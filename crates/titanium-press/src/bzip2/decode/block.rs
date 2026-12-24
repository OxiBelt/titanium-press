//! One block: from its checksum to its text.

use alloc::vec::Vec;

use super::Stop;
use super::bits::Bits;
use super::code::{Code, Entry};
use super::column::Column;
use super::inverse::Inverse;
use super::random;
use crate::bzip2::{FormatError, GROUP, MAX_CODE_LEN, MAX_SELECTORS, MAX_SYMBOLS, MAX_TABLES};

/// What a block has next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The checksum of the data.
    Checksum,
    /// Whether the block is randomised, and the row of the text.
    Origin,
    /// Which ranges of 16 byte values are in use.
    Ranges,
    /// Which values of the range with this number are in use.
    Values(u32),
    /// The numbers of tables and selectors.
    Counts,
    /// The table of each group, as places in a move-to-front list.
    Selectors,
    /// The first code length of the next table.
    FirstLength,
    /// The length of the code of the symbol with this number, as changes to
    /// the one before it.
    Length(usize),
    /// The symbols.
    Symbols,
}

/// Reads blocks. It can stop between any two steps for more input, and keeps
/// its memory from one block to the next.
pub(in crate::bzip2) struct Block {
    step: Step,
    checksum: u32,
    is_randomised: bool,
    origin: usize,
    ranges: u32,
    /// The byte values in use, in ascending order.
    values: [u8; 256],
    /// How many there are.
    used: usize,
    /// How many tables the block has, and how many of them were read.
    tables: usize,
    read: usize,
    /// How many selectors the block says it has, and those that were read,
    /// up to [`MAX_SELECTORS`].
    selector_count: usize,
    selectors: Vec<u8>,
    /// The selectors read, with those that are not kept.
    selector: usize,
    /// The move-to-front list of the selectors.
    order: [u8; MAX_TABLES],
    lengths: [u8; MAX_SYMBOLS],
    length: u8,
    codes: Vec<Code>,
    /// The selector of the next group.
    group: usize,
    /// The table of this group, and the symbols that it still has.
    table: usize,
    left: usize,
    column: Column,
    inverse: Inverse,
    text: Vec<u8>,
}

impl Block {
    pub(in crate::bzip2) const fn new() -> Self {
        Self {
            step: Step::Checksum,
            checksum: 0,
            is_randomised: false,
            origin: 0,
            ranges: 0,
            values: [0; 256],
            used: 0,
            tables: 0,
            read: 0,
            selector_count: 0,
            selectors: Vec::new(),
            selector: 0,
            order: [0; MAX_TABLES],
            lengths: [0; MAX_SYMBOLS],
            length: 0,
            codes: Vec::new(),
            group: 0,
            table: 0,
            left: 0,
            column: Column::new(),
            inverse: Inverse::new(),
            text: Vec::new(),
        }
    }

    /// The checksum that the block says its data has.
    pub(in crate::bzip2) fn checksum(&self) -> u32 {
        self.checksum
    }

    /// The text of the block that was read last, before the runs in it are
    /// expanded.
    pub(in crate::bzip2) fn text(&self) -> &[u8] {
        &self.text
    }

    /// The same text, taken out in a vector that has little more room. The
    /// next text may take the memory of `spare`.
    #[cfg(feature = "std")]
    pub(in crate::bzip2) fn take_text(&mut self, spare: &mut Vec<u8>) -> Vec<u8> {
        if self.text.len() < self.text.capacity() / 2 {
            return self.text.clone();
        }
        core::mem::replace(&mut self.text, core::mem::take(spare))
    }

    /// Starts over with a new block.
    pub(in crate::bzip2) fn start(&mut self) {
        self.step = Step::Checksum;
        self.text.clear();
    }

    /// Reads a block of at most `max_len` bytes of text, from after the bits
    /// that every block starts with. After [`Stop::Input`] the next call
    /// goes on where this one stopped.
    pub(in crate::bzip2) fn read(
        &mut self,
        bits: &mut Bits<'_>,
        max_len: usize,
    ) -> Result<(), Stop> {
        loop {
            self.step = match self.step {
                Step::Checksum => {
                    self.checksum = bits.take(32)? as u32;
                    Step::Origin
                }
                Step::Origin => {
                    let value = bits.take(25)? as u32;
                    self.is_randomised = value >> 24 != 0;
                    self.origin = (value & 0xff_ffff) as usize;
                    Step::Ranges
                }
                Step::Ranges => {
                    self.ranges = bits.take(16)? as u32;
                    self.used = 0;
                    Step::Values(0)
                }
                Step::Values(range) => {
                    if self.ranges & 0x8000 >> range != 0 {
                        self.read_values(range, bits.take(16)? as u32);
                    }
                    if range < 15 {
                        Step::Values(range + 1)
                    } else if self.used == 0 {
                        return Err(FormatError::NoSymbols.into());
                    } else {
                        Step::Counts
                    }
                }
                Step::Counts => {
                    let value = bits.take(18)? as usize;
                    (self.tables, self.selector_count) = (value >> 15, value & 0x7fff);
                    if !(2..=MAX_TABLES).contains(&self.tables) {
                        return Err(FormatError::InvalidTableCount.into());
                    }
                    if self.selector_count == 0 {
                        return Err(FormatError::InvalidSelector.into());
                    }
                    self.order = [0, 1, 2, 3, 4, 5];
                    self.selectors.clear();
                    self.selector = 0;
                    self.read = 0;
                    Step::Selectors
                }
                Step::Selectors => {
                    self.read_selectors(bits)?;
                    Step::FirstLength
                }
                Step::FirstLength => {
                    self.length = bits.take(5)? as u8;
                    Step::Length(0)
                }
                Step::Length(symbol) => self.read_lengths(symbol, bits)?,
                Step::Symbols => {
                    self.read_symbols(bits, max_len)?;
                    return Ok(self.sort_back()?);
                }
            };
        }
    }

