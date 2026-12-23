//! Search in the static dictionary (RFC 7932 section 8).
//!
//! The words are found by the hash of their first four bytes. The tables
//! are computed when the crate is compiled.

use crate::brotli::dictionary::{
    self, Change, INDEX_BITS, MAX_WORD, MIN_WORD, TRANSFORMS, Transform,
};

/// The number of words.
const WORDS: usize = {
    let mut count = 0;
    let mut len = MIN_WORD;
    while len <= MAX_WORD {
        count += 1 << INDEX_BITS[len];
        len += 1;
    }
    count
};

const HASH_BITS: u32 = 13;
/// The filter tells hashes apart that have so many more bits.
const FILTER_BITS: u32 = 4;
/// The bits of the index in a packed word. The length is above them.
const PACKED_INDEX: u32 = 11;

/// The hash of the first four bytes of a word for the filter.
#[inline(always)]
const fn hash(bytes: u32) -> usize {
    (bytes.wrapping_mul(0x9e37_79b1) >> (32 - HASH_BITS - FILTER_BITS)) as usize
}

/// The words by their hash.
struct Index {
    /// A bit for each hash, set if a word has it.
    filter: [u64; 1 << (HASH_BITS + FILTER_BITS - 6)],
    /// Where the words with the same upper [`HASH_BITS`] of the hash start
    /// in `words`, and the end of the last ones.
    starts: [u16; (1 << HASH_BITS) + 1],
    /// The length and the index of each word, longer words first.
    words: [u16; WORDS],
}

static INDEX: Index = index();

const fn index() -> Index {
    let mut filter = [0; 1 << (HASH_BITS + FILTER_BITS - 6)];
    let mut starts = [0; (1 << HASH_BITS) + 1];
    let mut hashes = [0; WORDS];
    let mut packed = [0; WORDS];
    let mut count = 0;
    let mut len = MIN_WORD;
    while len <= MAX_WORD {
        let mut i = 0;
        while i < 1 << INDEX_BITS[len] {
            let hash = hash(dictionary::first_bytes(len, i));
            filter[hash >> 6] |= 1 << (hash & 63);
            hashes[count] = hash >> FILTER_BITS;
            packed[count] = (len << PACKED_INDEX | i) as u16;
            starts[hashes[count] + 1] += 1;
            count += 1;
            i += 1;
        }
        len += 1;
    }
    let mut hash = 0;
    while hash < 1 << HASH_BITS {
        starts[hash + 1] += starts[hash];
        hash += 1;
    }
    // Each hash gets its words from the end on, the short ones first.
    let mut ends = starts;
    let mut words = [0; WORDS];
    let mut i = 0;
    while i < WORDS {
        let end = &mut ends[hashes[i] + 1];
        *end -= 1;
        words[*end as usize] = packed[i];
        i += 1;
    }
    Index {
        filter,
        starts,
        words,
    }
}

/// What a transform puts in front of the word and does with its first
/// letter, for the transforms that keep the whole word.
#[derive(Clone, Copy)]
enum Form {
    Plain,
    AfterSpace,
    Capital,
}

impl Form {
    /// Whether a transform keeps the word in this form.
    const fn has(self, t: &Transform) -> bool {
        match self {
            Self::Plain => t.prefix.is_empty() && matches!(t.change, Change::Identity),
            Self::AfterSpace => matches!(t.prefix, b" ") && matches!(t.change, Change::Identity),
            Self::Capital => t.prefix.is_empty() && matches!(t.change, Change::FermentFirst),
        }
    }

    /// The IDs of the transforms of this form. The first one, which also
    /// fills the end, adds no suffix.
    const fn ids(self) -> [u8; 48] {
        let mut ids = [0; 48];
        let mut count = 1;
        let mut id = 0;
        while id < TRANSFORMS.len() {
            let t = &TRANSFORMS[id];
            if self.has(t) && t.suffix.is_empty() {
                ids[0] = id as u8;
            } else if self.has(t) {
                ids[count] = id as u8;
                count += 1;
            }
            id += 1;
        }
        while count < ids.len() {
            ids[count] = ids[0];
            count += 1;
        }
        ids
    }
}

