//! The sequences section of a block (RFC 8878 section 3.1.1.3.2).
//!
//! Each sequence has three codes, each with extra bits: of the literal
//! length, the offset and the match length. For each kind of code the
//! section uses the table with which it gets the smallest: the predefined
//! one, that of the block before, one of a single code or a new one.

use alloc::vec::Vec;

use super::bits::Sink;
use super::fse::{DESCRIPTION_MAX, Distribution, LOG_MIN, PRICE_BITS, SYMBOLS, Table};
use super::{Effort, Sequence};
use crate::zstd::codes::{
    LENGTHS_LOG_MAX, LL_BITS, LL_CODES, LL_DEFAULT, LL_DEFAULT_LOG, MIN_MATCH, ML_BITS, ML_CODES,
    ML_DEFAULT, ML_DEFAULT_LOG, OF_CODES, OF_DEFAULT, OF_DEFAULT_LOG, OFFSETS_LOG_MAX,
};

/// The codes of the literal lengths below 64. From there on each power of
/// two has its own code.
static LL_CODE: [u8; 64] = low_codes(&LL_BITS);
/// The codes of the match lengths below 128 more than [`MIN_MATCH`]. From
/// there on each power of two has its own code.
static ML_CODE: [u8; 128] = low_codes(&ML_BITS);

/// The codes of the lengths below `N`, given the extra bits of each code.
const fn low_codes<const N: usize>(bits: &[u8]) -> [u8; N] {
    let mut codes = [0; N];
    let mut code = 0;
    let mut len = 0;
    while len < N {
        let end = len + (1 << bits[code]);
        while len < end {
            codes[len] = code as u8;
            len += 1;
        }
        code += 1;
    }
    codes
}

/// The codes of the literal length, the offset and the match length of a
/// sequence.
type Codes = [u8; 3];

/// Finds the codes of a sequence.
#[inline(always)]
pub(super) fn codes(sequence: &Sequence) -> Codes {
    let literals = sequence.literals;
    let match_len = sequence.match_len.wrapping_sub(MIN_MATCH);
    [
        match LL_CODE.get(literals as usize) {
            Some(&code) => code,
            None => 19 + log2(literals) as u8,
        },
        log2(sequence.offset_value) as u8,
        match ML_CODE.get(match_len as usize) {
            Some(&code) => code,
            None => 36 + log2(match_len) as u8,
        },
    ]
}

/// The place of the highest bit of `x`, which is not 0.
#[inline(always)]
pub(super) const fn log2(x: u32) -> u32 {
    31 - (x | 1).leading_zeros()
}

/// How often each code of a kind occurs.
type Counts = [u32; SYMBOLS];

/// What the format says about a kind of code.
struct Rules {
    predefined: Table,
    log_max: u32,
}

/// The rules of the literal lengths, the offsets and the match lengths.
static RULES: [Rules; 3] = [
    Rules {
        predefined: Table::new(&Distribution::predefined(&LL_DEFAULT, LL_DEFAULT_LOG)),
        log_max: LENGTHS_LOG_MAX,
    },
    Rules {
        predefined: Table::new(&Distribution::predefined(&OF_DEFAULT, OF_DEFAULT_LOG)),
        log_max: OFFSETS_LOG_MAX,
    },
    Rules {
        predefined: Table::new(&Distribution::predefined(&ML_DEFAULT, ML_DEFAULT_LOG)),
        log_max: LENGTHS_LOG_MAX,
    },
];

/// Which table a block uses for a kind of code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// None: there was no block with sequences yet.
    None,
    Predefined,
    /// One of the two tables of the [`Kind`].
    Own(usize),
}

/// The compression modes of the format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Predefined = 0,
    Single = 1,
    Described = 2,
    Repeat = 3,
}

/// The tables of a kind of code.
#[derive(Clone, Debug)]
struct Kind {
    /// The table of an earlier block, and room for that of the next one.
    tables: [Table; 2],
    /// The table of the last block with sequences that was written.
    previous: Source,
    /// The table of the block that is being written.
    current: Source,
}

