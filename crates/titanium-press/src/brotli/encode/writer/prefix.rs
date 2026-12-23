//! Prefix codes and their description in the stream (RFC 7932 section 3).

use alloc::vec::Vec;

use crate::brotli::codes::COMMAND_SYMBOLS;
use crate::deflate::encode::huffman::assign_lengths;

use super::bits::Bits;

/// The largest alphabet of a prefix code, that of the commands.
pub(super) const MAX_ALPHABET: usize = COMMAND_SYMBOLS;
/// The bits of the longest code.
pub(super) const MAX_CODE_BITS: u32 = 15;
/// The bits of the longest code of a code length.
const MAX_LENGTH_BITS: u8 = 5;

/// The symbols of the code for code lengths: the lengths 0 to 15, and two
/// that repeat.
const LENGTH_SYMBOLS: usize = 18;
/// Repeats the last code length other than 0, with 2 bits for the count.
const REPEAT_LAST: u8 = 16;
/// Repeats a length of 0, with 3 bits for the count.
const REPEAT_ZERO: u8 = 17;
/// The code length that [`REPEAT_LAST`] repeats at the start.
const FIRST_LAST: u8 = 8;

/// The order in which the lengths of the code for code lengths come.
const LENGTH_ORDER: [usize; LENGTH_SYMBOLS] =
    [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];
/// The code of each of these lengths and its number of bits.
const LENGTH_CODES: [(u8, u8); MAX_LENGTH_BITS as usize + 1] = [
    (0b00, 2),
    (0b0111, 4),
    (0b011, 3),
    (0b10, 2),
    (0b01, 2),
    (0b1111, 4),
];

/// Where the number of bits starts in a packed code, whose bits are below.
pub(super) const COUNT_SHIFT: u32 = 16;

/// The bits of a packed code and their number.
#[inline(always)]
pub(super) const fn unpack(code: u32) -> (u64, u32) {
    ((code & 0xffff) as u64, (code >> COUNT_SHIFT) & 0xf)
}

/// The extra bits of a symbol of the code for code lengths.
const fn repeat_bits(symbol: u8) -> u32 {
    match symbol {
        REPEAT_LAST => 2,
        REPEAT_ZERO => 3,
        _ => 0,
    }
}

/// Code lengths as the stream describes them in a complex prefix code.
#[derive(Clone, Debug, Default)]
struct Description {
    /// The symbols of the code for code lengths with their extra bits.
    tokens: Vec<(u8, u8)>,
    /// The lengths of the code for code lengths.
    lens: [u8; LENGTH_SYMBOLS],
    /// Whether only one symbol of that code occurs, which then has no bits.
    single: bool,
    /// The size of the description.
    bits: u64,
}

impl Description {
    /// Describes `lens`, whose last entry is not 0. `costs` are the bits
    /// that each symbol of the code for code lengths is assumed to take.
    fn build(&mut self, lens: &[u8], costs: &[u32; LENGTH_SYMBOLS]) {
        tokenize(lens, costs, &mut self.tokens);
        let mut counts = [0u32; LENGTH_SYMBOLS];
        for &(symbol, _) in &self.tokens {
            counts[usize::from(symbol)] += 1;
        }
        self.lens = [0; LENGTH_SYMBOLS];
        let mut keys = [0u64; LENGTH_SYMBOLS];
        let mut used = 0;
        for (symbol, &count) in counts.iter().enumerate() {
            if count != 0 {
                keys[used] = u64::from(count) << 16 | symbol as u64;
                used += 1;
            }
        }
        self.single = used == 1;
        if self.single {
            // Any length will do, and that of 3 is short to write.
            self.lens[(keys[0] & 0xffff) as usize] = 3;
        } else {
            let mut depths = [0; LENGTH_SYMBOLS];
            assign_lengths(
                &mut keys[..used],
                &mut depths[..used],
                MAX_LENGTH_BITS,
                &mut self.lens,
            );
        }
        let head: u32 = (self.order())
            .map(|&s| u32::from(LENGTH_CODES[usize::from(self.lens[s])].1))
            .sum();
        let body: u32 = (counts.iter().enumerate())
            .map(|(s, &count)| count * (self.token_bits(s) + repeat_bits(s as u8)))
            .sum();
        self.bits = u64::from(2 + head + body);
    }

