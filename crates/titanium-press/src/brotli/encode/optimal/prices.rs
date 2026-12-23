//! What literals, lengths and distances cost, in fractions of a bit.

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use super::super::super::codes::{
    COMMAND_SYMBOLS, COPY, INSERT, command_symbol, copy_code, insert_code,
};
use super::super::command::{Command, SHORT_CODES};

/// The binary digits of a price behind the point.
const FRACTION: u32 = 6;
/// The price of a bit.
pub(super) const BIT: u32 = 1 << FRACTION;

/// The binary logarithms of the numbers below 1024 as prices.
static LOG2: [u16; 1024] = {
    let mut table = [0; 1024];
    let mut n = 1_u64;
    while n < 1024 {
        let exponent = n.ilog2();
        // The mantissa with 32 binary digits behind the point. Each square
        // gives one more digit of its logarithm.
        let mut x = n << (32 - exponent);
        let mut log = exponent as u64;
        let mut digit = 0;
        while digit <= FRACTION {
            x = ((x as u128 * x as u128) >> 32) as u64;
            log <<= 1;
            if x >> 33 != 0 {
                log |= 1;
                x >>= 1;
            }
            digit += 1;
        }
        table[n as usize] = log.div_ceil(2) as u16;
        n += 1;
    }
    table
};

/// The binary logarithm of `n` as a price, 0 for 0.
#[inline]
pub(super) fn log2(n: u32) -> u32 {
    let shift = (32 - n.leading_zeros()).saturating_sub(10);
    u32::from(LOG2[(n >> shift) as usize]) + (shift << FRACTION)
}

/// The most distance symbols.
pub(super) const DISTANCE_SYMBOLS: usize = 64;

/// The symbol of a distance code and the number of its extra bits.
#[inline]
pub(super) fn distance_symbol(code: u32) -> (usize, u32) {
    if code < SHORT_CODES {
        return (code as usize, 0);
    }
    let distance = code - SHORT_CODES + 4;
    let bits = distance.ilog2() - 1;
    let symbol = SHORT_CODES + 2 * (bits - 1) + ((distance >> bits) & 1);
    (symbol as usize, bits)
}

/// How often each symbol occurs in some commands.
#[derive(Clone)]
pub(super) struct Counts {
    pub(super) literals: [u32; 256],
    pub(super) commands: [u32; COMMAND_SYMBOLS],
    pub(super) distances: [u32; DISTANCE_SYMBOLS],
}

impl Counts {
    /// The counts of `commands` that make `data`.
    pub(super) fn new(data: &[u8], commands: &[Command]) -> Self {
        let mut counts = Self {
            literals: [0; 256],
            commands: [0; COMMAND_SYMBOLS],
            distances: [0; DISTANCE_SYMBOLS],
        };
        let mut at = 0;
        for command in commands {
            for &byte in &data[at..at + command.insert as usize] {
                counts.literals[usize::from(byte)] += 1;
            }
            at += (command.insert + command.output) as usize;
            if command.copy == 0 {
                continue;
            }
            let symbol = command_symbol(
                insert_code(command.insert),
                copy_code(command.copy),
                command.distance == 0,
            );
            counts.commands[symbol] += 1;
            if symbol >= 128 {
                counts.distances[distance_symbol(command.distance).0] += 1;
            }
        }
        counts
    }
}

pub(super) struct Prices {
    /// The price of the literals in front of each position of the segment.
    pub(super) literals: Vec<u32>,
    /// The price of a command by insert and copy code, with the extra bits
    /// of both, if a distance follows.
    pub(super) commands: Box<[[u32; 24]; 24]>,
    /// The same if the command repeats the last distance.
    pub(super) repeats: Box<[[u32; 16]; 8]>,
    /// The price of a distance symbol with its extra bits.
    pub(super) distances: [u32; DISTANCE_SYMBOLS],
    /// The lowest price of a command.
    pub(super) lowest: u32,
}

