//! Levels 1 and 2: greedy parsing with one candidate for each position.

use alloc::boxed::Box;
use alloc::vec;

use super::sequence::{
    LAST_LITERALS, MATCH_MARGIN, Sequences, common, common_before, u32_at, u64_at,
};
use super::{Parser, Span};
use crate::lz4::block::{MAX_DISTANCE, MIN_MATCH};

/// After so many positions without a match, the steps get longer by one.
const PATIENCE: usize = 64;
/// Of the history before a segment, every position whose number is a
/// multiple of this is a candidate.
const HISTORY_STEP: usize = 3;

/// The parser of levels 1 and 2, with a table of `1 << BITS` positions.
#[derive(Clone)]
pub(super) struct Fast<const BITS: u32> {
    /// The last position with each hash, counted from the start of the
    /// window. The bytes there are always compared, so an entry that was
    /// never set does no harm.
    table: Box<[u32]>,
}

/// The hash of the lowest 5 bytes: a match of 4 bytes gains only one, so
/// longer ones are worth more than all of those.
#[inline(always)]
fn hash<const BITS: u32>(bytes: u64) -> usize {
    ((bytes << 24).wrapping_mul(0x9E37_79B1_85EB_CA87) >> (64 - BITS)) as usize
}

impl<const BITS: u32> Fast<BITS> {
    pub(super) fn new() -> Self {
        Self {
            table: vec![0; 1 << BITS].into_boxed_slice(),
        }
    }
}

impl<const BITS: u32> Parser for Fast<BITS> {
    fn restart(&mut self, data: &[u8], span: &Span) {
        self.table.fill(0);
        let window = &data[span.window..];
        let history = span.start - span.window;
        for at in (0..history).step_by(HISTORY_STEP) {
            if window.len() - at < 8 {
                break;
            }
            self.table[hash::<BITS>(u64_at(window, at))] = at as u32;
        }
    }

    fn parse(&mut self, data: &[u8], span: &Span, sequences: &mut Sequences<'_>) {
        // All positions count from the start of the window.
        let base = span.window;
        let window = &data[base..span.end];
        if window.len() - (span.start - base) <= MATCH_MARGIN {
            return;
        }
        let last_start = window.len() - MATCH_MARGIN;
        let match_end = window.len() - LAST_LITERALS;
        let table = &mut self.table[..1 << BITS];
        let mut low = span.start - base;
        let mut at = low;
        'matches: loop {
            // The next match.
            let mut patience = PATIENCE;
            let mut from;
            loop {
                if at > last_start {
                    break 'matches;
                }
                let bytes = u64_at(window, at);
                let slot = &mut table[hash::<BITS>(bytes)];
                from = *slot as usize;
                *slot = at as u32;
                // Not for the position itself either, in a new table.
                if at.wrapping_sub(from).wrapping_sub(1) < MAX_DISTANCE
                    && u32_at(window, from) == bytes as u32
                {
                    break;
                }
                at += patience / PATIENCE;
                patience += 1;
            }
            let before = common_before(window, from, at, low);
            let distance = at - from;
            let start = at - before;
            let end = at + MIN_MATCH + common(window, from + MIN_MATCH, at + MIN_MATCH, match_end);
            sequences.push(base + start, distance, end - start);
            low = end;
            at = end;
            if at > last_start {
                break;
            }
            table[hash::<BITS>(u64_at(window, at - 2))] = (at - 2) as u32;
        }
    }
}
