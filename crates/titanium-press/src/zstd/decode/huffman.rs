//! The Huffman codes of the literals (RFC 8878 section 4.2).
//!
//! A code has at most 11 bits, so one table with a cell for every 11 bits
//! decodes it. The streams are read backwards like those of FSE.

use super::bits::{Backward, load_u64};
use super::fse::{Table, WEIGHTS};
use crate::zstd::FormatError;

/// The most bits of a code.
const BITS_MAX: u32 = 11;
/// The number of cells of the table.
const CELLS: usize = 1 << BITS_MAX;
/// The most symbols of a code.
const SYMBOLS: usize = 256;

/// The symbols that one load decodes: 5 of 11 bits are 55, and a load has
/// at least 56 that are not used yet.
const BATCH: usize = 5;
/// The most bytes by which the next load is before the last: 55 bits and 7
/// that the last one had used already.
const LOAD_STEP: usize = 7;

/// The table of a Huffman code.
#[derive(Clone)]
pub(crate) struct HuffmanTable {
    /// For the next 11 bits, the number of bits of the code (low byte) and
    /// its symbol (high byte).
    cells: [u16; CELLS],
}

impl HuffmanTable {
    /// A table without a meaning.
    pub(crate) const fn new() -> Self {
        Self { cells: [0; CELLS] }
    }

    /// Makes the table for the description at the start of `input`, and
    /// returns the number of bytes that it takes (section 4.2.1).
    pub(crate) fn read(&mut self, input: &[u8]) -> Result<usize, FormatError> {
        let (&first, rest) = input.split_first().ok_or(FormatError::HuffmanCode)?;
        let mut weights = [0; SYMBOLS];
        let (symbols, len) = if first >= 128 {
            // Four bits for each weight, the high ones first.
            let count = usize::from(first - 127);
            let len = count.div_ceil(2);
            let bytes = rest.get(..len).ok_or(FormatError::HuffmanCode)?;
            // The last four bits may be of no symbol.
            for (pair, byte) in weights.as_chunks_mut::<2>().0.iter_mut().zip(bytes) {
                pair[0] = byte >> 4;
                pair[1] = byte & 15;
            }
            (count, len)
        } else {
            let len = usize::from(first);
            let bytes = rest.get(..len).ok_or(FormatError::HuffmanCode)?;
            (read_weights(bytes, &mut weights)?, len)
        };
        self.fill(&mut weights, symbols)?;
        Ok(1 + len)
    }

    /// Makes the table for the weights of the first `symbols` symbols, 255
    /// at most. The next symbol is the last one; its weight follows from
    /// the others.
    fn fill(&mut self, weights: &mut [u8; SYMBOLS], symbols: usize) -> Result<(), FormatError> {
        // How many symbols have each weight, and how much of the code they
        // take: a weight w is a part of 2^(w - 1).
        let mut counts = [0_usize; BITS_MAX as usize + 1];
        let mut sum = 0_u32;
        for &weight in &weights[..symbols] {
            let count = counts.get_mut(usize::from(weight));
            *count.ok_or(FormatError::HuffmanCode)? += 1;
            sum += (1 << weight) >> 1;
        }
        if sum == 0 {
            return Err(FormatError::HuffmanCode);
        }
        // The whole code is the next power of two, and what is left of it
        // must be the part of a single symbol.
        let bits = sum.ilog2() + 1;
        let last = (1 << bits) - sum;
        if bits > BITS_MAX || !last.is_power_of_two() {
            return Err(FormatError::HuffmanCode);
        }
        let weight = last.ilog2() + 1;
        weights[symbols] = weight as u8;
        counts[weight as usize] += 1;
        // The longest codes have as many bits as the description says, as
        // in the reference implementation.
        if counts[1] == 0 {
            return Err(FormatError::HuffmanCode);
        }

        // The codes go from the smallest weight to the largest, and by
        // symbol for the same weight. Shorter codes than 11 bits have all
        // the cells that start with them.
        let spare = BITS_MAX - bits;
        let mut starts = [0; BITS_MAX as usize + 1];
        let mut at = 0;
        for weight in 1..=bits as usize {
            starts[weight] = at;
            at += counts[weight] << (weight - 1) << spare;
        }
        for (symbol, &weight) in weights[..=symbols].iter().enumerate() {
            if weight == 0 {
                continue;
            }
            let start = &mut starts[usize::from(weight)];
            let len = 1 << (weight - 1) << spare;
            let cell = (symbol as u16) << 8 | (bits + 1 - u32::from(weight)) as u16;
            self.cells[*start..*start + len].fill(cell);
            *start += len;
        }
        Ok(())
    }

    /// Decodes one stream into `out`. It must have exactly that many
    /// symbols.
    pub(crate) fn decode(&self, stream: &[u8], out: &mut [u8]) -> Result<(), FormatError> {
        self.finish(Backward::new(stream)?, out)
    }