    /// The bits that the code for code lengths has for a symbol.
    fn token_bits(&self, symbol: usize) -> u32 {
        if self.single {
            0
        } else {
            u32::from(self.lens[symbol])
        }
    }

    /// The number of lengths that are left out at the start.
    fn skipped(&self) -> usize {
        match self.lens {
            [_, 0, 0, 0, ..] => 3,
            [_, 0, 0, ..] => 2,
            _ => 0,
        }
    }

    /// The symbols whose length in the code for code lengths is written.
    fn order(&self) -> impl Iterator<Item = &'static usize> {
        // With a single one, the decoder has to see that no other follows.
        let last = LENGTH_ORDER.iter().rposition(|&s| self.lens[s] != 0);
        let end = if self.single {
            LENGTH_SYMBOLS
        } else {
            last.map_or(0, |i| i + 1)
        };
        LENGTH_ORDER[..end].iter().skip(self.skipped())
    }

    fn write(&self, out: &mut Bits) {
        out.put(self.skipped() as u64, 2);
        for &symbol in self.order() {
            let (code, bits) = LENGTH_CODES[usize::from(self.lens[symbol])];
            out.put(u64::from(code), u32::from(bits));
        }
        let mut codes = [0; LENGTH_SYMBOLS];
        if !self.single {
            pack_codes(&self.lens, &mut codes);
        }
        for &(symbol, extra) in &self.tokens {
            let (code, bits) = unpack(codes[usize::from(symbol)]);
            out.put(code | u64::from(extra) << bits, bits + repeat_bits(symbol));
        }
    }

    /// What each symbol of the code for code lengths takes now. One that
    /// did not occur would take a long code.
    fn costs(&self) -> [u32; LENGTH_SYMBOLS] {
        core::array::from_fn(|s| match self.lens[s] {
            0 => u32::from(MAX_LENGTH_BITS) + 1,
            len => u32::from(len),
        })
    }
}

/// Turns code lengths into symbols of the code for code lengths, choosing
/// for each run of equal lengths what costs least.
fn tokenize(lens: &[u8], costs: &[u32; LENGTH_SYMBOLS], tokens: &mut Vec<(u8, u8)>) {
    tokens.clear();
    let mut last = FIRST_LAST;
    let mut at = 0;
    while at < lens.len() {
        let len = lens[at];
        let mut run = lens[at..].iter().take_while(|&&l| l == len).count();
        at += run;
        if len == 0 {
            push_run(0, REPEAT_ZERO, run, costs, tokens);
            continue;
        }
        if len != last {
            tokens.push((len, 0));
            run -= 1;
            last = len;
        }
        push_run(len, REPEAT_LAST, run, costs, tokens);
    }
}

/// Appends `run` times the code length `len`: some of them on their own,
/// and the others through a row of `repeat` symbols.
///
/// Each symbol of such a row multiplies the count of the one before it, so
/// that their extra bits are digits, most significant first.
fn push_run(
    len: u8,
    repeat: u8,
    run: usize,
    costs: &[u32; LENGTH_SYMBOLS],
    tokens: &mut Vec<(u8, u8)>,
) {
    let bits = repeat_bits(repeat);
    let digit = costs[usize::from(repeat)] + bits;
    let repeated = row_length(run, costs[usize::from(len)], digit, bits);
    tokens.extend(core::iter::repeat_n((len, 0), run - repeated));
    let first = tokens.len();
    // A digit is one less than its value, except for the last one.
    let mut rest = repeated.checked_sub(3);
    while let Some(value) = rest {
        tokens.push((repeat, (value & ((1 << bits) - 1)) as u8));
        rest = (value >> bits).checked_sub(1);
    }
    tokens[first..].reverse();
}

/// How many of `run` equal code lengths a row of repeating symbols should
/// stand for: none, or 3 and more. A code length on its own takes `single`
/// bits, and a symbol of the row `digit` bits with its `bits` extra bits.
fn row_length(run: usize, single: u32, digit: u32, bits: u32) -> usize {
    if run < 3 {
        return 0;
    }
    let base = 1usize << bits;
    let mut best = (run as u32 * single, 0);
    // The most lengths that a row of this many symbols stands for.
    let (mut symbols, mut most) = (1, base + 2);
    loop {
        let repeated = run.min(most);
        let cost = symbols * digit + (run - repeated) as u32 * single;
        if cost < best.0 {
            best = (cost, repeated);
        }
        if repeated == run {
            return best.1;
        }
        symbols += 1;
        most = ((most - 2) << bits) + base + 2;
    }
}

