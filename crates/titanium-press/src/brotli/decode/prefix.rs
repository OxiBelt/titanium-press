//! Reads the descriptions of prefix codes (RFC 7932 sections 3.4 and 3.5).

use alloc::vec::Vec;

use super::bits::{Reader, Stop};
use super::huffman::{Lengths, MAX_LEN, Table, template, value, with_length};
use crate::brotli::FormatError;

/// The number of code length symbols.
const LENGTH_SYMBOLS: usize = 18;
/// The symbol that repeats the last length, and the one that repeats 0.
const REPEAT_LENGTH: u32 = 16;
const REPEAT_ZERO: u32 = 17;

/// The order in which the lengths of the codes of the code length symbols
/// follow each other.
const ORDER: [u8; LENGTH_SYMBOLS] = [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// The bits that the longest code of a code length symbol has.
const LENGTH_ROOT: u32 = 5;

/// The table of the fixed code for the lengths in [`ORDER`]: 0, 4, 3, 2, 1
/// and 5 are `00`, `01`, `10`, `011`, `0111` and `1111`, the first bit last.
static FIXED: [u32; 16] = {
    const CODES: [(usize, usize, u32); 6] = [
        (0b00, 2, 0),
        (0b01, 2, 4),
        (0b10, 2, 3),
        (0b011, 3, 2),
        (0b0111, 4, 1),
        (0b1111, 4, 5),
    ];
    let mut table = [0; 16];
    let mut i = 0;
    while i < CODES.len() {
        let (code, len, length) = CODES[i];
        let mut at = code;
        while at < 16 {
            table[at] = with_length(template(length, 0), len);
            at += 1 << len;
        }
        i += 1;
    }
    table
};

/// What to read next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Which form the description has.
    Form,
    /// The number of symbols of a simple code.
    Count,
    /// The symbols of a simple code; this many are read.
    Symbols(usize),
    /// The lengths of a simple code of four symbols.
    Shape,
    /// The lengths of the codes for the code lengths; this many are read.
    LengthCodes(usize),
    /// The code lengths.
    Lengths,
}

/// Reads one description after another. A call that runs out of input goes
/// on with the next one where it stopped.
#[derive(Clone, Debug)]
pub(super) struct PrefixReader {
    step: Step,
    /// The code read last or in part. It may also hold the code for its
    /// lengths.
    code: Lengths,
    /// The number of symbols of a simple code, and the symbols.
    count: usize,
    simple: [u16; 4],
    /// The lengths of the codes for the code lengths, by symbol.
    length_codes: [u8; LENGTH_SYMBOLS],
    table: [u32; 1 << LENGTH_ROOT],
    /// What the codes so far leave of the code space, in units of the
    /// longest code.
    space: i32,
    /// The number of symbols whose code lengths are read.
    symbols: usize,
    /// The last length that is not 0.
    last: u8,
    /// The repeat symbol read last and the length of its run. The same
    /// symbol again makes the run longer.
    run: (u32, usize),
}

impl PrefixReader {
    pub(super) const fn new() -> Self {
        Self {
            step: Step::Form,
            code: Lengths::new(),
            count: 0,
            simple: [0; 4],
            length_codes: [0; LENGTH_SYMBOLS],
            table: [0; 1 << LENGTH_ROOT],
            space: 0,
            symbols: 0,
            last: 0,
            run: (0, 0),
        }
    }

    /// Forgets a description that is not complete.
    pub(super) fn reset(&mut self) {
        self.step = Step::Form;
    }

    /// Reads a code for an alphabet of `alphabet` symbols and appends its
    /// table with `root` bits to `tables`. Returns where the table starts.
    /// `template` makes the entry of a symbol without its length.
    pub(super) fn read(
        &mut self,
        reader: &mut Reader<'_>,
        alphabet: usize,
        tables: &mut Vec<u32>,
        root: u32,
        template: impl Fn(u32) -> u32,
    ) -> Result<usize, Stop> {
        while !self.step(reader, alphabet)? {}
        self.step = Step::Form;
        Ok(self.code.build(tables, root, template))
    }

