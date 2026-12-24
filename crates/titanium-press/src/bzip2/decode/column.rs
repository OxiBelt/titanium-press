//! From the symbols of a block to its last column.
//!
//! Symbols 0 and 1 are the digits of a number that says how often the
//! byte in front of the list is repeated, from the lowest digit on: digit
//! number k is worth (symbol + 1) * 2^k. A symbol s above 1 takes the byte
//! at the place s - 1 and moves it to the front. The column is kept as
//! runs of equal bytes, which is what comes out of the symbols and what
//! the inverse transform needs.

use alloc::vec::Vec;
use core::hint::select_unpredictable;

use super::code::Entry;
use crate::bzip2::{FormatError, GROUP};

/// The room for new runs: more than a group can add, and a power of two.
const ROOM: usize = 64;
const _: () = assert!(GROUP < ROOM);
/// A number of this many digits is longer than any block.
const DIGITS: u32 = 20;

/// A run of equal bytes: the length above the low 8 bits, which are the
/// byte.
pub(super) type Run = u32;
/// The length 1 in a run.
const ONE: Run = 1 << 8;

/// Takes the byte at `index` out of the eight in `word` and puts `first` in
/// front of the others. Returns the word and the byte.
#[inline(always)]
const fn take(word: u64, index: u32, first: u64) -> (u64, u32) {
    let shift = 8 * index;
    let moved = word << 8 | first;
    // The bytes after the one that is taken stay.
    let changed = (word ^ moved) & u64::MAX >> (56 - shift);
    (word ^ changed, (word >> shift) as u32 & 0xff)
}

/// The last column of a block.
pub(super) struct Column {
    /// The first 16 bytes of the move-to-front list, eight in each word from
    /// the low byte on.
    front: [u64; 2],
    /// The whole list. Its first 16 bytes do not count.
    list: [u8; 256],
    /// The runs so far. The entries after `last` do not count.
    runs: Vec<Run>,
    /// The run that may still grow.
    last: usize,
    /// The bytes of the runs before it.
    len: usize,
    /// What a digit of value 1 adds to the last run.
    weight: Run,
}

impl Column {
    pub(super) const fn new() -> Self {
        Self {
            front: [0; 2],
            list: [0; 256],
            runs: Vec::new(),
            last: 0,
            len: 0,
            weight: ONE,
        }
    }

    /// Starts a new column with this move-to-front list.
    pub(super) fn start(&mut self, list: &[u8; 256]) {
        self.list = *list;
        for (word, bytes) in self.front.iter_mut().zip(list.as_chunks().0) {
            *word = u64::from_le_bytes(*bytes);
        }
        self.reserve(0, 0);
        self.runs[0] = u32::from(list[0]);
        self.last = 0;
        self.len = 0;
        self.weight = ONE;
    }

    /// Makes room for the runs of a group after the one with this index, in
    /// a column of at most `max_len` bytes.
    fn reserve(&mut self, last: usize, max_len: usize) {
        if self.runs.len() < last + ROOM {
            // Only the first run can be empty, so `last` is at most
            // `max_len`.
            let len = max_len.min(2 * last) + ROOM;
            self.runs.reserve_exact(len - self.runs.len());
            self.runs.resize(len, 0);
        }
    }

    /// Adds the symbols of at most a group, none of them the end of the
    /// block, to a column of at most `max_len` bytes.
    pub(super) fn push(&mut self, entries: &[Entry], max_len: usize) -> Result<(), FormatError> {
        debug_assert!(entries.len() <= GROUP);
        let start = self.last;
        self.reserve(start, max_len);
        let mut runs = core::mem::take(&mut self.runs);
        let result = self.push_into(entries, &mut runs[start..start + ROOM], max_len);
        self.runs = runs;
        result
    }

    /// The same with the runs from the last one on, [`ROOM`] of them.
    #[inline]
    fn push_into(
        &mut self,
        entries: &[Entry],
        runs: &mut [Run],
        max_len: usize,
    ) -> Result<(), FormatError> {
        let runs = &mut runs[..ROOM];
        let ([mut front, mut second], mut weight) = (self.front, self.weight);
        let mut at = 0;
        let mut run = runs[0];
        let mut weights = 0;
        for &entry in entries {
            let place = entry.place();
            let byte;
            if place < 8 {
                (front, byte) = take(front, place, 0);
                front |= u64::from(byte);
            } else {
                if place < 16 {
                    (second, byte) = take(second, place - 8, front >> 56);
                } else {
                    let place = place as usize;
                    byte = self.list[place].into();
                    self.list.copy_within(16..place, 17);
                    self.list[16] = (second >> 56) as u8;
                    second = second << 8 | front >> 56;
                }
                front = front << 8 | u64::from(byte);
            }
            // A digit adds to the run, and any other symbol starts one.
            let more = run.wrapping_add(weight.wrapping_mul(entry.digit()));
            let is_digit = entry.digit() != 0;
            run = select_unpredictable(is_digit, more, ONE | byte);
            weights |= weight;
            weight = select_unpredictable(is_digit, weight << 1, ONE);
            at += usize::from(!is_digit);
            runs[at % ROOM] = run;
        }
        self.front = [front, second];
        self.weight = weight;
        if (weights | weight) >> DIGITS >= ONE {
            return Err(FormatError::BlockTooLong);
        }
        // No number overflowed: each is less than 2^21.
        let done: u32 = runs[..at].iter().map(|run| run >> 8).sum();
        self.last += at;
        self.len += done as usize;
        if self.len + (run >> 8) as usize > max_len {
            return Err(FormatError::BlockTooLong);
        }
        Ok(())
    }

    /// The runs and the number of bytes in them.
    pub(super) fn runs(&self) -> (&[Run], usize) {
        let runs = &self.runs[..=self.last];
        (runs, self.len + (runs[self.last] >> 8) as usize)
    }
}
