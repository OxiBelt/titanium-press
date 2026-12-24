//! The static dictionary and its word transforms (RFC 7932 section 8,
//! Appendices A and B).
//!
//! A distance beyond the window names a word of the dictionary and one of
//! 121 transforms, which put a prefix and a suffix around the word and
//! change some of its bytes.

use Change::{FermentAll, FermentFirst, Identity, OmitFirst, OmitLast};

/// The words, in the order of their lengths.
static WORDS: &[u8; 122_784] = include_bytes!("dictionary.bin");

/// The shortest and the longest word.
pub(super) const MIN_WORD: usize = 4;
pub(super) const MAX_WORD: usize = 24;
/// The most bytes that a transform makes of a word.
pub(super) const MAX_TRANSFORMED: usize = MAX_WORD + 13;

/// The binary logarithm of the number of words of each length.
pub(super) const INDEX_BITS: [u8; MAX_WORD + 1] = [
    0, 0, 0, 0, 10, 10, 11, 11, 10, 10, 10, 10, 10, 9, 9, 8, 7, 7, 8, 7, 7, 6, 6, 5, 5,
];

/// Where the words of each length start.
const OFFSETS: [u32; MAX_WORD + 1] = {
    let mut offsets = [0; MAX_WORD + 1];
    let mut len = MIN_WORD;
    while len < MAX_WORD {
        offsets[len + 1] = offsets[len] + ((len as u32) << INDEX_BITS[len]);
        len += 1;
    }
    offsets
};

/// A word. `len` is from [`MIN_WORD`] to [`MAX_WORD`], and `index` is below
/// the number of words of this length.
#[inline]
pub(super) fn word(len: usize, index: usize) -> &'static [u8] {
    let start = OFFSETS[len] as usize + index * len;
    &WORDS[start..start + len]
}

/// The first four bytes of a word, little-endian.
pub(super) const fn first_bytes(len: usize, index: usize) -> u32 {
    let at = OFFSETS[len] as usize + index * len;
    u32::from_le_bytes([WORDS[at], WORDS[at + 1], WORDS[at + 2], WORDS[at + 3]])
}

/// What a transform does with the bytes of the word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Identity,
    /// Turns the first letter into upper case, in a rough way that also
    /// changes other UTF-8 characters.
    FermentFirst,
    /// Does the same with every letter.
    FermentAll,
    /// Leaves out so many of the first bytes.
    OmitFirst(u8),
    /// Leaves out so many of the last bytes.
    OmitLast(u8),
}

/// A word transform.
#[derive(Clone, Copy, Debug)]
pub(super) struct Transform {
    pub(super) prefix: &'static [u8],
    pub(super) change: Change,
    pub(super) suffix: &'static [u8],
}

impl Transform {
    /// Writes the transformed `word` to the start of `out` and returns its
    /// length, 0 to [`MAX_TRANSFORMED`].
    pub(super) fn apply(&self, word: &[u8], out: &mut [u8; MAX_TRANSFORMED]) -> usize {
        let len = word.len();
        let word = match self.change {
            OmitFirst(n) => &word[len.min(usize::from(n))..],
            OmitLast(n) => &word[..len.saturating_sub(usize::from(n))],
            _ => word,
        };
        let start = self.prefix.len();
        let end = start + word.len();
        let total = end + self.suffix.len();
        out[..start].copy_from_slice(self.prefix);
        out[start..end].copy_from_slice(word);
        out[end..total].copy_from_slice(self.suffix);
        let word = &mut out[start..end];
        match self.change {
            FermentFirst => {
                ferment(word);
            }
            FermentAll => {
                let mut at = 0;
                while at < word.len() {
                    at += ferment(&mut word[at..]);
                }
            }
            _ => {}
        }
        total
    }
}

/// Changes the character at the start of `bytes`, which is not empty, and
/// returns its length. It may be longer than `bytes`.
fn ferment(bytes: &mut [u8]) -> usize {
    let (at, flip, len) = match bytes[0] {
        b'a'..=b'z' => (0, 32, 1),
        0..=191 => return 1,
        192..=223 => (1, 32, 2),
        224..=255 => (2, 5, 3),
    };
    if let Some(byte) = bytes.get_mut(at) {
        *byte ^= flip;
    }
    len
}

