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

/// The least symbols in the pieces that are put into blocks.
const PIECE: usize = 512;
/// About the most pieces of a category.
const MAX_PIECES: usize = 512;
/// The most groups of literal contexts that are told apart in one pass.
const GROUPS: usize = 32;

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
fn one_pass(symbols: usize) -> Tuning {
    Tuning {
        piece: PIECE.max(symbols / MAX_PIECES),
        switch: 20 * BIT,
        compared: 4,
    }
}

/// The division in rounds, with the most types to start with and the bits
/// that a switch to another block usually takes.
const fn rounds(level: Level, types: usize, switch: u64) -> Rounds {
    let highest = level.get() > 10;
    Rounds {
        types,
        switch: switch * BIT,
        count: if highest { 10 } else { 4 },
        with_contexts: if highest { 2 } else { 1 },
    }
}

impl Writer {
    /// Divides the categories into blocks where that makes them smaller.
    /// Every category must be there with one block already.
    pub(super) fn code_blocks(
        &mut self,
        literals: Literals<'_>,
        level: Level,
        effort: Effort,
        contexts: bool,
    ) {
        if self.symbols.literals != 0 {
            let width = self.planner.start(self.counts[0].row(0));
            if level.get() < 10 {
                self.literals_in_one_pass(literals, width, effort, contexts);
            } else {
                let rounds = rounds(level, 96, 16);
                self.literals_in_rounds(literals, width, rounds, effort, contexts);
            }
        }
        self.command_blocks(level, effort);
        if !self.symbols.distances.is_empty() {
            self.distance_blocks(level, effort);
        }
    }

    fn literals_in_one_pass(
        &mut self,
        literals: Literals<'_>,
        width: u16,
        effort: Effort,
        contexts: bool,
    ) {
        let count = self.symbols.literals;
        let mut groups = [0; LITERAL_CONTEXTS];
        let mut mode = None;
        if contexts {
            let grouping = self.contexts.choose(literals, count, GROUPS);
            groups = grouping.group_of;
            // Without a second group, the contexts would only take time.
            mode = (groups != [0; LITERAL_CONTEXTS]).then_some(grouping.mode);
        }
        number_literals(&mut self.planner, literals, width, mode, &groups);
        let [other, _] = &mut self.others;
        self.planner
            .run(&groups, one_pass(count), effort, &mut self.tools, other);
        self.take_literals(mode);
    }

    fn literals_in_rounds(
        &mut self,
        literals: Literals<'_>,
        width: u16,
        rounds: Rounds,
        effort: Effort,
        contexts: bool,
    ) {
        let single = [0; LITERAL_CONTEXTS];
        number_literals(&mut self.planner, literals, width, None, &single);
        self.planner.divide(rounds);
        if !contexts {
            let search = Search {
                groups: &single,
                rounds,
                effort,
            };
            search.run(&mut self.planner, &mut self.tools, &mut self.others);
            self.take_literals(None);
            return;
        }
        let search = Search {
            groups: &EVERY_LITERAL_CONTEXT,
            rounds,
            effort,
        };
        let mut best = (u64::MAX, 0);
        for mode in 0..context::LITERAL.len() as u8 {
            number_literals(
                &mut self.planner,
                literals,
                width,
                Some(mode),
                &EVERY_LITERAL_CONTEXT,
            );
            let [other, _] = &mut self.others;
            self.planner
                .code(search.groups, effort, &mut self.tools, other);
            best = best.min((other.bits(), mode));
        }
        let mode = Some(best.1);
        number_literals(
            &mut self.planner,
            literals,
            width,
            mode,
            &EVERY_LITERAL_CONTEXT,
        );
        search.run(&mut self.planner, &mut self.tools, &mut self.others);
        self.take_literals(mode);
    }

    /// Takes the literals in their other form if it is smaller.
    fn take_literals(&mut self, mode: Option<u8>) {
        let [other, _] = &mut self.others;
        if other.bits() < self.literal.bits() {
            swap(&mut self.literal, other);
            if let Some(mode) = mode {
                self.modes.resize(self.literal.split.type_count, mode);
            }
        }
    }

