//! Blocks: which prefix codes the symbols of a category use one after the
//! other, and how the stream says it (RFC 7932 section 6).

use alloc::vec::Vec;

use super::bits::Bits;
use super::prefix::{Effort, PrefixCode, unpack};
use crate::brotli::codes::{COUNT, COUNT_SYMBOLS, count_code};

/// The most types of blocks.
pub(super) const MAX_TYPES: usize = 256;

/// The division of the symbols of a category into blocks.
///
/// The first block has type 0. Two blocks in a row have different types, and
/// every type below `type_count` occurs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Split {
    pub(super) types: Vec<u8>,
    /// The number of symbols in each block.
    pub(super) lengths: Vec<u32>,
    pub(super) type_count: usize,
}

impl Split {
    /// Makes one block of all symbols.
    pub(super) fn set_single(&mut self, symbols: usize) {
        self.types.clear();
        self.lengths.clear();
        self.types.push(0);
        self.lengths.push(symbols as u32);
        self.type_count = 1;
    }

    /// Numbers the types in the order of their appearance, which leaves out
    /// those that do not occur.
    pub(super) fn rename_in_order(&mut self) {
        self.rename(&core::array::from_fn::<u16, MAX_TYPES, _>(|i| i as u16));
    }

    /// Replaces the types by `new_types`, joins blocks in a row that got the
    /// same one, and numbers the types in the order of their appearance.
    /// Returns the new number of each value in `new_types`.
    pub(super) fn rename(&mut self, new_types: &[u16]) -> [u8; MAX_TYPES] {
        let mut numbers = [0; MAX_TYPES];
        let mut seen = [false; MAX_TYPES];
        let mut type_count = 0;
        let mut kept: usize = 0;
        for block in 0..self.types.len() {
            let name = usize::from(new_types[usize::from(self.types[block])]);
            if !seen[name] {
                seen[name] = true;
                numbers[name] = type_count as u8;
                type_count += 1;
            }
            let length = self.lengths[block];
            if kept != 0 && self.types[kept - 1] == numbers[name] {
                self.lengths[kept - 1] += length;
                continue;
            }
            self.types[kept] = numbers[name];
            self.lengths[kept] = length;
            kept += 1;
        }
        self.types.truncate(kept);
        self.lengths.truncate(kept);
        self.type_count = type_count;
        numbers
    }
}

/// A block switch: its type code, its count code and the extra bits.
pub(super) type Switch = (u64, u32);

/// The switches between the blocks of a split, and their description.
#[derive(Clone, Debug, Default)]
pub(super) struct Switches {
    /// The switch to each block but the first.
    pub(super) switches: Vec<Switch>,
    /// The bits of all of them.
    pub(super) bits: u64,
    /// The number of types, the codes of the switches and the length of the
    /// first block, for the header of the meta-block.
    pub(super) header: Bits,
    /// The type code of each switch.
    type_codes: Vec<u16>,
}

impl Switches {
    /// Codes the switches of `split`.
    pub(super) fn set(&mut self, split: &Split, prefix: &mut PrefixCode) {
        self.switches.clear();
        self.header.clear();
        self.bits = 0;
        self.header.put_number(split.type_count);
        if split.type_count == 1 {
            return;
        }
        let type_codes = self.choose_type_codes(split, prefix);
        prefix.write(&mut self.header);
        let mut counts = [0; COUNT_SYMBOLS];
        let last = split.lengths.len() - 1;
        for &length in &split.lengths[..last] {
            counts[count_code(length)] += 1;
        }
        let last_code = last_count_code(split.lengths[last], &counts);
        counts[last_code] += 1;
        prefix.build(&counts, Effort::Plain);
        prefix.write(&mut self.header);
        let mut count_codes = [0; COUNT_SYMBOLS];
        prefix.codes(&mut count_codes);
        for (block, &length) in split.lengths.iter().enumerate() {
            let code = if block == last {
                last_code
            } else {
                count_code(length)
            };
            let (value, bits) = unpack(count_codes[code]);
            // The last block may be longer than what is left to code.
            let extra = u64::from(length.saturating_sub(COUNT[code].base)) << bits;
            let extra_bits = u32::from(COUNT[code].extra);
            if block == 0 {
                self.header.put(value, bits);
                self.header.put(extra >> bits, extra_bits);
                continue;
            }
            let (type_value, type_bits) =
                unpack(type_codes[usize::from(self.type_codes[block - 1])]);
            let switch = (
                type_value | (value | extra) << type_bits,
                type_bits + bits + extra_bits,
            );
            self.bits += u64::from(switch.1);
            self.switches.push(switch);
        }
    }