impl Kind {
    const fn new() -> Self {
        Self {
            tables: [Table::EMPTY; 2],
            previous: Source::None,
            current: Source::None,
        }
    }

    /// The table of a source other than none.
    fn table<'a>(&'a self, rules: &'a Rules, source: Source) -> &'a Table {
        match source {
            Source::Own(i) => &self.tables[i % 2],
            _ => &rules.predefined,
        }
    }

    /// Chooses the table with which the codes counted in `counts`, `n` of
    /// them, take the fewest bits, and appends its description. `last` is
    /// the code of the last sequence.
    ///
    /// Without an effort there is no choice of an earlier table, and only
    /// one of a new table if there is no other way.
    fn choose(
        &mut self,
        out: &mut Vec<u8>,
        rules: &Rules,
        counts: &Counts,
        n: u32,
        last: u8,
        effort: Option<Effort>,
    ) -> Mode {
        let used = (counts.iter().enumerate()).fold(0u64, |used, (code, &count)| {
            used | u64::from(count != 0) << code
        });
        let last = usize::from(last) % SYMBOLS;
        // A stream has the first state in full, but the last code comes
        // for free with the state it starts from.
        let price = |table: &Table| {
            (table.price(counts) + (table.log() << PRICE_BITS)).saturating_sub(table.price_of(last))
        };
        let (mut mode, mut least) = (Mode::Predefined, u32::MAX);
        if rules.predefined.has(used) {
            least = price(&rules.predefined);
        }
        let free = match self.previous {
            Source::Own(i) => {
                let table = &self.tables[i % 2];
                if effort.is_some() && table.has(used) {
                    let bits = price(table);
                    if bits < least {
                        (mode, least) = (Mode::Repeat, bits);
                    }
                }
                1 - i % 2
            }
            _ => 0,
        };
        self.current = match mode {
            Mode::Repeat => self.previous,
            _ => Source::Predefined,
        };
        if used.is_power_of_two() {
            if 8 << PRICE_BITS < least {
                mode = Mode::Single;
                self.current = Source::Own(free);
                self.tables[free].build_single(last as u8);
                out.push(last as u8);
            }
            return mode;
        }
        // With fewer codes a description does not pay.
        if (n < 8 || effort.is_none()) && least != u32::MAX {
            return mode;
        }
        let effort = effort.unwrap_or(Effort::Fast);
        let mut best = None;
        for log in logs(n, used.count_ones(), rules.log_max, effort) {
            let distribution = Distribution::new(counts, n, log);
            let mut description = [0; DESCRIPTION_MAX];
            let len = distribution.describe(&mut description);
            let bits = distribution.price(counts) + ((8 * len as u32 + log) << PRICE_BITS)
                - distribution.price_of(last);
            if bits < least {
                least = bits;
                best = Some((distribution, description, len));
            }
        }
        if let Some((distribution, description, len)) = best {
            mode = Mode::Described;
            self.current = Source::Own(free);
            self.tables[free].build(&distribution);
            out.extend_from_slice(&description[..len]);
        }
        mode
    }
}

/// The accuracy logs worth a try for `n` codes, `used` of them different.
fn logs(n: u32, used: u32, log_max: u32, effort: Effort) -> core::ops::RangeInclusive<u32> {
    let least = LOG_MIN.max(32 - (used - 1).leading_zeros());
    let usual = log2(n - 1).saturating_sub(2).clamp(least, log_max);
    match effort {
        Effort::Least | Effort::Fast => usual..=usual,
        Effort::Normal => usual..=(usual + 1).min(log_max),
        Effort::Best => least..=log_max,
    }
}

/// The writer of sequences sections, with the tables of earlier blocks.
#[derive(Clone, Debug)]
pub(super) struct Sequences {
    kinds: [Kind; 3],
    /// The codes of the block that is being written.
    codes: Vec<Codes>,
}

impl Sequences {
    pub(super) const fn new() -> Self {
        Self {
            kinds: [Kind::new(), Kind::new(), Kind::new()],
            codes: Vec::new(),
        }
    }

