//! What the match finders share: loads, hashes, the lengths of matches, and
//! the parse that they write.
//!
//! A finder works on a slice that ends with the current block and starts
//! with the history that it may use. Its tables hold positions in the slice,
//! plus 1 so that 0 is no position. It never looks past the end of the block,
//! so what it finds does not depend on whether more input is there already.

use alloc::vec::Vec;

use super::Sequence;
use crate::zstd::frame::BLOCK_MAX;

/// The bytes that a finder loads at once. It does not start a match, or
/// insert a position, with fewer left.
pub(super) const LOAD: usize = 8;

/// The shortest match that a finder looks for.
pub(super) const FOUND_MIN: usize = 4;

/// The bytes that a short copy of literals writes.
const SHORT: usize = 16;

/// Loads four little-endian bytes.
///
/// The data is always shorter than 4 GiB. To say so makes the bounds check a
/// single comparison.
#[inline(always)]
pub(super) fn load_u32(data: &[u8], at: usize) -> u32 {
    let at = at as u32 as usize;
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap_or_default())
}

/// Loads eight little-endian bytes.
#[inline(always)]
pub(super) fn load_u64(data: &[u8], at: usize) -> u64 {
    let at = at as u32 as usize;
    u64::from_le_bytes(data[at..at + 8].try_into().unwrap_or_default())
}

/// A hash of the first `BYTES` bytes of `word`, `log` bits long.
#[inline(always)]
pub(super) const fn hash<const BYTES: u32>(word: u64, log: u32) -> usize {
    let bytes = word << (64 - 8 * BYTES);
    (bytes.wrapping_mul(0x9E37_79B1_85EB_CA87) >> (64 - log)) as usize
}

/// How many bytes from `at` on are the same as from `earlier` on, up to the
/// end of the data.
#[inline(always)]
pub(super) fn common(data: &[u8], earlier: usize, at: usize) -> usize {
    let mut len = 0;
    while at + len + 8 <= data.len() {
        let difference = load_u64(data, earlier + len) ^ load_u64(data, at + len);
        if difference != 0 {
            return len + (difference.trailing_zeros() / 8) as usize;
        }
        len += 8;
    }
    while at + len < data.len() && data[earlier + len] == data[at + len] {
        len += 1;
    }
    len
}

/// How many bytes before `at`, at most `most`, are the same as before
/// `earlier`, which is not before `low`.
#[inline(always)]
pub(super) fn common_before(
    data: &[u8],
    earlier: usize,
    at: usize,
    low: usize,
    most: usize,
) -> usize {
    let most = most.min(earlier - low);
    let mut len = 0;
    // How many bytes are the same is hard to foresee, so there is no branch
    // for each of them.
    if earlier >= 8 {
        let difference = load_u64(data, earlier - 8) ^ load_u64(data, at - 8);
        len = (difference.leading_zeros() / 8) as usize;
        if len < 8 || most <= 8 {
            return len.min(most);
        }
    }
    while len < most && data[earlier - len - 1] == data[at - len - 1] {
        len += 1;
    }
    len
}

/// The last three offsets of a decoder, the most recent one first. One that
/// is not known is 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Offsets(pub(super) [u32; 3]);

impl Offsets {
    /// Those at the start of a frame.
    pub(crate) const FIRST: Self = Self([1, 4, 8]);
    /// Those where an encoder starts over, which does not know them.
    pub(crate) const UNKNOWN: Self = Self([0; 3]);

    /// Forgets the offsets above `most`, which a block may not use.
    pub(super) fn limit(&mut self, most: usize) {
        for offset in &mut self.0 {
            if *offset as usize > most {
                *offset = 0;
            }
        }
    }

    /// The offsets that the values 1 to 3 stand for in a sequence with this
    /// number of literals. One that is 0, or far too large, is none.
    #[inline(always)]
    pub(super) const fn choices(&self, literals: u32) -> [u32; 3] {
        let [first, second, third] = self.0;
        if literals > 0 {
            [first, second, third]
        } else {
            [second, third, first.wrapping_sub(1)]
        }
    }

    /// The value that stands for `offset` in a sequence with this number of
    /// literals (RFC 8878 section 3.1.1.5): the number of a repeat offset, or
    /// the offset plus 3. Updates the offsets like a decoder.
    #[inline(always)]
    pub(super) const fn take(&mut self, offset: u32, literals: usize) -> u32 {
        let [first, second, third] = self.0;
        if literals > 0 {
            if offset == first {
                return 1;
            }
            if offset == second {
                self.0 = [second, first, third];
                return 2;
            }
            if offset == third {
                self.0 = [third, first, second];
                return 3;
            }
        } else {
            if offset == second {
                self.0 = [second, first, third];
                return 1;
            }
            if offset == third {
                self.0 = [third, first, second];
                return 2;
            }
        }
        self.0 = [offset, first, second];
        if literals == 0 && offset + 1 == first {
            return 3;
        }
        offset + 3
    }
}

/// Some literals and a match after them, or without one at the end of a
/// block: then all but the number of literals is 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Token {
    pub(super) literals: u32,
    pub(super) offset: u32,
    /// As in a [`Sequence`], for the last offsets of the parser.
    pub(super) offset_value: u32,
    pub(super) len: u32,
}

impl Token {
    pub(super) const NONE: Self = Self {
        literals: 0,
        offset: 0,
        offset_value: 0,
        len: 0,
    };

