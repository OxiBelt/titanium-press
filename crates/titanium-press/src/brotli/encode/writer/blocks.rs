//! Divides the categories of a meta-block into blocks, and finds the prefix
//! codes of the contexts, as much as the level asks for.

use core::mem::swap;

use super::Writer;
use super::category::{Category, Tools};
use super::contexts::Literals;
use super::cost::BIT;
use super::greedy::Tuning;
use super::plan::Planner;
use super::prefix::Effort;
use super::refine::Rounds;
use crate::brotli::context::{self, DISTANCE_CONTEXTS, LITERAL_CONTEXTS};
use crate::brotli::encode::level::Level;

/// The most groups of literal contexts in one pass, below level 7 and from
/// there on.
const GROUPS: [usize; 2] = [16, 32];

/// Fewer literals than this save less with contexts than these take in the
/// header.
const LEAST_WITH_CONTEXTS: usize = 128;

/// All literal contexts, each in a group of its own.
const EVERY_LITERAL_CONTEXT: [u8; LITERAL_CONTEXTS] = {
    let mut groups = [0; LITERAL_CONTEXTS];
    let mut id = 0;
    while id < LITERAL_CONTEXTS {
        groups[id] = id as u8;
        id += 1;
    }
    groups
};
const EVERY_DISTANCE_CONTEXT: [u8; DISTANCE_CONTEXTS] = [0, 1, 2, 3];

/// The division of so many symbols in one pass.
fn one_pass(level: Level, symbols: usize) -> Tuning {
    /// The least symbols of a piece.
    const PIECE: usize = 512;
    let (pieces, compared) = if level.get() < 7 {
        (512, 4)
    } else {
        (1024, 16)
    };
    Tuning {
        piece: PIECE.max(symbols / pieces),
        switch: 14 * BIT,
        compared,
    }
}

/// The division in rounds, with the most types to start with and the bits
/// that a switch to another block usually takes.
const fn rounds(level: Level, types: usize, switch: u64) -> Rounds {
    let highest = level.get() > 10;
    Rounds {
        types,
        switch: switch * BIT,
        apart: if highest { 5 } else { 3 },
        joining: if highest { 3 } else { 2 },
        with_contexts: if highest { 2 } else { 1 },
    }
}

impl Writer {
    /// Divides the literals and the commands into blocks where that makes
    /// them smaller. They must be there with one block already.
    pub(super) fn code_blocks(
        &mut self,
        literals: Literals<'_>,
        level: Level,
        effort: Effort,
        cancel: &dyn Fn() -> bool,
    ) -> Option<()> {
        if self.symbols.literals != 0 {
            self.planner.start(self.counts[0].row(0));
            // Many rounds take long, and find nothing in random literals. So
            // these need to have something that one pass finds.
            let plain_bits = self.literal.bits();
            let random = 200 * plain_bits > 1599 * literals.count as u64;
            if level.get() < 10 || random {
                self.literals_in_one_pass(literals, level, effort);
            }
            if level.get() >= 10 && (!random || self.literal.bits() < plain_bits) {
                let rounds = rounds(level, 96, 16);
                self.literals_in_rounds(literals, rounds, effort, cancel)?;
            }
        }
        if cancel() {
            return None;
        }
        self.command_blocks(level, effort, cancel)
    }

    fn literals_in_one_pass(&mut self, literals: Literals<'_>, level: Level, effort: Effort) {
        let mut groups = [0; LITERAL_CONTEXTS];
        let mut mode = None;
        if level.get() >= 5 && literals.count >= LEAST_WITH_CONTEXTS {
            let most = GROUPS[usize::from(level.get() >= 7)];
            let grouping = self.contexts.choose(literals, &self.planner, most);
            groups = grouping.group_of;
            // Without a second group, the contexts would only take time.
            mode = (groups != [0; LITERAL_CONTEXTS]).then_some(grouping.mode);
        }
        number_literals(&mut self.planner, literals, None, &groups);
        self.planner.divide_quickly(one_pass(level, literals.count));
        if mode.is_some() {
            number_literals(&mut self.planner, literals, mode, &groups);
        } else if self.planner.has_one_block() {
            return;
        }
        let [other, _] = &mut self.others;
        self.planner.code(&groups, effort, &mut self.tools, other);
        self.take_literals(mode);
    }

    fn literals_in_rounds(
        &mut self,
        literals: Literals<'_>,
        rounds: Rounds,
        effort: Effort,
        cancel: &dyn Fn() -> bool,
    ) -> Option<()> {
        number_literals(&mut self.planner, literals, None, &[0; LITERAL_CONTEXTS]);
        self.planner.divide(rounds, cancel)?;
        let mode = Some(self.best_mode(literals, effort, cancel)?);
        let groups = &EVERY_LITERAL_CONTEXT;
        number_literals(&mut self.planner, literals, mode, groups);
        let search = Search {
            groups,
            rounds,
            effort,
        };
        search.run(&mut self.planner, &mut self.tools, &mut self.others, cancel)?;
        self.take_literals(mode);
        Some(())
    }

    /// The context mode that makes the literals the smallest with the blocks
    /// that the planner has.
    fn best_mode(
        &mut self,
        literals: Literals<'_>,
        effort: Effort,
        cancel: &dyn Fn() -> bool,
    ) -> Option<u8> {
        let groups = &EVERY_LITERAL_CONTEXT;
        let mut best = (u64::MAX, 0);
        for mode in 0..context::LITERAL.len() as u8 {
            if cancel() {
                return None;
            }
            number_literals(&mut self.planner, literals, Some(mode), groups);
            let [other, _] = &mut self.others;
            self.planner.code(groups, effort, &mut self.tools, other);
            best = best.min((other.bits(), mode));
        }
        Some(best.1)
    }