    /// Forgets the tables of earlier blocks.
    pub(super) fn reset(&mut self) {
        for kind in &mut self.kinds {
            kind.previous = Source::None;
        }
    }

    /// Appends the section of `sequences`. [`Sequences::commit`] has to
    /// follow if the block is written with it.
    pub(super) fn write(&mut self, out: &mut Vec<u8>, sequences: &[Sequence], effort: Effort) {
        let n = sequences.len();
        debug_assert!(n < 0x7f00 + (1 << 16));
        match n {
            0 => {
                // The tables stay those of the block before.
                for kind in &mut self.kinds {
                    kind.current = kind.previous;
                }
                out.push(0);
                return;
            }
            1..0x80 => out.push(n as u8),
            0x80..0x7f00 => out.extend_from_slice(&[(n >> 8) as u8 | 0x80, n as u8]),
            _ => {
                let [low, high, ..] = (n - 0x7f00).to_le_bytes();
                out.extend_from_slice(&[0xff, low, high]);
            }
        }
        let start = out.len();
        let counts = self.count(sequences);
        if !self.write_coded(out, sequences, &counts, Some(effort)) {
            out.truncate(start);
            let readable = self.write_coded(out, sequences, &counts, None);
            debug_assert!(readable);
        }
    }

    /// Appends the modes, the tables and the bitstream of the counted
    /// `sequences`. Returns whether all decoders can read them: zstd up to
    /// 1.3.4 refuses fewer than 4 bytes from the modes on, or from the
    /// start of a description on.
    ///
    /// Without an effort they always can. The predefined tables alone take
    /// 3 bytes for their states, a single code has a byte, and only an
    /// offset of 29 bits or more has to have a new table.
    fn write_coded(
        &mut self,
        out: &mut Vec<u8>,
        sequences: &[Sequence],
        counts: &[Counts; 3],
        effort: Option<Effort>,
    ) -> bool {
        let start = out.len();
        out.push(0);
        let n = sequences.len();
        let last = self.codes[n - 1];
        let mut modes = 0;
        let mut described = start;
        for i in 0..3 {
            let at = out.len();
            let kind = &mut self.kinds[i];
            let mode = kind.choose(out, &RULES[i], &counts[i], n as u32, last[i], effort);
            modes = modes << 2 | mode as u8;
            if mode == Mode::Described {
                described = at;
            }
        }
        out[start] = modes << 2;
        self.write_stream(out, sequences, counts);
        out.len() - described >= 4
    }

    /// Keeps the tables of the section written last for the next block.
    pub(super) fn commit(&mut self) {
        for kind in &mut self.kinds {
            kind.previous = kind.current;
        }
    }

    /// Finds and counts the codes of `sequences`.
    fn count(&mut self, sequences: &[Sequence]) -> [Counts; 3] {
        // Sequences take turns with two sets of counters, because it takes
        // a while until a counter can be raised again.
        let mut counts = [[[0u32; SYMBOLS]; 3]; 2];
        self.codes.clear();
        self.codes
            .extend(sequences.iter().enumerate().map(|(i, sequence)| {
                debug_assert!(sequence.offset_value != 0 && sequence.match_len >= MIN_MATCH);
                let codes = codes(sequence);
                for (counts, code) in counts[i % 2].iter_mut().zip(codes) {
                    counts[usize::from(code) % SYMBOLS] += 1;
                }
                codes
            }));
        let [mut sums, others] = counts;
        for (sums, others) in sums.iter_mut().zip(&others) {
            for (sum, other) in sums.iter_mut().zip(others) {
                *sum += other;
            }
        }
        sums
    }

