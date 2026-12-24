//! Estimates of what symbols cost, from how often they occur.
//!
//! Costs are integers in units of 2^-20 bits, so that they are the same on
//! every machine.

/// One bit in the unit of the costs.
pub(super) const BIT: u64 = 1 << BIT_SHIFT;
const BIT_SHIFT: u32 = 20;

/// The numbers below `1 << TABLE_BITS` have their logarithm in the table.
const TABLE_BITS: u32 = 12;

static LOGARITHMS: [u32; (1 << TABLE_BITS) + 1] = {
    let mut table = [0; (1 << TABLE_BITS) + 1];
    let mut n = 1;
    while n < table.len() {
        table[n] = exact_log2(n as u32);
        n += 1;
    }
    table
};

/// The binary logarithm of `n`, not 0, in units of 2^-20.
const fn exact_log2(n: u32) -> u32 {
    let whole = n.ilog2();
    // The mantissa in units of 2^-31. Squaring it gives one more bit of its
    // logarithm each time.
    let mut mantissa = (n as u64) << (31 - whole);
    let mut log = whole;
    let mut bit = 0;
    while bit < BIT_SHIFT + 1 {
        mantissa = (mantissa * mantissa) >> 31;
        let carry = mantissa >> 32;
        mantissa >>= carry;
        log = log << 1 | carry as u32;
        bit += 1;
    }
    log.div_ceil(2)
}

/// The binary logarithm of `n`, in the unit of the costs, and 0 for 0.
#[inline(always)]
pub(super) fn log2(n: u32) -> u64 {
    match LOGARITHMS.get(n as usize) {
        Some(&log) => u64::from(log),
        None => log2_large(n),
    }
}

/// [`log2`] beyond the table, between two entries of it.
fn log2_large(n: u32) -> u64 {
    let shift = n.ilog2() - (TABLE_BITS - 1);
    let index = (n >> shift) as usize;
    let rest = u64::from(n) & ((1 << shift) - 1);
    let log = u64::from(LOGARITHMS[index]);
    let step = u64::from(LOGARITHMS[index + 1]) - log;
    log + u64::from(shift) * BIT + ((step * rest) >> shift)
}

/// `n * log2(n)`, which is 0 for 0.
#[inline(always)]
pub(super) fn weigh(n: u32) -> u64 {
    u64::from(n) * log2(n)
}

/// What is known about the counts of the symbols of a prefix code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stats {
    /// The sum of all counts.
    pub(super) total: u32,
    /// The largest count.
    pub(super) most: u32,
    /// The number of symbols that occur.
    pub(super) used: u32,
    /// The sum of [`weigh`] of the counts.
    pub(super) weights: u64,
}

impl Stats {
    pub(super) fn of(counts: impl Iterator<Item = u32>) -> Self {
        let mut stats = Self::default();
        for count in counts {
            stats.total += count;
            stats.most = stats.most.max(count);
            stats.used += u32::from(count != 0);
            stats.weights += weigh(count);
        }
        stats
    }

    /// Adds `more` to a count that was `old`.
    #[inline(always)]
    pub(super) fn add(&mut self, old: u32, more: u32) {
        let new = old + more;
        self.total += more;
        self.most = self.most.max(new);
        self.used += u32::from(old == 0);
        self.weights += weigh(new) - weigh(old);
    }

    /// The bits of the symbols: their entropy, but with at least one bit
    /// for the most frequent symbol, as in a prefix code.
    #[inline]
    pub(super) fn symbols(&self) -> u64 {
        let rest = self.total - self.most;
        if self.most > rest {
            // One bit tells the most frequent symbol from the others.
            if rest == 0 {
                return 0;
            }
            let others = self.weights - weigh(self.most);
            return u64::from(self.total) * BIT + weigh(rest).saturating_sub(others);
        }
        weigh(self.total).saturating_sub(self.weights)
    }

    /// The bits of the symbols and of the description of their code.
    #[inline]
    pub(super) fn cost(&self) -> u64 {
        self.symbols() + description(self.used)
    }
}

/// About how many bits describe a prefix code for `used` symbols.
#[inline]
pub(super) const fn description(used: u32) -> u64 {
    let used = used as u64;
    match used {
        0 => 0,
        1..=4 => (4 + 9 * used) * BIT,
        _ => (30 + 4 * used) * BIT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weights_are_close_to_the_real_ones() {
        assert_eq!(weigh(0), 0);
        assert_eq!(weigh(1), 0);
        assert_eq!(weigh(2), 2 * BIT);
        assert_eq!(weigh(1 << 24), 24 * (1 << 24) * BIT);
        let large = (14..25).flat_map(|b| [(1 << b) - 1, (1 << b) + 1, 3 << (b - 2)]);
        for n in (1..20_000).chain(large) {
            let real = f64::from(n) * f64::from(n).log2();
            let error = (weigh(n) as f64 / BIT as f64 - real).abs();
            assert!(error < 0.01 + real * 2e-7, "{n}: {error}");
        }
    }

    #[test]
    fn a_frequent_symbol_costs_one_bit() {
        let cost = |counts: &[u32]| Stats::of(counts.iter().copied()).symbols();
        assert_eq!(cost(&[5, 0, 0]), 0);
        assert_eq!(cost(&[4, 4]), 8 * BIT);
        assert_eq!(cost(&[1, 1, 1, 1]), 8 * BIT);
        // 100 times one bit, and two more bits for each of the others.
        assert_eq!(cost(&[96, 1, 1, 1, 1]), 108 * BIT);
        assert_eq!(cost(&[]), 0);
    }
}
