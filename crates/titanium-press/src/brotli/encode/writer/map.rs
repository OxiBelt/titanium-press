//! Context maps: which prefix code belongs to each type of block and
//! context, and how the stream says it (RFC 7932 section 7.3).

use alloc::vec::Vec;

use super::bits::Bits;
use super::prefix::{Effort, PrefixCode, unpack};
use super::split::MAX_TYPES;

/// The most symbols that stand for runs of zeros.
const MAX_RUN_SYMBOLS: u32 = 16;
/// The largest alphabet of the entries of a context map.
const MAX_SYMBOLS: usize = MAX_TYPES + MAX_RUN_SYMBOLS as usize;

/// Memory to write context maps.
#[derive(Clone, Debug, Default)]
pub(super) struct MapWriter {
    /// The entries of the map after the move-to-front transform.
    moved: Vec<u8>,
    /// Symbols with their extra bits.
    tokens: Vec<(u16, u16)>,
}

impl MapWriter {
    /// Writes the number of trees and `map`, whose entries are all numbers
    /// below `trees`.
    pub(super) fn write(
        &mut self,
        map: &[u8],
        trees: usize,
        prefix: &mut PrefixCode,
        out: &mut Bits,
    ) {
        out.put_number(trees);
        if trees == 1 {
            return;
        }
        move_to_front(map, &mut self.moved);
        let mut moved = core::mem::take(&mut self.moved);
        // The size in the best form, its entries and its longest runs.
        let mut best = (u64::MAX, true, 0);
        for transform in [true, false] {
            let entries = if transform { &moved[..] } else { map };
            for run_symbols in 0..=longest_run(entries).max(1).ilog2().min(MAX_RUN_SYMBOLS) {
                let bits = self.code(entries, trees, run_symbols, prefix);
                if bits < best.0 {
                    best = (bits, transform, run_symbols);
                }
            }
        }
        let (_, transform, run_symbols) = best;
        if !transform {
            moved.clear();
            moved.extend_from_slice(map);
        }
        self.code(&moved, trees, run_symbols, prefix);
        self.moved = moved;
        match run_symbols {
            0 => out.put(0, 1),
            _ => out.put(1 | u64::from(run_symbols - 1) << 1, 5),
        }
        prefix.write(out);
        let mut codes = [0; MAX_SYMBOLS];
        prefix.codes(&mut codes[..trees + run_symbols as usize]);
        for &(symbol, extra) in &self.tokens {
            let (code, bits) = unpack(codes[usize::from(symbol)]);
            out.put(code, bits);
            if u32::from(symbol) <= run_symbols {
                out.put(u64::from(extra), u32::from(symbol));
            }
        }
        out.put(u64::from(transform), 1);
    }

    /// Makes the symbols of `entries` with runs of zeros up to a length of
    /// `2 << run_symbols`, less one, and their code. Returns their size.
    fn code(
        &mut self,
        entries: &[u8],
        trees: usize,
        run_symbols: u32,
        prefix: &mut PrefixCode,
    ) -> u64 {
        let mut counts = [0; MAX_SYMBOLS];
        let mut extra_bits = 0;
        self.tokens.clear();
        let mut at = 0;
        while at < entries.len() {
            let entry = entries[at];
            if entry != 0 {
                let symbol = u16::from(entry) + run_symbols as u16;
                self.tokens.push((symbol, 0));
                counts[usize::from(symbol)] += 1;
                at += 1;
                continue;
            }
            let run = entries[at..]
                .iter()
                .take_while(|&&entry| entry == 0)
                .count();
            let run = run.min((2 << run_symbols) - 1);
            at += run;
            let symbol = run.ilog2();
            self.tokens
                .push((symbol as u16, (run - (1 << symbol)) as u16));
            counts[symbol as usize] += 1;
            extra_bits += u64::from(symbol);
        }
        prefix.build(&counts[..trees + run_symbols as usize], Effort::Plain);
        prefix.bits() + extra_bits + if run_symbols == 0 { 1 } else { 5 }
    }
}

/// The length of the longest run of zeros.
fn longest_run(entries: &[u8]) -> usize {
    let runs = entries.split(|&entry| entry != 0);
    runs.map(<[u8]>::len).max().unwrap_or(0)
}

/// Replaces each entry by its place in a list of all numbers, where every
/// entry moves to the front when it occurs.
fn move_to_front(map: &[u8], moved: &mut Vec<u8>) {
    let mut list: [u8; 256] = core::array::from_fn(|i| i as u8);
    moved.clear();
    moved.extend(map.iter().map(|&entry| {
        let place = list.iter().position(|&e| e == entry).unwrap_or(0);
        list.copy_within(..place, 1);
        list[0] = entry;
        place as u8
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_entries_move_to_the_front() {
        let mut moved = Vec::new();
        move_to_front(&[0, 0, 2, 2, 2, 1, 0, 0, 2], &mut moved);
        assert_eq!(moved, [0, 0, 2, 0, 0, 2, 2, 0, 2]);
    }

    #[test]
    fn long_runs_take_few_bits() {
        let mut map = vec![0; 64 * 200];
        map[64 * 100..].fill(1);
        let mut out = Bits::default();
        MapWriter::default().write(&map, 2, &mut PrefixCode::default(), &mut out);
        assert!(out.len() < 100, "{}", out.len());
    }
}