    /// Reads the next part. Returns whether the code is complete.
    fn step(&mut self, reader: &mut Reader<'_>, alphabet: usize) -> Result<bool, Stop> {
        match self.step {
            Step::Form => {
                let skip = reader.take(2)? as usize;
                self.step = if skip == 1 {
                    Step::Count
                } else {
                    self.length_codes = [0; LENGTH_SYMBOLS];
                    self.space = 1 << LENGTH_ROOT;
                    Step::LengthCodes(skip)
                };
            }
            Step::Count => {
                self.count = reader.take(2)? as usize + 1;
                self.step = Step::Symbols(0);
            }
            Step::Symbols(i) if i < self.count => {
                let bits = (alphabet - 1).ilog2() + 1;
                let symbol = reader.take(bits)?;
                if symbol as usize >= alphabet || self.simple[..i].contains(&(symbol as u16)) {
                    return Err(FormatError::InvalidSymbol.into());
                }
                self.simple[i] = symbol as u16;
                self.step = Step::Symbols(i + 1);
            }
            Step::Symbols(4) => self.step = Step::Shape,
            Step::Symbols(count) => {
                self.set_simple([&[0][..], &[1, 1], &[1, 2, 2]][count - 1]);
                return Ok(true);
            }
            Step::Shape => {
                let deep = reader.take(1)? == 1;
                self.set_simple(if deep { &[1, 2, 3, 3] } else { &[2; 4] });
                return Ok(true);
            }
            Step::LengthCodes(i) => {
                if i < LENGTH_SYMBOLS && self.space > 0 {
                    let (entry, _) = reader.code(Table::new(&FIXED, 4))?;
                    let len = value(entry);
                    self.length_codes[usize::from(ORDER[i])] = len as u8;
                    if len > 0 {
                        self.space -= (1 << LENGTH_ROOT) >> len;
                    }
                    self.step = Step::LengthCodes(i + 1);
                } else {
                    self.start_lengths()?;
                }
            }
            Step::Lengths => {
                self.read_lengths(reader, alphabet)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Makes the simple code with the code lengths `lengths`.
    fn set_simple(&mut self, lengths: &[u8]) {
        let mut codes = [(u16::MAX, 0); 4];
        for (code, (&symbol, &len)) in codes.iter_mut().zip(self.simple.iter().zip(lengths)) {
            *code = (symbol, len);
        }
        let codes = &mut codes[..lengths.len()];
        codes.sort_unstable();
        self.code.clear();
        for &mut (symbol, len) in codes {
            self.code.push(usize::from(symbol), 1, len);
        }
    }

    /// Makes the code for the code lengths.
    fn start_lengths(&mut self) -> Result<(), FormatError> {
        self.code.clear();
        let mut used = 0;
        for (symbol, &len) in self.length_codes.iter().enumerate() {
            if len > 0 {
                self.code.push(symbol, 1, len);
                used += 1;
            }
        }
        // A single symbol takes no bits, whatever its length is.
        if self.space != 0 && used != 1 {
            return Err(FormatError::InvalidCodeLengths);
        }
        self.table = self.code.small_table(|symbol| {
            let extra = match symbol {
                REPEAT_LENGTH => 2,
                REPEAT_ZERO => 3,
                _ => 0,
            };
            template(symbol, extra)
        });
        self.code.clear();
        self.space = 1 << MAX_LEN;
        self.symbols = 0;
        self.last = 8;
        self.run = (0, 0);
        self.step = Step::Lengths;
        Ok(())
    }

    /// Reads code lengths until the code is complete.
    fn read_lengths(&mut self, reader: &mut Reader<'_>, alphabet: usize) -> Result<(), Stop> {
        while self.space > 0 && self.symbols < alphabet {
            let (entry, extra) = reader.code(Table::new(&self.table, LENGTH_ROOT))?;
            let symbol = value(entry);
            let (len, n) = if symbol < REPEAT_LENGTH {
                self.run = (0, 0);
                (symbol as u8, 1)
            } else {
                let (len, bits) = if symbol == REPEAT_ZERO {
                    (0, 3)
                } else {
                    (self.last, 2)
                };
                let before = if self.run.0 == symbol { self.run.1 } else { 0 };
                let run = (before.saturating_sub(2) << bits) + 3 + extra as usize;
                self.run = (symbol, run);
                (len, run - before)
            };
            if n > alphabet - self.symbols {
                return Err(FormatError::InvalidCodeLengths.into());
            }
            if len > 0 {
                self.last = len;
                self.code.push(self.symbols, n, len);
                self.space -= (n as i32) << (MAX_LEN - usize::from(len));
            }
            self.symbols += n;
        }
        if self.space != 0 {
            return Err(FormatError::InvalidCodeLengths.into());
        }
        Ok(())
    }
}
