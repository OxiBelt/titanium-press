//! Segments: the parts of the input after which the encoder starts over.
//!
//! At the start of a segment the encoder forgets the tables and the offsets
//! of the blocks before, and all input but the last part of it, the history
//! of the segment. So the blocks of a segment depend only on the segment
//! and its history, and an encoder that starts right there writes the same
//! bytes. With trees, the matches depend on the data before as well, but on
//! nothing else that the encoder does.

pub(crate) mod dictionary;

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::block::BlockWriter;
use super::blocks::Part;
use super::double::Double;
use super::fast::Fast;
use super::forest::Forest;
use super::level::{Config, Strategy, Trees};
use super::matches::{Offsets, Parse};
use super::pairs::Pairs;
use super::rows::Rows;
#[cfg(feature = "std")]
use crate::trees::Lists;
use crate::zstd::frame::BLOCK_MAX;

/// The match finder of a level.
#[derive(Clone, Debug)]
enum Finder {
    Fast(Fast),
    Double(Double),
    Rows16(Rows<16>),
    Rows32(Rows<32>),
    Rows64(Rows<64>),
    Pairs(Box<Pairs>),
    Trees(Box<Forest>),
}

impl Finder {
    fn new(config: &Config) -> Self {
        let table = config.table;
        match config.strategy {
            Strategy::Fast { step } => Self::Fast(Fast::new(table, step)),
            Strategy::Double { short } => Self::Double(Double::new(table, short)),
            Strategy::Rows { row: 4, .. } => Self::Rows16(Rows::new(table)),
            Strategy::Rows { row: 5, .. } => Self::Rows32(Rows::new(table)),
            Strategy::Rows { .. } => Self::Rows64(Rows::new(table)),
            Strategy::Pairs { long, .. } => Self::Pairs(Box::new(Pairs::new(table, long))),
            Strategy::Trees(_) => {
                let (limits, layout) = config.trees();
                Self::Trees(Box::new(Forest::new(limits, layout)))
            }
        }
    }

    /// Starts a segment with the history `data[..start]`. `by` says how much
    /// later than the data of the previous segment this data starts, if the
    /// segment follows that one.
    /// `offset` is where it starts in the frame.
    fn start(
        &mut self,
        config: &Config,
        data: &[u8],
        start: usize,
        by: Option<usize>,
        offset: u64,
    ) {
        match self {
            Self::Fast(finder) => match config.bytes {
                7 => finder.start::<7>(data, start),
                5 => finder.start::<5>(data, start),
                _ => finder.start::<6>(data, start),
            },
            Self::Double(finder) => finder.start::<5>(data, start),
            Self::Rows16(finder) => finder.start(by),
            Self::Rows32(finder) => finder.start(by),
            Self::Rows64(finder) => finder.start(by),
            Self::Pairs(finder) => finder.start(by),
            Self::Trees(finder) => finder.start(offset),
        }
    }

    /// Parses the block `data[start..]`, with matches from `low` on.
    fn parse(&mut self, config: &Config, data: &[u8], start: usize, low: usize, parse: &mut Parse) {
        let (depth, lazy) = match config.strategy {
            Strategy::Rows { depth, lazy, .. } => (depth, lazy),
            _ => (0, 0),
        };
        match self {
            Self::Fast(finder) => match config.bytes {
                7 => finder.parse::<7>(data, start, low, parse),
                5 => finder.parse::<5>(data, start, low, parse),
                _ => finder.parse::<6>(data, start, low, parse),
            },
            Self::Double(finder) => finder.parse::<5>(data, start, low, parse),
            Self::Rows16(finder) => finder.parse::<5>(data, start, low, depth, lazy, parse),
            Self::Rows32(finder) => finder.parse::<5>(data, start, low, depth, lazy, parse),
            Self::Rows64(finder) => finder.parse::<5>(data, start, low, depth, lazy, parse),
            // These write their blocks themselves.
            Self::Pairs(_) | Self::Trees(_) => (),
        }
    }
}

