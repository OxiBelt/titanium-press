//! The decoding tables of prefix codes.
//!
//! A table is indexed by the next input bits, the first one lowest. Its
//! first part covers the codes of up to `root` bits; longer codes go through
//! subtables, which the first part points to. Every entry packs what the
//! decoder needs into one `u32`:
//!
//! | Bits | Meaning |
//! |---|---|
//! | 0..=5 | bits to consume: code length plus extra bits |
//! | 6..=9 | code length (for a pointer the index width of the subtable) |
//! | 10 | pointer to a subtable |
//! | 11 | a distance code that refers to the last distances |
//! | 12..=31 | the value (for a pointer where the subtable starts) |
//!
//! The lengths in an entry of a subtable count the bits behind those that
//! index the first part. The codes of Brotli are complete, so every entry of
//! a table has a meaning.

use alloc::vec::Vec;

use super::bits::mask;

/// The entry points to a subtable.
pub(super) const POINTER: u32 = 1 << 10;
/// The entry is a distance code that refers to the last distances.
pub(super) const SHORT: u32 = 1 << 11;
/// Where the code length of an entry starts, and where its value does.
const LENGTH_SHIFT: u32 = 6;
const VALUE_SHIFT: u32 = 12;

/// The longest code.
pub(super) const MAX_LEN: usize = 15;
/// The number of symbols of the largest alphabet, that of the commands.
pub(super) const MAX_SYMBOLS: usize = 704;

/// The bits to consume for an entry.
#[inline(always)]
pub(super) const fn total_bits(entry: u32) -> u32 {
    entry & 0x3f
}

/// The code length of an entry.
#[inline(always)]
pub(super) const fn code_bits(entry: u32) -> u32 {
    (entry >> LENGTH_SHIFT) & 0xf
}

/// The value of an entry.
#[inline(always)]
pub(super) const fn value(entry: u32) -> u32 {
    entry >> VALUE_SHIFT
}

/// An entry without its code length: a value of up to 20 bits and the number
/// of extra bits behind the code, up to 24.
pub(super) const fn template(value: u32, extra: u32) -> u32 {
    (value << VALUE_SHIFT) | extra
}

/// The entry of a code with `len` bits.
pub(super) const fn with_length(template: u32, len: usize) -> u32 {
    template + len as u32 + ((len as u32) << LENGTH_SHIFT)
}

/// A table among those of a meta-block.
#[derive(Clone, Copy, Debug)]
pub(super) struct Table<'a> {
    /// The table and what follows it.
    entries: &'a [u32],
    root: u32,
}

impl<'a> Table<'a> {
    /// The table that starts `entries`, with `root` bits.
    #[inline(always)]
    pub(super) const fn new(entries: &'a [u32], root: u32) -> Self {
        Self { entries, root }
    }

    /// The entry of the code that `bits` start with, and the number of bits
    /// in front of those that the entry counts.
    #[inline(always)]
    pub(super) fn find(&self, bits: u64) -> (u32, u32) {
        let entry = self.entries[(bits & mask(self.root)) as usize];
        if entry & POINTER == 0 {
            return (entry, 0);
        }
        let index = (bits >> self.root) & mask(code_bits(entry));
        let entry = self.entries[value(entry) as usize + index as usize];
        (entry, self.root)
    }
}

/// A complete prefix code, given by the length of the code of each symbol.
#[derive(Clone, Debug)]
pub(super) struct Lengths {
    /// The number of codes of each length. All are 0 for a code of one
    /// symbol, which takes no bits.
    counts: [u16; MAX_LEN + 1],
    /// The symbols that have a code, in ascending order, and the lengths of
    /// their codes.
    symbols: [u16; MAX_SYMBOLS],
    lengths: [u8; MAX_SYMBOLS],
    /// The number of symbols that have a code.
    used: usize,
}

impl Lengths {
    pub(super) const fn new() -> Self {
        Self {
            counts: [0; MAX_LEN + 1],
            symbols: [0; MAX_SYMBOLS],
            lengths: [0; MAX_SYMBOLS],
            used: 0,
        }
    }

    pub(super) fn clear(&mut self) {
        self.counts = [0; MAX_LEN + 1];
        self.used = 0;
    }

    /// Adds `n` symbols from `symbol` on, behind those so far, whose codes
    /// have `len` bits. There are never more than [`MAX_SYMBOLS`].
    #[inline]
    pub(super) fn push(&mut self, symbol: usize, n: usize, len: u8) {
        let end = self.used + n;
        for (i, slot) in self.symbols[self.used..end].iter_mut().enumerate() {
            *slot = (symbol + i) as u16;
        }
        self.lengths[self.used..end].fill(len);
        if len > 0 {
            self.counts[usize::from(len)] += n as u16;
        }
        self.used = end;
    }

