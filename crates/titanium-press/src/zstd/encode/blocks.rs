//! Parses a part of the input for the fewest bits, and divides it into
//! blocks.
//!
//! The prices that a parse needs depend on what it leads to, so there are
//! several rounds. A draft of up to 128 KiB at a time takes the prices from
//! the draft before it. The drafts tell where blocks should end
//! ([`Splitter`]), and what each one has. With that the higher levels parse
//! each block again.

use alloc::vec::Vec;

use super::Effort;
use super::block::BlockWriter;
use super::level::Rounds;
use super::matches::{Offsets, Parse, Token};
use super::optimal::{Block, Finder, Optimal};
use super::prices::{Prices, Stats};
use super::split::Splitter;
use crate::zstd::frame::BLOCK_MAX;

/// A part of the input.
#[derive(Clone, Copy, Debug)]
pub(super) struct Part<'a> {
    pub(super) data: &'a [u8],
    pub(super) start: usize,
    pub(super) end: usize,
    /// The size of the window.
    pub(super) window: usize,
    /// Whether the frame ends with the data.
    pub(super) whole: bool,
}

impl<'a> Part<'a> {
    fn block(&self, start: usize, end: usize, rounds: &Rounds) -> Block<'a> {
        Block {
            data: &self.data[..end],
            start,
            // The window at the end of the block serves for all of it.
            low: end.saturating_sub(self.window),
            nice: rounds.nice,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Blocks {
    optimal: Optimal,
    prices: Prices,
    splitter: Splitter,
    /// What the last draft has, unless the encoder starts over.
    before: Option<Stats>,
    /// The drafts of a part, and room for one more parse.
    drafts: Vec<Token>,
    tokens: Vec<Token>,
}

impl Blocks {
    pub(super) const fn new() -> Self {
        Self {
            optimal: Optimal::new(),
            prices: Prices::EMPTY,
            splitter: Splitter::new(),
            before: None,
            drafts: Vec::new(),
            tokens: Vec::new(),
        }
    }

    /// Forgets the data before.
    pub(super) fn reset(&mut self) {
        self.before = None;
    }

    /// The local matches of an independent block, for combining with
    /// dictionary matches. With no previous block the first draft prices
    /// the second. Stop between passes if a pool query has been dropped.
    pub(super) fn independent<F: Finder + Clone>(
        &mut self,
        part: Part<'_>,
        rounds: &Rounds,
        finder: &F,
        parse: &mut Parse,
        cancel: &dyn Fn() -> bool,
    ) -> bool {
        if cancel() {
            return false;
        }
        let block = part.block(0, part.end, rounds);
        let mut prices = Stats::guess(part.data);
        for _ in 0..=rounds.repeats + 1 {
            self.drafts.clear();
            prices = self
                .one_draft(block, &prices, finder, Offsets::UNKNOWN)
                .stats;
            if cancel() {
                return false;
            }
        }
        let mut from = 0;
        for token in &self.drafts {
            if token.len > 0 {
                let at = from + token.literals as usize;
                parse.push(
                    part.data,
                    from,
                    at,
                    token.offset as usize,
                    token.len as usize,
                );
                from = at + token.len as usize;
            }
        }
        parse.push_literals(part.data, from, part.end);
        true
    }

    /// Appends the blocks for `part` to `out`. `finder` starts with the
    /// first position of the part, and `parse` has the last offsets.
    pub(super) fn write<F: Finder + Clone>(
        &mut self,
        part: Part<'_>,
        rounds: &Rounds,
        finder: &F,
        parse: &mut Parse,
        writer: &mut BlockWriter,
        out: &mut Vec<u8>,
    ) {
        self.draft(part, rounds, finder.clone(), parse.offsets);
        let mut finder = finder.clone();
        self.splitter.split(part.data, part.start, &self.drafts);
        let (mut at, mut first) = (part.start, 0);
        for &(end, last) in &self.splitter.ends {
            let end = part.start + end;
            let mut tokens = &self.drafts[first..last];
            for _ in 0..rounds.repeats {
                self.prices.set(&stats(part.data, at, tokens));
                let mut offsets = parse.offsets;
                let mut choices = finder.clone();
                self.tokens.clear();
                let block = part.block(at, end, rounds);
                (self.optimal).parse(
                    block,
                    &self.prices,
                    &mut choices,
                    &mut offsets,
                    &mut self.tokens,
                );
                tokens = &self.tokens;
            }
            if rounds.repeats > 0 {
                finder.skip(end - at);
            }
            let offsets = parse.offsets;
            parse.start(end - at);
            // Where the literals of the next sequence start and end. They can
            // be from two drafts.
            let (mut from, mut to) = (at, at);
            for token in tokens {
                to += token.literals as usize;
                if token.len > 0 {
                    let len = token.len as usize;
                    parse.push(part.data, from, to, token.offset as usize, len);
                    to += len;
                    from = to;
                }
            }
            if from < to {
                parse.push_literals(part.data, from, to);
            }
            let block = &part.data[at..end];
            let last_one = part.whole && end == part.data.len();
            let (literals, sequences) = (parse.literals(), parse.sequences());
            if !writer.write(out, block, literals, sequences, last_one, Effort::Best) {
                // A decoder does not see the sequences.
                parse.offsets = offsets;
            }
            (at, first) = (end, last);
        }
    }

    /// Makes the drafts of a part.
    fn draft<F: Finder + Clone>(
        &mut self,
        part: Part<'_>,
        rounds: &Rounds,
        mut finder: F,
        mut offsets: Offsets,
    ) {
        self.drafts.clear();
        let mut at = part.start;
        while at < part.end {
            let end = part.end.min(at + BLOCK_MAX);
            let block = part.block(at, end, rounds);
            let first = self.drafts.len();
            let (before, guess) = if let Some(before) = self.before.take() {
                (before, rounds.guess)
            } else {
                // The guess is far off, so what comes from it is only good
                // for the prices of the next draft.
                let guess = Stats::guess(&block.data[at..]);
                let draft = self.one_draft(block, &guess, &finder, offsets);
                self.drafts.truncate(first);
                (draft.stats, false)
            };
            let mut best = self.one_draft(block, &before, &finder, offsets);
            if guess {
                let second = self.drafts.len();
                let guess = Stats::guess(&block.data[at..]);
                let draft = self.one_draft(block, &guess, &finder, offsets);
                if draft.stats.price() < best.stats.price() {
                    best = draft;
                    self.drafts.drain(first..second);
                } else {
                    self.drafts.truncate(second);
                }
            }
            (offsets, finder) = (best.offsets, best.finder);
            self.before = Some(best.stats.after(before));
            at = end;
        }
    }

    /// Appends a draft of `block` with the prices that `given` lead to.
    fn one_draft<F: Finder + Clone>(
        &mut self,
        block: Block<'_>,
        given: &Stats,
        finder: &F,
        mut offsets: Offsets,
    ) -> Draft<F> {
        self.prices.set(given);
        let first = self.drafts.len();
        let mut finder = finder.clone();
        let (prices, tokens) = (&self.prices, &mut self.drafts);
        (self.optimal).parse(block, prices, &mut finder, &mut offsets, tokens);
        Draft {
            stats: stats(block.data, block.start, &tokens[first..]),
            offsets,
            finder,
        }
    }
}

/// What a draft has, and the state after it.
struct Draft<F> {
    stats: Stats,
    offsets: Offsets,
    finder: F,
}

/// What tokens for the data from `at` on have.
fn stats(data: &[u8], mut at: usize, tokens: &[Token]) -> Stats {
    let mut stats = Stats::EMPTY;
    for token in tokens {
        stats.count(data, at, token);
        at += token.size();
    }
    stats
}