    /// Takes the literals in their other form if it is smaller.
    fn take_literals(&mut self, mode: Option<u8>) {
        let [other, _] = &mut self.others;
        // The header has the context mode of each type.
        let bits = |literals: &Category| literals.bits() + 2 * literals.split.type_count as u64;
        if bits(other) < bits(&self.literal) {
            swap(&mut self.literal, other);
            self.modes.clear();
            if let Some(mode) = mode {
                self.modes.resize(self.literal.split.type_count, mode);
            }
        }
    }

    fn command_blocks(
        &mut self,
        level: Level,
        effort: Effort,
        cancel: &dyn Fn() -> bool,
    ) -> Option<()> {
        let planner = &mut self.planner;
        planner.start(self.counts[1].row(0));
        let numbers = &planner.numbers;
        let commands = self.symbols.commands.iter();
        planner
            .symbols
            .extend(commands.map(|&symbol| numbers[usize::from(symbol)]));
        if level.get() < 10 {
            planner.divide_quickly(one_pass(level, self.symbols.commands.len()));
            if planner.has_one_block() {
                return Some(());
            }
            planner.code(&[], effort, &mut self.tools, &mut self.others[0]);
        } else {
            let search = Search {
                groups: &[],
                rounds: rounds(level, 48, 11),
                effort,
            };
            planner.divide(search.rounds, cancel)?;
            search.run(planner, &mut self.tools, &mut self.others, cancel)?;
        }
        if self.others[0].bits() < self.command.bits() {
            swap(&mut self.command, &mut self.others[0]);
        }
        Some(())
    }

    /// Divides the distances into blocks where that makes them smaller than
    /// they are with one block.
    pub(super) fn distance_blocks(
        &mut self,
        level: Level,
        effort: Effort,
        cancel: &dyn Fn() -> bool,
    ) -> Option<()> {
        let planner = &mut self.planner;
        planner.start(self.counts[2].row(0));
        let width = planner.width() as u16;
        let symbols = &self.symbols;
        let distances = symbols.distance_symbols.iter();
        let numbered = distances
            .zip(&symbols.distance_contexts)
            .map(|(&symbol, &context)| (symbol, u16::from(context) * width));
        let numbers = &planner.numbers;
        let plain = numbered
            .clone()
            .map(|(symbol, _)| numbers[usize::from(symbol)]);
        planner.symbols.extend(plain);
        let groups = &EVERY_DISTANCE_CONTEXT;
        let search = Search {
            groups,
            rounds: rounds(level, 48, 11),
            effort,
        };
        if level.get() < 10 {
            planner.divide_quickly(one_pass(level, symbols.distances.len()));
        } else {
            planner.divide(search.rounds, cancel)?;
        }
        for (symbol, (_, first)) in planner.symbols.iter_mut().zip(numbered) {
            *symbol += first;
        }
        if level.get() < 10 {
            planner.code(groups, effort, &mut self.tools, &mut self.others[0]);
        } else {
            search.run(planner, &mut self.tools, &mut self.others, cancel)?;
        }
        if self.others[0].bits() < self.distance.bits() {
            swap(&mut self.distance, &mut self.others[0]);
        }
        Some(())
    }
}

/// The rounds that take the contexts into account.
struct Search<'a> {
    groups: &'a [u8],
    rounds: Rounds,
    effort: Effort,
}

impl Search<'_> {
    /// Codes the symbols with the blocks that the planner has, and again as
    /// long as better ones are found. The first of `forms` becomes the
    /// smallest one.
    fn run(
        &self,
        planner: &mut Planner,
        tools: &mut Tools,
        forms: &mut [Category; 2],
        cancel: &dyn Fn() -> bool,
    ) -> Option<()> {
        let [best, other] = forms;
        planner.code(self.groups, self.effort, tools, best);
        for _ in 0..self.rounds.with_contexts {
            if cancel() {
                return None;
            }
            planner.divide_again(self.groups, self.rounds.switch);
            planner.code(self.groups, self.effort, tools, other);
            if other.bits() >= best.bits() {
                break;
            }
            swap(best, other);
        }
        Some(())
    }
}

/// Gives the planner the literals by their numbers, with their contexts
/// if there is a mode.
fn number_literals(
    planner: &mut Planner,
    literals: Literals<'_>,
    mode: Option<u8>,
    groups: &[u8; LITERAL_CONTEXTS],
) {
    let width = planner.width();
    let Planner {
        numbers, symbols, ..
    } = planner;
    let numbers = numbers.as_slice();
    symbols.resize(literals.count, 0);
    let mut rest = symbols.as_mut_slice();
    let mut take = |len: usize| {
        let (part, behind) = core::mem::take(&mut rest).split_at_mut(len);
        rest = behind;
        part.iter_mut()
    };
    let Some(mode) = mode else {
        literals.runs(|run, _| {
            for (symbol, &byte) in take(run.len()).zip(run) {
                *symbol = numbers[usize::from(byte)];
            }
        });
        return;
    };
    let first = groups.map(|group| u16::from(group) * width as u16);
    let [last_table, second_table] = &context::LITERAL[usize::from(mode)];
    literals.runs(|run, [mut last, mut second]| {
        for (symbol, &byte) in take(run.len()).zip(run) {
            let id = last_table[usize::from(last)] | second_table[usize::from(second)];
            (last, second) = (byte, last);
            *symbol = first[usize::from(id)] + numbers[usize::from(byte)];
        }
    });
}