    /// Appends the bitstream of the counted `sequences` with the chosen
    /// tables.
    fn write_stream(&self, out: &mut Vec<u8>, sequences: &[Sequence], counts: &[Counts; 3]) {
        let table = |i: usize| self.kinds[i].table(&RULES[i], self.kinds[i].current);
        let tables = [table(0), table(1), table(2)];
        let extra = |i: usize| -> (u64, u32) {
            let used = counts[i]
                .iter()
                .zip(&EXTRA_BITS[i])
                .filter(|&(&count, _)| count != 0);
            used.fold((0, 0), |(sum, most), (&count, &bits)| {
                let bits = u32::from(bits);
                (sum + u64::from(count) * u64::from(bits), most.max(bits))
            })
        };
        let extras = [extra(0), extra(1), extra(2)];
        let states: u32 = tables.iter().map(|table| table.log()).sum();
        let sum: u64 = extras.iter().map(|&(sum, _)| sum).sum();
        let start = out.len();
        let bits = sum + u64::from(states) * (sequences.len() as u64);
        out.resize(start + bits as usize / 8 + 1 + Sink::MARGIN, 0);
        let most = extras[1].1 + extras[2].1;
        let section = &mut out[start..];
        let len = encode(section, sequences, &self.codes, tables, most);
        out.truncate(start + len);
    }
}

/// The number of extra bits of each code of the three kinds.
pub(super) static EXTRA_BITS: [[u8; SYMBOLS]; 3] = {
    let mut bits = [[0; SYMBOLS]; 3];
    let mut code = 0;
    while code < SYMBOLS {
        if code < LL_CODES {
            bits[0][code] = LL_BITS[code];
        }
        if code < OF_CODES {
            bits[1][code] = code as u8;
        }
        if code < ML_CODES {
            bits[2][code] = ML_BITS[code];
        }
        code += 1;
    }
    bits
};

/// Writes the sequences to the start of `out`, from the last one to the
/// first one, since the decoder reads backwards, and returns the length.
/// `most` is the most extra bits of an offset and a match length together.
fn encode(
    out: &mut [u8],
    sequences: &[Sequence],
    codes: &[Codes],
    [ll_table, of_table, ml_table]: [&Table; 3],
    most: u32,
) -> usize {
    // Up to a flush there are 57 bits, less the higher ones that come with
    // a value: up to 10 of a state, 4 of a literal length and 5 of a match
    // length. So the states and the literal length always fit.
    const { assert!(2 * LENGTHS_LOG_MAX + OFFSETS_LOG_MAX + 16 + 10 <= Sink::ROOM) };
    let limit = (Sink::ROOM + 7 - 5).saturating_sub(most);
    let mut sink = Sink::new(0);
    let mut rest = sequences.iter().zip(codes).rev();
    let Some((sequence, last)) = rest.next() else {
        return 0;
    };
    let [ll, of, ml] = last.map(usize::from);
    let mut ll_state = ll_table.start(ll);
    let mut of_state = of_table.start(of);
    let mut ml_state = ml_table.start(ml);
    extra(&mut sink, out, sequence, [ll, of, ml], limit);
    for (sequence, codes) in rest {
        let [ll, of, ml] = codes.map(usize::from);
        of_state = of_table.encode(&mut sink, of_state, of);
        ml_state = ml_table.encode(&mut sink, ml_state, ml);
        ll_state = ll_table.encode(&mut sink, ll_state, ll);
        extra(&mut sink, out, sequence, [ll, of, ml], limit);
    }
    ml_table.end(&mut sink, ml_state);
    of_table.end(&mut sink, of_state);
    ll_table.end(&mut sink, ll_state);
    sink.close(out)
}

/// Writes the extra bits of a sequence. They are the low bits of a length,
/// because the least length of each code is a multiple of their range.
/// With more than `limit` bits in the register, those of the offset and
/// the match length may not fit.
#[inline(always)]
fn extra(
    sink: &mut Sink,
    out: &mut [u8],
    sequence: &Sequence,
    [ll, of, ml]: [usize; 3],
    limit: u32,
) {
    let bits = EXTRA_BITS[0][ll % SYMBOLS];
    sink.add(u64::from(sequence.literals), u32::from(bits));
    if sink.count() > limit {
        sink.flush(out);
    }
    let bits = EXTRA_BITS[2][ml % SYMBOLS];
    let match_len = sequence.match_len.wrapping_sub(MIN_MATCH);
    sink.add(u64::from(match_len), u32::from(bits));
    sink.add(u64::from(sequence.offset_value), (of % SYMBOLS) as u32);
    sink.flush(out);
}

#[cfg(test)]
mod tests;
