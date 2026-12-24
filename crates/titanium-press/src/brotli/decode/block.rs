//! What the commands of a compressed meta-block are decoded with.
//!
//! The header of the meta-block ([`super::header`]) makes a [`MetaBlock`].
//! Apart from the counts of the current blocks and of the bytes left, it
//! does not change while the commands are decoded, and it knows nothing of
//! the output: every loop that decodes commands works with it.

use alloc::vec::Vec;

use super::bits::{Reader, Stop};
use super::huffman::{SHORT, Table, code_bits, template, total_bits, value};
use crate::brotli::FormatError;
use crate::brotli::codes::{COMMAND_SYMBOLS, COPY, INSERT, insert_and_copy, repeats_distance};
use crate::brotli::context::{self, DISTANCE_CONTEXTS, LITERAL_CONTEXTS};

/// The categories of symbols, each with its own blocks and prefix codes.
pub(super) const LITERALS: usize = 0;
pub(super) const COMMANDS: usize = 1;
pub(super) const DISTANCES: usize = 2;

/// The bits that index the first part of the tables for block types and
/// counts.
pub(super) const BLOCK_ROOT: u32 = 8;

/// The number of symbols in a block without a count: as many as the largest
/// meta-block has bytes.
const WHOLE: u32 = 1 << 24;

/// The blocks of one category.
#[derive(Clone, Debug, Default)]
pub(super) struct Blocks {
    /// The number of block types.
    pub(super) types: usize,
    /// The type of the current block, and that of the block before it.
    pub(super) current: usize,
    previous: usize,
    /// The symbols left in the current block.
    pub(super) left: u32,
    /// Where the tables for block types and counts start. They only exist if
    /// there are at least two types.
    pub(super) type_table: usize,
    pub(super) count_table: usize,
}

impl Blocks {
    /// The state in front of the first block, which has type 0.
    pub(super) fn new(types: usize) -> Self {
        Self {
            types,
            current: 0,
            previous: 1,
            left: WHOLE,
            type_table: 0,
            count_table: 0,
        }
    }

    /// Reads the number of symbols of a block.
    pub(super) fn read_count(&self, reader: &mut Reader<'_>, tables: &[u32]) -> Result<u32, Stop> {
        let table = Table::new(&tables[self.count_table..], BLOCK_ROOT);
        let (entry, extra) = reader.code(table)?;
        Ok(value(entry) + extra)
    }

    /// Reads the switch to the next block, behind the last symbol of the
    /// current one.
    #[cold]
    pub(super) fn switch(&mut self, reader: &mut Reader<'_>, tables: &[u32]) -> Result<(), Stop> {
        if self.types < 2 {
            return Err(FormatError::MissingBlockType.into());
        }
        let (symbol, left) = reader.attempt(|reader| {
            let table = Table::new(&tables[self.type_table..], BLOCK_ROOT);
            let (entry, _) = reader.code(table)?;
            Ok((value(entry) as usize, self.read_count(reader, tables)?))
        })?;
        let next = match symbol {
            0 => self.previous,
            1 => self.current + 1,
            _ => symbol - 2,
        };
        self.previous = self.current;
        self.current = if next == self.types { 0 } else { next };
        self.left = left;
        Ok(())
    }
}

/// A compressed meta-block behind its header.
#[derive(Clone, Debug, Default)]
pub(super) struct MetaBlock {
    /// The bytes that its commands still have to make.
    pub(super) left: usize,
    /// The tables of all prefix codes. A position in it stands for the table
    /// that starts there.
    pub(super) tables: Vec<u32>,
    /// The bits that index the first part of the tables of each category.
    pub(super) roots: [u32; 3],
    /// The blocks of each category.
    pub(super) blocks: [Blocks; 3],
    /// The context mode of each literal block type.
    pub(super) modes: Vec<u8>,
    /// The tables for literals: one for each context of each block type.
    pub(super) literals: Vec<[u32; LITERAL_CONTEXTS]>,
    /// Which literal block types have the same table for every context.
    pub(super) uniform: Vec<bool>,
    /// Literal block types with different context modes share a table, so
    /// that the contexts in its entries ([`literal_template`]) are wrong.
    pub(super) mixed: bool,
    /// The table for commands of each block type.
    pub(super) commands: Vec<u32>,
    /// The tables for distances: one for each context of each block type.
    pub(super) distances: Vec<[u32; DISTANCE_CONTEXTS]>,
    /// The number of postfix bits of a distance code.
    pub(super) postfix: u32,
}

impl MetaBlock {
    /// The table that starts at `start`, for symbols of `category`.
    #[inline(always)]
    pub(super) fn table(&self, category: usize, start: u32) -> Table<'_> {
        Table::new(&self.tables[start as usize..], self.roots[category])
    }

    /// The table for the next literal, behind the bytes `second` and `last`.
    #[inline(always)]
    pub(super) fn literal_table(&self, second: u8, last: u8) -> Table<'_> {
        let current = self.blocks[LITERALS].current;
        let [lasts, seconds] = &context::LITERAL[usize::from(self.modes[current] & 3)];
        let context = lasts[usize::from(last)] | seconds[usize::from(second)];
        self.table(LITERALS, self.literals[current][usize::from(context)])
    }

    /// The table for the next command.
    #[inline(always)]
    pub(super) fn command_table(&self) -> Table<'_> {
        self.table(COMMANDS, self.commands[self.blocks[COMMANDS].current])
    }

    /// The table for the next distance, in a command whose copy length has
    /// the context `context`.
    #[inline(always)]
    pub(super) fn distance_table(&self, context: usize) -> Table<'_> {
        let start = self.distances[self.blocks[DISTANCES].current][context];
        self.table(DISTANCES, start)
    }
}

