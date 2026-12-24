//! Finite State Entropy (RFC 8878 section 4.1): the distribution of a
//! block's codes, its description and the tables that encode with it.
//!
//! A distribution shares the `1 << log` cells of a table out among the
//! symbols. A symbol with `n` cells takes `log - log2(n)` bits on average,
//! so these prices tell the size of a stream before it is written.

use super::bits::Sink;

/// The least accuracy log that a description can state.
pub(super) const LOG_MIN: u32 = 5;
/// The largest accuracy log of all tables.
pub(super) const LOG_MAX: u32 = 9;
/// The cells of the largest table.
const CELLS: usize = 1 << LOG_MAX;
/// The room for symbols, which is more than any alphabet has. It is a
/// power of two, so that a masked index needs no bounds check.
pub(super) const SYMBOLS: usize = 64;
/// More than the bytes of any description, which has at most 12 bits for
/// each of 53 symbols, and [`Sink::MARGIN`].
pub(super) const DESCRIPTION_MAX: usize = 96;
/// Prices are in units of `1 / (1 << PRICE_BITS)` bits.
pub(super) const PRICE_BITS: u32 = 12;

/// The binary logarithm of `x`, which is not 0, in units of
/// `1 / (1 << 24)`.
const fn log2(x: u32) -> u32 {
    let whole = 31 - x.leading_zeros();
    // The mantissa, from 1 to 2, in units of `1 / (1 << 31)`. Each
    // squaring gives one more bit of its logarithm.
    let mut mantissa = (x as u64) << (31 - whole);
    let mut log = whole;
    let mut bit = 0;
    while bit < 24 {
        mantissa = (mantissa * mantissa) >> 31;
        let two = (mantissa >> 32) as u32;
        mantissa >>= two;
        log = log << 1 | two;
        bit += 1;
    }
    log
}

/// The logarithms of the numbers of cells.
static LOG2: [u32; CELLS + 1] = {
    let mut table = [0; CELLS + 1];
    let mut n = 1;
    while n <= CELLS {
        table[n] = log2(n as u32);
        n += 1;
    }
    table
};

/// What a symbol that occurs `count` times saves with one more than
/// `cells` cells.
#[inline(always)]
fn gain(count: u32, cells: i16) -> u64 {
    let cells = cells as usize % CELLS;
    u64::from(count) * u64::from(LOG2[cells + 1] - LOG2[cells])
}

/// How the cells of a table are shared out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Distribution {
    /// The accuracy log: there are `1 << log` cells.
    log: u32,
    /// The number of symbols up to the last one that has a cell.
    symbols: usize,
    /// The cells of each symbol. -1 is a probability of less than 1, which
    /// gets one cell too.
    cells: [i16; SYMBOLS],
}

impl Distribution {
    /// A distribution that the format defines.
    pub(super) const fn predefined<const N: usize>(cells: &[i16; N], log: u32) -> Self {
        let mut all = [0; SYMBOLS];
        let mut i = 0;
        while i < N {
            all[i] = cells[i];
            i += 1;
        }
        Self {
            log,
            symbols: N,
            cells: all,
        }
    }

    /// The distribution over `1 << log` cells with which the symbols
    /// counted in `counts`, `total` of them, take the fewest bits.
    ///
    /// At least two symbols occur, and not more than there are cells.
    /// `total` is at most `1 << 16`, so that prices fit in 32 bits.
    pub(super) fn new(counts: &[u32; SYMBOLS], total: u32, log: u32) -> Self {
        debug_assert!((LOG_MIN..=LOG_MAX).contains(&log) && total <= 1 << 16);
        let mut used = [0u8; SYMBOLS];
        let mut n = 0;
        let mut cells = [0i16; SYMBOLS];
        // Round the share of each symbol, but give it one cell at least.
        let scale = (1u64 << (32 + log)) / u64::from(total);
        let mut left = 1i32 << log;
        for (symbol, &count) in counts.iter().enumerate() {
            if count != 0 {
                let share = (u64::from(count) * scale + (1 << 31)) >> 32;
                cells[symbol] = share.max(1) as i16;
                left -= i32::from(cells[symbol]);
                used[n] = symbol as u8;
                n += 1;
            }
        }
        debug_assert!(n >= 2 && n <= 1 << log);
        let used = &used[..n];
        // Then move single cells from where they cost the least to where
        // they save the most. When no move gains anything, no other
        // distribution is better, because each further cell of a symbol
        // saves less than the one before it.
        loop {
            let (mut most, mut to) = (0, 0);
            let (mut least, mut from) = (u64::MAX, 0);
            for &symbol in used {
                let symbol = usize::from(symbol) % SYMBOLS;
                let (count, cells) = (counts[symbol], cells[symbol]);
                let more = gain(count, cells);
                if more > most {
                    (most, to) = (more, symbol);
                }
                if cells > 1 {
                    let less = gain(count, cells - 1);
                    if less < least {
                        (least, from) = (less, symbol);
                    }
                }
            }
            if left == 0 && most <= least {
                break;
            }
            if left <= 0 {
                cells[from] -= 1;
                left += 1;
            }
            if left > 0 {
                cells[to] += 1;
                left -= 1;
            }
        }
        // A symbol that deserves less than its cell gets one at the end of
        // the table.
        for &symbol in used {
            let symbol = usize::from(symbol) % SYMBOLS;
            if cells[symbol] == 1 && u64::from(counts[symbol]) << log < u64::from(total) {
                cells[symbol] = -1;
            }
        }
        Self {
            log,
            symbols: used.last().map_or(0, |&last| usize::from(last) + 1),
            cells,
        }
    }