const fn t(prefix: &'static [u8], change: Change, suffix: &'static [u8]) -> Transform {
    Transform {
        prefix,
        change,
        suffix,
    }
}

/// The transforms, by their ID.
pub(super) static TRANSFORMS: [Transform; 121] = [
    t(b"", Identity, b""),
    t(b"", Identity, b" "),
    t(b" ", Identity, b" "),
    t(b"", OmitFirst(1), b""),
    t(b"", FermentFirst, b" "),
    t(b"", Identity, b" the "),
    t(b" ", Identity, b""),
    t(b"s ", Identity, b" "),
    t(b"", Identity, b" of "),
    t(b"", FermentFirst, b""),
    t(b"", Identity, b" and "),
    t(b"", OmitFirst(2), b""),
    t(b"", OmitLast(1), b""),
    t(b", ", Identity, b" "),
    t(b"", Identity, b", "),
    t(b" ", FermentFirst, b" "),
    t(b"", Identity, b" in "),
    t(b"", Identity, b" to "),
    t(b"e ", Identity, b" "),
    t(b"", Identity, b"\""),
    t(b"", Identity, b"."),
    t(b"", Identity, b"\">"),
    t(b"", Identity, b"\n"),
    t(b"", OmitLast(3), b""),
    t(b"", Identity, b"]"),
    t(b"", Identity, b" for "),
    t(b"", OmitFirst(3), b""),
    t(b"", OmitLast(2), b""),
    t(b"", Identity, b" a "),
    t(b"", Identity, b" that "),
    t(b" ", FermentFirst, b""),
    t(b"", Identity, b". "),
    t(b".", Identity, b""),
    t(b" ", Identity, b", "),
    t(b"", OmitFirst(4), b""),
    t(b"", Identity, b" with "),
    t(b"", Identity, b"'"),
    t(b"", Identity, b" from "),
    t(b"", Identity, b" by "),
    t(b"", OmitFirst(5), b""),
    t(b"", OmitFirst(6), b""),
    t(b" the ", Identity, b""),
    t(b"", OmitLast(4), b""),
    t(b"", Identity, b". The "),
    t(b"", FermentAll, b""),
    t(b"", Identity, b" on "),
    t(b"", Identity, b" as "),
    t(b"", Identity, b" is "),
    t(b"", OmitLast(7), b""),
    t(b"", OmitLast(1), b"ing "),
    t(b"", Identity, b"\n\t"),
    t(b"", Identity, b":"),
    t(b" ", Identity, b". "),
    t(b"", Identity, b"ed "),
    t(b"", OmitFirst(9), b""),
    t(b"", OmitFirst(7), b""),
    t(b"", OmitLast(6), b""),
    t(b"", Identity, b"("),
    t(b"", FermentFirst, b", "),
    t(b"", OmitLast(8), b""),
    t(b"", Identity, b" at "),
    t(b"", Identity, b"ly "),
    t(b" the ", Identity, b" of "),
    t(b"", OmitLast(5), b""),
    t(b"", OmitLast(9), b""),
    t(b" ", FermentFirst, b", "),
    t(b"", FermentFirst, b"\""),
    t(b".", Identity, b"("),
    t(b"", FermentAll, b" "),
    t(b"", FermentFirst, b"\">"),
    t(b"", Identity, b"=\""),
    t(b" ", Identity, b"."),
    t(b".com/", Identity, b""),
    t(b" the ", Identity, b" of the "),
    t(b"", FermentFirst, b"'"),
    t(b"", Identity, b". This "),
    t(b"", Identity, b","),
    t(b".", Identity, b" "),
    t(b"", FermentFirst, b"("),
    t(b"", FermentFirst, b"."),
    t(b"", Identity, b" not "),
    t(b" ", Identity, b"=\""),
    t(b"", Identity, b"er "),
    t(b" ", FermentAll, b" "),
    t(b"", Identity, b"al "),
    t(b" ", FermentAll, b""),
    t(b"", Identity, b"='"),
    t(b"", FermentAll, b"\""),
    t(b"", FermentFirst, b". "),
    t(b" ", Identity, b"("),
    t(b"", Identity, b"ful "),
    t(b" ", FermentFirst, b". "),
    t(b"", Identity, b"ive "),
    t(b"", Identity, b"less "),
    t(b"", FermentAll, b"'"),
    t(b"", Identity, b"est "),
    t(b" ", FermentFirst, b"."),
    t(b"", FermentAll, b"\">"),
    t(b" ", Identity, b"='"),
    t(b"", FermentFirst, b","),
    t(b"", Identity, b"ize "),
    t(b"", FermentAll, b"."),
    t(b"\xc2\xa0", Identity, b""),
    t(b" ", Identity, b","),
    t(b"", FermentFirst, b"=\""),
    t(b"", FermentAll, b"=\""),
    t(b"", Identity, b"ous "),
    t(b"", FermentAll, b", "),
    t(b"", FermentFirst, b"='"),
    t(b" ", FermentFirst, b","),
    t(b" ", FermentAll, b"=\""),
    t(b" ", FermentAll, b", "),
    t(b"", FermentAll, b","),
    t(b"", FermentAll, b"("),
    t(b"", FermentAll, b". "),
    t(b" ", FermentAll, b"."),
    t(b"", FermentAll, b"='"),
    t(b" ", FermentAll, b". "),
    t(b" ", FermentFirst, b"=\""),
    t(b" ", FermentAll, b"='"),
    t(b" ", FermentFirst, b"='"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checksum::Crc32;

    #[test]
    fn the_data_has_the_check_values_of_the_rfc() {
        assert_eq!(Crc32::checksum(WORDS), 0x5136_cb04);
        let end = OFFSETS[MAX_WORD] as usize + (MAX_WORD << INDEX_BITS[MAX_WORD]);
        assert_eq!(end, WORDS.len());
        // The transforms as Appendix B turns them into bytes.
        let mut bytes = Vec::new();
        for t in &TRANSFORMS {
            bytes.extend_from_slice(t.prefix);
            bytes.push(0);
            bytes.push(match t.change {
                Identity => 0,
                FermentFirst => 1,
                FermentAll => 2,
                OmitFirst(n) => 2 + n,
                OmitLast(n) => 11 + n,
            });
            bytes.extend_from_slice(t.suffix);
            bytes.push(0);
        }
        assert_eq!(bytes.len(), 648);
        assert_eq!(Crc32::checksum(&bytes), 0x3d96_5f81);
    }

    fn apply(id: usize, word: &[u8]) -> Vec<u8> {
        let mut out = [0; MAX_TRANSFORMED];
        let len = TRANSFORMS[id].apply(word, &mut out);
        out[..len].to_vec()
    }

    #[test]
    fn transforms_change_words() {
        assert_eq!(word(4, 0), b"time");
        assert_eq!(apply(0, b"time"), b"time");
        assert_eq!(apply(5, b"time"), b"time the ");
        assert_eq!(apply(9, b"time"), b"Time");
        assert_eq!(apply(44, b"time"), b"TIME");
        assert_eq!(apply(3, b"time"), b"ime");
        assert_eq!(apply(12, b"time"), b"tim");
        assert_eq!(apply(49, b"time"), b"timing ");
        assert_eq!(apply(73, b"time"), b" the time of the ");
        // More bytes to leave out than there are.
        assert_eq!(apply(54, b"time"), b"");
        assert_eq!(apply(64, b"time"), b"");
        // Two and three bytes for a character, also cut short.
        assert_eq!(apply(44, "\u{e9}a".as_bytes()), "\u{c9}A".as_bytes());
        assert_eq!(
            apply(44, &[0xe2, 0x82, 0xac, b'z']),
            [0xe2, 0x82, 0xa9, b'Z']
        );
        assert_eq!(apply(44, &[b'a', 0xc3]), [b'A', 0xc3]);
        assert_eq!(apply(9, &[0xe2, 0x82]), [0xe2, 0x82]);
    }

    #[test]
    fn no_transformed_word_is_too_long() {
        let longest = |t: &Transform| {
            let mut out = [0; MAX_TRANSFORMED];
            t.apply(word(MAX_WORD, 0), &mut out)
        };
        assert_eq!(TRANSFORMS.iter().map(longest).max(), Some(MAX_TRANSFORMED));
    }
}
