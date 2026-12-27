//! Turns the segments of a stream into commands.
//!
//! What is found in the window may not depend on how the finder got to a
//! segment, since several of them share the segments of a stream. So the
//! positions enter the tables by rules that do not know of the parse, and
//! what is behind the window does not count.

mod bytes;
mod grid;
mod lazy;
mod rows;
mod worth;

use alloc::vec::Vec;
use core::ops::Range;

use super::command::Command;
use super::level::{Method, Settings};
use super::parse::Place;
use crate::brotli::window_size;
use crate::dictionary::PreparedDictionary;
use grid::Grid;
use lazy::Lazy;
use rows::PERIOD;

/// The most bytes of a segment.
const MAX_SEGMENT: usize = 4 << 20;

/// The input of a parse.
#[derive(Clone, Copy)]
struct Input<'a> {
    /// The history in front of the segment and the segment, so that a copy
    /// may reach back to the first byte, and at most a window.
    data: &'a [u8],
    /// The shared raw prefix, outside the sliding window.
    prefix: Option<&'a PreparedDictionary>,
    /// Where the segment starts.
    start: u32,
    /// The size of the window.
    window: u32,
    /// The offset of the data in the stream.
    offset: u64,
    /// The number of the first byte in the tables.
    base: u32,
}

impl Input<'_> {
    /// The dictionary words start behind both the window and the prefix.
    fn far(&self, at: u32) -> u32 {
        self.reach(at) + self.prefix.map_or(0, |p| p.bytes().len() as u32)
    }

    /// A prefix match, if it pays for its distance.
    fn prefix_copy(&self, at: u32) -> Option<super::parse::Copy> {
        let mut copy =
            super::parse::prefix_copy(self.prefix?, &self.data[at as usize..], self.reach(at))?;
        copy.score = worth::score(copy.len, copy.distance);
        (copy.score > worth::FLOOR).then_some(copy)
    }

    /// The extent of the decoder's window. Decoders do not know of
    /// stripes, so this can be beyond the history.
    #[inline(always)]
    fn reach(&self, at: u32) -> u32 {
        (self.offset + u64::from(at)).min(u64::from(self.window)) as u32
    }
}

/// Turns segments into commands.
///
/// The commands of a segment depend only on its bytes, on its history and on
/// its place, not on what the finder has seen before.
#[derive(Clone, Debug)]
pub(super) struct Finder {
    settings: Settings,
    tables: Tables,
    /// The positions in front of this index are in the tables.
    entered: usize,
    /// The number of the first byte of the data. The tables hold the sum
    /// of it and an index, modulo [`PERIOD`].
    base: u32,
    /// The number at which the tables last got rid of old positions.
    swept: u32,
}

#[derive(Clone, Debug)]
enum Tables {
    Grid5(Grid<5>),
    Grid6(Grid<6>),
    Rows8(Lazy<8>),
    Rows16(Lazy<16>),
    Rows64(Lazy<64>),
    Rows128(Lazy<128>),
    Rows256(Lazy<256>),
}

macro_rules! with {
    ($tables:expr, $table:ident => $body:expr) => {
        match $tables {
            Tables::Grid5($table) => $body,
            Tables::Grid6($table) => $body,
            Tables::Rows8($table) => $body,
            Tables::Rows16($table) => $body,
            Tables::Rows64($table) => $body,
            Tables::Rows128($table) => $body,
            Tables::Rows256($table) => $body,
        }
    };
}

impl Tables {
    fn new(settings: &Settings, len_hint: Option<usize>) -> Self {
        match settings.method {
            Method::Grid { key: 5, .. } => Self::Grid5(Grid::new(settings, len_hint)),
            Method::Grid { .. } => Self::Grid6(Grid::new(settings, len_hint)),
            Method::Lazy { entries: 8 } => Self::Rows8(Lazy::new(settings, len_hint)),
            Method::Lazy { entries: 16 } => Self::Rows16(Lazy::new(settings, len_hint)),
            Method::Lazy { entries: 64 } => Self::Rows64(Lazy::new(settings, len_hint)),
            Method::Lazy { entries: 128 } => Self::Rows128(Lazy::new(settings, len_hint)),
            Method::Lazy { .. } => Self::Rows256(Lazy::new(settings, len_hint)),
        }
    }