    /// The bits, in units of [`PRICE_BITS`], of the symbols counted in
    /// `counts`, which all have cells.
    pub(super) fn price(&self, counts: &[u32; SYMBOLS]) -> u32 {
        (counts.iter().zip(&self.cells))
            .map(|(&count, &cells)| count * price(self.log, cells))
            .sum()
    }

    /// The bits, in units of [`PRICE_BITS`], of a symbol that has cells.
    pub(super) fn price_of(&self, symbol: usize) -> u32 {
        price(self.log, self.cells[symbol % SYMBOLS])
    }

    /// Writes the description of the distribution (RFC 8878 section
    /// 4.1.1) and returns its length in bytes.
    pub(super) fn describe(&self, out: &mut [u8; DESCRIPTION_MAX]) -> usize {
        let mut sink = Sink::new(0);
        sink.add(u64::from(self.log - LOG_MIN), 4);
        // A value is at most `remaining`, and takes `bits` bits, or one
        // less if it is below what this leaves unused.
        let mut remaining = (1i32 << self.log) + 1;
        let mut bits = self.log + 1;
        let mut cells = self.cells[..self.symbols].iter();
        while let Some(&n) = cells.next() {
            let unused = (1 << bits) - 1 - remaining;
            let value = i32::from(n) + 1;
            let short = value < unused;
            let value = if value >> (bits - 1) == 0 {
                value
            } else {
                value + unused
            };
            sink.add(value as u64, bits - u32::from(short));
            remaining -= i32::from(n.abs());
            bits = 32 - remaining.leading_zeros();
            if n == 0 {
                // The number of zeros that follow, in digits up to 3.
                let rest = cells.as_slice();
                let run = rest.iter().take_while(|&&n| n == 0).count();
                cells = rest[run..].iter();
                for _ in 0..run / 3 {
                    sink.add(3, 2);
                    sink.flush(out);
                }
                sink.add((run % 3) as u64, 2);
            }
            sink.flush(out);
        }
        debug_assert!(remaining == 1);
        sink.finish(out)
    }
}

/// The bits of a symbol with `cells` cells, in units of [`PRICE_BITS`].
#[inline(always)]
const fn price(log: u32, cells: i16) -> u32 {
    (log << PRICE_BITS) - (LOG2[cells.unsigned_abs() as usize % (CELLS + 1)] >> (24 - PRICE_BITS))
}

/// How a symbol changes the state: `(state + bits) >> 16` low bits of it
/// are written, and `(state >> written) + place` is where the next state
/// stands in the table.
#[derive(Clone, Copy, Debug)]
struct Transform {
    bits: u32,
    place: u32,
}

/// A table that encodes symbols.
#[derive(Clone, Debug)]
pub(super) struct Table {
    log: u32,
    /// The symbols that have cells, as a bit set.
    symbols: u64,
    transforms: [Transform; SYMBOLS],
    /// The states, ordered by their symbols: the cell plus `1 << log`.
    states: [u16; CELLS],
    /// The price of each symbol, in units of [`PRICE_BITS`].
    prices: [u16; SYMBOLS],
}

impl Table {
    /// A table without symbols.
    pub(super) const EMPTY: Self = Self {
        log: 0,
        symbols: 0,
        transforms: [Transform { bits: 0, place: 0 }; SYMBOLS],
        states: [0; CELLS],
        prices: [0; SYMBOLS],
    };

    /// The table of a distribution.
    pub(super) const fn new(distribution: &Distribution) -> Self {
        let mut table = Self::EMPTY;
        table.build(distribution);
        table
    }

