//! Rows of the most recent positions of each hash.
//!
//! Every position enters the row of the hash of its next bytes, whatever
//! the parse does, and pushes out the oldest one. So what a search finds
//! within the window depends only on the bytes of the window, not on how
//! the table got there: a table that was given the last window of the input
//! alone is as good as one that has seen all of it.
//!
//! An entry is a word: the low 24 bits of the position, and 8 more bits of
//! the hash, the tag, which tells whether the position is worth a look. A
//! row has the newest entry first and starts at a cache line.

use alloc::vec;
use alloc::vec::Vec;

/// The bytes that a hash covers.
const KEY: usize = 5;
/// The bytes that are read for a hash.
pub(super) const READ: u32 = 8;

const TAG_BITS: u32 = 8;
const TAG: u32 = (1 << TAG_BITS) - 1;
/// A cache line in words.
const LINE: usize = 16;

/// The distances that an entry can tell apart: twice as far back it looks
/// new again.
pub(super) const PERIOD: u32 = 1 << (32 - TAG_BITS);

/// The rows, of `N` entries each: 16, 32 or 64.
#[derive(Clone, Debug)]
pub(super) struct Rows<const N: usize> {
    words: Vec<u32>,
    /// Where the first cache line begins.
    start: usize,
    /// The binary logarithm of the number of rows in use.
    bits: u32,
}

/// The row of a position and its entry there.
#[derive(Clone, Copy)]
pub(super) struct Place {
    row: usize,
    tag: u32,
    entry: u32,
}

impl<const N: usize> Rows<N> {
    /// Empty rows, `1 << bits` of them. They have position 0.
    pub(super) fn new(bits: u32) -> Self {
        let words = vec![0; (N << bits) + LINE - 1];
        let start = words.as_ptr().align_offset(LINE * size_of::<u32>());
        Self {
            start: if start < LINE { start } else { 0 },
            words,
            bits,
        }
    }

    /// Uses `1 << bits` rows from now on. They have what they had, or are
    /// new and empty: then it returns true.
    pub(super) fn resize(&mut self, bits: u32) -> bool {
        self.bits = bits;
        let short = self.words.len() < (N << bits) + LINE - 1;
        if short {
            *self = Self::new(bits);
        }
        short
    }

    /// Moves every entry that is more than `window` in front of `position`
    /// to just outside the window, so that it does not look new after a
    /// [`PERIOD`].
    pub(super) fn sweep(&mut self, position: u32, window: u32) {
        let now = position << TAG_BITS | TAG;
        let outside = position.wrapping_sub(window + 1) << TAG_BITS;
        // A select rather than a conditional store, so that the loop
        // compiles to vector instructions.
        for entry in &mut self.words {
            let old = now.wrapping_sub(*entry) >> TAG_BITS > window;
            *entry = if old { outside } else { *entry };
        }
    }

    #[inline(always)]
    pub(super) fn view(&mut self) -> View<'_, N> {
        let rows = self.words[self.start..].as_chunks_mut().0;
        View {
            rows: &mut rows[..1 << self.bits],
            shift: 64 - TAG_BITS - self.bits,
        }
    }
}

/// The rows in use, with their address at hand.
pub(super) struct View<'a, const N: usize> {
    rows: &'a mut [[u32; N]],
    shift: u32,
}

impl<const N: usize> View<'_, N> {
    /// The place of `position` from its next [`READ`] bytes.
    #[inline(always)]
    pub(super) fn place(&self, bytes: u64, position: u32) -> Place {
        let key = bytes << (64 - 8 * KEY);
        let hash = key.wrapping_mul(0x9e37_79b1_85eb_ca87) >> self.shift;
        let tag = hash as u32 & TAG;
        Place {
            row: (hash >> TAG_BITS) as usize,
            tag,
            entry: position << TAG_BITS | tag,
        }
    }

    /// Enters a position.
    #[inline(always)]
    pub(super) fn enter(&mut self, place: Place) {
        if let Some(row) = self.rows.get_mut(place.row) {
            row.copy_within(..N - 1, 1);
            row[0] = place.entry;
        }
    }

    /// The distances to the entries with the same tag, the newest first.
    #[inline(always)]
    pub(super) fn distances(&self, place: Place) -> Distances<'_, N> {
        let row = self.rows.get(place.row).unwrap_or(&[0; N]);
        let blocks = row.as_chunks::<16>().0;
        let mut found = 0;
        for (i, block) in blocks.iter().enumerate() {
            found |= u64::from(with_tag(block, place.tag)) << (16 * i);
        }
        Distances {
            row,
            entry: place.entry,
            found,
        }
    }
}

/// A bit for each entry of `block` that has the tag `tag`, the first entry
/// lowest.
#[inline(always)]
fn with_tag(block: &[u32; 16], tag: u32) -> u32 {
    let mut found = 0;
    for (i, entry) in block.iter().enumerate() {
        found |= if entry & TAG == tag { 1 << i } else { 0 };
    }
    found
}

/// How far back the next bytes may repeat, the nearest first.
pub(super) struct Distances<'a, const N: usize> {
    row: &'a [u32; N],
    entry: u32,
    /// A bit for each entry that is left.
    found: u64,
}

impl<const N: usize> Iterator for Distances<'_, N> {
    type Item = u32;

    #[inline(always)]
    fn next(&mut self) -> Option<u32> {
        if self.found == 0 {
            return None;
        }
        let entry = self.row[self.found.trailing_zeros() as usize % N];
        self.found &= self.found - 1;
        // The tags are equal and cancel out.
        Some(self.entry.wrapping_sub(entry) >> TAG_BITS)
    }
}
