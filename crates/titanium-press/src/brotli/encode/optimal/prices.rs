//! What literals, lengths and distances cost, in fractions of a bit.
//!
//! The first prices are a guess from the bytes of the segment. The next
//! ones come from the symbols of the commands so far: how often each occurs
//! in the region of a position and in the whole segment, for literals also
//! behind the same two bytes, for distances also behind a copy of the same
//! length. The writer codes them in about this way.

use alloc::vec;
use alloc::vec::Vec;

use super::super::super::codes::{
    COMMAND_SYMBOLS, COPY, INSERT, command_symbol, copy_code, insert_code, repeats_distance,
};
use super::super::super::context;
use super::super::command::{Command, SHORT_CODES};
use super::Segment;

/// The binary digits of a price behind the point.
const FRACTION: u32 = 6;
/// The price of a bit. A segment of 1 MiB costs far less than 2^30.
pub(super) const BIT: u32 = 1 << FRACTION;
/// No code is longer than this many bits.
const LONGEST_CODE: u32 = 15 * BIT;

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
fn log2(n: u32) -> u32 {
    let shift = (32 - n.leading_zeros()).saturating_sub(10);
    u32::from(LOG2[(n >> shift) as usize]) + (shift << FRACTION)
}

/// The number of distance symbols without direct codes and postfix bits.
const ORDINARY_SYMBOLS: usize = 64;
/// Price prefix references in the same units with two more high bits.
/// Only the writer picks the postfix that keeps extra bits within 24.
const DISTANCE_SYMBOLS: usize = ORDINARY_SYMBOLS + 4;

/// The symbol of a distance code.
#[inline]
pub(super) fn distance_symbol(code: u32) -> usize {
    if code < SHORT_CODES {
        return code as usize;
    }
    let distance = code - SHORT_CODES + 4;
    let bits = distance.ilog2() - 1;
    (SHORT_CODES + 2 * (bits - 1) + ((distance >> bits) & 1)) as usize
}

/// The number of extra bits of a distance symbol.
fn distance_bits(symbol: usize) -> u32 {
    (symbol as u32)
        .checked_sub(SHORT_CODES)
        .map_or(0, |symbol| symbol / 2 + 1)
}

/// The binary logarithm of the bytes of a region.
const REGION_BITS: u32 = 15;

/// How often each symbol occurs.
#[derive(Clone)]
struct Counts {
    literals: [u32; 256],
    commands: [u32; COMMAND_SYMBOLS],
    distances: [[u32; DISTANCE_SYMBOLS]; context::DISTANCE_CONTEXTS],
}

impl Counts {
    const NONE: Self = Self {
        literals: [0; 256],
        commands: [0; COMMAND_SYMBOLS],
        distances: [[0; DISTANCE_SYMBOLS]; context::DISTANCE_CONTEXTS],
    };

    fn add(&mut self, other: &Self) {
        let pairs = |a: &mut [u32], b: &[u32]| {
            for (a, b) in a.iter_mut().zip(b) {
                *a += b;
            }
        };
        pairs(&mut self.literals, &other.literals);
        pairs(&mut self.commands, &other.commands);
        pairs(
            self.distances.as_flattened_mut(),
            other.distances.as_flattened(),
        );
    }
}

/// The literals behind each context.
type Contexts = Vec<[u32; 256]>;

/// The context modes that are considered: text and numbers.
const MODES: [usize; 2] = [2, 3];

/// The context ID of a literal behind two bytes, the last one first.
#[inline(always)]
fn literal_context(mode: usize, before: [u8; 2]) -> usize {
    let [last, second] = &context::LITERAL[mode];
    usize::from(last[usize::from(before[0])] | second[usize::from(before[1])])
}

/// The symbols of the commands for a segment.
struct Statistics {
    regions: Vec<Counts>,
    /// The context mode, and the literals behind each of its contexts.
    mode: usize,
    contexts: Contexts,
}

