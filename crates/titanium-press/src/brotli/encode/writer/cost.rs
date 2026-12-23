//! Estimates of what symbols cost, from how often they occur.
//!
//! Costs are integers in units of 2^-16 bits, so that they are the same on
//! every machine.

/// One bit in the unit of the costs.
pub(super) const BIT: u64 = 1 << 16;

/// The counts whose logarithm is in the table.
const TABLE_BITS: u32 = 12;

/// `n * log2(n)` for small `n`.
static TABLE: [u32; (1 << TABLE_BITS) + 1] = {
    let mut table = [0; (1 << TABLE_BITS) + 1];
    let mut n = 2;
    while n < table.len() {
        table[n] = ((n as u64 * log2(n as u32) + (1 << 9)) >> 10) as u32;
        n += 1;
    }
    table
};

/// The binary logarithm of `n`, not 0, in units of 2^-26.
const fn log2(n: u32) -> u64 {
    let whole = n.ilog2();
    // The mantissa in units of 2^-31. Squaring it gives one more bit of its
    // logarithm each time.
    let mut mantissa = (n as u64) << (31 - whole);
    let mut log = whole as u64;
    let mut bit = 0;
    while bit < 26 {
        mantissa = (mantissa * mantissa) >> 31;
        let carry = mantissa >> 32;
        mantissa >>= carry;
        log = log << 1 | carry;
        bit += 1;
    }
    log
}

/// `n * log2(n)`, which is 0 for 0.
#[inline(always)]
pub(super) fn weigh(n: u32) -> u64 {
    match TABLE.get(n as usize) {
        Some(&weight) => u64::from(weight),
        None => weigh_large(n),
    }
}

/// [`weigh`] beyond the table, between two entries of it.
fn weigh_large(n: u32) -> u64 {
    let shift = n.ilog2() - (TABLE_BITS - 1);
    let index = (n >> shift) as usize;
    let rest = u64::from(n) & ((1 << shift) - 1);
    let at = u64::from(TABLE[index]);
    let step = u64::from(TABLE[index + 1]) - at + (u64::from(shift) << 16);
    (at << shift) + ((u64::from(shift) * index as u64) << (shift + 16)) + rest * step
}

/// The bits of symbols that occur `counts` times, without the description
/// of their code: the entropy, but with at least one bit for the most
/// frequent symbol, as in a prefix code.
pub(super) fn symbol_cost(counts: impl Iterator<Item = u32>) -> u64 {
    let (mut total, mut most, mut weights) = (0, 0, 0);
    for count in counts {
        total += count;
        most = most.max(count);
        weights += weigh(count);
    }
    finish_cost(total, most, weights)
}

/// The cost of `total` symbols, of which the most frequent one occurs `most`
/// times, from the sum of the weights of their counts.
#[inline(always)]
fn finish_cost(total: u32, most: u32, weights: u64) -> u64 {
    let rest = total - most;
    if most > rest {
        // One bit tells the most frequent symbol from the others.
        let others = weights - weigh(most);
        return u64::from(total) * BIT + weigh(rest).saturating_sub(others);
    }
    weigh(total).saturating_sub(weights)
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
        let counts =
            (1..20_000).chain((14..25).flat_map(|b| [(1 << b) - 1, (1 << b) + 1, 3 << (b - 2)]));
        for n in counts {
            let real = f64::from(n) * f64::from(n).log2();
            let error = (weigh(n) as f64 / BIT as f64 - real).abs();
            assert!(error < 0.01 + real * 1e-7, "{n}: {error}");
        }
    }

    #[test]
    fn a_frequent_symbol_costs_one_bit() {
        assert_eq!(symbol_cost([5, 0, 0].into_iter()), 5 * BIT);
        assert_eq!(symbol_cost([4, 4].into_iter()), 8 * BIT);
        assert_eq!(symbol_cost([1, 1, 1, 1].into_iter()), 8 * BIT);
        // 100 times one bit, and two more bits for each of the others.
        assert_eq!(symbol_cost([96, 1, 1, 1, 1].into_iter()), 108 * BIT);
        assert_eq!(symbol_cost(core::iter::empty()), 0);
    }
}
