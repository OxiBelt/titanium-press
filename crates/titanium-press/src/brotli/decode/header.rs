//! Reads the header of a meta-block (RFC 7932 section 9.2).

use alloc::vec::Vec;

use super::bits::{Reader, Stop};
use super::block::{
    BLOCK_ROOT, Blocks, COMMANDS, DISTANCES, LITERALS, MetaBlock, distance_template,
    literal_template,
};
use super::huffman::{Table, template, value};
use super::prefix::PrefixReader;
use crate::brotli::FormatError;
use crate::brotli::codes::{COMMAND_SYMBOLS, COUNT, COUNT_SYMBOLS};
use crate::brotli::context::{DISTANCE_CONTEXTS, LITERAL_CONTEXTS};

/// What a header says about its meta-block. The number of bytes of the
/// meta-block, or of the metadata, is in [`MetaBlock::left`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// It is empty.
    Empty,
    /// Bytes follow that are not part of the output.
    Metadata,
    /// The bytes of the output follow.
    Stored,
    /// Commands follow.
    Compressed,
}

/// What to read next. The numbers are categories.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The length and the kind of the meta-block.
    Length,
    /// The number of block types.
    Types(usize),
    /// The prefix code for block types.
    TypeCode(usize),
    /// The prefix code for block counts.
    CountCode(usize),
    /// The number of symbols in the first block.
    FirstCount(usize),
    /// The parameters of the distance codes.
    DistanceCodes,
    /// The context modes of the literal block types.
    Modes,
    /// The number of prefix codes that a context map refers to.
    Codes(usize),
    /// The number of symbols for runs of zeros in a context map.
    Runs(usize),
    /// The prefix code for the values of a context map.
    MapCode(usize),
    /// The values of a context map.
    Map(usize),
    /// Whether a context map is stored as positions in a list.
    MapForm(usize),
    /// The prefix codes for the symbols of a category.
    Prefix(usize),
}

/// Reads one header after another. A call that runs out of input goes on
/// with the next one where it stopped.
#[derive(Clone, Debug)]
pub(super) struct HeaderReader {
    step: Step,
    /// The meta-block is the last one of the stream.
    pub(super) last: bool,
    prefix: PrefixReader,
    /// The number of direct distance codes.
    direct: u32,
    /// The number of prefix codes of each category.
    codes: [usize; 3],
    /// The number of symbols for runs of zeros in the current context map.
    runs: usize,
    /// The table for its values.
    map_table: Vec<u32>,
    /// The context maps of the literals and the distances.
    maps: [Vec<u8>; 3],
    /// Where the tables of the current category start.
    starts: Vec<u32>,
    /// The context mode of each literal code.
    modes: [u8; 256],
}

impl HeaderReader {
    pub(super) const fn new() -> Self {
        Self {
            step: Step::Length,
            last: false,
            prefix: PrefixReader::new(),
            direct: 0,
            codes: [0; 3],
            runs: 0,
            map_table: Vec::new(),
            maps: [const { Vec::new() }; 3],
            starts: Vec::new(),
            modes: [0; 256],
        }
    }

    /// Forgets a header that is not complete.
    pub(super) fn reset(&mut self) {
        self.step = Step::Length;
        self.prefix.reset();
        self.starts.clear();
    }

    /// Whether nothing of the next header is read.
    #[cfg(feature = "std")]
    pub(super) fn is_at_start(&self) -> bool {
        self.step == Step::Length
    }

    /// Reads a header into `block`.
    pub(super) fn read(
        &mut self,
        reader: &mut Reader<'_>,
        block: &mut MetaBlock,
    ) -> Result<Kind, Stop> {
        loop {
            self.step = match self.step {
                Step::Length => {
                    let (last, kind, len) = reader.attempt(read_length)?;
                    self.last = last;
                    block.left = len;
                    if kind != Kind::Compressed {
                        return Ok(kind);
                    }
                    block.tables.clear();
                    Step::Types(LITERALS)
                }
                Step::Prefix(category) => {
                    self.read_prefix_codes(category, reader, block)?;
                    if category == DISTANCES {
                        self.step = Step::Length;
                        return Ok(Kind::Compressed);
                    }
                    Step::Prefix(category + 1)
                }
                Step::Codes(category)
                | Step::Runs(category)
                | Step::MapCode(category)
                | Step::Map(category)
                | Step::MapForm(category) => {
                    let next = self.read_map(category, reader, block)?;
                    if next == Step::Prefix(LITERALS) {
                        self.prepare_codes(block);
                    }
                    next
                }
                _ => self.read_blocks(reader, block)?,
            };
        }
    }