impl Statistics {
    fn new(segment: &Segment<'_>, commands: &[Command]) -> Self {
        let bytes = segment.bytes();
        let regions = (bytes.len() >> REGION_BITS) + 1;
        let mut regions = vec![Counts::NONE; regions];
        let mut contexts = MODES.map(|_| vec![[0; 256]; context::LITERAL_CONTEXTS]);
        let mut at = 0;
        for command in commands {
            let mut before = segment.last_two(at);
            let copy = at + command.insert as usize;
            for (i, &byte) in (at..copy).zip(&bytes[at..copy]) {
                regions[i >> REGION_BITS].literals[usize::from(byte)] += 1;
                for (&mode, contexts) in MODES.iter().zip(&mut contexts) {
                    contexts[literal_context(mode, before)][usize::from(byte)] += 1;
                }
                before = [byte, before[0]];
            }
            if command.copy != 0 {
                regions[at >> REGION_BITS].count(command);
            }
            at = copy + command.output as usize;
        }
        let [text, numbers] = contexts;
        let (mode, contexts) = if entropy(&text) <= entropy(&numbers) {
            (MODES[0], text)
        } else {
            (MODES[1], numbers)
        };
        Self {
            regions,
            mode,
            contexts,
        }
    }
}

impl Counts {
    fn count(&mut self, command: &Command) {
        let symbol = command_symbol(
            insert_code(command.insert),
            copy_code(command.copy),
            command.distance == 0,
        );
        self.commands[symbol] += 1;
        if !repeats_distance(symbol) {
            let context = context::distance(command.copy);
            self.distances[context][distance_symbol(command.distance)] += 1;
        }
    }
}

/// Most contexts of a short segment have no literals.
fn is_empty(counts: &[u32; 256]) -> bool {
    *counts == [0; 256]
}

/// The price of all literals with a code for each context.
fn entropy(contexts: &Contexts) -> u64 {
    let entropy = |counts: &[u32; 256]| {
        let total = log2(counts.iter().sum());
        let price = |&count: &u32| u64::from(count) * u64::from(total - log2(count));
        counts.iter().map(price).sum::<u64>()
    };
    contexts
        .iter()
        .filter(|counts| !is_empty(counts))
        .map(entropy)
        .sum()
}

/// The prices of the commands that start in a region.
pub(super) struct Table {
    /// The price of a command by insert and copy code, with the extra bits
    /// of both, if a distance follows.
    pub(super) commands: [[[u32; 8]; 3]; 24],
    /// The same if the command repeats the last distance. Only the copy
    /// codes below 16 can.
    pub(super) repeats: [[[u32; 8]; 3]; 8],
    /// The price of a distance symbol with its extra bits, by context.
    pub(super) distances: [[u32; DISTANCE_SYMBOLS]; context::DISTANCE_CONTEXTS],
    /// The lowest price of a command without its extra bits.
    pub(super) lowest: u32,
}

impl Table {
    /// Takes the price of each command symbol and of each distance symbol
    /// in a context, without extra bits.
    fn new(command: impl Fn(usize) -> u32, distance: impl Fn(usize, usize) -> u32) -> Self {
        let mut table = Self {
            commands: [[[0; 8]; 3]; 24],
            repeats: [[[u32::MAX / 2; 8]; 3]; 8],
            distances: [[0; DISTANCE_SYMBOLS]; context::DISTANCE_CONTEXTS],
            lowest: (0..COMMAND_SYMBOLS).map(&command).min().unwrap_or(0),
        };
        let price = |insert: usize, copy: usize, repeat: bool| {
            let extra = u32::from(INSERT[insert].extra + COPY[copy].extra);
            command(command_symbol(insert, copy, repeat)) + extra * BIT
        };
        for (insert, row) in table.commands.iter_mut().enumerate() {
            for (copy, entry) in row.as_flattened_mut().iter_mut().enumerate() {
                *entry = price(insert, copy, false);
            }
        }
        for (insert, row) in table.repeats.iter_mut().enumerate() {
            for (copy, entry) in row[..2].as_flattened_mut().iter_mut().enumerate() {
                *entry = price(insert, copy, true);
            }
        }
        for (context, row) in table.distances.iter_mut().enumerate() {
            for (symbol, entry) in row.iter_mut().enumerate() {
                *entry = distance(context, symbol) + distance_bits(symbol) * BIT;
            }
        }
        table
    }
}