static IDS: [[u8; 48]; 3] = [
    Form::Plain.ids(),
    Form::AfterSpace.ids(),
    Form::Capital.ids(),
];

/// The transforms that leave out the last bytes, by their number.
const OMIT_LAST: [u8; 10] = {
    let mut ids = [0; 10];
    let mut id = 0;
    while id < TRANSFORMS.len() {
        let t = &TRANSFORMS[id];
        if let Change::OmitLast(bytes) = t.change
            && t.suffix.is_empty()
        {
            ids[bytes as usize] = id as u8;
        }
        id += 1;
    }
    ids
};

/// A transformed word that makes the next bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Word {
    /// The length of the word.
    pub(super) copy: u32,
    /// The number of bytes that it makes.
    pub(super) output: u32,
    /// What its distance is above the farthest one in the window.
    pub(super) beyond: u32,
}

/// Whether some word starts with the four bytes of `next`, little-endian,
/// or perhaps only has their hash.
#[inline(always)]
fn may_start(next: u32) -> bool {
    let hash = hash(next);
    INDEX.filter[hash >> 6] >> (hash & 63) & 1 != 0
}

/// The forms in which a word may make the bytes of `next`, little-endian: a
/// bit for each.
#[inline(always)]
pub(super) fn forms(next: u64) -> u32 {
    let first = next as u8;
    let plain = may_start(next as u32);
    let space = first == b' ' && may_start((next >> 8) as u32);
    let capital = first.is_ascii_uppercase() && may_start(next as u32 ^ 0x20);
    u32::from(plain) | u32::from(space) << 1 | u32::from(capital) << 2
}

/// The best word that makes the first bytes of `next`, by the value that
/// `worth` gives it, if one has more than `floor`. It has one of `forms`.
#[inline(never)]
pub(super) fn find(
    next: &[u8],
    forms: u32,
    floor: i32,
    worth: impl Fn(Word) -> i32,
) -> Option<Word> {
    let mut best = None;
    let mut most = floor;
    for form in [Form::Plain, Form::AfterSpace, Form::Capital] {
        if forms >> form as u32 & 1 != 0 {
            search(next, form, |word| {
                let value = worth(word);
                if value > most {
                    most = value;
                    best = Some(word);
                }
            });
        }
    }
    best
}

/// Gives every word with the hash of `next` that makes its first bytes in
/// a form to `found`.
fn search(next: &[u8], form: Form, mut found: impl FnMut(Word)) {
    let before = usize::from(matches!(form, Form::AfterSpace));
    let Some((&first, rest)) = next.get(before..).and_then(|next| next.split_first()) else {
        return;
    };
    let first = if matches!(form, Form::Capital) {
        first ^ 0x20
    } else {
        first
    };
    let &[second, third, fourth, ..] = rest else {
        return;
    };
    let hash = hash(u32::from_le_bytes([first, second, third, fourth])) >> FILTER_BITS;
    let words = usize::from(INDEX.starts[hash])..usize::from(INDEX.starts[hash + 1]);
    for &packed in &INDEX.words[words] {
        let len = usize::from(packed >> PACKED_INDEX);
        let index = usize::from(packed) & ((1 << PACKED_INDEX) - 1);
        let word = dictionary::word(len, index);
        if word[0] != first {
            continue;
        }
        let equal = word[1..].iter().zip(rest).take_while(|(a, b)| a == b);
        let equal = 1 + equal.count();
        let (id, more) = if equal == len {
            suffix(&rest[len - 1..], form)
        } else if matches!(form, Form::Plain) && equal >= MIN_WORD && len - equal < 10 {
            (OMIT_LAST[len - equal], 0)
        } else {
            continue;
        };
        found(Word {
            copy: len as u32,
            output: (before + equal + more) as u32,
            beyond: 1 + index as u32 + (u32::from(id) << INDEX_BITS[len]),
        });
    }
}

