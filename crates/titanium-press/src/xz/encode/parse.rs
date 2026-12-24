//! Turns a segment into tokens.
//!
//! A segment is parsed without anything that the encoder made of the data
//! before it, so that all segments can be parsed at the same time. What a
//! parser would like to know is guessed or left out:
//!
//! - The prices come from dry runs over the last bytes before the segment.
//! - The latest distances are not known, so no token uses one of them until
//!   the segment itself has set it.
//!
//! Neither is needed to write the tokens: the encoder codes them with the
//! model and the distances that it really has by then.
//!
//! Data that cannot be compressed is found here as well, in units of up to
//! 64 KiB. Whether a unit is stored depends on its tokens only, not on the
//! model that they would be coded with, and the model starts over after
//! stored data. So the state of the encoder behind a segment is known
//! before the segment is coded.

use alloc::vec::Vec;

use super::chains::Chains;
use super::fast::{self, Fast};
use super::matches::Source;
use super::model::{Model, Place, Sink, Token};
use super::optimal::{self, Optimal};
use super::range::{Carry, MAX_STORED, code_tokens};
use super::trees::{Lists, Reader};

/// How far before a segment the dry run starts.
pub(super) const WARM_UP: usize = if cfg!(fuzzing) { 1 << 9 } else { 1 << 15 };

/// The shortest segment that is worth a second dry run. At this length the
/// run adds 8 to 17% to the time, and 2% to that of a whole segment.
const LEAST_TRIAL: usize = 4 * WARM_UP;

/// More than the most bytes that a parser goes on at once.
const MAX_STEP: usize = if optimal::MAX_STEP > fast::MAX_STEP {
    optimal::MAX_STEP
} else {
    fast::MAX_STEP
};

/// A run of data in a segment that is coded in the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Run {
    /// So many of the tokens.
    Tokens(usize),
    /// So many bytes without compression.
    Stored(usize),
}

/// What a segment consists of.
#[derive(Debug, Default)]
pub(super) struct Parsed {
    pub(super) runs: Vec<Run>,
    pub(super) tokens: Vec<Token>,
}

impl Parsed {
    pub(super) fn clear(&mut self) {
        self.runs.clear();
        self.tokens.clear();
    }

    /// The runs of a segment that starts at `at`, each with its start and
    /// its tokens, if it has any. There are few.
    pub(super) fn runs_from(&self, mut at: usize) -> Vec<(usize, Run, &[Token])> {
        let mut tokens = &self.tokens[..];
        let runs = self.runs.iter().map(|&run| {
            let (start, mut own) = (at, &tokens[..0]);
            match run {
                Run::Stored(len) => at += len,
                Run::Tokens(count) => {
                    (own, tokens) = tokens.split_at(count);
                    at += own.iter().map(|token| token.len as usize).sum::<usize>();
                }
            }
            (start, run, own)
        });
        runs.collect()
    }

    fn add_tokens(&mut self, more: usize) {
        match self.runs.last_mut() {
            Some(Run::Tokens(count)) => *count += more,
            _ => self.runs.push(Run::Tokens(more)),
        }
    }
}

/// Adds up what tokens cost with a model that learns from them.
struct Cost {
    model: Model,
    /// In sixteenths of a bit.
    sum: u64,
}

impl Sink for Cost {
    #[inline(always)]
    fn bit(&mut self, context: usize, bit: u32) {
        self.sum += u64::from(self.model.price(context, bit));
        self.model.bit(context, bit);
    }

    #[inline(always)]
    fn direct(&mut self, _value: u32, count: u32) {
        self.sum += u64::from(count) << 4;
    }
}

/// Divides the tokens into units and finds those that are better stored.
struct Units {
    cost: Cost,
    /// Whether the model of `cost` has learned from the unit before.
    learned: bool,
    /// Where the unit starts: in the data, among the tokens, and what was
    /// known there.
    start: usize,
    first: usize,
    place: Place,
}

impl Units {
    /// Whether a unit that starts at `start` and the next step fit into a
    /// stored chunk.
    fn has_room(&self, at: usize) -> bool {
        at - self.start <= MAX_STORED - MAX_STEP
    }

    fn start(&mut self, at: usize, first: usize, place: Place) {
        (self.start, self.first, self.place) = (at, first, place);
    }

    /// Ends the unit at `at`. Returns whether it is stored, which starts
    /// the state over.
    fn end(&mut self, block: &[u8], at: usize, parsed: &mut Parsed) -> bool {
        let tokens = &parsed.tokens[self.first..];
        let len = at - self.start;
        if len == 0 {
            return false;
        }
        // Most units have matches enough to tell at once.
        if tokens.len() < len - len / 8 {
            self.learned = false;
        } else {
            if !self.learned {
                self.cost.model.reset();
                self.learned = true;
            }
            self.cost.sum = 0;
            let (mut at, mut place) = (self.start, self.place);
            for &token in tokens {
                place.code(&mut self.cost, block, at, token);
                at += token.len as usize;
            }
            if self.cost.sum / 128 >= len as u64 {
                self.learned = false;
                parsed.tokens.truncate(self.first);
                parsed.runs.push(Run::Stored(len));
                return true;
            }
        }
        let count = tokens.len();
        parsed.add_tokens(count);
        false
    }
}

/// What it takes to try a second dry run.
struct Trial {
    /// The parser of that run.
    other: Optimal,
    /// For the size of what the parsers made.
    carry: Carry,
    chunks: Vec<u8>,
}

impl Trial {
    fn new() -> Self {
        Self {
            other: Optimal::new(),
            carry: Carry::new(),
            chunks: Vec::new(),
        }
    }

