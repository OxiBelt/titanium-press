//! Assigns every symbol of a category to the type of blocks where it costs
//! least, taking the switches between blocks into account.

use alloc::vec::Vec;

use super::cost::BIT;
use super::split::Split;

/// The types that are looked at together. Their number is rounded up to a
/// multiple of this, so that no single types are left over.
const LANES: usize = 16;

/// The bits that a symbol takes with each type, in units of 2^-8 bits.
#[derive(Clone, Debug, Default)]
pub(super) struct SymbolCosts {
    types: usize,
    /// The costs of a symbol are `types.div_ceil(LANES)` entries.
    costs: Vec<[i16; LANES]>,
}

impl SymbolCosts {
    /// More than any symbol costs, in bits. A path never costs more than
    /// a switch above the best one, so two of these and a switch fit into an
    /// `i16`.
    const MOST: u64 = 40;

    /// Starts with so many symbols and types, without their costs.
    pub(super) fn reset(&mut self, symbols: usize, types: usize) {
        self.types = types;
        self.costs.clear();
        // The types that only fill up the last entry are never the best.
        let missing = 2 * Self::short(Self::MOST * BIT);
        self.costs
            .resize(symbols * types.div_ceil(LANES), [missing; LANES]);
    }

    pub(super) fn set(&mut self, symbol: usize, kind: usize, cost: u64) {
        let entry = symbol * self.types.div_ceil(LANES) + kind / LANES;
        self.costs[entry][kind % LANES] = Self::short(cost);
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
    paths: Vec<[i16; LANES]>,
    /// For each symbol of the window and each type, whether the best path
    /// changes to it behind the symbol, and whether it is the best one.
    marks: Vec<[u8; LANES]>,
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
        let entries = costs.types.div_ceil(LANES);
        let switch = SymbolCosts::short(switch);
        split.types.clear();
        split.lengths.clear();
        split.type_count = costs.types;
        self.paths.clear();
        self.paths.resize(entries, [0; LANES]);
        for window in symbols.chunks(WINDOW) {
            self.marks.resize(window.len() * entries, [0; LANES]);
            for (&symbol, marks) in window.iter().zip(self.marks.chunks_exact_mut(entries)) {
                let costs = &costs.costs[usize::from(symbol) * entries..][..entries];
                step(&mut self.paths, costs, switch, marks);
            }
            self.trace_back(window.len(), entries);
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
                self.paths.fill([switch; LANES]);
                self.paths.as_flattened_mut()[usize::from(last)] = 0;
            }
        }
    }

    /// Follows the best path back through the marks of a window.
    fn trace_back(&mut self, len: usize, entries: usize) {
        self.blocks.clear();
        let marks_at = |at: usize| self.marks[at * entries..][..entries].as_flattened();
        let cheapest = |at: usize| {
            let best = marks_at(at).iter().position(|&mark| mark & CHEAPEST != 0);
            best.unwrap_or(0)
        };
        let mut kind = cheapest(len - 1);
        let mut end = len;
        for at in (0..len - 1).rev() {
            if marks_at(at)[kind] & SWITCHED != 0 {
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

/// The least of all lanes, found by halves.
#[inline(always)]
fn least_of(mut lanes: [i16; LANES]) -> i16 {
    let mut half = LANES / 2;
    while half != 0 {
        for i in 0..half {
            lanes[i] = lanes[i].min(lanes[i + half]);
        }
        half /= 2;
    }
    lanes[0]
}

/// Goes one symbol further on the best path to each type.
#[inline]
fn step(
    paths: &mut [[i16; LANES]],
    costs: &[[i16; LANES]],
    switch: i16,
    marks: &mut [[u8; LANES]],
) {
    let mut least = [i16::MAX; LANES];
    for (paths, costs) in paths.iter_mut().zip(costs) {
        for ((path, cost), least) in paths.iter_mut().zip(costs).zip(&mut least) {
            *path += cost;
            *least = (*least).min(*path);
        }
    }
    let least = least_of(least);
    for (paths, marks) in paths.iter_mut().zip(marks) {
        for (path, mark) in paths.iter_mut().zip(marks) {
            let above = *path - least;
            *mark = u8::from(above >= switch) * SWITCHED + u8::from(above == 0) * CHEAPEST;
            *path = above.min(switch);
        }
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