    /// The symbols in the order of their codes: by length, then by value.
    fn sorted(&self) -> [u16; MAX_SYMBOLS] {
        let mut next = [0; MAX_LEN + 1];
        for len in 1..MAX_LEN {
            next[len + 1] = next[len] + usize::from(self.counts[len]);
        }
        let mut sorted = [0; MAX_SYMBOLS];
        for (&symbol, &len) in self.symbols[..self.used].iter().zip(&self.lengths) {
            let next = &mut next[usize::from(len) & MAX_LEN];
            sorted[*next] = symbol;
            *next += 1;
        }
        sorted
    }

    /// Appends the table of this code to `tables` and returns where it
    /// starts. `template` makes the entry of a symbol without its length.
    pub(super) fn build(
        &self,
        tables: &mut Vec<u32>,
        root: u32,
        template: impl Fn(u32) -> u32,
    ) -> usize {
        let start = tables.len();
        tables.resize(start + (1 << root), 0);
        let sorted = self.sorted();
        if self.used == 1 {
            tables[start..].fill(template(u32::from(sorted[0])));
            return start;
        }
        let (mut code, mut done) = self.fill(&mut tables[start..], &sorted, &template);
        // The longer codes: a subtable takes those that share the bits that
        // index the first part.
        let mut counts = self.counts;
        let max = counts.iter().rposition(|&n| n > 0).unwrap_or(0);
        let prefix = |code: u64| (code & mask(root)) as usize;
        let mut len = root as usize + 1;
        while done < self.used {
            let first = prefix(code);
            let bits = index_bits(&counts, root as usize, max);
            let subtable = tables.len();
            tables[start + first] = pointer(subtable - start, bits);
            tables.resize(subtable + (1 << bits), 0);
            let entries = &mut tables[subtable..];
            while done < self.used && prefix(code) == first {
                while counts[len] == 0 {
                    len += 1;
                }
                let rest = len - root as usize;
                let entry = with_length(template(u32::from(sorted[done])), rest);
                let at = (code >> root) as usize;
                for slot in entries[at..].iter_mut().step_by(1 << rest) {
                    *slot = entry;
                }
                counts[len] -= 1;
                done += 1;
                code = next_code(code, len);
            }
        }
        start
    }

    /// Fills the first part of a table, which is `table`, with the codes
    /// that fit. Returns the first code that is longer, bit-reversed, and
    /// the number of symbols in front of it.
    fn fill(
        &self,
        table: &mut [u32],
        sorted: &[u16],
        template: impl Fn(u32) -> u32,
    ) -> (u64, usize) {
        let mut code = 0;
        let mut done = 0;
        // The first `filled` entries hold the codes up to a length. Twice as
        // many hold them for the next length, too.
        let mut filled = 1;
        for len in 1..=table.len().ilog2() as usize {
            table.copy_within(..filled, filled);
            filled *= 2;
            for &symbol in &sorted[done..done + usize::from(self.counts[len])] {
                table[code as usize] = with_length(template(u32::from(symbol)), len);
                code = next_code(code, len);
            }
            done += usize::from(self.counts[len]);
        }
        (code, done)
    }

    /// The table of a code whose lengths are at most the binary logarithm
    /// of `N`.
    pub(super) fn small_table<const N: usize>(&self, template: impl Fn(u32) -> u32) -> [u32; N] {
        let sorted = self.sorted();
        let mut table = [template(u32::from(sorted[0])); N];
        if self.used > 1 {
            self.fill(&mut table, &sorted, template);
        }
        table
    }
}

/// The entry that points to the subtable at `start`, which `bits` bits index.
const fn pointer(start: usize, bits: usize) -> u32 {
    POINTER | template(start as u32, 0) | ((bits as u32) << LENGTH_SHIFT)
}

/// The index width of the next subtable: what the longest code with its
/// prefix needs. `counts` are the codes that no table holds yet, of which
/// the longest have `max` bits.
fn index_bits(counts: &[u16; MAX_LEN + 1], root: usize, max: usize) -> usize {
    let mut bits = 1;
    // The codes of the length that the shorter ones leave.
    let mut left = 2 - i32::from(counts[root + 1]);
    while left > 0 && root + bits < max {
        bits += 1;
        left = 2 * left - i32::from(counts[root + bits]);
    }
    bits
}

/// The code behind `code` among those of `len` bits. Both are bit-reversed;
/// behind the last one follows 0.
#[inline(always)]
const fn next_code(code: u64, len: usize) -> u64 {
    let mut bit = 1 << (len - 1);
    while code & bit != 0 {
        bit >>= 1;
    }
    if bit == 0 {
        0
    } else {
        (code & (bit - 1)) + bit
    }
}
