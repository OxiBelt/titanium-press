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
//! row starts at a cache line. A short one has the newest entry first: that
//! costs a move of the row for each position, but a search needs only one
//! look at it. A long one is a ring.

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

/// The rows, of `N` entries each: a power of two up to 256. The hash is that
/// of `K` bytes.
#[derive(Clone, Debug)]
pub(super) struct Rows<const N: usize, const K: usize> {
    words: Vec<u32>,
    /// Where the first cache line begins.
    start: usize,
    /// The slot of the newest entry of each row, modulo `N`, if the rows
    /// are rings. The older ones follow.
    newest: Vec<u8>,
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
    const RINGS: bool = N > 32;

    /// Empty rows, `1 << bits` of them. They have position 0.
    pub(super) fn new(bits: u32) -> Self {
        let words = vec![0; (N << bits) + LINE - 1];
        let start = words.as_ptr().align_offset(LINE * size_of::<u32>());
        Self {
            start: if start < LINE { start } else { 0 },
            words,
            newest: vec![0; if Self::RINGS { 1 << bits } else { 0 }],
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
    /// [`PERIOD`]. Its tag is lost.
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
            newest: &mut self.newest,
            shift: 64 - TAG_BITS - self.bits,
        }
    }
}

/// The rows in use, with their address at hand.
pub(super) struct View<'a, const N: usize, const K: usize> {
    rows: &'a mut [[u32; N]],
    newest: &'a mut [u8],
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
        let Some(row) = self.rows.get_mut(place.row) else {
            return;
        };
        if !Rows::<N, K>::RINGS {
            row.copy_within(..N - 1, 1);
            row[0] = place.entry;
        } else if let Some(newest) = self.newest.get_mut(place.row) {
            *newest = newest.wrapping_sub(1);
            row[usize::from(*newest) % N] = place.entry;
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
        let first = if Rows::<N, K>::RINGS {
            usize::from(self.newest.get(place.row).copied().unwrap_or(0)) % N
        } else {
            0
        };
        let found = block_with_tag(row, first / BLOCK, place.entry);
        Distances {
            row,
            entry: place.entry,
            first,
            blocks: 0,
            start: first / BLOCK * BLOCK,
            found: found >> (first % BLOCK) << (first % BLOCK),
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
    /// The slot of the newest entry.
    first: usize,
    /// How many blocks were looked at before the present one.
    blocks: usize,
    /// The first slot of the present block.
    start: usize,
    /// A bit for each entry that is left of it.
    found: u32,
}

impl<const N: usize> Distances<'_, N> {
    /// Goes to the next block. Returns false behind the last one.
    #[inline(always)]
    fn advance(&mut self) -> bool {
        self.blocks += 1;
        self.start = (self.start + BLOCK) % N;
        // The slots of the first block in front of the newest entry are
        // the last ones.
        let oldest = (1 << (self.first % BLOCK)) - 1;
        let more = self.blocks < N / BLOCK;
        if !more && (oldest == 0 || self.blocks > N / BLOCK) {
            return false;
        }
        let found = block_with_tag(self.row, self.start / BLOCK, self.entry);
        self.found = if more { found } else { found & oldest };
        true
    }
}

impl<const N: usize> Iterator for Distances<'_, N> {
    type Item = u32;

    #[inline(always)]
    fn next(&mut self) -> Option<u32> {
        while self.found == 0 {
            if !self.advance() {
                return None;
            }
        }
        let slot = self.start + self.found.trailing_zeros() as usize;
        self.found &= self.found - 1;
        // The tags are equal and cancel out.
        Some(self.entry.wrapping_sub(self.row[slot % N]) >> TAG_BITS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BYTES: u64 = 0x1234_5678_9abc_def0;

    fn distances<const N: usize>(rows: &mut Rows<N, 5>, bytes: u64, position: u32) -> Vec<u32> {
        let view = rows.view();
        let place = view.place(bytes, position);
        view.distances(place).collect()
    }

    fn check_order<const N: usize>() {
        // Positions near the end of the numbers, which wrap.
        let start = u32::MAX - 100;
        let mut rows = Rows::<N, 5>::new(4);
        rows.sweep(start, 1000);
        let mut entered = Vec::new();
        for i in 0..600u32 {
            let position = start.wrapping_add(3 * i);
            let mut found = distances(&mut rows, BYTES, position);
            // An empty entry may have the tag.
            found.retain(|&distance| distance <= 3 * i);
            let expected = entered
                .iter()
                .rev()
                .take(N)
                .map(|&e| position.wrapping_sub(e));
            assert_eq!(found, expected.collect::<Vec<_>>(), "{N} {i}");
            let mut view = rows.view();
            view.enter(view.place(BYTES, position));
            entered.push(position);
        }
    }

    #[test]
    fn a_row_has_the_latest_positions_in_order() {
        check_order::<8>();
        check_order::<16>();
        check_order::<32>();
        check_order::<64>();
        check_order::<128>();
        check_order::<256>();
    }

    #[test]
    fn only_bytes_of_the_hash_count() {
        let mut rows = Rows::<8, 5>::new(4);
        let mut view = rows.view();
        view.enter(view.place(BYTES, 5000));
        assert!(distances(&mut rows, BYTES ^ 0xff << 40, 5007).contains(&7));
        // Each of these has another hash.
        for bit in 0..40 {
            assert!(!distances(&mut rows, BYTES ^ 1 << bit, 5007).contains(&7));
        }
    }

    #[test]
    fn a_sweep_moves_what_is_older_than_the_window_right_behind_it() {
        for position in [5000, 3 * PERIOD + 50, u32::MAX, 20] {
            let mut rows = Rows::<8, 5>::new(4);
            let mut view = rows.view();
            for age in [PERIOD - 1, 5000, 1000, 102, 101, 100, 99, 1] {
                view.enter(view.place(BYTES, position.wrapping_sub(age)));
            }
            rows.sweep(position, 100);
            assert_eq!(distances(&mut rows, BYTES, position), [1, 99, 100]);
            let age = |entry: &u32| position.wrapping_sub(entry >> TAG_BITS) % PERIOD;
            assert!(rows.words.iter().all(|entry| age(entry) <= 101));
        }
    }

    #[test]
    fn rows_start_at_a_cache_line() {
        for bits in [4, 7] {
            let mut rows = Rows::<16, 5>::new(bits);
            let view = rows.view();
            assert_eq!(view.rows.len(), 1 << bits);
            assert_eq!(view.rows.as_ptr().addr() % 64, 0);
        }
    }
}