/// The prices for a segment.
#[derive(Default)]
pub(super) struct Prices {
    /// The price of all literals in front of each position.
    pub(super) literals: Vec<u32>,
    /// The prices of commands in each region, or one for all of them.
    tables: Vec<Table>,
}

/// How much a symbol in the region counts, and one anywhere.
const NEAR: u32 = 4;
const ANYWHERE: u32 = 1;
const BOTH: u32 = NEAR + ANYWHERE;
/// How many literals of the segment count in each context.
const PRIOR: u64 = 32;
/// How much more a distance counts in its own context than in the others.
const IN_CONTEXT: u32 = 4;

impl Prices {
    /// The prices of commands at a position of the segment.
    #[inline(always)]
    pub(super) fn table(&self, i: usize) -> &Table {
        &self.tables[(i >> REGION_BITS).min(self.tables.len() - 1)]
    }

    /// Guesses the prices: literals by the bytes around them, low symbols
    /// cheaper than high ones.
    pub(super) fn guess(&mut self, segment: &Segment<'_>) {
        self.guess_literals(segment.bytes());
        self.tables.clear();
        self.tables.push(Table::new(
            |symbol| log2(11 + symbol as u32),
            |_, symbol| log2(20 + symbol as u32),
        ));
    }

    fn guess_literals(&mut self, bytes: &[u8]) {
        const HALF: usize = 2000;
        let mut counts = [0_u32; 256];
        let first = &bytes[..bytes.len().min(HALF)];
        for &byte in first {
            counts[usize::from(byte)] += 1;
        }
        let mut total = first.len() as u32;
        let price = |(i, &byte): (usize, &u8)| {
            if let Some(&new) = bytes.get(i + HALF) {
                counts[usize::from(new)] += 1;
                total += 1;
            }
            if i >= HALF {
                counts[usize::from(bytes[i - HALF])] -= 1;
                total -= 1;
            }
            let price = log2(total) - log2(counts[usize::from(byte)]);
            // Often a code has more than the ideal bits.
            if price < BIT {
                (price + BIT) / 2
            } else {
                price
            }
        };
        self.set_literals(bytes.iter().enumerate().map(price));
    }

    fn set_literals(&mut self, prices: impl Iterator<Item = u32>) {
        self.literals.clear();
        self.literals.push(0);
        let mut sum = 0;
        self.literals.extend(prices.map(|price| {
            sum += price;
            sum
        }));
    }

    /// Learns the prices from some commands for the segment.
    pub(super) fn learn(&mut self, segment: &Segment<'_>, commands: &[Command]) {
        let statistics = Statistics::new(segment, commands);
        let mut all = Counts::NONE;
        for region in &statistics.regions {
            all.add(region);
        }
        self.tables.clear();
        self.tables.extend(
            statistics
                .regions
                .iter()
                .map(|near| learn_table(near, &all)),
        );
        self.learn_literals(segment, &statistics, &all);
    }

    fn learn_literals(&mut self, segment: &Segment<'_>, statistics: &Statistics, all: &Counts) {
        let near: Vec<_> = statistics
            .regions
            .iter()
            .map(|near| symbol_prices(&mix(&near.literals, &all.literals), 0))
            .collect();
        let anywhere = symbol_prices(&all.literals, 0);
        let total = u64::from(all.literals.iter().sum::<u32>().max(1));
        let in_context = |counts: &[u32; 256]| {
            let mut mixed = [0; 256];
            for (i, mixed) in mixed.iter_mut().enumerate() {
                let prior = u64::from(all.literals[i]) * PRIOR * 256 / total;
                *mixed = counts[i] * 256 + prior as u32;
            }
            let total = log2(mixed.iter().sum());
            mixed.map(|count| (total - log2(count)).min(LONGEST_CODE))
        };
        let unused = in_context(&[0; 256]);
        let contexts: Vec<_> = statistics
            .contexts
            .iter()
            .map(|counts| {
                if is_empty(counts) {
                    unused
                } else {
                    in_context(counts)
                }
            })
            .collect();
        let mode = statistics.mode;
        let mut before = segment.last_two(0);
        // Both what is near and the context change the price.
        let price = |(i, &byte): (usize, &u8)| {
            let context = &contexts[literal_context(mode, before)];
            before = [byte, before[0]];
            let byte = usize::from(byte);
            (context[byte] + near[i >> REGION_BITS][byte])
                .saturating_sub(anywhere[byte])
                .clamp(BIT, LONGEST_CODE)
        };
        self.set_literals(segment.bytes().iter().enumerate().map(price));
    }
}

