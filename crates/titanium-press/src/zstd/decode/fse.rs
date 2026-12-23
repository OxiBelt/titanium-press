//! The FSE tables of the decoder (RFC 8878 section 4.1).
//!
//! A table has a cell for each state. The cell of a state tells the symbol,
//! already turned into the value that it stands for, and how to get to the
//! next state.

use super::bits::Forward;
use crate::zstd::FormatError;
use crate::zstd::codes::{
    LENGTHS_LOG_MAX, LL_BASE, LL_BITS, LL_DEFAULT, LL_DEFAULT_LOG, ML_BASE, ML_BITS, ML_CODES,
    ML_DEFAULT, ML_DEFAULT_LOG, OF_CODES, OF_DEFAULT, OF_DEFAULT_LOG, OFFSETS_LOG_MAX,
};

/// The states of the tables for literal lengths and match lengths.
pub(crate) const LENGTH_STATES: usize = 1 << LENGTHS_LOG_MAX;
/// The states of the tables for offsets.
pub(crate) const OFFSET_STATES: usize = 1 << OFFSETS_LOG_MAX;

/// The most symbols of any alphabet: the match length codes.
const SYMBOLS_MAX: usize = ML_CODES;

/// What the symbols of an alphabet stand for: a value, and the number of
/// extra bits that are added to it.
pub(super) struct Alphabet {
    base: &'static [u32],
    extra: &'static [u8],
    /// The largest accuracy log that the format allows.
    log_max: u32,
}

/// The offset codes: 1 << code, plus as many extra bits.
const OF_BASE: [u32; OF_CODES] = {
    let mut base = [0; OF_CODES];
    let mut code = 0;
    while code < OF_CODES {
        base[code] = 1 << code;
        code += 1;
    }
    base
};
const OF_BITS: [u8; OF_CODES] = {
    let mut bits = [0; OF_CODES];
    let mut code = 0;
    while code < OF_CODES {
        bits[code] = code as u8;
        code += 1;
    }
    bits
};

pub(super) const LITERAL_LENGTHS: Alphabet = Alphabet {
    base: &LL_BASE,
    extra: &LL_BITS,
    log_max: LENGTHS_LOG_MAX,
};
pub(super) const MATCH_LENGTHS: Alphabet = Alphabet {
    base: &ML_BASE,
    extra: &ML_BITS,
    log_max: LENGTHS_LOG_MAX,
};
pub(super) const OFFSETS: Alphabet = Alphabet {
    base: &OF_BASE,
    extra: &OF_BITS,
    log_max: OFFSETS_LOG_MAX,
};
/// The weights of a Huffman code (section 4.2.1.2).
pub(super) const WEIGHTS: Alphabet = Alphabet {
    base: &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
    extra: &[0; 12],
    log_max: 6,
};

/// The table of the predefined distribution of literal length codes.
pub(super) static LL_TABLE: Table<LENGTH_STATES> =
    Table::new().filled(&LL_DEFAULT, LL_DEFAULT_LOG, &LITERAL_LENGTHS);
/// The table of the predefined distribution of match length codes.
pub(super) static ML_TABLE: Table<LENGTH_STATES> =
    Table::new().filled(&ML_DEFAULT, ML_DEFAULT_LOG, &MATCH_LENGTHS);
/// The table of the predefined distribution of offset codes.
pub(super) static OF_TABLE: Table<OFFSET_STATES> =
    Table::new().filled(&OF_DEFAULT, OF_DEFAULT_LOG, &OFFSETS);

/// A state: from the lowest bit on, the value (32 bits), the next state
/// before the bits that are read for it are added (16 bits), the number of
/// those bits (8 bits) and of the extra bits of the value (8 bits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Cell(u64);

impl Cell {
    const fn new(base: u32, next: u32, bits: u32, extra: u8) -> Self {
        Self(base as u64 | (next as u64) << 32 | (bits as u64) << 48 | (extra as u64) << 56)
    }

    #[inline(always)]
    pub(super) const fn base(self) -> u32 {
        self.0 as u32
    }

    #[inline(always)]
    pub(super) const fn next(self) -> usize {
        (self.0 >> 32) as u16 as usize
    }

    /// The number of bits that are added to [`Cell::next`].
    #[inline(always)]
    pub(super) const fn bits(self) -> u32 {
        (self.0 >> 48) as u8 as u32
    }

    /// The number of bits that are added to [`Cell::base`].
    #[inline(always)]
    pub(super) const fn extra(self) -> u32 {
        (self.0 >> 56) as u32
    }
}