/// The transform of a form with the longest suffix that `next` starts with,
/// and the length of the suffix.
fn suffix(next: &[u8], form: Form) -> (u8, usize) {
    let mut best = (IDS[form as usize][0], 0);
    for &id in &IDS[form as usize] {
        let suffix = TRANSFORMS[usize::from(id)].suffix;
        if suffix.len() > best.1 && next.starts_with(suffix) {
            best = (id, suffix.len());
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;
    use crate::brotli::dictionary::MAX_TRANSFORMED;

    /// The longest word found, with a check of what it makes.
    fn longest(next: &[u8]) -> Option<Word> {
        let mut first = [0; 8];
        first.copy_from_slice(&next[..8]);
        let forms = forms(u64::from_le_bytes(first));
        let found = find(next, forms, 0, |word| word.output as i32)?;
        let bits = INDEX_BITS[found.copy as usize];
        let index = found.beyond as usize - 1;
        let word = dictionary::word(found.copy as usize, index % (1 << bits));
        let mut made = [0; MAX_TRANSFORMED];
        let len = TRANSFORMS[index >> bits].apply(word, &mut made);
        assert_eq!(len, found.output as usize);
        assert!(next.starts_with(&made[..len]));
        Some(found)
    }

    /// Every word, and some bytes that no transform puts behind it.
    fn words() -> impl Iterator<Item = Vec<u8>> {
        (MIN_WORD..=MAX_WORD).flat_map(|len| {
            let words = (0..1 << INDEX_BITS[len]).map(move |i| dictionary::word(len, i));
            words.map(|word| [word, b"\0\0\0\0"].concat())
        })
    }

    #[test]
    fn every_word_is_found() {
        for next in words() {
            let word = longest(&next).unwrap();
            assert!(word.output as usize >= next.len() - 4, "{next:?}");
        }
    }

    #[test]
    fn words_are_found_with_what_is_around_them() {
        for t in &TRANSFORMS {
            let all = [Form::Plain, Form::AfterSpace, Form::Capital];
            let omits = matches!(t.change, Change::OmitLast(n) if n > 0);
            if !all.iter().any(|form| form.has(t)) && !(omits && t.suffix.is_empty()) {
                continue;
            }
            for word in [&b"time"[..], b"children", b"entertainment"] {
                let mut next = [0; MAX_TRANSFORMED];
                let len = t.apply(word, &mut next);
                if len >= MIN_WORD {
                    let found = longest(&next).unwrap();
                    assert!(found.output as usize >= len, "{t:?}");
                }
            }
        }
    }

    #[test]
    fn only_a_word_worth_more_is_found() {
        let next = b"children of";
        let forms = forms(u64::from_le_bytes(*b"children"));
        let worth = |word: Word| word.output as i32;
        let best = find(next, forms, 0, worth).unwrap().output as i32;
        assert!(best >= 8);
        assert!(find(next, forms, best - 1, worth).is_some());
        assert_eq!(find(next, forms, best, worth), None);
    }

    #[test]
    fn few_other_bytes_need_a_search() {
        let mut state = 1u64;
        let mut next = || {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            state ^ state >> 32
        };
        let searches = (0..10_000).filter(|_| forms(next()) != 0).count();
        assert!(searches < 1500, "{searches}");
    }

    #[test]
    fn the_end_of_the_data_ends_words() {
        let next = b" children ";
        for len in 0..next.len() {
            for forms in 0..8 {
                let found = find(&next[..len], forms, 0, |word| word.output as i32);
                assert!(found.is_none_or(|word| word.output as usize <= len));
            }
        }
    }
}