    fn parse(
        &mut self,
        settings: &Settings,
        input: Input<'_>,
        entered: u32,
        commands: &mut Vec<Command>,
    ) -> u32 {
        match self {
            Self::Grid5(grid) => parse_grid(grid, settings, input, entered, commands),
            Self::Grid6(grid) => parse_grid(grid, settings, input, entered, commands),
            Self::Rows8(lazy) => parse_lazy(lazy, settings, input, entered, commands),
            Self::Rows16(lazy) => parse_lazy(lazy, settings, input, entered, commands),
            Self::Rows64(lazy) => parse_lazy(lazy, settings, input, entered, commands),
            Self::Rows128(lazy) => parse_lazy(lazy, settings, input, entered, commands),
            Self::Rows256(lazy) => parse_lazy(lazy, settings, input, entered, commands),
        }
    }
}

fn parse_grid<const K: usize>(
    grid: &mut Grid<K>,
    settings: &Settings,
    input: Input<'_>,
    entered: u32,
    commands: &mut Vec<Command>,
) -> u32 {
    match settings.method {
        Method::Grid { step: 1, .. } => grid.parse::<1>(settings, input, entered, commands),
        Method::Grid { step: 2, .. } => grid.parse::<2>(settings, input, entered, commands),
        _ => grid.parse::<4>(settings, input, entered, commands),
    }
}

fn parse_lazy<const N: usize>(
    lazy: &mut Lazy<N>,
    settings: &Settings,
    input: Input<'_>,
    entered: u32,
    commands: &mut Vec<Command>,
) -> u32 {
    match settings.recent {
        2 => lazy.parse::<2>(settings, input, entered, commands),
        4 => lazy.parse::<4>(settings, input, entered, commands),
        10 => lazy.parse::<10>(settings, input, entered, commands),
        _ => lazy.parse::<16>(settings, input, entered, commands),
    }
}

impl Finder {
    /// The number of the first byte. An empty table has position 0, which
    /// is in front of it.
    const FIRST: u32 = 1;

    /// A finder for a stream of about `len_hint` bytes. The commands may
    /// depend on it.
    pub(super) fn new(settings: Settings, len_hint: Option<usize>) -> Self {
        Self {
            settings,
            tables: Tables::new(&settings, len_hint),
            entered: 0,
            base: Self::FIRST,
            swept: 0,
        }
    }

    /// Tells that the first `by` bytes of the data are gone, so that all
    /// indices are less by as much.
    pub(super) fn rebase(&mut self, by: usize) {
        if self.entered < by {
            self.skip(by);
        }
        self.base = self.number(by);
        self.entered -= by;
    }

    /// Appends the commands of the segment `data[range]`, which has at most
    /// [`MAX_SEGMENT`] bytes, to `commands`. In front of it, `data` has at
    /// least its history. What is behind the segment does not matter.
    ///
    /// The finder first enters the positions of the history that it has not
    /// seen. So any segment can be the first one of a new finder, and
    /// segments can be left out.
    pub(super) fn parse(
        &mut self,
        data: &[u8],
        range: Range<usize>,
        place: Place,
        prefix: Option<&PreparedDictionary>,
        commands: &mut Vec<Command>,
    ) {
        debug_assert!(range.len() <= MAX_SEGMENT);
        let window = window_size(self.settings.window_bits);
        let from = range.start - place.history;
        if self.entered < from {
            self.skip(from);
        }
        self.sweep(range.end, window as u32);
        let input = Input {
            prefix,
            data: &data[from..range.end],
            start: place.history as u32,
            window: window as u32,
            offset: place.position - place.history as u64,
            base: self.number(from),
        };
        let entered = (self.entered - from) as u32;
        let entered = self.tables.parse(&self.settings, input, entered, commands);
        self.entered = from + entered as usize;
    }

    /// The number of the byte at `index`.
    fn number(&self, index: usize) -> u32 {
        self.base.wrapping_add(index as u32)
    }

    /// Goes on at the index `from` as if it came right behind the positions
    /// in the tables. So these are out of reach from there on.
    fn skip(&mut self, from: usize) {
        self.base = self.number(self.entered).wrapping_sub(from as u32);
        self.entered = from;
    }

    /// Removes old positions from the tables before their numbers could be
    /// taken for some up to `end`.
    fn sweep(&mut self, end: usize, window: u32) {
        let ahead = self.number(end).wrapping_sub(self.swept);
        if ahead >= PERIOD - window - 1 {
            self.swept = self.number(self.entered);
            with!(&mut self.tables, table => table.sweep(self.swept, window));
        }
    }
}

// Between two sweeps a finder enters a window and a segment, and what the
// first sweep left is up to a window older.
const _: () = assert!(2 * window_size(22) + MAX_SEGMENT + 1 < PERIOD as usize);

#[cfg(test)]
mod tests;