    /// Decodes the rest of a stream.
    fn finish(&self, mut bits: Backward<'_>, out: &mut [u8]) -> Result<(), FormatError> {
        for batch in out.chunks_mut(BATCH) {
            bits.refill();
            for symbol in batch {
                let cell = self.cells[bits.peek(BITS_MAX) as usize % CELLS];
                bits.skip(u32::from(cell as u8));
                *symbol = (cell >> 8) as u8;
            }
        }
        if bits.is_done() {
            Ok(())
        } else {
            Err(FormatError::BitStream)
        }
    }

    /// Decodes four streams, which have the lengths `lens` and follow each
    /// other in `input`, into `out`: a fourth of it each, rounded up, and
    /// what is left for the last one.
    pub(crate) fn decode_four(
        &self,
        input: &[u8],
        lens: [usize; 4],
        out: &mut [u8],
    ) -> Result<(), FormatError> {
        let part = out.len().div_ceil(4);
        if 3 * part > out.len() {
            return Err(FormatError::Literals);
        }
        let mut start = 0;
        let mut streams = [&input[..0]; 4];
        for (stream, len) in streams.iter_mut().zip(lens) {
            *stream = input
                .get(start..)
                .and_then(|rest| rest.get(..len))
                .ok_or(FormatError::Literals)?;
            start += len;
        }
        let (a, rest) = out.split_at_mut(part);
        let (b, rest) = rest.split_at_mut(part);
        let (c, d) = rest.split_at_mut(part);
        let mut outs = [a, b, c, d];

        let mut readers = [
            Backward::new(streams[0])?,
            Backward::new(streams[1])?,
            Backward::new(streams[2])?,
            Backward::new(streams[3])?,
        ];
        let done = self.fast(&mut readers, &mut outs);
        for (reader, out) in readers.into_iter().zip(outs) {
            self.finish(reader, &mut out[done..])?;
        }
        Ok(())
    }