impl Prices {
    pub(super) fn new() -> Self {
        Self {
            literals: Vec::new(),
            commands: Box::new([[0; 24]; 24]),
            repeats: Box::new([[0; 16]; 8]),
            distances: [0; DISTANCE_SYMBOLS],
            lowest: 0,
        }
    }

    /// Guesses the prices from the bytes of a segment.
    pub(super) fn guess(&mut self, data: &[u8]) {
        self.literals_near(data);
        self.set_commands(|symbol| log2(11 + symbol as u32));
        self.set_distances(|symbol| log2(20 + symbol as u32));
    }

    /// Takes the prices from the counts of some commands for the segment.
    pub(super) fn learn(&mut self, data: &[u8], counts: &Counts) {
        let literals = symbol_prices(&counts.literals, false);
        self.literals.clear();
        self.literals.reserve(data.len() + 1);
        let mut sum = 0;
        self.literals.push(0);
        self.literals.extend(data.iter().map(|&byte| {
            sum += literals[usize::from(byte)];
            sum
        }));
        let commands = symbol_prices(&counts.commands, true);
        self.set_commands(|symbol| commands[symbol]);
        let distances = symbol_prices(&counts.distances, true);
        self.set_distances(|symbol| distances[symbol]);
    }

    fn set_commands(&mut self, price: impl Fn(usize) -> u32) {
        let extra = |insert: usize, copy: usize| {
            u32::from(INSERT[insert].extra + COPY[copy].extra) << FRACTION
        };
        for (insert, row) in self.commands.iter_mut().enumerate() {
            for (copy, entry) in row.iter_mut().enumerate() {
                *entry = price(command_symbol(insert, copy, false)) + extra(insert, copy);
            }
        }
        for (insert, row) in self.repeats.iter_mut().enumerate() {
            for (copy, entry) in row.iter_mut().enumerate() {
                *entry = price(command_symbol(insert, copy, true)) + extra(insert, copy);
            }
        }
        self.lowest = (0..COMMAND_SYMBOLS).map(price).min().unwrap_or(0);
    }

    fn set_distances(&mut self, price: impl Fn(usize) -> u32) {
        for (symbol, entry) in self.distances.iter_mut().enumerate() {
            let extra = (symbol as u32).saturating_sub(SHORT_CODES) / 2
                + u32::from(symbol as u32 >= SHORT_CODES);
            *entry = price(symbol) + (extra << FRACTION);
        }
    }

    /// Literals by the entropy of the bytes around them.
    fn literals_near(&mut self, data: &[u8]) {
        const HALF: usize = 2000;
        let mut counts = vec![0_u32; 256];
        let mut total = data.len().min(HALF) as u32;
        for &byte in &data[..total as usize] {
            counts[usize::from(byte)] += 1;
        }
        self.literals.clear();
        self.literals.reserve(data.len() + 1);
        self.literals.push(0);
        let mut sum = 0;
        for (i, &byte) in data.iter().enumerate() {
            if let Some(&new) = data.get(i + HALF) {
                counts[usize::from(new)] += 1;
                total += 1;
            }
            if i >= HALF {
                counts[usize::from(data[i - HALF])] -= 1;
                total -= 1;
            }
            let price = log2(total) - log2(counts[usize::from(byte)].max(1)) + 2;
            sum += if price < BIT {
                (price + BIT) / 2
            } else {
                price
            };
            self.literals.push(sum);
        }
    }
}

/// The prices of symbols that occur so often. With `rare`, a symbol that
/// does not occur costs more, the more there are.
fn symbol_prices<const N: usize>(counts: &[u32; N], rare: bool) -> [u32; N] {
    let total: u32 = counts.iter().sum();
    let missing = if rare {
        counts.iter().filter(|&&count| count == 0).count() as u32
    } else {
        0
    };
    let all = log2(total);
    let none = log2(total + missing) + 2 * BIT;
    counts.map(|count| {
        if count == 0 {
            none
        } else {
            (all - log2(count)).max(BIT)
        }
    })
}