/// The canonical codes of the code lengths `lens`, packed. A symbol
/// without a code gets 0.
fn pack_codes(lens: &[u8], codes: &mut [u32]) {
    let mut next = [0u32; MAX_CODE_BITS as usize + 1];
    for &len in lens {
        next[usize::from(len)] += 1;
    }
    next[0] = 0;
    let mut code = 0;
    for count in &mut next {
        let first = code;
        code = (code + *count) << 1;
        *count = first;
    }
    for (packed, &len) in codes.iter_mut().zip(lens) {
        let bits = u32::from(len);
        *packed = 0;
        if bits != 0 {
            let code = next[usize::from(len)];
            next[usize::from(len)] += 1;
            *packed = code.reverse_bits() >> (32 - bits) | bits << COUNT_SHIFT;
        }
    }
}

/// How much work goes into a code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Effort {
    /// The best code for the counts.
    Plain,
    /// Also codes for counts that were made more even, whose descriptions
    /// are shorter.
    Smooth,
}

/// How far a count may be from the mean of a run that it joins: the square
/// of the distance, in multiples of the mean.
const TOLERANCES: [u64; 2] = [1, 3];

/// A prefix code for counted symbols, with its description.
#[derive(Clone, Debug, Default)]
pub(super) struct PrefixCode {
    /// The code lengths. A code with one symbol has only 0.
    lens: Vec<u8>,
    /// The symbols of a simple code, in the order of the stream.
    simple: [u16; 4],
    /// The number of these symbols, 0 for a complex code.
    simple_count: usize,
    /// The bits of a symbol in the description of a simple code.
    symbol_width: u32,
    /// The description of a complex code.
    description: Description,
    /// The bits of the description.
    header_bits: u64,
    /// The bits of all the counted symbols.
    body_bits: u64,
    scratch: Scratch,
}

/// Memory for the construction of codes.
#[derive(Clone, Debug, Default)]
struct Scratch {
    keys: Vec<u64>,
    depths: Vec<u32>,
    lens: Vec<u8>,
    smoothed: Vec<u32>,
    /// The better description of the lengths and one more.
    descriptions: [Description; 2],
}

impl PrefixCode {
    /// Makes a code for symbols that occur `counts` times. The alphabet has
    /// as many symbols as there are counts, at most [`MAX_ALPHABET`], and
    /// the counts add up to less than 2^32.
    pub(super) fn build(&mut self, counts: &[u32], effort: Effort) {
        self.symbol_width = usize::BITS - (counts.len() - 1).leading_zeros();
        let used = self.scratch.lengths(counts);
        self.lens.clone_from(&self.scratch.lens);
        if used <= self.simple.len() {
            self.build_simple(counts, used);
            return;
        }
        self.simple_count = 0;
        let end = self.scratch.describe();
        core::mem::swap(&mut self.description, &mut self.scratch.descriptions[0]);
        self.header_bits = self.description.bits;
        self.body_bits = body_bits(counts, &self.lens);
        if effort == Effort::Plain {
            return;
        }
        for tolerance in TOLERANCES {
            smooth(&counts[..end], tolerance, &mut self.scratch.smoothed);
            let smoothed = core::mem::take(&mut self.scratch.smoothed);
            self.scratch.lengths(&smoothed);
            self.scratch.smoothed = smoothed;
            self.scratch.lens.resize(counts.len(), 0);
            self.scratch.describe();
            let header_bits = self.scratch.descriptions[0].bits;
            let body_bits = body_bits(counts, &self.scratch.lens);
            if header_bits + body_bits < self.header_bits + self.body_bits {
                core::mem::swap(&mut self.description, &mut self.scratch.descriptions[0]);
                self.lens.clone_from(&self.scratch.lens);
                self.header_bits = header_bits;
                self.body_bits = body_bits;
            }
        }
    }