    /// Reads a part of what is in front of the context maps. Returns the
    /// next step.
    fn read_blocks(
        &mut self,
        reader: &mut Reader<'_>,
        block: &mut MetaBlock,
    ) -> Result<Step, Stop> {
        // Behind the last category follow the parameters of the distances.
        let next = |category| match category {
            DISTANCES => Step::DistanceCodes,
            _ => Step::Types(category + 1),
        };
        Ok(match self.step {
            Step::Types(category) => {
                let types = reader.attempt(read_number)?;
                block.blocks[category] = Blocks::new(types);
                if types == 1 {
                    next(category)
                } else {
                    Step::TypeCode(category)
                }
            }
            Step::TypeCode(category) => {
                let blocks = &mut block.blocks[category];
                let plain = |symbol| template(symbol, 0);
                let tables = &mut block.tables;
                blocks.type_table =
                    self.prefix
                        .read(reader, blocks.types + 2, tables, BLOCK_ROOT, plain)?;
                Step::CountCode(category)
            }
            Step::CountCode(category) => {
                let count = |symbol: u32| {
                    let code = COUNT[symbol as usize];
                    template(code.base, u32::from(code.extra))
                };
                let tables = &mut block.tables;
                block.blocks[category].count_table =
                    self.prefix
                        .read(reader, COUNT_SYMBOLS, tables, BLOCK_ROOT, count)?;
                Step::FirstCount(category)
            }
            Step::FirstCount(category) => {
                let blocks = &mut block.blocks[category];
                blocks.left = blocks.read_count(reader, &block.tables)?;
                next(category)
            }
            Step::DistanceCodes => {
                let bits = reader.take(6)?;
                block.postfix = bits & 3;
                self.direct = (bits >> 2) << block.postfix;
                block.modes.clear();
                Step::Modes
            }
            _ => {
                while block.modes.len() < block.blocks[LITERALS].types {
                    block.modes.push(reader.take(2)? as u8);
                }
                Step::Codes(LITERALS)
            }
        })
    }

    /// Reads a part of the context map of `category`. Returns the next step.
    fn read_map(
        &mut self,
        category: usize,
        reader: &mut Reader<'_>,
        block: &MetaBlock,
    ) -> Result<Step, Stop> {
        let contexts = if category == LITERALS {
            LITERAL_CONTEXTS
        } else {
            DISTANCE_CONTEXTS
        };
        let size = contexts * block.blocks[category].types;
        let map = &mut self.maps[category];
        let next = if category == LITERALS {
            Step::Codes(DISTANCES)
        } else {
            Step::Prefix(LITERALS)
        };
        Ok(match self.step {
            Step::Codes(_) => {
                let codes = reader.attempt(read_number)?;
                self.codes[category] = codes;
                map.clear();
                if codes == 1 {
                    map.resize(size, 0);
                    next
                } else {
                    Step::Runs(category)
                }
            }
            Step::Runs(_) => {
                self.runs = reader.attempt(|reader| {
                    Ok(match reader.take(1)? {
                        0 => 0,
                        _ => reader.take(4)? as usize + 1,
                    })
                })?;
                self.map_table.clear();
                Step::MapCode(category)
            }
            Step::MapCode(_) => {
                let runs = self.runs as u32;
                let table = &mut self.map_table;
                let alphabet = self.codes[category] + self.runs;
                // The number of a run symbol is that of its extra bits.
                let entry = |symbol| template(symbol, if symbol > runs { 0 } else { symbol });
                self.prefix
                    .read(reader, alphabet, table, BLOCK_ROOT, entry)?;
                Step::Map(category)
            }
            Step::Map(_) => {
                while map.len() < size {
                    let (entry, extra) = reader.code(Table::new(&self.map_table, BLOCK_ROOT))?;
                    let symbol = value(entry) as usize;
                    if symbol > self.runs {
                        map.push((symbol - self.runs) as u8);
                    } else {
                        let run = (1 << symbol) + extra as usize;
                        if run > size - map.len() {
                            return Err(FormatError::InvalidContextMap.into());
                        }
                        map.resize(map.len() + run, 0);
                    }
                }
                Step::MapForm(category)
            }
            _ => {
                if reader.take(1)? == 1 {
                    from_positions(map);
                }
                next
            }
        })
    }

    /// Chooses the form of the tables, once the context maps are known.
    fn prepare_codes(&mut self, block: &mut MetaBlock) {
        let codes = [
            self.codes[LITERALS],
            block.blocks[COMMANDS].types,
            self.codes[DISTANCES],
        ];
        block.roots = codes.map(root);
        block.mixed = false;
        block.uniform.clear();
        let mut used = [false; 256];
        let types = self.maps[LITERALS].as_chunks::<LITERAL_CONTEXTS>().0;
        for (map, &mode) in types.iter().zip(&block.modes) {
            let uniform = map.iter().all(|code| *code == map[0]);
            block.uniform.push(uniform);
            if uniform {
                continue;
            }
            for code in map.map(usize::from) {
                block.mixed |= used[code] && self.modes[code] != mode;
                used[code] = true;
                self.modes[code] = mode;
            }
        }
    }

