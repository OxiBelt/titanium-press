//! Finds the words of the static dictionary that the data has at a
//! position, with their transforms (RFC 7932 section 8).
//!
//! The words are sorted by a hash of their first four letters in lower
//! case, which one lookup finds in any spelling. Not considered are the
//! transforms that leave out the first bytes of a word and other spellings
//! of words that are not ASCII.

use super::super::super::dictionary::{
    Change, INDEX_BITS, MAX_TRANSFORMED, MAX_WORD, MIN_WORD, TRANSFORMS, word,
};

/// Used at compile time only.
const DATA: &[u8; 122_784] = include_bytes!("../../dictionary.bin");
/// The number of words.
const WORDS: usize = 13_504;
const HASH_BITS: u32 = 14;
const INDEX_MASK: u32 = (1 << 11) - 1;

struct Index {
    /// Where the words of each hash start in `words`.
    starts: [u16; (1 << HASH_BITS) + 1],
    /// The index of a word, above it the length minus [`MIN_WORD`], and in
    /// the upper half more bits of the hash.
    words: [u32; WORDS],
}

static INDEX: Index = index();

/// The hash of four bytes, the same for upper and lower case letters: the
/// place in the index and the bits to check.
#[inline(always)]
const fn hash(bytes: [u8; 4]) -> (usize, u32) {
    let mut folded = 0;
    let mut i = 0;
    while i < 4 {
        folded |= (bytes[i].to_ascii_lowercase() as u32) << (8 * i);
        i += 1;
    }
    let hash = folded.wrapping_mul(0x9e37_79b1);
    ((hash >> (32 - HASH_BITS)) as usize, hash & 0xffff)
}

const fn index() -> Index {
    let mut index = Index {
        starts: [0; (1 << HASH_BITS) + 1],
        words: [0; WORDS],
    };
    // Counts the words of each hash, then puts them in place.
    let mut place = false;
    loop {
        let mut len = MIN_WORD;
        let mut at = 0;
        while len <= MAX_WORD {
            let mut i = 0;
            while i < 1 << INDEX_BITS[len] {
                let (hash, check) = hash([DATA[at], DATA[at + 1], DATA[at + 2], DATA[at + 3]]);
                if place {
                    index.starts[hash] -= 1;
                    let entry = check << 16 | ((len - MIN_WORD) << 11 | i) as u32;
                    index.words[index.starts[hash] as usize] = entry;
                } else {
                    index.starts[hash] += 1;
                }
                at += len;
                i += 1;
            }
            len += 1;
        }
        if place {
            index.starts[1 << HASH_BITS] = WORDS as u16;
            return index;
        }
        let mut hash = 1;
        while hash < 1 << HASH_BITS {
            index.starts[hash] += index.starts[hash - 1];
            hash += 1;
        }
        place = true;
    }
}

/// How the letters of a word are written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Spelling {
    Plain,
    First,
    All,
}

/// The transforms with one prefix and spelling: their IDs and suffixes.
#[derive(Clone, Copy)]
struct Suffix {
    id: u8,
    len: u8,
    /// The suffix, little-endian, and the bits of it that count.
    bytes: u64,
    mask: u64,
}

/// The prefixes of transforms.
const PREFIXES: [&[u8]; 9] = [
    b"",
    b" ",
    b"s ",
    b", ",
    b"e ",
    b".",
    b" the ",
    b".com/",
    b"\xc2\xa0",
];

/// The transforms that add a suffix, by prefix and spelling, and where
/// those of each pair start.
static SUFFIXES: ([Suffix; TRANSFORMS_LEN], [u8; PREFIXES.len() * 3 + 1]) = suffixes();
const TRANSFORMS_LEN: usize = 121;