    /// Describes a code of at most four symbols.
    fn build_simple(&mut self, counts: &[u32], used: usize) {
        let mut symbols = [(0, 0); 4];
        let all = self.lens.iter().zip(counts).enumerate();
        let coded = all.filter(|&(_, (_, &count))| count != 0);
        for (entry, (symbol, (&len, _))) in symbols.iter_mut().zip(coded) {
            *entry = (len, symbol as u16);
        }
        symbols[..used].sort_unstable();
        self.simple = symbols.map(|(_, symbol)| symbol);
        self.simple_count = used.max(1);
        let select = u64::from(used == 4);
        self.header_bits = 4 + u64::from(self.symbol_width) * self.simple_count as u64 + select;
        self.body_bits = body_bits(counts, &self.lens);
    }

    /// The bits of the description and of all the counted symbols.
    pub(super) const fn bits(&self) -> u64 {
        self.header_bits + self.body_bits
    }

    /// The bits of all the counted symbols.
    pub(super) const fn body_bits(&self) -> u64 {
        self.body_bits
    }

    /// Writes the description of the code.
    pub(super) fn write(&self, out: &mut Bits) {
        if self.simple_count == 0 {
            self.description.write(out);
            return;
        }
        out.put(1 | (self.simple_count as u64 - 1) << 2, 4);
        for &symbol in &self.simple[..self.simple_count] {
            out.put(u64::from(symbol), self.symbol_width);
        }
        if self.simple_count == 4 {
            let uneven = self.lens[usize::from(self.simple[0])] == 1;
            out.put(u64::from(uneven), 1);
        }
    }

    /// The packed codes of all symbols of the alphabet.
    pub(super) fn codes(&self, codes: &mut [u32]) {
        pack_codes(&self.lens, codes);
    }
}

impl Scratch {
    /// Computes the best code lengths for `counts` and returns the number of
    /// symbols that occur. Without two of them all lengths are 0.
    fn lengths(&mut self, counts: &[u32]) -> usize {
        self.lens.clear();
        self.lens.resize(counts.len(), 0);
        self.keys.clear();
        let used = counts.iter().enumerate().filter(|&(_, &count)| count != 0);
        self.keys
            .extend(used.map(|(symbol, &count)| u64::from(count) << 16 | symbol as u64));
        let used = self.keys.len();
        if used >= 2 {
            self.depths.clear();
            self.depths.resize(used, 0);
            assign_lengths(
                &mut self.keys,
                &mut self.depths,
                MAX_CODE_BITS as u8,
                &mut self.lens,
            );
        }
        used
    }

    /// Describes the code lengths, of which at least two are not 0, and
    /// returns how many there are up to the last that is not 0.
    fn describe(&mut self) -> usize {
        let end = self
            .lens
            .iter()
            .rposition(|&len| len != 0)
            .map_or(0, |i| i + 1);
        let lens = &self.lens[..end];
        let [best, other] = &mut self.descriptions;
        // The first costs are a guess, the next ones what came of it.
        best.build(lens, &[3; LENGTH_SYMBOLS]);
        other.build(lens, &best.costs());
        if other.bits < best.bits {
            core::mem::swap(best, other);
        }
        end
    }
}

/// The bits of symbols that occur `counts` times.
fn body_bits(counts: &[u32], lens: &[u8]) -> u64 {
    let bits = counts.iter().zip(lens);
    bits.map(|(&count, &len)| u64::from(count) * u64::from(len))
        .sum()
}

