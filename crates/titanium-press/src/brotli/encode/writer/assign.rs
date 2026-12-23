//! Assigns every symbol of a category to the type of blocks where it costs
//! least, taking the switches between blocks into account.

use alloc::vec::Vec;

use super::cost::BIT;
use super::split::Split;

/// The bits that a symbol takes with each type, in units of 2^-8 bits.
#[derive(Clone, Debug, Default)]
pub(super) struct SymbolCosts {
    types: usize,
    costs: Vec<i16>,
}

impl SymbolCosts {
    /// More than any symbol costs, in bits. A path never costs more than
    /// this and a switch above the best one, which fits an `i16`.
    const MOST: u64 = 40;

    /// Starts with costs of 0 for so many symbols and types.
    pub(super) fn reset(&mut self, symbols: usize, types: usize) {
        self.types = types;
        self.costs.clear();
        self.costs.resize(symbols * types, 0);
    }

    pub(super) fn set(&mut self, symbol: usize, kind: usize, cost: u64) {
        self.costs[symbol * self.types + kind] = Self::short(cost);
    }

    /// A cost in the smaller unit.
    fn short(cost: u64) -> i16 {
        (cost.min(Self::MOST * BIT) / (BIT >> 8)) as i16
    }
}

/// What is remembered of a type at a symbol.
const SWITCHED: u8 = 1;
const CHEAPEST: u8 = 2;
/// The symbols whose types are found at once, which bounds the memory.
const WINDOW: usize = 1 << 16;

/// Finds the cheapest types.
#[derive(Clone, Debug, Default)]
pub(super) struct Assigner {
    /// What the best path that ends in each type costs above the best one.
    paths: Vec<i16>,
    /// For each symbol of the window and each type, whether the best path
    /// changes to it behind the symbol, and whether it is the best one.
    marks: Vec<u8>,
    /// The blocks of a window, from its end.
    blocks: Vec<(u8, u32)>,
}

impl Assigner {
    /// Divides `symbols` into blocks of the types that `costs` knows, if a
    /// switch to another block takes `switch`. The numbers of the types stay
    /// the same, so the split needs new ones.
    pub(super) fn run(
        &mut self,
        symbols: &[u16],
        costs: &SymbolCosts,
        switch: u64,
        split: &mut Split,
    ) {
        let types = costs.types;
        let switch = SymbolCosts::short(switch);
        split.types.clear();
        split.lengths.clear();
        split.type_count = types;
        self.paths.clear();
        self.paths.resize(types, 0);
        for window in symbols.chunks(WINDOW) {
            self.marks.clear();
            self.marks.resize(window.len() * types, 0);
            for (&symbol, marks) in window.iter().zip(self.marks.chunks_exact_mut(types)) {
                let costs = &costs.costs[usize::from(symbol) * types..][..types];
                step(&mut self.paths, costs, switch, marks);
            }
            self.trace_back(window.len(), types);
            for &(kind, length) in self.blocks.iter().rev() {
                match (split.types.last(), split.lengths.last_mut()) {
                    (Some(&last), Some(sum)) if last == kind => *sum += length,
                    _ => {
                        split.types.push(kind);
                        split.lengths.push(length);
                    }
                }
            }
            // The next window goes on from the type that this one ends with.
            if let Some(&last) = split.types.last() {
                self.paths.fill(switch);
                self.paths[usize::from(last)] = 0;
            }
        }
    }

    /// Follows the best path back through the marks of a window.
    fn trace_back(&mut self, len: usize, types: usize) {
        self.blocks.clear();
        let cheapest = |at: usize| {
            let marks = &self.marks[at * types..][..types];
            marks
                .iter()
                .position(|&mark| mark & CHEAPEST != 0)
                .unwrap_or(0)
        };
        let mut kind = cheapest(len - 1);
        let mut end = len;
        for at in (0..len - 1).rev() {
            if self.marks[at * types + kind] & SWITCHED != 0 {
                let before = cheapest(at);
                if before != kind {
                    self.blocks.push((kind as u8, (end - at - 1) as u32));
                    (kind, end) = (before, at + 1);
                }
            }
        }
        self.blocks.push((kind as u8, end as u32));
    }
}

/// Goes one symbol further on the best path to each type.
#[inline]
fn step(paths: &mut [i16], costs: &[i16], switch: i16, marks: &mut [u8]) {
    let mut least = i16::MAX;
    for (path, &cost) in paths.iter_mut().zip(costs) {
        *path += cost;
        least = least.min(*path);
    }
    for (path, mark) in paths.iter_mut().zip(marks) {
        let above = *path - least;
        *mark = u8::from(above >= switch) * SWITCHED + u8::from(above == 0) * CHEAPEST;
        *path = above.min(switch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_change_where_the_symbols_do() {
        let mut costs = SymbolCosts::default();
        costs.reset(2, 3);
        for kind in 0..2 {
            costs.set(kind, kind, BIT / 2);
            costs.set(1 - kind, kind, 4 * BIT);
            costs.set(kind, 2, 20 * BIT);
        }
        let mut symbols = vec![0; 100];
        symbols.extend([1; 200]);
        // Too few to switch twice.
        symbols.extend([0, 0, 0]);
        symbols.extend([1; 70_000]);
        symbols.extend([0; 30]);
        let mut split = Split::default();
        Assigner::default().run(&symbols, &costs, 10 * BIT, &mut split);
        assert_eq!(split.types, [0, 1, 0]);
        assert_eq!(split.lengths, [100, 70_203, 30]);
    }
}