    /// Finds the type code of each switch and leaves their prefix code in
    /// `prefix`. Returns the packed codes.
    fn choose_type_codes(
        &mut self,
        split: &Split,
        prefix: &mut PrefixCode,
    ) -> [u32; MAX_TYPES + 2] {
        // Where a type is both the one before and the next one, either way
        // of naming it may give the smaller code.
        let mut sizes = [0; 2];
        for (size, next_first) in sizes.iter_mut().zip([false, true]) {
            self.set_type_codes(split, next_first, prefix);
            *size = prefix.bits();
        }
        if sizes[0] <= sizes[1] {
            self.set_type_codes(split, false, prefix);
        }
        let mut codes = [0; MAX_TYPES + 2];
        prefix.codes(&mut codes[..split.type_count + 2]);
        codes
    }

    fn set_type_codes(&mut self, split: &Split, next_first: bool, prefix: &mut PrefixCode) {
        let mut counts = [0; MAX_TYPES + 2];
        let (mut before, mut current) = (1, 0);
        self.type_codes.clear();
        for &kind in &split.types[1..] {
            let kind = usize::from(kind);
            let is_next = kind == (current + 1) % split.type_count;
            let code = if is_next && (next_first || kind != before) {
                1
            } else if kind == before {
                0
            } else {
                kind + 2
            };
            (before, current) = (current, kind);
            counts[code] += 1;
            self.type_codes.push(code as u16);
        }
        prefix.build(&counts[..split.type_count + 2], Effort::Plain);
    }
}

/// The count code of the last block, which `left` symbols are left for: it
/// may stand for more than that, so a frequent code can be cheaper than the
/// right one. `counts` are the numbers of the other codes.
fn last_count_code(left: u32, counts: &[u32; COUNT_SYMBOLS]) -> usize {
    let right = count_code(left);
    let total: u32 = counts.iter().sum();
    let cost = |code: usize| {
        // A new code makes the description longer.
        let bits = total.checked_div(counts[code]).map_or(8, u32::ilog2);
        bits + u32::from(COUNT[code].extra)
    };
    (right..COUNT_SYMBOLS)
        .min_by_key(|&code| cost(code))
        .unwrap_or(right)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_joins_blocks_and_numbers_types() {
        let mut split = Split {
            types: vec![0, 1, 2, 0, 3, 1],
            lengths: vec![10, 20, 30, 40, 50, 60],
            type_count: 4,
        };
        let numbers = split.rename(&[7, 5, 5, 1]);
        assert_eq!(split.types, [0, 1, 0, 2, 1]);
        assert_eq!(split.lengths, [10, 50, 40, 50, 60]);
        assert_eq!(split.type_count, 3);
        assert_eq!([numbers[7], numbers[5], numbers[1]], [0, 1, 2]);
    }

    #[test]
    fn two_types_in_turn_need_no_bits_for_the_type() {
        let split = Split {
            types: vec![0, 1, 0, 1, 0],
            lengths: vec![1, 1, 1, 1, 1],
            type_count: 2,
        };
        let mut switches = Switches::default();
        switches.set(&split, &mut PrefixCode::default());
        // Only the two extra bits of each count.
        assert_eq!(switches.switches, [(0, 2); 4]);
        assert_eq!(switches.bits, 8);
    }

    #[test]
    fn the_last_block_may_claim_more_symbols() {
        let mut counts = [0; COUNT_SYMBOLS];
        assert_eq!(last_count_code(3, &counts), 0);
        counts[5] = 9;
        assert_eq!(last_count_code(3, &counts), 5);
        assert_eq!(last_count_code(32, &counts), 5);
        assert_eq!(last_count_code(33, &counts), 6);
    }
}
