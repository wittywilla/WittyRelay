// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! How much to have under way at once.
//!
//! SCTP sends more and more until something is lost, and then takes long to get back: on a slow line with little room
//! that costs half its speed. So what is handed to it is limited to about what the line holds, measured from what the
//! browser confirms: the fastest it got through times the shortest time that took (the idea of BBR).

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const LEAST: usize = 128 * 1024;
const MOST: usize = 4 * 1024 * 1024;
/// The shortest time is measured again this often, with less under way for a moment.
const AGAIN: Duration = Duration::from_secs(15);
const MARKS: usize = 4096;

struct Mark {
    /// What had been written with this message.
    until: u64,
    at: Instant,
    /// What was confirmed by then, and when that was.
    confirmed: u64,
    confirmed_at: Instant,
    /// There was nothing more to send.
    idle: bool,
}

pub(crate) struct Pace {
    written: u64,
    confirmed: u64,
    confirmed_at: Instant,
    marks: VecDeque<Mark>,
    /// Bytes a second, and when that was measured.
    rates: VecDeque<(f64, Instant)>,
    trip: Duration,
    trip_at: Instant,
    /// The shortest since a new measurement began.
    probing: Option<(Instant, Duration)>,
    /// The speed at the last look, and how often it hadn't grown.
    was: (f64, u32),
    looked: Instant,
    idle: bool,
}

impl Pace {
    pub(crate) fn new(now: Instant) -> Pace {
        Pace {
            written: 0,
            confirmed: 0,
            confirmed_at: now,
            marks: VecDeque::new(),
            rates: VecDeque::new(),
            trip: Duration::MAX,
            trip_at: now,
            probing: None,
            was: (0.0, 0),
            looked: now,
            idle: true,
        }
    }

    fn rate(&self) -> f64 {
        self.rates.iter().map(|r| r.0).fold(0.0, f64::max)
    }

    /// The most that may be written and unconfirmed.
    pub(crate) fn most(&self) -> usize {
        if self.trip == Duration::MAX {
            return LEAST;
        }
        let holds = self.rate() * self.trip.as_secs_f64();
        if self.probing.is_some() {
            return (holds / 2.0) as usize + 16 * 1024;
        }
        // Twice as much while it still gets faster.
        let gain = if self.was.1 < 3 { 2.0 } else { 1.5 };
        ((holds * gain) as usize + 32 * 1024).clamp(LEAST, MOST)
    }

    pub(crate) fn wrote(&mut self, bytes: usize, now: Instant) {
        if self.written == self.confirmed {
            // After a pause the time without anything to confirm isn't the line's.
            self.confirmed_at = now;
        }
        self.written += bytes as u64;
        if self.marks.len() < MARKS {
            self.marks.push_back(Mark {
                until: self.written,
                at: now,
                confirmed: self.confirmed,
                confirmed_at: self.confirmed_at,
                idle: self.idle,
            });
        }
    }

    /// Nothing waits to be written, though more would be allowed.
    pub(crate) fn ran_dry(&mut self, dry: bool) {
        self.idle = dry;
    }

    /// Begins to count anew: what is under way changed without anything being confirmed.
    pub(crate) fn forget(&mut self, under_way: usize, now: Instant) {
        self.confirmed = self
            .written
            .saturating_sub(under_way as u64)
            .max(self.confirmed);
        self.confirmed_at = now;
        self.marks.clear();
    }

    /// `under_way` is what was written and isn't confirmed yet.
    pub(crate) fn heard(&mut self, under_way: usize, now: Instant) {
        let confirmed = self.written.saturating_sub(under_way as u64);
        if confirmed <= self.confirmed {
            return;
        }
        self.confirmed = confirmed;
        self.confirmed_at = now;
        let mut last = None;
        while self.marks.front().is_some_and(|m| m.until <= confirmed) {
            last = self.marks.pop_front();
        }
        let Some(mark) = last else { return };
        let took = now.saturating_duration_since(mark.at);
        if took <= self.trip {
            (self.trip, self.trip_at) = (took.max(Duration::from_micros(100)), now);
        }
        let over = now
            .saturating_duration_since(mark.confirmed_at)
            .max(self.trip);
        let rate = (confirmed - mark.confirmed) as f64 / over.as_secs_f64();
        if !mark.idle || rate > self.rate() {
            let old = (self.trip * 10).max(Duration::from_secs(2));
            self.rates
                .retain(|(r, at)| *r > rate && now.saturating_duration_since(*at) < old);
            self.rates.push_back((rate, now));
        }
        if now.saturating_duration_since(self.looked) >= self.trip {
            self.looked = now;
            let rate = self.rate();
            if rate > self.was.0 * 1.25 {
                self.was = (rate, 0);
            } else if !mark.idle {
                self.was.1 += 1;
            }
        }
        match &mut self.probing {
            Some((since, shortest)) => {
                *shortest = took.min(*shortest);
                let shortest = *shortest;
                if now.saturating_duration_since(*since)
                    > (self.trip * 3).max(Duration::from_millis(100))
                {
                    (self.trip, self.trip_at, self.probing) = (shortest, now, None);
                }
            }
            None if now.saturating_duration_since(self.trip_at) > AGAIN => {
                self.probing = Some((now, took));
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line of so many bytes a second, with so much delay there and back. Returns the most that waited on it.
    fn run(rate: f64, trip: Duration, seconds: u64) -> (Pace, f64, f64) {
        let start = Instant::now();
        let mut pace = Pace::new(start);
        let step = Duration::from_millis(1);
        // When each piece is confirmed.
        let mut line: VecDeque<(Instant, usize)> = VecDeque::new();
        let (mut free, mut under_way, mut sent, mut waits) = (start, 0, 0_u64, Duration::ZERO);
        let mut now = start;
        while now < start + Duration::from_secs(seconds) {
            now += step;
            while line.front().is_some_and(|(at, _)| *at <= now) {
                under_way -= line.pop_front().unwrap().1;
            }
            pace.heard(under_way, now);
            pace.ran_dry(false);
            while under_way < pace.most() {
                let n = 16 * 1024;
                free = free.max(now) + Duration::from_secs_f64(n as f64 / rate);
                waits = waits.max(free - now);
                line.push_back((free + trip, n));
                under_way += n;
                sent += n as u64;
                pace.wrote(n, now);
            }
        }
        (pace, sent as f64 / seconds as f64, waits.as_secs_f64())
    }

    #[test]
    fn a_line_is_filled_and_little_waits_on_it() {
        for (mbit, ms) in [(20.0, 80), (50.0, 80), (500.0, 20), (100.0, 5), (4.0, 300)] {
            let rate = mbit * 125_000.0;
            let trip = Duration::from_millis(ms);
            let (_, got, waits) = run(rate, trip, 40);
            assert!(got > rate * 0.85, "{mbit} Mbit/s, {ms} ms: {got}");
            let room = trip.as_secs_f64() * 1.3 + LEAST as f64 / rate + 0.02;
            assert!(waits < room, "{mbit} Mbit/s, {ms} ms: {waits} s waited");
        }
    }
}
