//! The first step of the encoder backwards: four equal bytes are followed
//! by a byte that says how often the same byte comes after them.

use alloc::vec::Vec;

use crate::bzip2::crc::Crc;

/// The equal bytes that a count follows.
const REPEATS: usize = 4;

/// Data that is a piece of a text and then one byte `count` times.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::bzip2) struct Span {
    /// The piece of the text.
    pub(in crate::bzip2) start: usize,
    pub(in crate::bzip2) end: usize,
    pub(in crate::bzip2) byte: u8,
    pub(in crate::bzip2) count: usize,
    /// Where the next span starts in the text.
    pub(in crate::bzip2) next: usize,
    /// The text ends where a count has to be.
    pub(in crate::bzip2) is_cut: bool,
}

impl Span {
    /// The span that starts at `start`, where no run has begun yet; `None`
    /// at the end of the text.
    #[inline]
    pub(in crate::bzip2) fn new(text: &[u8], start: usize) -> Option<Self> {
        if start >= text.len() {
            return None;
        }
        let mut span = Self {
            start,
            end: text.len(),
            next: text.len(),
            ..Self::default()
        };
        if let Some(at) = repeats(text, start) {
            span.end = at + REPEATS;
            span.byte = text[at];
            match text.get(span.end) {
                Some(&count) => {
                    span.count = count.into();
                    span.next = span.end + 1;
                }
                None => span.is_cut = true,
            }
        }
        Some(span)
    }

    pub(in crate::bzip2) fn len(&self) -> usize {
        self.end - self.start + self.count
    }
}

/// The first place at or after `start` that has [`REPEATS`] equal bytes.
#[inline]
fn repeats(text: &[u8], start: usize) -> Option<usize> {
    const ONES: u64 = u64::from_ne_bytes([1; 8]);
    /// The words that start at each of the four bytes.
    const WORDS: usize = 8 + REPEATS - 1;
    let mut at = start;
    while let Some(chunk) = text.get(at..).and_then(|rest| rest.first_chunk::<WORDS>()) {
        let word = |i: usize| {
            let mut bytes = [0; 8];
            bytes.copy_from_slice(&chunk[i..i + 8]);
            u64::from_le_bytes(bytes)
        };
        // A byte is zero where the four bytes from there on are equal.
        let first = word(0);
        let differ = (first ^ word(1)) | (first ^ word(2)) | (first ^ word(3));
        let zeros = differ.wrapping_sub(ONES) & !differ & (ONES << 7);
        if zeros != 0 {
            return Some(at + zeros.trailing_zeros() as usize / 8);
        }
        at += 8;
    }
    let rest = text.get(at..)?;
    let found = rest.windows(REPEATS).position(|w| w == [w[0]; REPEATS]);
    found.map(|i| at + i)
}

/// What a text stands for: the number of bytes, their checksum, and whether
/// it is cut where a count has to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bzip2) struct Measure {
    pub(in crate::bzip2) len: u64,
    pub(in crate::bzip2) checksum: u32,
    pub(in crate::bzip2) is_cut: bool,
}

/// Measures the data that `text` stands for.
pub(in crate::bzip2) fn measure(text: &[u8]) -> Measure {
    let mut crc = Crc::new();
    let (mut at, mut len, mut is_cut) = (0, 0, false);
    while let Some(span) = Span::new(text, at) {
        crc.update(&text[span.start..span.end]);
        crc.fill(span.byte, span.count);
        len += span.len() as u64;
        is_cut = span.is_cut;
        at = span.next;
    }
    Measure {
        len,
        checksum: crc.value(),
        is_cut,
    }
}

/// Appends the data that `text` stands for to `out`, at most `room` bytes
/// of it; returns `None` if there is more, else whether the text is cut
/// where a count has to be.
pub(in crate::bzip2) fn append(text: &[u8], out: &mut Vec<u8>, mut room: u64) -> Option<bool> {
    let (mut at, mut is_cut) = (0, false);
    while let Some(span) = Span::new(text, at) {
        room = room.checked_sub(span.len() as u64)?;
        out.extend_from_slice(&text[span.start..span.end]);
        out.resize(out.len() + span.count, span.byte);
        is_cut = span.is_cut;
        at = span.next;
    }
    Some(is_cut)
}

/// Gives out the data that a text stands for in pieces of any size.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::bzip2) struct Expander {
    /// What is left of the current span.
    span: Span,
}

impl Expander {
    /// Writes the next data to `out` from `pos` on. Returns whether that was
    /// the rest of it.
    pub(in crate::bzip2) fn write(&mut self, text: &[u8], out: &mut [u8], pos: &mut usize) -> bool {
        loop {
            let span = &mut self.span;
            let room = &mut out[*pos..];
            let now = room.len().min(span.end - span.start);
            room[..now].copy_from_slice(&text[span.start..span.start + now]);
            span.start += now;
            let room = &mut room[now..];
            let fill = room.len().min(span.count);
            room[..fill].fill(span.byte);
            span.count -= fill;
            *pos += now + fill;
            if span.len() > 0 {
                return false;
            }
            match Span::new(text, span.next) {
                Some(next) => self.span = next,
                None => return true,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The definition: one byte after the other.
    fn expand(text: &[u8]) -> (Vec<u8>, bool) {
        let mut out = Vec::new();
        let mut equal = 0;
        for &byte in text {
            if equal == REPEATS {
                let last = out[out.len() - 1];
                out.resize(out.len() + usize::from(byte), last);
                equal = 0;
            } else {
                equal = if equal > 0 && out.last() == Some(&byte) {
                    equal + 1
                } else {
                    1
                };
                out.push(byte);
            }
        }
        (out, equal == REPEATS)
    }

    /// Texts with many runs, from few different bytes.
    fn texts() -> Vec<Vec<u8>> {
        let mut state = 1u32;
        let mut next = move || {
            state = state.wrapping_mul(0x9e37_79b1).wrapping_add(0x7f4a_7c15);
            state >> 16
        };
        let mut texts: Vec<Vec<u8>> = (0..400)
            .map(|i| {
                let values = 1 + i % 5;
                (0..next() % 90).map(|_| (next() % values) as u8).collect()
            })
            .collect();
        texts.push(b"aaaa\xffaaaa\0aaaa".to_vec());
        texts.push(b"aaaa\x04aaaabbbb\0\0\0\0\0\0".to_vec());
        texts
    }

    #[test]
    fn every_way_to_expand_agrees_with_the_definition() {
        for text in texts() {
            let (wanted, cut) = expand(&text);
            let measured = measure(&text);
            assert_eq!(measured.len, wanted.len() as u64);
            assert_eq!(measured.checksum, Crc::checksum(&wanted));
            assert_eq!(measured.is_cut, cut);
            let mut out = b"x".to_vec();
            assert_eq!(append(&text, &mut out, measured.len), Some(cut));
            assert_eq!(out[1..], wanted);
            if let Some(less) = measured.len.checked_sub(1) {
                assert_eq!(append(&text, &mut Vec::new(), less), None);
            }
            for piece in [1, 2, 3, 7, 64, 1000] {
                let mut expander = Expander::default();
                let mut out = Vec::new();
                loop {
                    let mut buffer = vec![0; piece];
                    let mut pos = 0;
                    let done = expander.write(&text, &mut buffer, &mut pos);
                    out.extend_from_slice(&buffer[..pos]);
                    if done {
                        break;
                    }
                    assert_eq!(pos, piece);
                }
                assert_eq!(out, wanted, "{piece}");
            }
        }
    }
}