const fn same(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

const fn suffixes() -> ([Suffix; TRANSFORMS_LEN], [u8; PREFIXES.len() * 3 + 1]) {
    let none = Suffix {
        id: 0,
        len: 0,
        bytes: 0,
        mask: 0,
    };
    let mut table = [none; TRANSFORMS_LEN];
    let mut starts = [0; PREFIXES.len() * 3 + 1];
    let mut count = 0;
    let mut group = 0;
    while group < PREFIXES.len() * 3 {
        starts[group] = count as u8;
        let mut id = 0;
        while id < TRANSFORMS_LEN {
            let t = &TRANSFORMS[id];
            let spelling = match t.change {
                Change::Identity => 0,
                Change::FermentFirst => 1,
                Change::FermentAll => 2,
                Change::OmitFirst(_) | Change::OmitLast(_) => 3,
            };
            if spelling == group % 3 && same(t.prefix, PREFIXES[group / 3]) {
                let mut entry = Suffix {
                    id: id as u8,
                    len: t.suffix.len() as u8,
                    bytes: 0,
                    mask: 0,
                };
                let mut i = 0;
                while i < t.suffix.len() {
                    entry.bytes |= (t.suffix[i] as u64) << (8 * i);
                    entry.mask |= 0xff << (8 * i);
                    i += 1;
                }
                table[count] = entry;
                count += 1;
            }
            id += 1;
        }
        group += 1;
    }
    starts[group] = count as u8;
    (table, starts)
}

/// The IDs of the transforms that leave out the last byte and more of them.
static OMIT_LAST: [u8; 9] = [12, 27, 23, 42, 63, 56, 48, 59, 64];
/// Leaves out the last byte and adds `ing `.
const ING: usize = 49;

/// A word that makes some bytes of the data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Word {
    /// The word and the transform, as in the distance.
    pub(super) id: u32,
    /// The length of the word before its transform, 0 if there is none.
    pub(super) len: u32,
}

/// No word makes more bytes.
pub(super) const MAX_WORDS: usize = MAX_TRANSFORMED;

/// The word with the lowest ID that makes each number of bytes.
pub(super) type Words = [Word; MAX_TRANSFORMED + 1];

pub(super) const NO_WORDS: Words = [Word {
    id: u32::MAX,
    len: 0,
}; MAX_TRANSFORMED + 1];

/// Puts the words that make the first bytes of `data`, at least four, into
/// `words`, which has no words. Returns the most bytes that one makes.
pub(super) fn find(data: &[u8], words: &mut Words) -> usize {
    let mut longest = find_with(data, 0, words);
    if matches!(data[0], b' ' | b's' | b',' | b'e' | b'.' | 0xc2) {
        for (p, prefix) in PREFIXES.iter().enumerate().skip(1) {
            if data.starts_with(prefix) {
                longest = longest.max(find_with(&data[prefix.len()..], p, words));
            }
        }
    }
    longest
}

/// The words behind a prefix.
fn find_with(data: &[u8], prefix: usize, words: &mut Words) -> usize {
    let Some(first) = data.first_chunk::<4>() else {
        return 0;
    };
    let (hash, check) = hash(*first);
    let from = usize::from(INDEX.starts[hash]);
    let to = usize::from(INDEX.starts[hash + 1]);
    let before = PREFIXES[prefix].len();
    let mut longest = 0;
    for &entry in &INDEX.words[from..to] {
        if entry >> 16 != check {
            continue;
        }
        let len = (entry >> 11 & 31) as usize + MIN_WORD;
        let index = (entry & INDEX_MASK) as usize;
        let word = word(len, index);
        let same = word.iter().zip(data).take_while(|(w, d)| w == d).count();
        let mut add = |output: usize, transform: usize| {
            let id = (index | transform << INDEX_BITS[len]) as u32;
            let output = before + output;
            if id < words[output].id {
                words[output] = Word {
                    id,
                    len: len as u32,
                };
                longest = longest.max(output);
            }
        };
        if prefix == 0 && same >= 4 {
            for (id, cut) in OMIT_LAST.iter().zip(1..=len - 4) {
                if same >= len - cut {
                    add(len - cut, usize::from(*id));
                }
            }
            if same >= len - 1 && data[len - 1..].starts_with(b"ing ") {
                add(len + 3, ING);
            }
        }
        let spelling = if same == len {
            Spelling::Plain
        } else if let Some(spelling) = spelling(word, data) {
            spelling
        } else {
            continue;
        };
        let group = prefix * 3 + spelling as usize;
        let rest = super::matches::load(data, len);
        let left = data.len() - len;
        let (table, starts) = &SUFFIXES;
        for suffix in &table[usize::from(starts[group])..usize::from(starts[group + 1])] {
            if rest & suffix.mask == suffix.bytes && usize::from(suffix.len) <= left {
                add(len + usize::from(suffix.len), usize::from(suffix.id));
            }
        }
    }
    longest
}