/// Replaces runs of similar counts by their mean, so that their codes have
/// the same length. A count of 0 may become 1 but not the other way round.
fn smooth(counts: &[u32], tolerance: u64, smoothed: &mut Vec<u32>) {
    /// Shorter runs save nothing in the description.
    const SHORTEST: usize = 4;
    smoothed.clear();
    while let Some(&first) = counts.get(smoothed.len()) {
        let start = smoothed.len();
        let mut sum = u64::from(first);
        let mut len = 1;
        for &count in &counts[start + 1..] {
            // |count - mean|^2 <= tolerance * mean, times the squared length.
            let distance = (u64::from(count) * len).abs_diff(sum);
            if distance * distance > tolerance * sum * len {
                break;
            }
            sum += u64::from(count);
            len += 1;
        }
        let len = len as usize;
        if len < SHORTEST || sum == 0 {
            smoothed.extend_from_slice(&counts[start..start + len]);
        } else {
            let mean = ((sum + len as u64 / 2) / len as u64).max(1);
            smoothed.extend(core::iter::repeat_n(mean as u32, len));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The code lengths that symbols of the code for code lengths stand for.
    fn expand(tokens: &[(u8, u8)]) -> Vec<u8> {
        let mut lens = Vec::new();
        let (mut last, mut before, mut count) = (FIRST_LAST, 0, 0);
        for &(symbol, extra) in tokens {
            let extra = usize::from(extra) + 3;
            let len = match symbol {
                REPEAT_LAST => last,
                REPEAT_ZERO => 0,
                len => {
                    last = if len == 0 { last } else { len };
                    len
                }
            };
            let old = if symbol == before { count } else { 0 };
            count = match symbol {
                REPEAT_LAST | REPEAT_ZERO if old != 0 => ((old - 2) << repeat_bits(symbol)) + extra,
                REPEAT_LAST | REPEAT_ZERO => extra,
                _ => 1,
            };
            let new = if count > 1 { count - old } else { 1 };
            lens.extend(core::iter::repeat_n(len, new));
            before = if symbol < REPEAT_LAST { 0 } else { symbol };
        }
        lens
    }

    #[test]
    fn runs_of_every_length_come_back() {
        let mut tokens = Vec::new();
        for run in 1..720 {
            for len in [0, 5, 8] {
                for cost in [1, 3, 6] {
                    let mut lens = vec![len; run];
                    lens.extend([4, 0, 0, 0, 4]);
                    lens.extend(vec![len; run]);
                    lens.push(1);
                    let mut costs = [3; LENGTH_SYMBOLS];
                    costs[usize::from(len)] = cost;
                    tokenize(&lens, &costs, &mut tokens);
                    assert_eq!(expand(&tokens), lens, "{run} times {len}: {tokens:?}");
                }
            }
        }
        // 8 is what the first repeat stands for.
        tokenize(&[8; 700], &[3; LENGTH_SYMBOLS], &mut tokens);
        assert!(tokens.iter().all(|&(symbol, _)| symbol == REPEAT_LAST));
        assert!(tokens.len() <= 5);
    }

    #[test]
    fn few_symbols_have_a_simple_code() {
        let mut code = PrefixCode::default();
        for (counts, bits) in [
            ([0, 0, 0, 0, 0, 0], 4 + 3),
            ([0, 9, 0, 0, 0, 0], 4 + 3),
            ([0, 9, 0, 1, 0, 0], 4 + 6 + 10),
            ([0, 1, 0, 1, 0, 5], 4 + 9 + 9),
            ([1, 1, 0, 1, 0, 5], 4 + 12 + 1 + 13),
            ([1, 1, 0, 1, 0, 1], 4 + 12 + 1 + 8),
        ] {
            code.build(&counts, Effort::Smooth);
            assert_eq!(code.bits(), bits, "{counts:?}");
            let mut out = Bits::default();
            code.write(&mut out);
            assert_eq!(out.len() + code.body_bits(), bits);
        }
    }

    #[test]
    fn equal_counts_have_a_short_description() {
        let mut code = PrefixCode::default();
        code.build(&[7; 256], Effort::Plain);
        // All lengths are 8, so there is only one kind of symbol: all but
        // the first three of the 18 lengths of the code for code lengths,
        // and the extra bits of a row of four symbols.
        assert_eq!(code.bits(), 2 + 2 * 15 + 4 * 2 + 256 * 7 * 8);
    }

    #[test]
    fn smoothing_only_saves_bits() {
        let mut state = 1u32;
        let (mut plain, mut smooth) = (PrefixCode::default(), PrefixCode::default());
        for round in 0..200 {
            let counts: Vec<u32> = (0..704)
                .map(|_| {
                    state = state.wrapping_mul(0x915f_77f5).wrapping_add(1);
                    (state >> 24) % (round + 2)
                })
                .collect();
            plain.build(&counts, Effort::Plain);
            smooth.build(&counts, Effort::Smooth);
            assert!(smooth.bits() <= plain.bits());
            let mut out = Bits::default();
            smooth.write(&mut out);
            assert_eq!(out.len() + smooth.body_bits(), smooth.bits());
        }
    }

    #[test]
    fn a_run_joins_similar_counts() {
        let mut smoothed = Vec::new();
        smooth(
            &[5, 6, 5, 4, 90, 91, 0, 0, 0, 0, 1, 2, 1, 0, 1],
            3,
            &mut smoothed,
        );
        assert_eq!(smoothed, [5, 5, 5, 5, 90, 91, 0, 0, 0, 0, 1, 1, 1, 1, 1]);
    }
}
