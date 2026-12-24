//! The Burrows-Wheeler step: the rotations of a block in order.
//!
//! A rotation is the block read from one of its bytes to the end and on
//! from the start. bzip2 sorts all of them and codes the last byte of each
//! one in that order, which brings bytes together that come before similar
//! text. [`Sorter::sort`] finds these bytes and the row of the block itself.
//!
//! # Only some rotations are compared
//!
//! A rotation is *small* if it sorts before the one that starts a byte
//! later, and *large* if it sorts after it. The first byte of the two
//! decides that, or in a run the first other byte after it. They are equal
//! only in a block of one repeated byte, where there is nothing to sort. A
//! small rotation right after a large one is a *star*, so at most every
//! second rotation is one. The order of the stars is enough to place all
//! rotations in two passes, without comparing any more.
//!
//! 1. `keys` finds the stars and writes the text in a code that keeps the
//!    order of the bytes and is short for the frequent ones.
//! 2. `stars` sorts the stars by up to 60 bits of the code, and those that
//!    are equal so far by more of it, if they are few.
//! 3. `ranks` sorts the others, mostly long repeats, by the places of stars
//!    that follow later in the text.
//! 4. `induce` places all rotations.
//!
//! All this works on a copy of the text that begins at a star. This star
//! stands for the one after the end, too, so that no step from a byte to the
//! one before it has to go around the end of the text.
//!
//! # Bounds
//!
//! Every step but the sorting of stars takes linear time, and how often
//! a star is sorted is limited for every text: once by its first bits, then
//! by the bits up to its third later star or by [`PATIENCE`] bits, 44 or
//! more at a time, and at most eight times in each of at most 20 sweeps
//! over the later stars. Usual data needs one sweep and sorts less than one
//! star again for each byte of the text. The worst texts of the tests take
//! less than half of the binary logarithm of the length instead of one.
//!
//! The memory is about 10 bytes for each byte of the largest block so far,
//! less than 17 whatever the text is, and 256 KiB.

use alloc::vec::Vec;

use self::induce::induce;
use self::keys::{Code, Coded, histogram, scan};

mod induce;
mod keys;
mod ranks;
mod stars;

/// The bits of a position in the text, and of the number of a star.
const POS_BITS: u32 = 20;
const POS_MASK: u64 = (1 << POS_BITS) - 1;
/// How many bytes of the text come once more on each side of its copy.
const MARGIN: usize = 2;
/// The common bits up to which equal stars are sorted by the text only, if
/// they are few. The other way needs the ranks of all stars first.
const PATIENCE: usize = 1000;

/// Sorts the rotations of blocks. It keeps its memory from one block to the
/// next.
pub(in crate::bzip2) struct Sorter {
    /// The text from its first star on, with a margin on each side.
    text: Vec<u8>,
    /// The same text in the code of its bytes.
    packed: Vec<u8>,
    /// The places of the stars in bytes and in bits, and then the rows.
    rows: Vec<u32>,
    /// The stars in order: a key in the high bits, a number in the low ones.
    stars: Vec<u64>,
    /// For each star its place in `stars`.
    ranks: Vec<u32>,
    /// The starts of the stars with each value of the first bits.
    buckets: Vec<u32>,
    /// The starts of groups of equal stars, and of those that are left for
    /// the later stars.
    groups: Vec<u32>,
    open: Vec<u32>,
    /// The first stars of the groups as bits, for one sweep and the next.
    leaders: [Vec<u64>; 2],
    /// How often stars were sorted again, for the tests of the bound.
    #[cfg_attr(not(test), allow(dead_code))]
    work: usize,
}

impl Sorter {
    pub(in crate::bzip2) fn new() -> Self {
        Self {
            text: Vec::new(),
            packed: Vec::new(),
            rows: Vec::new(),
            stars: Vec::new(),
            ranks: Vec::new(),
            buckets: Vec::new(),
            groups: Vec::new(),
            open: Vec::new(),
            leaders: [Vec::new(), Vec::new()],
            work: 0,
        }
    }