fn learn_table(near: &Counts, all: &Counts) -> Table {
    let commands = symbol_prices(&mix(&near.commands, &all.commands), BOTH);
    let mut distances = [[0; DISTANCE_SYMBOLS]; context::DISTANCE_CONTEXTS];
    let mut sums = [0; DISTANCE_SYMBOLS];
    for (mixed, (near, all)) in distances
        .iter_mut()
        .zip(near.distances.iter().zip(&all.distances))
    {
        *mixed = mix(near, all);
        for (sum, mixed) in sums.iter_mut().zip(mixed) {
            *sum += *mixed;
        }
    }
    let distances = distances.map(|mut counts| {
        for (count, sum) in counts.iter_mut().zip(&sums) {
            *count = *count * IN_CONTEXT + sum;
        }
        // Keep prices for ordinary streams unchanged, including the
        // assumed cost of an absent symbol.
        let ordinary = counts[ORDINARY_SYMBOLS..].iter().all(|&n| n == 0);
        prices_for(
            &counts,
            BOTH,
            if ordinary {
                ORDINARY_SYMBOLS
            } else {
                DISTANCE_SYMBOLS
            },
        )
    });
    Table::new(
        |symbol| commands[symbol],
        |context, symbol| distances[context][symbol],
    )
}

/// How much each symbol counts.
fn mix<const N: usize>(near: &[u32; N], all: &[u32; N]) -> [u32; N] {
    let mut mixed = [0; N];
    for (mixed, (near, all)) in mixed.iter_mut().zip(near.iter().zip(all)) {
        *mixed = near * NEAR + all * ANYWHERE;
    }
    mixed
}

/// The prices of symbols that count so much. One that does not occur costs
/// more than a code for it would, in a code where each such symbol counts
/// `missing`.
fn symbol_prices<const N: usize>(counts: &[u32; N], missing: u32) -> [u32; N] {
    prices_for(counts, missing, N)
}

fn prices_for<const N: usize>(counts: &[u32; N], missing: u32, symbols: usize) -> [u32; N] {
    let total: u32 = counts.iter().sum();
    let absent = counts[..symbols]
        .iter()
        .filter(|&&count| count == 0)
        .count() as u32;
    let rare = log2(total + absent * missing) + 2 * BIT - log2(missing);
    let total = log2(total);
    counts.map(|count| {
        if count == 0 {
            rare
        } else {
            (total - log2(count)).max(BIT)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logarithms_are_exact_to_a_step_and_never_fall() {
        for bits in 0..32 {
            assert_eq!(log2(1 << bits), bits * BIT);
        }
        // 64 * log2(3) = 101.4 and 64 * log2(1000) = 637.8
        assert_eq!((log2(3), log2(1000)), (101, 638));
        assert!((1..5000).all(|n| log2(n) <= log2(n + 1)));
    }

    #[test]
    fn a_symbol_costs_less_the_more_often_it_occurs() {
        let prices = symbol_prices(&[8, 0, 4, 4, 0, 0, 0, 0], 1);
        assert_eq!(prices[0], BIT);
        assert_eq!(prices[2..4], [2 * BIT; 2]);
        assert!(prices[1] > 4 * BIT);
    }

    #[test]
    fn distance_symbols_have_their_extra_bits() {
        // RFC 7932 section 4: without direct codes and postfix bits.
        let first = |symbol: usize| (16..).find(|&code| distance_symbol(code) == symbol);
        assert_eq!(first(16), Some(16));
        for symbol in 16..40 {
            let (from, to) = (first(symbol).unwrap(), first(symbol + 1).unwrap());
            assert_eq!(to - from, 1 << distance_bits(symbol));
        }
    }
}