/// How the data writes a word that it does not have as it is.
fn spelling(word: &[u8], data: &[u8]) -> Option<Spelling> {
    let data = data.get(..word.len())?;
    if word[0].is_ascii_lowercase() && data[0] == word[0] ^ 32 && data[1..] == word[1..] {
        return Some(Spelling::First);
    }
    let upper = word
        .iter()
        .zip(data)
        .all(|(w, d)| w.is_ascii() && w.to_ascii_uppercase() == *d);
    upper.then_some(Spelling::All)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks that `found` makes `output` bytes of the data.
    fn check(data: &[u8], output: usize, found: Word) {
        let len = found.len as usize;
        let index = found.id as usize & ((1 << INDEX_BITS[len]) - 1);
        let transform = found.id as usize >> INDEX_BITS[len];
        let mut made = [0; MAX_TRANSFORMED];
        let made_len = TRANSFORMS[transform].apply(word(len, index), &mut made);
        assert_eq!(made_len, output);
        assert_eq!(made[..output], data[..output]);
    }

    /// Whether the three spellings of a word differ.
    fn has_spellings(word: &[u8]) -> bool {
        let is_letter = u8::is_ascii_lowercase;
        word.is_ascii() && is_letter(&word[0]) && word[1..].iter().any(is_letter)
    }

    #[test]
    fn words_are_found_with_each_transform_that_keeps_the_first_byte() {
        for (id, transform) in TRANSFORMS.iter().enumerate() {
            if matches!(transform.change, Change::OmitFirst(_)) {
                continue;
            }
            for (len, bits) in INDEX_BITS.iter().enumerate().skip(MIN_WORD) {
                let words = 1 << bits;
                let index = (id * 911 + len * 17..)
                    .map(|index| index % words)
                    .find(|&index| has_spellings(word(len, index)))
                    .unwrap();
                let mut data = [b'~'; MAX_TRANSFORMED + 1];
                let mut made = [0; MAX_TRANSFORMED];
                let made_len = transform.apply(word(len, index), &mut made);
                data[..made_len].copy_from_slice(&made[..made_len]);
                let cut = match transform.change {
                    Change::OmitLast(cut) => usize::from(cut),
                    _ => 0,
                };
                // The index needs four letters of the word.
                if len < cut + 4 {
                    continue;
                }
                let mut found = NO_WORDS;
                let longest = find(&data, &mut found);
                let expected = (index | id << bits) as u32;
                assert!(longest >= made_len, "transform {id} length {len}");
                assert!(found[made_len].id <= expected);
                for (output, &found) in found.iter().enumerate() {
                    if found.len != 0 {
                        assert!(output <= longest);
                        check(&data, output, found);
                    }
                }
            }
        }
    }

    #[test]
    fn data_without_a_word_has_none() {
        for data in [&b"tim"[..], b"~~~~~~", b" zq#"] {
            let mut found = NO_WORDS;
            assert_eq!(find(data, &mut found), 0);
            assert!(found == NO_WORDS);
        }
    }
}
