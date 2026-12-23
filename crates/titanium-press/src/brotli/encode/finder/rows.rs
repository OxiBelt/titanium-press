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

/// The bytes that are read for a hash.
pub(super) const READ: u32 = 8;

const TAG_BITS: u32 = 8;
const TAG: u32 = (1 << TAG_BITS) - 1;
/// A cache line in words.
const LINE: usize = 16;

/// The distances that an entry can tell apart: twice as far back it looks
/// new again.
pub(super) const PERIOD: u32 = 1 << (32 - TAG_BITS);

/// The rows, of `N` entries each. `N` is 1, 8, 16, 32 or 64. The hash is
/// that of `K` bytes.
#[derive(Clone, Debug)]
pub(super) struct Rows<const N: usize, const K: usize> {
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
    entry: u32,
}

impl<const N: usize, const K: usize> Rows<N, K> {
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
    pub(super) fn view(&mut self) -> View<'_, N, K> {
        let rows = self.words[self.start..].as_chunks_mut().0;
        View {
            rows: &mut rows[..1 << self.bits],
            shift: 64 - TAG_BITS - self.bits,
        }
    }
}

/// The rows in use, with their address at hand.
pub(super) struct View<'a, const N: usize, const K: usize> {
    rows: &'a mut [[u32; N]],
    shift: u32,
}

impl<const N: usize, const K: usize> View<'_, N, K> {
    /// The place of `position` from its next [`READ`] bytes.
    #[inline(always)]
    pub(super) fn place(&self, bytes: u64, position: u32) -> Place {
        let key = bytes << (64 - 8 * K);
        let hash = key.wrapping_mul(0x9e37_79b1_85eb_ca87) >> self.shift;
        let tag = hash as u32 & TAG;
        Place {
            row: (hash >> TAG_BITS) as usize,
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

    /// The distance to the newest entry, or a value beyond any window if it
    /// has another tag.
    #[inline(always)]
    pub(super) fn newest(&self, place: Place) -> u32 {
        // The difference of two tags is moved to the top.
        self.rows.get(place.row).map_or(u32::MAX, |row| {
            place.entry.wrapping_sub(row[0]).rotate_right(TAG_BITS)
        })
    }

    /// The distances to the entries with the same tag, the newest first.
    #[inline(always)]
    pub(super) fn distances(&self, place: Place) -> Distances<'_, N> {
        let row = self.rows.get(place.row).unwrap_or(&[0; N]);
        Distances {
            row,
            entry: place.entry,
            block: 0,
            found: block_with_tag(row, 0, place.entry),
        }
    }
}

/// The entries whose tags are compared at once, if a row has so many.
const BLOCK: usize = 16;

/// A bit for each entry of the row's block `block` that has the tag of
/// `entry`, the first entry lowest.
#[inline(always)]
fn block_with_tag<const N: usize>(row: &[u32; N], block: usize, entry: u32) -> u32 {
    if let Some(block) = row.as_chunks::<BLOCK>().0.get(block) {
        with_tag(block, entry)
    } else {
        row.first_chunk::<8>().map_or(0, |row| with_tag(row, entry))
    }
}

/// The same for the entries `block`. The compiler makes a comparison of
/// vectors of this.
#[inline(always)]
fn with_tag<const B: usize>(block: &[u32; B], entry: u32) -> u32 {
    let equal: [bool; B] = core::array::from_fn(|i| block[i] as u8 == entry as u8);
    let mut found = 0u16;
    for (i, &equal) in equal.iter().enumerate() {
        found |= u16::from(equal) << i;
    }
    u32::from(found)
}

/// How far back the next bytes may repeat, the nearest first.
pub(super) struct Distances<'a, const N: usize> {
    row: &'a [u32; N],
    entry: u32,
    /// The block that `found` is about.
    block: usize,
    /// A bit for each entry that is left of it.
    found: u32,
}

impl<const N: usize> Iterator for Distances<'_, N> {
    type Item = u32;

    #[inline(always)]
    fn next(&mut self) -> Option<u32> {
        while self.found == 0 {
            self.block += 1;
            if self.block >= N / BLOCK {
                return None;
            }
            self.found = block_with_tag(self.row, self.block, self.entry);
        }
        let slot = self.block * BLOCK + self.found.trailing_zeros() as usize;
        self.found &= self.found - 1;
        // The tags are equal and cancel out.
        Some(self.entry.wrapping_sub(self.row[slot % N]) >> TAG_BITS)
    }
}
