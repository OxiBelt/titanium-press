//! Finds copies and decides on the commands of a segment.

mod bytes;
mod lazy;
mod rows;
#[cfg(test)]
mod tests;

use alloc::vec::Vec;
use core::ops::Range;

use super::command::Command;
use super::level::Settings;
use crate::brotli::window_size;
use lazy::Lazy;
use rows::PERIOD;

/// The most bytes of a segment.
const MAX_SEGMENT: usize = 4 << 20;

/// The input of a parse.
#[derive(Clone, Copy)]
struct Input<'a> {
    /// The window in front of the segment and the segment. A copy may start
    /// anywhere in it, up to a window back.
    data: &'a [u8],
    /// Where the segment starts.
    start: u32,
    /// The size of the window.
    window: u32,
    /// Whether the stream starts here.
    first: bool,
}

/// Turns segments into commands.
///
/// The commands of a segment depend only on its bytes and on the window in
/// front of it, whatever the finder was given before.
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

/// The tables of the levels, by the length of a row.
#[derive(Clone, Debug)]
enum Tables {
    Rows16(Lazy<16>),
    Rows32(Lazy<32>),
    Rows64(Lazy<64>),
}

macro_rules! with {
    ($tables:expr, $table:ident => $body:expr) => {
        match $tables {
            Tables::Rows16($table) => $body,
            Tables::Rows32($table) => $body,
            Tables::Rows64($table) => $body,
        }
    };
}

impl Finder {
    /// The number of the first byte. An empty table has position 0, which
    /// is in front of it.
    const FIRST: u32 = 1;

    /// A finder for a stream of about `len_hint` bytes. The commands may
    /// depend on it.
    pub(super) fn new(settings: Settings, len_hint: Option<usize>) -> Self {
        let tables = match settings.entries {
            16 => Tables::Rows16(Lazy::new(&settings, len_hint)),
            32 => Tables::Rows32(Lazy::new(&settings, len_hint)),
            _ => Tables::Rows64(Lazy::new(&settings, len_hint)),
        };
        Self {
            settings,
            tables,
            entered: 0,
            base: Self::FIRST,
            swept: 0,
        }
    }

    /// Makes the finder as good as a new one, but keeps its memory.
    pub(super) fn reset(&mut self, len_hint: Option<usize>) {
        self.skip(0);
        if with!(&mut self.tables, tables => tables.reset(&self.settings, len_hint)) {
            (self.base, self.swept) = (Self::FIRST, 0);
        }
    }

    /// Prepares for the segment that starts at `end`, as if everything in
    /// front of it had been parsed. `data` has the last window in front of
    /// `end`, or all bytes of the stream if they are fewer.
    pub(super) fn prime(&mut self, data: &[u8], end: usize) {
        let from = end.saturating_sub(self.window());
        self.enter(data, from, end);
    }

    /// Tells that the first `by` bytes of the data are gone, so that all
    /// indices are less by as much.
    pub(super) fn rebase(&mut self, by: usize) {
        self.base = self.base.wrapping_add(by as u32);
        self.entered = self.entered.saturating_sub(by);
    }

    /// Appends the commands of the segment `data[range]` to `commands`.
    ///
    /// `position` is the offset of the segment in the stream. In front of
    /// it `data` has the last window, or all bytes of the stream if they
    /// are fewer. What is behind the segment does not matter. A segment has
    /// at most [`MAX_SEGMENT`] bytes.
    pub(super) fn parse(
        &mut self,
        data: &[u8],
        range: Range<usize>,
        position: u64,
        commands: &mut Vec<Command>,
    ) {
        debug_assert!(range.len() <= MAX_SEGMENT);
        let window = self.window();
        let before = position.min(window as u64) as usize;
        let from = range.start - before;
        let data = &data[..range.end];
        self.enter(data, from, range.start);
        let input = Input {
            data: &data[from..],
            start: before as u32,
            window: window as u32,
            first: position == 0,
        };
        let base = self.number(from);
        let settings = &self.settings;
        let entered = with!(&mut self.tables, tables => match settings.recent {
            2 => tables.parse::<2>(settings, input, base, commands),
            4 => tables.parse::<4>(settings, input, base, commands),
            10 => tables.parse::<10>(settings, input, base, commands),
            _ => tables.parse::<16>(settings, input, base, commands),
        });
        self.entered = self.entered.max(from + entered as usize);
    }

    /// Goes on at the index `from` as if it came right behind the positions
    /// in the tables. So they are out of reach from there on.
    fn skip(&mut self, from: usize) {
        self.base = self.number(self.entered).wrapping_sub(from as u32);
        self.entered = from;
    }

    fn window(&self) -> usize {
        window_size(self.settings.window_bits)
    }

    /// The number of the byte at `index`.
    fn number(&self, index: usize) -> u32 {
        self.base.wrapping_add(index as u32)
    }

    /// Enters the positions from `from` to `end` that are not in the tables
    /// yet, as far as they have the bytes of a hash behind them.
    fn enter(&mut self, data: &[u8], from: usize, end: usize) {
        if self.entered < from {
            self.skip(from);
        }
        let from = self.entered;
        // The numbers up to the end of the next segment have to differ from
        // all that are in the tables.
        let window = self.window() as u32;
        let ahead = self.number(end).wrapping_sub(self.swept);
        if ahead > PERIOD - window - MAX_SEGMENT as u32 - 2 {
            self.swept = self.number(from);
            with!(&mut self.tables, tables => tables.sweep(self.swept, window));
        }
        let base = self.number(from);
        let len = end.saturating_sub(from) as u32;
        let entered = with!(&mut self.tables, tables => {
            tables.enter(&data[from.min(data.len())..], len, base)
        });
        self.entered = from + entered as usize;
    }
}