    /// Replaces `last` with the last byte of every rotation of `text`, in
    /// the order of the rotations, and returns the row of `text` itself.
    ///
    /// The result depends on `text` only. If other rotations are equal to
    /// `text`, the row may be the one of any of them. `text` is shorter than
    /// 2^20 bytes.
    pub(in crate::bzip2) fn sort(&mut self, text: &[u8], last: &mut Vec<u8>) -> usize {
        let len = text.len();
        debug_assert!(len < 1 << POS_BITS);
        last.clear();
        let Some(first) = first_star(text) else {
            // All rotations are equal.
            last.extend_from_slice(text);
            return 0;
        };
        self.load(text, first);
        let counts = histogram(text);
        let code = Code::new(&counts);

        let half = len / 2 + 1;
        let (places, spots) = at_least(&mut self.rows, 2 * half).split_at_mut(half);
        let count = scan(
            &self.text[MARGIN..][..len],
            &code,
            &mut self.packed,
            places,
            spots,
        );
        let coded = Coded {
            bits: &self.packed,
            end: code.total,
            spots: &spots[..count],
        };
        let stars = at_least(&mut self.stars, count);
        let equal = stars::sort(stars, &coded, &mut self.buckets, &mut self.groups);
        let least = if equal > count / 6 { 0 } else { PATIENCE };
        self.work = stars::refine(stars, &coded, &mut self.groups, &mut self.open, least);
        if !self.open.is_empty() {
            self.work += ranks::settle(
                stars,
                &coded,
                &self.open,
                &mut self.ranks,
                &mut self.leaders,
            );
        }
        for star in &mut *stars {
            *star = u64::from(places[(*star & POS_MASK) as usize]);
        }

        let rows = &mut self.rows[..len + 1];
        induce(&self.text, &counts, stars, rows);
        last.extend(rows[..len].iter().map(|&row| row as u8));
        find(&rows[..len], ((len - first) % len) as u32)
    }

    /// Copies the text so that it begins at the star `first`.
    fn load(&mut self, text: &[u8], first: usize) {
        let len = text.len();
        let (end, start) = text.split_at(first);
        self.text.clear();
        self.text.reserve(len + 2 * MARGIN);
        self.text.extend_from_slice(&[0; MARGIN]);
        self.text.extend_from_slice(start);
        self.text.extend_from_slice(end);
        self.text.extend_from_within(MARGIN..2 * MARGIN);
        self.text.copy_within(len..len + MARGIN, 0);
    }
}

/// The first `len` elements of `memory`, which gets no more than it needs.
fn at_least<T: Copy + Default>(memory: &mut Vec<T>, len: usize) -> &mut [T] {
    if let Some(more) = len.checked_sub(memory.len()) {
        memory.reserve_exact(more);
        memory.resize(len, T::default());
    }
    &mut memory[..len]
}

/// The start of the first run that comes after a larger byte and before
/// a larger one, which is a star. There is none if all bytes are equal.
/// Two rounds find it if the run goes over the end of the text.
fn first_star(text: &[u8]) -> Option<usize> {
    let mut start = None;
    let mut previous = *text.last()?;
    for _ in 0..2 {
        for (i, &byte) in text.iter().enumerate() {
            if byte < previous {
                start = Some(i);
            } else if byte > previous && start.is_some() {
                return start;
            }
            previous = byte;
        }
    }
    None
}

/// The row of the rotation that starts at `place`.
fn find(rows: &[u32], place: u32) -> usize {
    let found = |row: &u32| row >> 8 == place;
    // Many rows without a branch between them are several times as fast.
    let any = |rows: &[u32]| rows.iter().fold(false, |any, row| any | found(row));
    let start = rows.chunks(64).position(any).unwrap_or(0) * 64;
    start + rows[start..].iter().position(found).unwrap_or(0)
}

#[cfg(test)]
mod tests;