/// A table of at most `N` states, a power of two.
#[derive(Clone)]
pub(super) struct Table<const N: usize> {
    pub(super) cells: [Cell; N],
    /// The accuracy log: there are `1 << log` states.
    pub(super) log: u32,
}

/// The number of states that each symbol has in a table; -1 is one state
/// for a probability of less than 1.
struct Distribution {
    counts: [i16; SYMBOLS_MAX],
    /// The number of symbols up to the last one that has a state.
    symbols: usize,
    log: u32,
    /// The bytes that the description takes.
    len: usize,
}

impl Distribution {
    /// Reads the description at the start of `input` (section 4.1.1).
    fn read(input: &[u8], alphabet: &Alphabet) -> Result<Self, FormatError> {
        let mut bits = Forward::new(input);
        let log = (bits.peek() & 15) + 5;
        bits.skip(4);
        if log > alphabet.log_max {
            return Err(FormatError::Distribution);
        }
        let mut counts = [0; SYMBOLS_MAX];
        let mut symbol = 0;
        // The states that no symbol has yet, plus 1.
        let mut left = (1 << log) + 1_u32;
        while left > 1 {
            if symbol >= alphabet.base.len() {
                return Err(FormatError::Distribution);
            }
            // The next value is at most `left`. The smallest `short` values
            // take one bit less than the others.
            let width = 32 - left.leading_zeros();
            let half = 1 << (width - 1);
            let short = 2 * half - 1 - left;
            let word = bits.peek();
            let mut value = word & (half - 1);
            if value < short {
                bits.skip(width - 1);
            } else {
                value = word & (2 * half - 1);
                if value >= half {
                    value -= short;
                }
                bits.skip(width);
            }
            counts[symbol] = value as i16 - 1;
            symbol += 1;
            left -= if value == 0 { 1 } else { value - 1 };
            if value == 1 {
                // How many more symbols have no states, 3 at most each time.
                loop {
                    let more = bits.peek() & 3;
                    bits.skip(2);
                    symbol += more as usize;
                    if more < 3 {
                        break;
                    }
                }
            }
        }
        Ok(Self {
            counts,
            symbols: symbol,
            log,
            len: bits.finish().ok_or(FormatError::Distribution)?,
        })
    }
}

impl<const N: usize> Table<N> {
    /// A table without a meaning.
    pub(super) const fn new() -> Self {
        assert!(N.is_power_of_two());
        Self {
            cells: [Cell(0); N],
            log: 0,
        }
    }

    /// The table for `counts`, which add up to `1 << log`.
    const fn filled(mut self, counts: &[i16], log: u32, alphabet: &Alphabet) -> Self {
        self.fill(counts, log, alphabet);
        self
    }

    /// Fills the table for `counts`, which add up to `1 << log`, at most
    /// `N` (section 4.1.1, "From normalized distribution to decoding
    /// tables").
    const fn fill(&mut self, counts: &[i16], log: u32, alphabet: &Alphabet) {
        let size = 1 << log;
        self.log = log;
        // The symbol of each state. Those of probability less than 1 have
        // the last states, from `end` on.
        let mut symbols = [0_u8; N];
        // For each symbol, the number of its states so far, on top of all.
        let mut numbers = [0_u16; SYMBOLS_MAX];
        let mut end = size;
        let mut symbol = 0;
        while symbol < counts.len() {
            if counts[symbol] == -1 {
                end -= 1;
                symbols[end] = symbol as u8;
                numbers[symbol] = 1;
            } else {
                numbers[symbol] = counts[symbol] as u16;
            }
            symbol += 1;
        }
        let step = (size >> 1) + (size >> 3) + 3;
        let mut at = 0;
        symbol = 0;
        while symbol < counts.len() {
            let mut count = 0;
            while count < counts[symbol] {
                symbols[at] = symbol as u8;
                at = (at + step) & (size - 1);
                while at >= end {
                    at = (at + step) & (size - 1);
                }
                count += 1;
            }
            symbol += 1;
        }

        let mut state = 0;
        while state < size {
            let symbol = symbols[state] as usize;
            let number = numbers[symbol] as u32;
            numbers[symbol] += 1;
            let bits = log - number.ilog2();
            let next = (number << bits) - size as u32;
            self.cells[state] =
                Cell::new(alphabet.base[symbol], next, bits, alphabet.extra[symbol]);
            state += 1;
        }
    }

    /// Makes the table for the distribution at the start of `input`, and
    /// returns the number of bytes that its description takes.
    pub(super) fn read(&mut self, input: &[u8], alphabet: &Alphabet) -> Result<usize, FormatError> {
        let distribution = Distribution::read(input, alphabet)?;
        let counts = &distribution.counts[..distribution.symbols];
        self.fill(counts, distribution.log, alphabet);
        Ok(distribution.len)
    }