    /// Decodes batches of symbols from all four streams at once, while each
    /// of them has a load and more left. Returns how many symbols of each
    /// are done.
    ///
    /// The next bits are the highest ones of a word. A 1 bit takes the place
    /// of the lowest one, which is not needed: how far it has moved up is
    /// how many bits are used, so nothing has to count them.
    fn fast(&self, readers: &mut [Backward<'_>; 4], outs: &mut [&mut [u8]; 4]) -> usize {
        if readers.iter().any(|reader| !reader.is_whole()) {
            return 0;
        }
        let streams = readers.each_ref().map(Backward::stream);
        let mut at = readers.each_ref().map(Backward::at);
        let mut words = readers
            .each_ref()
            .map(|reader| (reader.word() | 1) << reader.used());
        let mut done = 0;
        loop {
            // The last stream has the fewest symbols.
            let batches = at
                .into_iter()
                .map(|at| at / LOAD_STEP)
                .fold((outs[3].len() - done) / BATCH, usize::min);
            if batches == 0 {
                break;
            }
            let end = done + batches * BATCH;
            let [a, b, c, d] = outs.each_mut().map(|out| out[done..end].as_chunks_mut().0);
            for (((a, b), c), d) in a.iter_mut().zip(b).zip(c).zip(d) {
                let mut batch: [&mut [u8; BATCH]; 4] = [a, b, c, d];
                for symbol in 0..BATCH {
                    for (word, out) in words.iter_mut().zip(&mut batch) {
                        let cell = self.cells[(*word >> (64 - BITS_MAX)) as usize];
                        *word = word.wrapping_shl(u32::from(cell));
                        out[symbol] = (cell >> 8) as u8;
                    }
                }
                for stream in 0..4 {
                    let used = words[stream].trailing_zeros();
                    at[stream] -= (used >> 3) as usize;
                    words[stream] = (load_u64(streams[stream], at[stream]) | 1) << (used & 7);
                }
            }
            done = end;
        }
        for (stream, reader) in readers.iter_mut().enumerate() {
            reader.move_to(at[stream], words[stream].trailing_zeros());
        }
        done
    }
}

/// Reads weights that are compressed with FSE, and returns their number: at
/// most 255 (section 4.2.1.2).
fn read_weights(input: &[u8], weights: &mut [u8; SYMBOLS]) -> Result<usize, FormatError> {
    let mut table = Table::<64>::new();
    let len = table.read(input, &WEIGHTS)?;
    let mut bits = Backward::new(&input[len..])?;
    let mut states = [0; 2];
    for state in &mut states {
        *state = bits.read(table.log) as usize;
    }
    // Two states take turns. The one whose next state would need more bits
    // than there are is the last but one symbol; the other one has the last.
    let mut count = 0;
    loop {
        for turn in 0..2 {
            if count >= SYMBOLS - 2 {
                return Err(FormatError::HuffmanCode);
            }
            let cell = table.cell(states[turn]);
            weights[count] = cell.base() as u8;
            bits.refill();
            states[turn] = cell.next() + bits.read(cell.bits()) as usize;
            count += 1;
            if bits.is_overrun() {
                weights[count] = table.cell(states[1 - turn]).base() as u8;
                return Ok(count + 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes codes so that they are read backwards from the end.
    fn stream(codes: &[(u32, u32)]) -> Vec<u8> {
        let (mut bytes, mut word, mut used) = (Vec::new(), 0_u64, 0);
        for &(code, len) in codes.iter().rev().chain(&[(1, 1)]) {
            word |= u64::from(code) << used;
            used += len;
            while used >= 8 {
                bytes.push(word as u8);
                word >>= 8;
                used -= 8;
            }
        }
        if used > 0 {
            bytes.push(word as u8);
        }
        bytes
    }

    /// The code of the example of RFC 8878 section 4.2.1: the weights 4, 3,
    /// 2, 0, 1 and, for the last symbol, 1.
    fn example() -> HuffmanTable {
        let mut table = HuffmanTable::new();
        assert_eq!(table.read(&[132, 0x43, 0x20, 0x10]), Ok(4));
        table
    }

    /// The codes of the example, with their lengths.
    const CODES: [(u32, u32); 6] = [(1, 1), (1, 2), (1, 3), (0, 0), (0, 4), (1, 4)];

    #[test]
    fn the_example_of_the_rfc() {
        let table = example();
        for (len, seed) in (0..200).zip(1_u32..) {
            let symbols: Vec<u8> = (0..len)
                .map(|i| [0, 1, 2, 4, 5][(seed.wrapping_mul(0x9E37_79B1) >> (i % 29)) as usize % 5])
                .collect();
            let codes: Vec<_> = symbols.iter().map(|&s| CODES[usize::from(s)]).collect();
            let mut out = vec![9; len];
            assert_eq!(table.decode(&stream(&codes), &mut out), Ok(()));
            assert_eq!(out, symbols);
            // Another symbol or one less does not fit.
            let mut out = vec![9; len + 1];
            let more = table.decode(&stream(&codes), &mut out);
            assert_eq!(more, Err(FormatError::BitStream));
            if len > 0 {
                let fewer = table.decode(&stream(&codes), &mut out[..len - 1]);
                assert_eq!(fewer, Err(FormatError::BitStream));
            }
        }
    }

    #[test]
    fn four_streams() {
        let table = example();
        for len in (0..40).chain([200, 999, 1000, 1001, 1002, 1003]) {
            let symbols: Vec<u8> = (0..len).map(|i| [0, 2, 0, 1, 4, 0, 5][i * i % 7]).collect();
            let part = len.div_ceil(4);
            let mut input = Vec::new();
            let mut lens = [0; 4];
            for (i, len) in lens.iter_mut().enumerate() {
                let end = symbols.len().min((i + 1) * part);
                let codes: Vec<_> = symbols[end.min(i * part)..end]
                    .iter()
                    .map(|&s| CODES[usize::from(s)])
                    .collect();
                let bytes = stream(&codes);
                *len = bytes.len();
                input.extend(bytes);
            }
            let mut out = vec![9; len];
            let result = table.decode_four(&input, lens, &mut out);
            if 3 * part > len {
                assert_eq!(result, Err(FormatError::Literals), "{len}");
                continue;
            }
            assert_eq!((result, &out), (Ok(()), &symbols), "{len}");
            // Bits that move from one stream to the next are wrong.
            input.push(1);
            lens[3] += 1;
            let result = table.decode_four(&input, lens, &mut out);
            assert_eq!(result, Err(FormatError::BitStream), "{len}");
            lens[3] += 1;
            let result = table.decode_four(&input, lens, &mut out);
            assert_eq!(result, Err(FormatError::Literals), "{len}");
        }
    }

    #[test]
    fn descriptions_must_be_complete_codes() {
        let read = |input: &[u8]| HuffmanTable::new().read(input);
        let wrong = Err(FormatError::HuffmanCode);
        // Two symbols with a bit each.
        assert_eq!(read(&[128, 0x10]), Ok(2));
        // 11 bits are allowed: the weights 11 to 1 and another 1.
        assert_eq!(read(&[138, 0xba, 0x98, 0x76, 0x54, 0x32, 0x10]), Ok(7));
        // 12 bits are not, and neither is a weight of 12.
        assert_eq!(read(&[129, 0xbb]), wrong);
        assert_eq!(read(&[128, 0xc0]), wrong);
        // No symbols, too few bytes, and a rest that no symbol can take.
        assert_eq!(read(&[128, 0]), wrong);
        assert_eq!(read(&[]), wrong);
        assert_eq!(read(&[130, 0x11]), wrong);
        assert_eq!(read(&[130, 0x31, 0x10]), Ok(3));
        assert_eq!(read(&[129, 0x41]), wrong);
        // No code has the greatest length: the weights 2 and 2.
        assert_eq!(read(&[128, 0x20]), wrong);
        // Weights that are compressed, but to nothing.
        assert_eq!(read(&[0]), Err(FormatError::Distribution));
        assert_eq!(read(&[2, 0x10]), wrong);
    }
}
