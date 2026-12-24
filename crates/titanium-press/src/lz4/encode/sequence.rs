//! What the parsers of all levels share: reading the input and writing
//! sequences.

use crate::lz4::block::{MAX_CODE, MIN_MATCH};

/// So many bytes at the end of a block are literals.
pub(super) const LAST_LITERALS: usize = 5;
/// The last match starts at least so many bytes before the end of a block.
pub(super) const MATCH_MARGIN: usize = 12;

/// The bytes that `len` bytes of input take at most: one literal run, with a
/// token and the rest of its length.
pub(super) const fn bound(len: usize) -> usize {
    len + len / 255 + 16
}

/// The little-endian word of 4 bytes at `at`.
#[inline(always)]
pub(super) fn u32_at(data: &[u8], at: usize) -> u32 {
    let mut word = [0; 4];
    word.copy_from_slice(&data[at..at + 4]);
    u32::from_le_bytes(word)
}

/// The little-endian word of 8 bytes at `at`.
#[inline(always)]
pub(super) fn u64_at(data: &[u8], at: usize) -> u64 {
    let mut word = [0; 8];
    word.copy_from_slice(&data[at..at + 8]);
    u64::from_le_bytes(word)
}

/// How many bytes from `a` and `b` on (`a < b`) are equal, before `end`.
#[inline(always)]
pub(super) fn common(data: &[u8], a: usize, b: usize, end: usize) -> usize {
    let mut len = 0;
    while b + len + 8 <= end {
        let differs = u64_at(data, a + len) ^ u64_at(data, b + len);
        if differs != 0 {
            return len + (differs.trailing_zeros() / 8) as usize;
        }
        len += 8;
    }
    while b + len < end && data[a + len] == data[b + len] {
        len += 1;
    }
    len
}

/// How many bytes before `a` and `b` (`a < b`) are equal, down to `low` for
/// `b` and the start of the data for `a`.
#[inline(always)]
pub(super) fn common_before(data: &[u8], a: usize, b: usize, low: usize) -> usize {
    let most = a.min(b - low);
    let mut len = 0;
    while len < most && a - len >= 8 {
        let differs = u64_at(data, a - len - 8) ^ u64_at(data, b - len - 8);
        if differs != 0 {
            return most.min(len + (differs.leading_zeros() / 8) as usize);
        }
        len += 8;
    }
    while len < most && data[a - len - 1] == data[b - len - 1] {
        len += 1;
    }
    len.min(most)
}

/// The sequences of a block, or of a part of it, as they are stored.
pub(super) struct Sequences<'a> {
    /// The input, with the literals.
    data: &'a [u8],
    /// Where the literals of the next sequence start.
    pub(super) anchor: usize,
    /// The sequences are in `out[..len]`. The rest has room for them all:
    /// [`bound`] of the input.
    out: &'a mut [u8],
    pub(super) len: usize,
}

impl<'a> Sequences<'a> {
    /// Appends to the sequences in `out[..len]`, whose last match ends
    /// before `anchor`.
    pub(super) fn new(data: &'a [u8], anchor: usize, out: &'a mut [u8], len: usize) -> Self {
        Self {
            data,
            anchor,
            out,
            len,
        }
    }

    /// Adds the literals up to `at` and the match there, of `len` bytes.
    #[inline(always)]
    pub(super) fn push(&mut self, at: usize, distance: usize, len: usize) {
        let code = len - MIN_MATCH;
        let run = at - self.anchor;
        let short = code.min(MAX_CODE) as u8;
        // A short run is copied with a margin, like most runs.
        if run < MAX_CODE
            && let Some(literals) = self.data.get(self.anchor..self.anchor + 16)
            && let Some(out) = self.out.get_mut(self.len..self.len + 17)
        {
            out[0] = (run as u8) << 4 | short;
            out[1..].copy_from_slice(literals);
            self.len += 1 + run;
        } else {
            self.len = put_run(self.out, self.len, &self.data[self.anchor..at], short);
        }
        self.out[self.len..self.len + 2].copy_from_slice(&(distance as u16).to_le_bytes());
        self.len += 2;
        if code >= MAX_CODE {
            self.len = put_length(self.out, self.len, code - MAX_CODE);
        }
        self.anchor = at + len;
    }
}

/// Writes a token with the match length `code` and the literals after it to
/// `out[at..]`. Returns the end of them.
pub(super) fn put_run(out: &mut [u8], at: usize, literals: &[u8], code: u8) -> usize {
    let at = put_token(out, at, literals.len(), code);
    let end = at + literals.len();
    out[at..end].copy_from_slice(literals);
    end
}

/// Writes a token for `run` literals and the match length `code` to
/// `out[at..]`, and the rest of the literal length. Returns the end of it.
pub(in crate::lz4) fn put_token(out: &mut [u8], at: usize, run: usize, code: u8) -> usize {
    out[at] = (run.min(MAX_CODE) as u8) << 4 | code;
    if run < MAX_CODE {
        at + 1
    } else {
        put_length(out, at + 1, run - MAX_CODE)
    }
}

/// Writes the part of a length that is not in the token. Returns the end of
/// it.
fn put_length(out: &mut [u8], at: usize, rest: usize) -> usize {
    let full = rest / 255;
    out[at..at + full].fill(255);
    out[at + full] = (rest % 255) as u8;
    at + full + 1
}