/// Encodes the segments of a frame, block by block.
#[derive(Clone, Debug)]
pub(crate) struct Segments {
    config: Config,
    finder: Finder,
    parse: Parse,
    writer: BlockWriter,
    /// The end of the last block in the data, and in the frame.
    end: usize,
    offset: u64,
}

impl Segments {
    pub(crate) fn new(config: Config) -> Self {
        Self {
            config,
            finder: Finder::new(&config),
            parse: Parse::new(),
            writer: BlockWriter::new(),
            end: 0,
            offset: 0,
        }
    }

    /// The encoder in `segments`, if it has these settings, or else a new one
    /// there.
    pub(crate) fn reuse(segments: &mut Option<Self>, config: Config) -> &mut Self {
        if segments.as_ref().is_some_and(|old| old.config != config) {
            *segments = None;
        }
        segments.get_or_insert_with(|| Self::new(config))
    }

    /// Starts a segment at `data[start..]`, after its history. The data goes
    /// on to the end of the first block at least. The segment starts at
    /// `offset` in its frame, and `follows` says that it comes right after
    /// the last one that this encoder has seen. With trees it has to, unless
    /// it is the first one.
    pub(crate) fn start(&mut self, data: &[u8], start: usize, offset: u64, follows: bool) {
        let by = follows.then(|| self.end - start);
        self.finder.start(&self.config, data, start, by, offset);
        self.start_over(start, offset);
    }

    /// Forgets what the blocks before had, for a segment at `offset`.
    fn start_over(&mut self, start: usize, offset: u64) {
        self.writer.reset(offset == 0);
        self.parse.offsets = if offset == 0 {
            Offsets::FIRST
        } else {
            Offsets::UNKNOWN
        };
        (self.end, self.offset) = (start, offset);
    }

    /// Appends the blocks for `data[start..end]`, at most as much as
    /// [`Config::part`] says, to `out`. If `whole`, the frame ends with the
    /// data, or else [`Config::lookahead`] more bytes should follow. All
    /// parts of a segment get data with the same start.
    pub(crate) fn part(
        &mut self,
        data: &[u8],
        [start, end]: [usize; 2],
        whole: bool,
        out: &mut Vec<u8>,
    ) {
        debug_assert!(start == self.end && end - start <= self.config.part());
        let (parse, writer) = (&mut self.parse, &mut self.writer);
        let window = 1 << self.config.window;
        // The window at the end of a block serves for all of it, so an offset
        // that fits at the start of the block fits everywhere.
        let low = data.len().min(start + BLOCK_MAX).saturating_sub(window);
        parse.offsets.limit(start.saturating_sub(low));
        // Only the trees look at what comes behind the part.
        let (data, whole) = match self.finder {
            Finder::Trees(_) => (data, whole),
            _ => (&data[..end], whole && end == data.len()),
        };
        let part = Part {
            data,
            start,
            end,
            window,
            whole,
        };
        match (&mut self.finder, &self.config.strategy) {
            (Finder::Pairs(finder), Strategy::Pairs { depths, rounds, .. }) => {
                finder.write(part, *depths, rounds, parse, writer, out);
            }
            (Finder::Trees(finder), Strategy::Trees(Trees { rounds, .. })) => {
                finder.write(part, self.offset, rounds, parse, writer, out);
            }
            (finder, _) => {
                let offsets = parse.offsets;
                parse.start(end - start);
                finder.parse(&self.config, data, start, low, parse);
                let (block, effort) = (&data[start..], self.config.effort);
                let (literals, sequences) = (parse.literals(), parse.sequences());
                if !writer.write(out, block, literals, sequences, whole, effort) {
                    // A decoder does not see the sequences.
                    parse.offsets = offsets;
                }
            }
        }
        self.offset += (end - start) as u64;
        self.end = end;
    }

