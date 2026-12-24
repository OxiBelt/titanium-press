//! The filters that a block can have in front of LZMA2: Delta and the
//! branch converters (BCJ).
//!
//! They change the data so that LZMA2 finds more matches in it, but not
//! its size, and none of them can fail. A decoder undoes them in place,
//! over a whole block ([`Chain::undo`]) or piece by piece ([`Pieces`]).

mod bcj;
mod delta;

use alloc::vec::Vec;

pub(super) use bcj::Bcj;
use delta::Delta;

/// The most filters a block has besides LZMA2.
const MAX_FILTERS: usize = 3;

/// A filter and what it must remember between two pieces of a block.
#[derive(Clone, Debug)]
pub(super) enum Filter {
    Delta(Delta),
    Bcj {
        bcj: Bcj,
        /// The position of the next byte in the program.
        position: u32,
        /// What the x86 filter knows of the bytes before it.
        mask: u32,
    },
}

impl Filter {
    /// The Delta filter with its property byte: the distance less one.
    pub(super) fn delta(distance: u8) -> Self {
        Self::Delta(Delta::new(distance))
    }

    pub(super) fn bcj(bcj: Bcj, start: u32) -> Self {
        Self::Bcj {
            bcj,
            position: start,
            mask: 0,
        }
    }

    /// Undoes the filter in the next bytes of a block. Returns for how many
    /// of them: the last few may depend on bytes that follow. The caller
    /// passes them again in front of those, or leaves them as they are at
    /// the end of the block.
    fn undo(&mut self, data: &mut [u8]) -> usize {
        match self {
            Self::Delta(delta) => {
                delta.undo(data);
                data.len()
            }
            Self::Bcj {
                bcj,
                position,
                mask,
            } => {
                let done = bcj.undo(data, *position, mask);
                // The formats count positions modulo 2^32.
                *position = position.wrapping_add(done as u32);
                done
            }
        }
    }
}

/// The filters of a block besides LZMA2.
#[derive(Clone, Debug, Default)]
pub(super) struct Chain {
    /// In the order in which the decoder undoes them; empty places follow.
    filters: [Option<Filter>; MAX_FILTERS],
}

impl Chain {
    /// Adds the next filter of a block header. The encoder applied them in
    /// that order, so each is undone before the ones added earlier. There
    /// is room for three.
    pub(super) fn push(&mut self, filter: Filter) {
        self.filters.rotate_right(1);
        self.filters[0] = Some(filter);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.filters.iter().all(Option::is_none)
    }

    /// Undoes the filters in a whole block.
    pub(super) fn undo(&mut self, block: &mut [u8]) {
        for filter in self.filters.iter_mut().flatten() {
            filter.undo(block);
        }
    }
}

/// Undoes the filters of a block that comes in pieces.
#[derive(Clone, Debug, Default)]
pub(super) struct Pieces {
    chain: Chain,
    /// The bytes that are not taken yet.
    bytes: Vec<u8>,
    /// How many of them each filter is done with.
    done: [usize; MAX_FILTERS],
}

impl Pieces {
    /// The start of a block with these filters.
    pub(super) fn new(chain: Chain) -> Self {
        Self {
            chain,
            ..Self::default()
        }
    }

    /// Adds the next piece of the block; `last` ends the block.
    pub(super) fn push(&mut self, piece: &[u8], last: bool) {
        self.bytes.extend_from_slice(piece);
        let mut end = self.bytes.len();
        for (filter, done) in self.chain.filters.iter_mut().zip(&mut self.done) {
            if let Some(filter) = filter {
                let count = filter.undo(&mut self.bytes[*done..end]);
                *done = if last { end } else { *done + count };
            } else {
                *done = end;
            }
            end = *done;
        }
    }

    /// The bytes that all filters are done with.
    pub(super) fn ready(&self) -> &[u8] {
        &self.bytes[..self.done[MAX_FILTERS - 1]]
    }

    /// Removes the first `count` bytes that are [`ready`](Self::ready).
    pub(super) fn take(&mut self, count: usize) {
        self.bytes.drain(..count);
        for done in &mut self.done {
            *done -= count;
        }
    }
}

#[cfg(test)]
mod tests;