    /// Adds the values in use of a range; the map has the bit of the lowest
    /// one on top of 16.
    fn read_values(&mut self, range: u32, map: u32) {
        for low in (0..16).filter(|low| map & 0x8000 >> low != 0) {
            // At most 16 ranges have 16 values each.
            self.values[self.used] = (range << 4 | low) as u8;
            self.used += 1;
        }
    }

    /// Reads the selectors. They need no check for their number: those that
    /// no block can use are read, too, but not kept.
    fn read_selectors(&mut self, bits: &mut Bits<'_>) -> Result<(), Stop> {
        while self.selector < self.selector_count {
            // A place is that many ones and a zero. More bits than that
            // follow in any case.
            let place = ((bits.peek(6)? as u8) << 2).leading_ones() as usize;
            if place >= self.tables {
                return Err(FormatError::InvalidSelector.into());
            }
            bits.skip(place as u32 + 1);
            self.order[..=place].rotate_right(1);
            if self.selector < MAX_SELECTORS {
                self.selectors.push(self.order[0]);
            }
            self.selector += 1;
        }
        Ok(())
    }

    /// Reads the code lengths of a table from `symbol` on, and returns what
    /// comes next.
    fn read_lengths(&mut self, mut symbol: usize, bits: &mut Bits<'_>) -> Result<Step, Stop> {
        // The values in use without the first one, two digits for the runs
        // and the end of the block.
        let symbols = self.used + 2;
        while symbol < symbols {
            if !(1..=MAX_CODE_LEN).contains(&usize::from(self.length)) {
                return Err(FormatError::InvalidCodeLength.into());
            }
            self.step = Step::Length(symbol);
            match bits.peek(2)? {
                0b10 => {
                    self.length += 1;
                    bits.skip(2);
                }
                0b11 => {
                    self.length -= 1;
                    bits.skip(2);
                }
                _ => {
                    self.lengths[symbol] = self.length;
                    symbol += 1;
                    bits.skip(1);
                }
            }
        }
        if self.codes.len() == self.read {
            self.codes.push(Code::new());
        }
        self.codes[self.read].set(&self.lengths[..symbols]);
        self.read += 1;
        if self.read < self.tables {
            return Ok(Step::FirstLength);
        }
        self.group = 0;
        self.left = 0;
        self.column.start(&self.values);
        Ok(Step::Symbols)
    }

    /// Reads the symbols up to the end of the block into the last column.
    fn read_symbols(&mut self, bits: &mut Bits<'_>, max_len: usize) -> Result<(), Stop> {
        let mut entries = [Entry::INVALID; GROUP];
        loop {
            if self.left == 0 {
                let Some(&table) = self.selectors.get(self.group) else {
                    return Err(FormatError::InvalidSelector.into());
                };
                self.table = table.into();
                if !self.codes[self.table].is_valid() {
                    return Err(FormatError::InvalidCodeLengths.into());
                }
                self.group += 1;
                if self.codes[self.table].group(bits, &mut entries) {
                    self.column.push(&entries, max_len)?;
                    continue;
                }
                self.left = GROUP;
            }
            // More bits than any code has follow each symbol, and the end
            // of the block as well.
            let entry = self.codes[self.table].entry(bits.peek(MAX_CODE_LEN as u32)? as u32);
            if entry == Entry::INVALID {
                return Err(FormatError::InvalidCode.into());
            }
            bits.skip(entry.len());
            if entry.is_last() {
                return Ok(());
            }
            self.left -= 1;
            self.column.push(&[entry], max_len)?;
        }
    }

    /// Restores the text from the last column.
    fn sort_back(&mut self) -> Result<(), FormatError> {
        let (runs, len) = self.column.runs();
        if self.origin >= len {
            return Err(FormatError::InvalidOrigin);
        }
        self.inverse.text(runs, len, self.origin, &mut self.text);
        if self.is_randomised {
            random::restore(&mut self.text);
        }
        Ok(())
    }
}