    /// Appends the segment `frame[start..end]` to `out`, whose matches are in
    /// `lists`, and returns these. For the levels with trees.
    #[cfg(feature = "std")]
    pub(crate) fn segment(
        &mut self,
        frame: &[u8],
        [start, end]: [usize; 2],
        lists: Lists,
        out: &mut Vec<u8>,
    ) -> Lists {
        let Finder::Trees(finder) = &mut self.finder else {
            return lists;
        };
        finder.lend(start as u64, lists);
        let from = start.saturating_sub(self.config.history);
        self.start_over(start - from, start as u64);
        let to = frame.len().min(end + self.config.lookahead());
        let part = [start - from, end - from];
        self.part(&frame[from..to], part, to == frame.len(), out);
        match &mut self.finder {
            Finder::Trees(finder) => finder.give_back(),
            _ => Lists::default(),
        }
    }

    /// Appends the segments of `input[range]`, which starts at the start of
    /// one and ends at the end of one or of the input.
    pub(crate) fn encode(
        &mut self,
        input: &[u8],
        range: core::ops::Range<usize>,
        out: &mut Vec<u8>,
    ) {
        let config = self.config;
        let mut start = range.start;
        loop {
            let end = range.end.min(start.saturating_add(config.segment));
            let from = start.saturating_sub(config.history);
            let to = input.len().min(end.saturating_add(config.lookahead()));
            let data = &input[from..to];
            let mut at = start - from;
            self.start(data, at, start as u64, start > range.start);
            loop {
                let next = (end - from).min(at + config.part());
                self.part(data, [at, next], to == input.len(), out);
                at = next;
                if at == end - from {
                    break;
                }
            }
            start = end;
            if start == range.end {
                break;
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::Level;
    use super::*;
    use crate::zstd::{DecodeOptions, decompress};

    /// Words, numbers and long repeats.
    pub(crate) fn sample(len: usize) -> Vec<u8> {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut out: Vec<u8> = Vec::with_capacity(len + 3000);
        while out.len() < len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let from = (state >> 20) as usize % out.len().max(1);
            match state % 16 {
                0 => out.extend_from_within(from..out.len().min(from + 3000)),
                1..5 => out.extend_from_slice(&state.to_le_bytes()),
                5..12 => out.extend_from_within(from..out.len().min(from + 9)),
                _ => out.extend_from_slice(b"a word of the text, "),
            }
        }
        out.truncate(len);
        out
    }

    /// Levels with segments of 50,000 bytes and a smaller window. That makes
    /// some of the highest ones the same.
    pub(crate) fn configs() -> impl Iterator<Item = Config> {
        let levels = [-200, -7, -1].into_iter().chain(1..=16);
        let levels = levels.chain([18, 19]);
        levels.filter_map(Level::new).map(|level| Config {
            segment: 50_000,
            history: 20_000,
            window: 15,
            table: 13,
            ..level.config()
        })
    }

    /// One frame with these settings.
    pub(crate) fn frame(config: Config, input: &[u8]) -> Vec<u8> {
        let mut frame = Vec::new();
        let header = config.frame(Some(input.len() as u64), false);
        header.write_header(&mut frame);
        Segments::new(config).encode(input, 0..input.len(), &mut frame);
        frame
    }

    #[test]
    fn segments_do_not_depend_on_those_before() {
        let input = sample(223_456);
        for config in configs() {
            let mut whole = Vec::new();
            Segments::new(config).encode(&input, 0..input.len(), &mut whole);
            // The trees go on from one segment to the next.
            let steps = if config.lookahead() > 0 { 0 } else { 3 };
            for step in 1..=steps {
                let mut parts = Vec::new();
                // An encoder that has seen other segments before gives the
                // same bytes as a new one.
                let mut kept = Segments::new(config);
                for start in (0..input.len()).step_by(step * config.segment) {
                    let range = start..input.len().min(start + step * config.segment);
                    if step == 2 {
                        kept = Segments::new(config);
                    }
                    kept.encode(&input, range, &mut parts);
                }
                assert!(parts == whole, "{config:?} {step}");
            }
            // The window has to be as large as the blocks.
            let header = Config {
                window: 17,
                ..config
            };
            let mut frame = Vec::new();
            header.frame(None, false).write_header(&mut frame);
            frame.extend_from_slice(&whole);
            let output = decompress(&frame, &DecodeOptions::default());
            assert!(output.as_deref() == Ok(&input[..]), "{config:?}");
        }
    }
}