/// What a command symbol stands for.
#[derive(Clone, Copy, Debug)]
pub(super) struct CommandCode {
    /// The least number of literals and of bytes to copy.
    pub(super) insert: u16,
    pub(super) copy: u16,
    /// The extra bits that are added to them, in this order.
    pub(super) insert_extra: u8,
    pub(super) copy_extra: u8,
    /// The context of the distance.
    pub(super) context: u8,
    /// The distance is the last one again.
    pub(super) repeat: bool,
}

/// The meaning of each command symbol.
pub(super) static COMMAND_CODES: [CommandCode; COMMAND_SYMBOLS] = {
    let mut codes = [CommandCode {
        insert: 0,
        copy: 0,
        insert_extra: 0,
        copy_extra: 0,
        context: 0,
        repeat: false,
    }; COMMAND_SYMBOLS];
    let mut symbol = 0;
    while symbol < COMMAND_SYMBOLS {
        let (insert, copy) = insert_and_copy(symbol);
        codes[symbol] = CommandCode {
            insert: INSERT[insert].base as u16,
            copy: COPY[copy].base as u16,
            insert_extra: INSERT[insert].extra,
            copy_extra: COPY[copy].extra,
            context: context::distance(COPY[copy].base) as u8,
            repeat: repeats_distance(symbol),
        };
        symbol += 1;
    }
    codes
};

/// The table entry of a literal, without its length. The value holds the
/// literal in its lowest eight bits, then what the literal adds to the
/// context of the next one in mode `mode` (six bits), and to the one behind
/// that (three bits).
pub(super) const fn literal_template(literal: u32, mode: u8) -> u32 {
    let [last, second] = &context::LITERAL[(mode & 3) as usize];
    let last = last[literal as usize] as u32;
    let second = second[literal as usize] as u32;
    template((second << 14) | (last << 8) | literal, 0)
}

/// The context that the literal of `entry` gives the next one, and the one
/// behind that.
#[inline(always)]
pub(super) const fn literal_contexts(entry: u32) -> (u32, u32) {
    let value = value(entry);
    ((value >> 8) & 0x3f, value >> 14)
}

/// What the lower part of the value of a distance entry is too large by, so
/// that it is never negative: `4 << postfix` is at most this.
const DISTANCE_OFFSET: u32 = 32;

/// The table entry of a distance symbol, without its length: for a short
/// code [`SHORT`] and the code, else what [`distance`] needs.
///
/// The value has two parts. The upper two bits stand in front of the extra
/// bits, and the distance is this number, shifted by `postfix`, plus the
/// lower eight bits, minus [`DISTANCE_OFFSET`].
pub(super) const fn distance_template(symbol: u32, postfix: u32, direct: u32) -> u32 {
    if symbol < 16 {
        return SHORT | template(symbol, 0);
    }
    let code = symbol - 16;
    if code < direct {
        return template(code + 1 + DISTANCE_OFFSET, 0);
    }
    let code = code - direct;
    let extra = 1 + (code >> (postfix + 1));
    let high = 2 | ((code >> postfix) & 1);
    let low = (code & ((1 << postfix) - 1)) + direct + 1;
    template(
        (high << 8) | (low + DISTANCE_OFFSET - (4 << postfix)),
        extra,
    )
}

/// The distance of an entry that is not [`SHORT`], with the value `extra` of
/// its extra bits.
#[inline(always)]
pub(super) const fn distance(entry: u32, extra: u32, postfix: u32) -> u32 {
    let bits = total_bits(entry) - code_bits(entry);
    let number = ((value(entry) >> 8) << bits) + extra;
    (number << postfix) + (value(entry) & 0xff) - DISTANCE_OFFSET
}

/// The last four distances, which short codes refer to.
#[derive(Clone, Copy, Debug)]
pub(super) struct LastDistances {
    ring: [u32; 4],
    /// The index of the oldest one, which the next one replaces.
    next: usize,
}

/// The distance that a short code is relative to, 0 for the last one, and
/// what is added to it.
const SHORT_CODES: [(u8, i8); 16] = [
    (0, 0),
    (1, 0),
    (2, 0),
    (3, 0),
    (0, -1),
    (0, 1),
    (0, -2),
    (0, 2),
    (0, -3),
    (0, 3),
    (1, -1),
    (1, 1),
    (1, -2),
    (1, 2),
    (1, -3),
    (1, 3),
];

impl LastDistances {
    /// The distances at the start of a stream.
    pub(super) const START: Self = Self {
        ring: [16, 15, 11, 4],
        next: 0,
    };

    /// Distances that are not known. They are so great that they stand for
    /// words that no dictionary has, also with what a short code adds.
    #[cfg(feature = "std")]
    pub(super) const UNKNOWN: Self = Self {
        ring: [1 << 30; 4],
        next: 0,
    };

    /// The last distance.
    #[inline(always)]
    pub(super) const fn last(&self) -> u32 {
        self.ring[self.next.wrapping_sub(1) & 3]
    }

    /// Adds the distance of a copy, unless its code was 0.
    #[inline(always)]
    pub(super) const fn push(&mut self, distance: u32) {
        self.ring[self.next & 3] = distance;
        self.next = self.next.wrapping_add(1);
    }

    /// The distance that the short code `code` stands for.
    #[inline(always)]
    pub(super) fn short(&self, code: u32) -> Result<u32, FormatError> {
        let (back, add) = SHORT_CODES[(code & 15) as usize];
        let base = self.ring[self.next.wrapping_sub(1 + usize::from(back)) & 3];
        match base.checked_add_signed(i32::from(add)) {
            None | Some(0) => Err(FormatError::InvalidDistance),
            Some(distance) => Ok(distance),
        }
    }
}
