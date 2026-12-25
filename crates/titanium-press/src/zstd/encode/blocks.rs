//! Parses a part of the input for the fewest bits, and divides it into
//! blocks.
//!
//! The prices that a parse needs depend on what it leads to. So a draft of
//! up to 128 KiB at a time takes them from the draft before it. The drafts
//! tell where blocks should end ([`Splitter`]).

use alloc::vec::Vec;

use super::Effort;
use super::block::BlockWriter;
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
    /// Whether the frame ends with this part.
    pub(super) last: bool,
}

impl<'a> Part<'a> {
    fn block(&self, start: usize, end: usize, nice: u32) -> Block<'a> {
        Block {
            data: &self.data[..end],
            start,
            // The window at the end of the block serves for all of it.
            low: end.saturating_sub(self.window),
            nice,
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
    /// The drafts of a part.
    drafts: Vec<Token>,
}

impl Blocks {
    pub(super) const fn new() -> Self {
        Self {
            optimal: Optimal::new(),
            prices: Prices::EMPTY,
            splitter: Splitter::new(),
            before: None,
            drafts: Vec::new(),
        }
    }

    /// Forgets the data before.
    pub(super) fn reset(&mut self) {
        self.before = None;
    }

    /// Appends the blocks for `part` to `out`. `finder` starts with the
    /// first position of the part, and `parse` has the last offsets. A match
    /// of `nice` bytes is taken without looking further.
    pub(super) fn write<F: Finder + Clone>(
        &mut self,
        part: Part<'_>,
        nice: u32,
        finder: &F,
        parse: &mut Parse,
        writer: &mut BlockWriter,
        out: &mut Vec<u8>,
    ) {
        self.draft(part, nice, finder.clone(), parse.offsets);
        self.splitter.split(part.data, part.start, &self.drafts);
        let (mut at, mut first) = (part.start, 0);
        for &(end, last) in &self.splitter.ends {
            let end = part.start + end;
            let tokens = &self.drafts[first..last];
            let offsets = parse.offsets;
            parse.start(end - at);
            let mut from = at;
            for token in tokens {
                let next = from + token.literals as usize;
                if token.len > 0 {
                    parse.push(
                        part.data,
                        from,
                        next,
                        token.offset as usize,
                        token.len as usize,
                    );
                } else {
                    parse.push_literals(part.data, from, next);
                }
                from += token.size();
            }
            let block = &part.data[at..end];
            let last_one = part.last && end == part.end;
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
        nice: u32,
        mut finder: F,
        mut offsets: Offsets,
    ) {
        self.drafts.clear();
        let mut at = part.start;
        while at < part.end {
            let end = part.end.min(at + BLOCK_MAX);
            let block = part.block(at, end, nice);
            let first = self.drafts.len();
            let before = self.before.take().unwrap_or_else(|| {
                // The guess is far off, so what comes from it is only good
                // for the prices of the next draft.
                let guess = Stats::guess(&block.data[at..]);
                let draft = self.one_draft(block, &guess, &finder, offsets);
                self.drafts.truncate(first);
                draft.stats
            });
            let draft = self.one_draft(block, &before, &finder, offsets);
            (offsets, finder) = (draft.offsets, draft.finder);
            self.before = Some(draft.stats.after(before));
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
