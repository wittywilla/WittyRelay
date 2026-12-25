//! temporary: says what the control does
use quinn::congestion::{Bbr, BbrConfig, Controller, ControllerFactory};
use std::{any::Any, sync::Arc, time::Instant};
#[derive(Clone)]
struct Log {
    b: Bbr,
    at: Instant,
    last: Instant,
    lim: u32,
    n: u32,
    lost: u64,
    acked: u64,
}
impl Controller for Log {
    fn on_sent(&mut self, now: Instant, bytes: u64, l: u64) {
        self.b.on_sent(now, bytes, l)
    }
    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        a: bool,
        rtt: &quinn_proto::RttEstimator,
    ) {
        self.acked += bytes;
        self.b.on_ack(now, sent, bytes, a, rtt)
    }
    fn on_end_acks(&mut self, now: Instant, f: u64, a: bool, l: Option<u64>) {
        self.b.on_end_acks(now, f, a, l);
        self.n += 1;
        self.lim += u32::from(a);
        if now - self.last > std::time::Duration::from_millis(200) {
            eprintln!(
                "BBR {:p} {:?} win={} fly={f} acks={} limited={} acked={} lost={} {:?}",
                self,
                now - self.at,
                self.b.window(),
                self.n,
                self.lim,
                self.acked,
                self.lost,
                self.b
            );
            (self.last, self.n, self.lim, self.acked, self.lost) = (now, 0, 0, 0, 0);
        }
    }
    fn on_congestion_event(&mut self, now: Instant, s: Instant, p: bool, l: u64) {
        self.lost += l;
        self.b.on_congestion_event(now, s, p, l)
    }
    fn on_mtu_update(&mut self, m: u16) {
        self.b.on_mtu_update(m)
    }
    fn window(&self) -> u64 {
        self.b.window()
    }
    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }
    fn initial_window(&self) -> u64 {
        self.b.initial_window()
    }
    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}
struct F(Arc<BbrConfig>);
impl ControllerFactory for F {
    fn build(self: Arc<Self>, now: Instant, m: u16) -> Box<dyn Controller> {
        Box::new(Log {
            b: Bbr::new(self.0.clone(), m),
            at: now,
            last: now,
            lim: 0,
            n: 0,
            lost: 0,
            acked: 0,
        })
    }
}
pub(crate) fn factory() -> Arc<dyn ControllerFactory + Send + Sync> {
    Arc::new(F(Arc::new(BbrConfig::default())))
}