    /// Reads the prefix codes of `category`, and makes the tables that the
    /// context map refers to.
    fn read_prefix_codes(
        &mut self,
        category: usize,
        reader: &mut Reader<'_>,
        block: &mut MetaBlock,
    ) -> Result<(), Stop> {
        let (postfix, direct) = (block.postfix, self.direct);
        let (alphabet, count) = match category {
            LITERALS => (256, self.codes[LITERALS]),
            COMMANDS => (COMMAND_SYMBOLS, block.blocks[COMMANDS].types),
            _ => (
                (16 + direct + (48 << postfix)) as usize,
                self.codes[DISTANCES],
            ),
        };
        while self.starts.len() < count {
            let mode = self.modes[self.starts.len() & 0xff];
            let entry = |symbol| match category {
                LITERALS => literal_template(symbol, mode),
                COMMANDS => template(symbol, 0),
                _ => distance_template(symbol, postfix, direct),
            };
            let tables = &mut block.tables;
            let root = block.roots[category];
            let start = self.prefix.read(reader, alphabet, tables, root, entry)?;
            self.starts.push(start as u32);
        }
        let starts = &self.starts;
        let start = |code: u8| starts[usize::from(code)];
        let map = &self.maps[category];
        match category {
            LITERALS => {
                let types = map.as_chunks::<LITERAL_CONTEXTS>().0;
                block.literals.clear();
                block
                    .literals
                    .extend(types.iter().map(|map| map.map(start)));
            }
            COMMANDS => {
                block.commands.clear();
                block.commands.extend_from_slice(starts);
            }
            _ => {
                let types = map.as_chunks::<DISTANCE_CONTEXTS>().0;
                block.distances.clear();
                block
                    .distances
                    .extend(types.iter().map(|map| map.map(start)));
            }
        }
        self.starts.clear();
        Ok(())
    }
}

/// The bits that index the first part of a table, if there are `codes` of
/// them in the category: a larger table finds more codes at once, but few of
/// them fit into the cache.
const fn root(codes: usize) -> u32 {
    match codes {
        0..=4 => 10,
        5..=16 => 9,
        _ => 8,
    }
}

/// Reads whether the meta-block is the last one, its kind and its length.
/// These are at most 31 bits.
fn read_length(reader: &mut Reader<'_>) -> Result<(bool, Kind, usize), Stop> {
    let last = reader.take(1)? == 1;
    if last && reader.take(1)? == 1 {
        return Ok((last, Kind::Empty, 0));
    }
    let digits = match reader.take(2)? {
        3 => {
            if reader.take(1)? == 1 {
                return Err(FormatError::ReservedBit.into());
            }
            let len = match reader.take(2)? {
                0 => 0,
                bytes => read_digits(reader, bytes, 8, 1)? + 1,
            };
            reader.align()?;
            return Ok((last, Kind::Metadata, len));
        }
        more => 4 + more,
    };
    let len = read_digits(reader, digits, 4, 4)? + 1;
    if last || reader.take(1)? == 0 {
        return Ok((last, Kind::Compressed, len));
    }
    reader.align()?;
    Ok((last, Kind::Stored, len))
}

/// Reads a number of `digits` digits with `bits` bits each. The highest one
/// is not zero where the number has more than `fewest` digits.
fn read_digits(
    reader: &mut Reader<'_>,
    digits: u32,
    bits: u32,
    fewest: u32,
) -> Result<usize, Stop> {
    let number = reader.take(digits * bits)?;
    if digits > fewest && number >> ((digits - 1) * bits) == 0 {
        return Err(FormatError::InvalidMetaBlockLength.into());
    }
    Ok(number as usize)
}

/// Reads a number from 1 to 256, which takes at most 11 bits.
fn read_number(reader: &mut Reader<'_>) -> Result<usize, Stop> {
    if reader.take(1)? == 0 {
        return Ok(1);
    }
    let bits = reader.take(3)?;
    Ok((1 << bits) + reader.take(bits)? as usize + 1)
}

/// Replaces positions in a list, whose entries move to its front when they
/// are named, by the entries. The list starts with the numbers in order.
pub(super) fn from_positions(map: &mut [u8]) {
    let mut list: [u8; 256] = core::array::from_fn(|i| i as u8);
    for slot in map {
        let position = usize::from(*slot);
        *slot = list[position];
        list.copy_within(..position, 1);
        list[0] = *slot;
    }
}