    /// Makes the table for a single symbol, which takes no bits.
    pub(super) fn repeat(&mut self, symbol: u8, alphabet: &Alphabet) -> Result<(), FormatError> {
        let symbol = usize::from(symbol);
        let base = alphabet.base.get(symbol).ok_or(FormatError::Sequences)?;
        self.log = 0;
        self.cells[0] = Cell::new(*base, 0, 0, alphabet.extra[symbol]);
        Ok(())
    }

    /// The cell of `state`, which is less than `N`.
    #[inline(always)]
    pub(super) const fn cell(&self, state: usize) -> Cell {
        self.cells[state & (N - 1)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The states of a table partition the states before them: for each
    /// symbol, every state is reached from exactly one of its cells.
    fn check<const N: usize>(table: &Table<N>) {
        let size = 1 << table.log;
        let mut bases: Vec<u32> = table.cells[..size].iter().map(|c| c.base()).collect();
        bases.sort_unstable();
        bases.dedup();
        for base in bases {
            let mut reached = vec![0; size];
            for cell in &table.cells[..size] {
                if cell.base() == base {
                    for bits in 0..1 << cell.bits() {
                        reached[cell.next() + bits] += 1;
                    }
                }
            }
            assert!(reached.iter().all(|&n| n == 1), "{base}");
        }
    }

    #[test]
    fn predefined_tables_are_consistent() {
        check(&LL_TABLE);
        check(&ML_TABLE);
        check(&OF_TABLE);
    }

    /// Checks a table against (symbol, number of bits, next state).
    fn check_states<const N: usize>(
        table: &Table<N>,
        alphabet: &Alphabet,
        states: &[(usize, u32, u32)],
    ) {
        assert_eq!(1 << table.log, states.len());
        for (cell, &(symbol, bits, next)) in table.cells.iter().zip(states) {
            let (base, extra) = (alphabet.base[symbol], alphabet.extra[symbol]);
            assert_eq!(*cell, Cell::new(base, next, bits, extra));
        }
    }

    /// The tables of RFC 8878 appendix A.
    #[test]
    fn predefined_tables_are_those_of_the_rfc() {
        check_states(
            &LL_TABLE,
            &LITERAL_LENGTHS,
            &[
                (0, 4, 0),
                (0, 4, 16),
                (1, 5, 32),
                (3, 5, 0),
                (4, 5, 0),
                (6, 5, 0),
                (7, 5, 0),
                (9, 5, 0),
                (10, 5, 0),
                (12, 5, 0),
                (14, 6, 0),
                (16, 5, 0),
                (18, 5, 0),
                (19, 5, 0),
                (21, 5, 0),
                (22, 5, 0),
                (24, 5, 0),
                (25, 5, 32),
                (26, 5, 0),
                (27, 6, 0),
                (29, 6, 0),
                (31, 6, 0),
                (0, 4, 32),
                (1, 4, 0),
                (2, 5, 0),
                (4, 5, 32),
                (5, 5, 0),
                (7, 5, 32),
                (8, 5, 0),
                (10, 5, 32),
                (11, 5, 0),
                (13, 6, 0),
                (16, 5, 32),
                (17, 5, 0),
                (19, 5, 32),
                (20, 5, 0),
                (22, 5, 32),
                (23, 5, 0),
                (25, 4, 0),
                (25, 4, 16),
                (26, 5, 32),
                (28, 6, 0),
                (30, 6, 0),
                (0, 4, 48),
                (1, 4, 16),
                (2, 5, 32),
                (3, 5, 32),
                (5, 5, 32),
                (6, 5, 32),
                (8, 5, 32),
                (9, 5, 32),
                (11, 5, 32),
                (12, 5, 32),
                (15, 6, 0),
                (17, 5, 32),
                (18, 5, 32),
                (20, 5, 32),
                (21, 5, 32),
                (23, 5, 32),
                (24, 5, 32),
                (35, 6, 0),
                (34, 6, 0),
                (33, 6, 0),
                (32, 6, 0),
            ],
        );
        check_states(
            &ML_TABLE,
            &MATCH_LENGTHS,
            &[
                (0, 6, 0),
                (1, 4, 0),
                (2, 5, 32),
                (3, 5, 0),
                (5, 5, 0),
                (6, 5, 0),
                (8, 5, 0),
                (10, 6, 0),
                (13, 6, 0),
                (16, 6, 0),
                (19, 6, 0),
                (22, 6, 0),
                (25, 6, 0),
                (28, 6, 0),
                (31, 6, 0),
                (33, 6, 0),
                (35, 6, 0),
                (37, 6, 0),
                (39, 6, 0),
                (41, 6, 0),
                (43, 6, 0),
                (45, 6, 0),
                (1, 4, 16),
                (2, 4, 0),
                (3, 5, 32),
                (4, 5, 0),
                (6, 5, 32),
                (7, 5, 0),
                (9, 6, 0),
                (12, 6, 0),
                (15, 6, 0),
                (18, 6, 0),
                (21, 6, 0),
                (24, 6, 0),
                (27, 6, 0),
                (30, 6, 0),
                (32, 6, 0),
                (34, 6, 0),
                (36, 6, 0),
                (38, 6, 0),
                (40, 6, 0),
                (42, 6, 0),
                (44, 6, 0),
                (1, 4, 32),
                (1, 4, 48),
                (2, 4, 16),
                (4, 5, 32),
                (5, 5, 32),
                (7, 5, 32),
                (8, 5, 32),
                (11, 6, 0),
                (14, 6, 0),
                (17, 6, 0),
                (20, 6, 0),
                (23, 6, 0),
                (26, 6, 0),
                (29, 6, 0),
                (52, 6, 0),
                (51, 6, 0),
                (50, 6, 0),
                (49, 6, 0),
                (48, 6, 0),
                (47, 6, 0),
                (46, 6, 0),
            ],
        );
        check_states(
            &OF_TABLE,
            &OFFSETS,
            &[
                (0, 5, 0),
                (6, 4, 0),
                (9, 5, 0),
                (15, 5, 0),
                (21, 5, 0),
                (3, 5, 0),
                (7, 4, 0),
                (12, 5, 0),
                (18, 5, 0),
                (23, 5, 0),
                (5, 5, 0),
                (8, 4, 0),
                (14, 5, 0),
                (20, 5, 0),
                (2, 5, 0),
                (7, 4, 16),
                (11, 5, 0),
                (17, 5, 0),
                (22, 5, 0),
                (4, 5, 0),
                (8, 4, 16),
                (13, 5, 0),
                (19, 5, 0),
                (1, 5, 0),
                (6, 4, 16),
                (10, 5, 0),
                (16, 5, 0),
                (28, 5, 0),
                (27, 5, 0),
                (26, 5, 0),
                (25, 5, 0),
                (24, 5, 0),
            ],
        );
    }

    #[test]
    fn the_example_of_the_rfc() {
        // A log of 5 and the counts 1, 1, ..: 32 symbols with one state
        // each, except that the alphabet of offsets has just as many.
        let mut bits = Vec::new();
        let mut push = |value: u32, width: u32| {
            for bit in 0..width {
                bits.push(value >> bit & 1);
            }
        };
        push(0, 4);
        let mut left = 33_u32;
        while left > 1 {
            // The value 2 is a count of 1.
            let width = 32 - left.leading_zeros();
            let short = (1 << width) - 1 - left;
            push(2, if 2 < short { width - 1 } else { width });
            left -= 1;
        }
        let mut bytes: Vec<u8> = bits
            .chunks(8)
            .map(|byte| byte.iter().rev().fold(0, |all, &bit| all << 1 | bit as u8))
            .collect();
        let mut table = Table::<OFFSET_STATES>::new();
        assert_eq!(table.read(&bytes, &OFFSETS), Ok(bytes.len()));
        assert_eq!(table.log, 5);
        check(&table);
        assert!(table.cells[..32].iter().all(|cell| cell.bits() == 5));
        // One byte less is not enough.
        bytes.pop();
        assert_eq!(table.read(&bytes, &OFFSETS), Err(FormatError::Distribution));
    }

    #[test]
    fn descriptions_must_fit_the_alphabet() {
        let mut table = Table::<OFFSET_STATES>::new();
        // A log of 9 for offsets.
        assert_eq!(table.read(&[4], &OFFSETS), Err(FormatError::Distribution));
        assert_eq!(table.read(&[], &OFFSETS), Err(FormatError::Distribution));
        // Zeros for more symbols than there are.
        let zeros = [0x10, 0xfe, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
        assert_eq!(table.read(&zeros, &OFFSETS), Err(FormatError::Distribution));
        assert_eq!(table.repeat(32, &OFFSETS), Err(FormatError::Sequences));
        assert_eq!(table.repeat(31, &OFFSETS), Ok(()));
        assert_eq!(table.cell(0), Cell::new(1 << 31, 0, 0, 31));
    }
}