    fn command_blocks(&mut self, level: Level, effort: Effort) {
        let planner = &mut self.planner;
        planner.start(self.counts[1].row(0));
        let numbers = &planner.numbers;
        let commands = self.symbols.commands.iter();
        planner
            .symbols
            .extend(commands.map(|&symbol| numbers[usize::from(symbol)]));
        if level.get() < 10 {
            let tuning = one_pass(self.symbols.commands.len());
            planner.run(&[], tuning, effort, &mut self.tools, &mut self.others[0]);
        } else {
            let search = Search {
                groups: &[],
                rounds: rounds(level, 48, 11),
                effort,
            };
            planner.divide(search.rounds);
            search.run(planner, &mut self.tools, &mut self.others);
        }
        if self.others[0].bits() < self.command.bits() {
            swap(&mut self.command, &mut self.others[0]);
        }
    }

    fn distance_blocks(&mut self, level: Level, effort: Effort) {
        let planner = &mut self.planner;
        let width = planner.start(self.counts[2].row(0));
        let symbols = &self.symbols;
        let distances = symbols.distance_symbols.iter();
        let numbered = distances
            .zip(&symbols.distance_contexts)
            .map(|(&symbol, &context)| (symbol, u16::from(context) * width));
        let groups = &EVERY_DISTANCE_CONTEXT;
        if level.get() < 10 {
            let numbers = &planner.numbers;
            planner
                .symbols
                .extend(numbered.map(|(symbol, first)| first + numbers[usize::from(symbol)]));
            let tuning = one_pass(symbols.distances.len());
            planner.run(groups, tuning, effort, &mut self.tools, &mut self.others[0]);
        } else {
            let search = Search {
                groups,
                rounds: rounds(level, 48, 11),
                effort,
            };
            let numbers = &planner.numbers;
            planner.symbols.extend(
                numbered
                    .clone()
                    .map(|(symbol, _)| numbers[usize::from(symbol)]),
            );
            planner.divide(search.rounds);
            for (symbol, (_, first)) in planner.symbols.iter_mut().zip(numbered) {
                *symbol += first;
            }
            search.run(planner, &mut self.tools, &mut self.others);
        }
        if self.others[0].bits() < self.distance.bits() {
            swap(&mut self.distance, &mut self.others[0]);
        }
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
    fn run(&self, planner: &mut Planner, tools: &mut Tools, forms: &mut [Category; 2]) {
        let [best, other] = forms;
        planner.code(self.groups, self.effort, tools, best);
        for _ in 0..self.rounds.with_contexts {
            planner.divide_again(self.groups, self.rounds.switch);
            planner.code(self.groups, self.effort, tools, other);
            if other.bits() >= best.bits() {
                return;
            }
            swap(best, other);
        }
    }
}

/// Gives the planner the literals by their numbers, with their contexts
/// if there is a mode. `width` is the number of literals that occur.
fn number_literals(
    planner: &mut Planner,
    literals: Literals<'_>,
    width: u16,
    mode: Option<u8>,
    groups: &[u8; LITERAL_CONTEXTS],
) {
    let Planner {
        numbers, symbols, ..
    } = planner;
    symbols.clear();
    let Some(mode) = mode else {
        literals.runs(|run, _| {
            symbols.extend(run.iter().map(|&byte| numbers[usize::from(byte)]));
        });
        return;
    };
    let first = groups.map(|group| u16::from(group) * width);
    let [last_table, second_table] = &context::LITERAL[usize::from(mode)];
    literals.runs(|run, [mut last, mut second]| {
        symbols.extend(run.iter().map(|&byte| {
            let id = last_table[usize::from(last)] | second_table[usize::from(second)];
            (last, second) = (byte, last);
            first[usize::from(id)] + numbers[usize::from(byte)]
        }));
    });
}
