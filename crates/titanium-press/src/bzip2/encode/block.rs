//! A whole block, from its text to its bits.

use alloc::vec::Vec;

use crate::bzip2::{BLOCK_START, GROUP};

use super::codes::{Tables, codes};
use super::sort::Sorter;
use super::symbols::Symbols;
use super::writer::{Bits, Sink};

/// Compresses blocks and keeps its memory from one to the next.
pub(in crate::bzip2) struct Compressor {
    sorter: Sorter,
    last: Vec<u8>,
    symbols: Symbols,
    tables: Tables,
}

impl Clone for Compressor {
    /// A new one: between two blocks the memory holds nothing of use.
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl Compressor {
    pub(in crate::bzip2) fn new() -> Self {
        Self {
            sorter: Sorter::new(),
            last: Vec::new(),
            symbols: Symbols::new(),
            tables: Tables::new(),
        }
    }

    /// Appends the block with this `text`, which is not empty, and the
    /// checksum `crc` of the input it stands for.
    pub(in crate::bzip2) fn write(
        &mut self,
        text: &[u8],
        crc: u32,
        bits: &mut Bits,
        output: &mut Vec<u8>,
    ) {
        let origin = self.sorter.sort(text, &mut self.last);
        self.symbols.find(&self.last);
        let alphabet = self.symbols.alphabet;
        let symbols = self.symbols.as_slice();
        self.tables.choose(symbols, alphabet);

        bits.put(output, BLOCK_START, 48);
        bits.put(output, crc.into(), 32);
        // One bit that is always zero, for blocks that are not random.
        bits.put(output, origin as u64, 25);
        self.write_map(bits, output);
        self.write_tables(alphabet, bits, output);
        let codes: Vec<_> = (0..self.tables.count)
            .map(|table| codes(self.tables.lengths(table, alphabet)))
            .collect();
        let mut sink = bits.begin(output, self.tables.bits);
        for (group, &table) in symbols.chunks(GROUP).zip(&self.tables.selectors) {
            let codes = &codes[usize::from(table)];
            for some in group.chunks(Sink::CODES) {
                for &symbol in some {
                    sink.put(codes[usize::from(symbol) % codes.len()]);
                }
                sink.flush();
            }
        }
        let (left, unused) = sink.end();
        *bits = left;
        output.truncate(output.len() - unused);
    }

    /// Writes which byte values there are.
    fn write_map(&self, bits: &mut Bits, output: &mut Vec<u8>) {
        let used = &self.symbols.used;
        let ranges = used
            .iter()
            .fold(0, |ranges, &range| ranges << 1 | u64::from(range != 0));
        bits.put(output, ranges, 16);
        for &range in used.iter().filter(|&&range| range != 0) {
            bits.put(output, range.into(), 16);
        }
    }

    /// Writes the table for each group and the lengths of the codes.
    fn write_tables(&self, alphabet: usize, bits: &mut Bits, output: &mut Vec<u8>) {
        let Tables {
            count, selectors, ..
        } = &self.tables;
        bits.put(output, *count as u64, 3);
        bits.put(output, selectors.len() as u64, 15);
        // A selector is the place of the table in a list of them, to whose
        // front it then moves: so many ones and a zero.
        let mut list = [0, 1, 2, 3, 4, 5];
        for &table in selectors {
            let place = list.iter().position(|&t| t == table).unwrap_or(0);
            list.copy_within(..place, 1);
            list[0] = table;
            bits.put(output, (1 << (place + 1)) - 2, place as u32 + 1);
        }
        for table in 0..*count {
            let mut lengths = self.tables.lengths(table, alphabet).peekable();
            let mut length = lengths.peek().copied().unwrap_or(1);
            bits.put(output, length.into(), 5);
            for next in lengths {
                while length < next {
                    bits.put(output, 0b10, 2);
                    length += 1;
                }
                while length > next {
                    bits.put(output, 0b11, 2);
                    length -= 1;
                }
                bits.put(output, 0, 1);
            }
        }
    }
}