    /// The compressed size of the data behind `middle`, if the encoder
    /// starts with the first of the tokens at `at`.
    fn size(&mut self, block: &[u8], at: usize, middle: usize, tokens: &[Token]) -> usize {
        let mut to = at;
        let first = tokens.iter().take_while(|token| {
            to += token.len as usize;
            to <= middle
        });
        let (first, second) = tokens.split_at(first.count());
        let first_len: usize = first.iter().map(|token| token.len as usize).sum();
        self.carry.start_block();
        self.chunks.clear();
        code_tokens(&mut self.carry, block, at, first, &mut self.chunks);
        let before = self.chunks.len();
        let at = at + first_len;
        code_tokens(&mut self.carry, block, at, second, &mut self.chunks);
        self.chunks.len() - before
    }
}

/// The parsers with their memory, for one thread.
pub(super) struct Parser {
    optimal: Option<Optimal>,
    fast: Option<Fast>,
    units: Units,
    trial: Option<Trial>,
}

/// Where a parser gets the matches from.
pub(super) enum Finder<'a> {
    Chains(Chains<'a>),
    /// The lists of the segment, and those of the one before it, if the dry
    /// run can use them.
    Lists(&'a Lists, Option<&'a Lists>),
}

impl Parser {
    pub(super) fn new() -> Self {
        Self {
            optimal: None,
            fast: None,
            units: Units {
                cost: Cost {
                    model: Model::new(),
                    sum: 0,
                },
                learned: false,
                start: 0,
                first: 0,
                place: Place::START,
            },
            trial: None,
        }
    }

    /// Parses the segment from `at` to the end of `source`. `fresh` says
    /// that the state is that of the start of a block.
    pub(super) fn parse(
        &mut self,
        source: Source<'_>,
        finder: &Finder<'_>,
        at: usize,
        fresh: bool,
        parsed: &mut Parsed,
    ) {
        parsed.clear();
        self.units.learned = false;
        match finder {
            Finder::Chains(chains) => self.parse_fast(source, chains, at, fresh, parsed),
            Finder::Lists(lists, before) => {
                self.parse_optimal(source, lists, *before, at, fresh, parsed);
            }
        }
    }

    fn parse_fast(
        &mut self,
        source: Source<'_>,
        chains: &Chains<'_>,
        mut at: usize,
        fresh: bool,
        parsed: &mut Parsed,
    ) {
        let parser = self.fast.get_or_insert_with(Fast::new);
        parser.stop();
        parser.short.start(source.block, at, source.end);
        parser.place = if fresh { Place::START } else { Place::UNKNOWN };
        while at < source.end {
            self.units.start(at, parsed.tokens.len(), parser.place);
            while at < source.end && self.units.has_room(at) {
                at = parser.next(source, chains, at, &mut |token| parsed.tokens.push(token));
            }
            if self.units.end(source.block, at, parsed) {
                parser.place = Place::START;
            }
        }
    }

    fn parse_optimal(
        &mut self,
        source: Source<'_>,
        lists: &Lists,
        before: Option<&Lists>,
        mut at: usize,
        fresh: bool,
        parsed: &mut Parsed,
    ) {
        let parser = self.optimal.get_or_insert_with(Optimal::new);
        parser.stop();
        match before {
            Some(before) if !fresh => {
                let tokens = &mut parsed.tokens;
                learn(parser, &mut self.trial, source, before, at, tokens);
                tokens.clear();
            }
            _ => {
                parser.reset();
                parser.short.start(source.block, at, source.end);
            }
        }
        parser.place = if fresh { Place::START } else { Place::UNKNOWN };
        let mut reader = Reader::new(lists, false);
        while at < source.end {
            self.units.start(at, parsed.tokens.len(), parser.place);
            while at < source.end && self.units.has_room(at) {
                at = parser.next(source, &mut reader, at, &mut parsed.tokens);
            }
            if self.units.end(source.block, at, parsed) {
                parser.reset();
            }
        }
    }
}

/// Lets the model of the parser learn from the data before a segment that
/// starts at `at`. The tokens are not needed after this.
///
/// Which tokens a parser takes depends on what it has learned, and it learns
/// from the tokens that it takes. So it can stay with a choice that was good
/// only for a new model. Between long segments, a second parser starts in
/// another way, and the one that makes the second half of the data smaller
/// goes on.
fn learn(
    parser: &mut Optimal,
    trial: &mut Option<Trial>,
    source: Source<'_>,
    before: &Lists,
    at: usize,
    tokens: &mut Vec<Token>,
) {
    let block = source.block;
    let start = (before.tail - source.base) as usize;
    let data = Source { end: at, ..source };
    parser.reset();
    parser.short.start(block, start, source.end);
    if at - start < WARM_UP || source.end - at < LEAST_TRIAL {
        dry_run(parser, data, before, tokens);
        return;
    }
    let trial = trial.get_or_insert_with(Trial::new);
    let middle = start.midpoint(at);
    trial.other.reset();
    trial.other.short.copy_from(&parser.short);
    trial.other.prefer_literals(block, start, middle, at);
    dry_run(&mut trial.other, data, before, tokens);
    let other = trial.size(block, start, middle, tokens);
    dry_run(parser, data, before, tokens);
    if other <= trial.size(block, start, middle, tokens) {
        core::mem::swap(parser, &mut trial.other);
    }
}

/// Parses the last bytes of the segment before this one again.
fn dry_run(parser: &mut Optimal, source: Source<'_>, before: &Lists, tokens: &mut Vec<Token>) {
    let mut at = (before.tail - source.base) as usize;
    let mut reader = Reader::new(before, true);
    tokens.clear();
    while at < source.end {
        at = parser.next(source, &mut reader, at, tokens);
    }
    parser.stop();
}