    /// The bytes that it stands for.
    #[inline(always)]
    pub(super) const fn size(&self) -> usize {
        self.literals as usize + self.len as usize
    }

    #[inline(always)]
    pub(super) const fn sequence(&self) -> Sequence {
        Sequence {
            literals: self.literals,
            offset_value: self.offset_value,
            match_len: self.len,
        }
    }
}

/// The literals and sequences of a block.
#[derive(Clone, Debug)]
pub(crate) struct Parse {
    /// The literals, and room for more.
    pub(super) bytes: Vec<u8>,
    /// The number of literals.
    pub(super) len: usize,
    pub(super) sequences: Vec<Sequence>,
    pub(crate) offsets: Offsets,
}

impl Parse {
    pub(crate) const fn new() -> Self {
        Self {
            bytes: Vec::new(),
            len: 0,
            sequences: Vec::new(),
            offsets: Offsets::FIRST,
        }
    }

    /// Starts a block of `size` bytes.
    pub(crate) fn start(&mut self, size: usize) {
        debug_assert!(size <= BLOCK_MAX);
        if self.bytes.len() < size + SHORT {
            self.bytes.resize(size + SHORT, 0);
        }
        self.len = 0;
        self.sequences.clear();
    }

    pub(crate) fn literals(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    pub(crate) fn sequences(&self) -> &[Sequence] {
        &self.sequences
    }

    /// Appends the literals `data[from..to]`.
    #[inline(always)]
    pub(super) fn push_literals(&mut self, data: &[u8], from: usize, to: usize) {
        let count = to - from;
        let start = self.len;
        self.len += count;
        if count <= SHORT
            && let Some(bytes) = data.get(from..from + SHORT)
        {
            self.bytes[start..start + SHORT].copy_from_slice(bytes);
        } else {
            self.bytes[start..start + count].copy_from_slice(&data[from..to]);
        }
    }

    /// Appends the literals `data[from..at]` and a match of `len` bytes.
    #[inline(always)]
    pub(super) fn push(&mut self, data: &[u8], from: usize, at: usize, offset: usize, len: usize) {
        self.push_literals(data, from, at);
        let offset_value = self.offsets.take(offset as u32, at - from);
        self.sequences.push(Sequence {
            literals: (at - from) as u32,
            offset_value,
            match_len: len as u32,
        });
    }
}

/// A match that a finder found.
#[derive(Clone, Copy, Debug)]
pub(super) struct Found {
    pub(super) at: usize,
    pub(super) offset: usize,
    pub(super) len: usize,
}

/// The length of the match at `at` with one of the last offsets, if there
/// is one.
#[inline(always)]
pub(super) fn repeat(data: &[u8], at: usize, offset: usize) -> Option<usize> {
    (offset != 0 && load_u32(data, at - offset) == load_u32(data, at))
        .then(|| FOUND_MIN + common(data, at - offset + FOUND_MIN, at + FOUND_MIN))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_lengths() {
        let mut data = vec![7; 100];
        for end in 60..100 {
            for differs in 40..end {
                data[differs] = 8;
                assert_eq!(common(&data[..end], 3, 40), differs - 40);
                data[differs] = 7;
            }
            assert_eq!(common(&data[..end], 3, 40), end - 40);
        }
        data[10] = 8;
        assert_eq!(common_before(&data, 20, 50, 0, 50), 9);
        assert_eq!(common_before(&data, 20, 50, 0, 5), 5);
        assert_eq!(common_before(&data, 20, 50, 17, 50), 3);
        for differs in 0..30 {
            let mut data = vec![7; 100];
            data[differs] = 8;
            for (earlier, low) in [(30, 0), (30, 25), (9, 0), (8, 0), (7, 0), (4, 4)] {
                for most in [0, 1, 7, 8, 9, 40] {
                    let same = if differs < earlier {
                        earlier - differs - 1
                    } else {
                        earlier
                    };
                    let len = same.min(earlier - low).min(most);
                    assert_eq!(common_before(&data, earlier, 50, low, most), len);
                }
            }
        }
    }

    #[test]
    fn offsets_are_those_of_a_decoder() {
        // RFC 8878 table 18, the other way around.
        let mut offsets = Offsets::FIRST;
        for (offset, literals, value, after) in [
            (1111, 11, 1114, [1111, 1, 4]),
            (1111, 22, 1, [1111, 1, 4]),
            (2222, 22, 2225, [2222, 1111, 1]),
            (3333, 33, 3336, [3333, 2222, 1111]),
            (2222, 22, 2, [2222, 3333, 1111]),
            (1111, 33, 3, [1111, 2222, 3333]),
            (1110, 0, 3, [1110, 1111, 2222]),
            (1111, 0, 1, [1111, 1110, 2222]),
            (2222, 0, 2, [2222, 1111, 1110]),
            (2222, 0, 2225, [2222, 2222, 1111]),
        ] {
            assert_eq!(offsets.take(offset, literals), value);
            assert_eq!(offsets.0, after);
        }
        // Offsets that are not known are none.
        let mut offsets = Offsets::UNKNOWN;
        assert_eq!(offsets.take(5, 0), 8);
        assert_eq!(offsets.take(5, 1), 1);
        assert_eq!(offsets.take(9, 1), 12);
        assert_eq!(offsets.0, [9, 5, 0]);
    }
}
