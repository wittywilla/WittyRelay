// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A file's password as text: the same whether it is typed on a phone, a television or a computer.

use unicode_normalization::{UnicodeNormalization, char::is_public_assigned};

/// The fewest characters in one of a person's own.
pub const SHORTEST: usize = 12;
const LONGEST: usize = 256;
/// How many words are made: 66 bits.
const WORDS: usize = 6;

/// It holds characters no keyboard types, or far too many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotAPassword;

/// The text that is worked on: letters in one form, and any row of spaces and dashes as one space. Words alone are also
/// taken without regard to capitals, which phones put at the start by themselves.
pub fn normal(typed: &str) -> Result<String, NotAPassword> {
    if typed.chars().count() > LONGEST {
        return Err(NotAPassword);
    }
    let mut out = String::with_capacity(typed.len());
    for c in typed.trim().nfkc() {
        if c.is_whitespace() || matches!(c, '-' | '\u{2010}'..='\u{2015}' | '\u{2212}') {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else if c.is_control() || !is_public_assigned(c) {
            return Err(NotAPassword);
        } else {
            out.push(c);
        }
    }
    let out = out.trim().to_owned();
    let words =
        out.split(' ').count() >= 4 && out.bytes().all(|b| b.is_ascii_alphabetic() || b == b' ');
    Ok(if words { out.to_ascii_lowercase() } else { out })
}

/// A strong one that is easy to read out and to type with a remote: six short English words.
pub fn made_words() -> Result<String, getrandom::Error> {
    let list = bip39::Language::English.word_list();
    let mut random = [0_u8; WORDS * 2];
    getrandom::fill(&mut random)?;
    // The list has 2048 words, so 11 bits pick one evenly.
    let words = random
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| list[usize::from(u16::from_be_bytes(*b)) % list.len()]);
    Ok(words.collect::<Vec<_>>().join(" "))
}