    /// Turns this into the table of one symbol, which takes no bits: there
    /// is a single cell.
    pub(super) fn build_single(&mut self, symbol: u8) {
        self.log = 0;
        self.symbols = 1 << symbol;
        self.states[0] = 1;
        let symbol = usize::from(symbol) % SYMBOLS;
        self.prices[symbol] = 0;
        self.transforms[symbol] = Transform {
            bits: 1u32.wrapping_neg(),
            place: 1u32.wrapping_neg(),
        };
    }

    /// Turns this into the table of a distribution (RFC 8878 section
    /// 4.1.1).
    pub(super) const fn build(&mut self, distribution: &Distribution) {
        let log = distribution.log;
        let size = 1 << log;
        self.log = log;
        self.symbols = 0;
        let mut cells = [0u8; CELLS];
        // The symbols of less than 1 take the last cells.
        let mut free = size;
        // Where the next state of each symbol goes.
        let mut places = [0u16; SYMBOLS];
        let mut place = 0;
        let mut symbol = 0;
        while symbol < distribution.symbols {
            let n = distribution.cells[symbol];
            if n < 0 {
                free -= 1;
                cells[free] = symbol as u8;
            }
            let n = n.unsigned_abs() as u32;
            if n != 0 {
                self.symbols |= 1 << symbol;
                self.prices[symbol] = price(log, n as i16) as u16;
                // A state from `n << most` on gives up `most` bits, and a
                // lower one a bit less.
                let most = log - (31 - n.leading_zeros());
                self.transforms[symbol] = Transform {
                    bits: (most << 16).wrapping_sub(n << most),
                    place: (place as u32).wrapping_sub(n),
                };
                places[symbol] = place;
                place += n as u16;
            }
            symbol += 1;
        }
        // The others are spread over the rest.
        let step = (size >> 1) + (size >> 3) + 3;
        let mut cell = 0;
        symbol = 0;
        while symbol < distribution.symbols {
            let mut n = distribution.cells[symbol];
            while n > 0 {
                cells[cell % CELLS] = symbol as u8;
                cell = (cell + step) % size;
                while cell >= free {
                    cell = (cell + step) % size;
                }
                n -= 1;
            }
            symbol += 1;
        }
        cell = 0;
        while cell < size {
            let symbol = cells[cell % CELLS] as usize % SYMBOLS;
            self.states[places[symbol] as usize % CELLS] = (size + cell) as u16;
            places[symbol] += 1;
            cell += 1;
        }
    }

    /// The accuracy log, which is the size of a state in bits.
    pub(super) const fn log(&self) -> u32 {
        self.log
    }

    /// Whether every symbol of a bit set has cells.
    pub(super) const fn has(&self, symbols: u64) -> bool {
        symbols & !self.symbols == 0
    }

    /// The bits, in units of [`PRICE_BITS`], of the symbols counted in
    /// `counts`, which all have cells.
    pub(super) fn price(&self, counts: &[u32; SYMBOLS]) -> u32 {
        (counts.iter().zip(&self.prices))
            .map(|(&count, &price)| count * u32::from(price))
            .sum()
    }

    /// The bits, in units of [`PRICE_BITS`], of a symbol that has cells.
    pub(super) fn price_of(&self, symbol: usize) -> u32 {
        u32::from(self.prices[symbol % SYMBOLS])
    }

    /// The first state of `symbol`, where a stream may start. Unlike some
    /// other states it takes at least one bit to leave.
    #[inline(always)]
    pub(super) fn start(&self, symbol: usize) -> u32 {
        let transform = self.transforms[symbol % SYMBOLS];
        let most = transform.bits.wrapping_add(0xffff) >> 16;
        let least = (most << 16).wrapping_sub(transform.bits);
        self.state(least >> most, transform)
    }

    /// Encodes `symbol`: writes the bits of `state` that have to go, at
    /// most [`Table::log`], and returns the next state.
    #[inline(always)]
    pub(super) fn encode(&self, sink: &mut Sink, state: u32, symbol: usize) -> u32 {
        let transform = self.transforms[symbol % SYMBOLS];
        let bits = state.wrapping_add(transform.bits) >> 16;
        let rest = sink.add(u64::from(state), bits) as u32;
        self.state(rest, transform)
    }

    /// Writes the last state, from which the decoder starts.
    pub(super) fn end(&self, sink: &mut Sink, state: u32) {
        sink.add(u64::from(state), self.log);
    }

    #[inline(always)]
    fn state(&self, rest: u32, transform: Transform) -> u32 {
        u32::from(self.states[rest.wrapping_add(transform.place) as usize % CELLS])
    }
}

#[cfg(test)]
mod tests;
