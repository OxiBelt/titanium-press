//! The symbols of distances (RFC 7932 section 4).

use alloc::vec::Vec;

use super::super::command::SHORT_CODES;
use super::cost::{BIT, Stats};

/// How distances become symbols: the parameters NPOSTFIX and NDIRECT.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct DistanceCode {
    /// The low bits of the distance that the symbol holds, 0 to 3.
    pub(super) postfix: u32,
    /// The number of small distances with a symbol of their own: a multiple
    /// of `1 << postfix`, at most 15 times that.
    pub(super) direct: u32,
}

impl DistanceCode {
    /// The most symbols that any parameters give.
    pub(super) const MAX_SYMBOLS: usize = 16 + (15 << 3) + (48 << 3);

    /// The number of symbols.
    pub(super) const fn symbols(self) -> usize {
        (SHORT_CODES + self.direct + (48 << self.postfix)) as usize
    }

    /// The first symbol that has extra bits.
    const fn first_with_extra(self) -> u32 {
        SHORT_CODES + self.direct
    }

    /// The symbol of a distance code of a [`Command`].
    #[inline(always)]
    pub(super) const fn symbol(self, code: u32) -> usize {
        let first = self.first_with_extra();
        if code < first {
            return code as usize;
        }
        // The two highest bits and the postfix make the symbol.
        let value = code - first + (4 << self.postfix);
        let high = value.ilog2() - 1;
        let second = (value >> high) & 1;
        let step = ((high - self.postfix - 1) << 1) | second;
        let postfix = value & ((1 << self.postfix) - 1);
        (first + (step << self.postfix) + postfix) as usize
    }

    /// The number of extra bits of a symbol, at most 24.
    pub(super) const fn extra_bits(self, symbol: usize) -> u32 {
        match (symbol as u32).checked_sub(self.first_with_extra()) {
            Some(rest) => 1 + (rest >> (self.postfix + 1)),
            None => 0,
        }
    }

    /// The extra bits of all symbols that occur `counts` times.
    pub(super) fn total_extra_bits(self, counts: &[u32]) -> u64 {
        let first = self.first_with_extra() as usize;
        let steps = counts[first..].chunks(2 << self.postfix).zip(1..);
        steps
            .map(|(counts, bits)| bits * counts.iter().map(|&count| u64::from(count)).sum::<u64>())
            .sum()
    }

    /// The extra bits of a distance code whose symbol has `bits` of them.
    #[inline(always)]
    pub(super) const fn extra(self, code: u32, bits: u32) -> u64 {
        let value = code.wrapping_sub(self.direct).wrapping_sub(SHORT_CODES);
        let value = value.wrapping_add(4 << self.postfix) >> self.postfix;
        value as u64 & ((1 << bits) - 1)
    }
}

/// Distance codes from here on are counted by their highest bits only.
const FAR: u32 = 1024;
/// The groups of far distances with the same two highest bits.
// With a 128 MiB prefix, a 16 MiB window and the static dictionary the
// highest set bit of a distance is at most bit 27.
const FAR_STEPS: usize = 2 * 27;
/// The low bits of far distances that are counted: the longest postfix.
const LOW_BITS: u32 = 3;

/// Finds the parameters for some distances.
#[derive(Clone, Debug, Default)]
pub(super) struct DistanceChooser {
    /// How often each distance code below [`FAR`] occurs.
    near: Vec<u32>,
    /// The far distances by their two highest bits and their lowest bits.
    far: Vec<[u32; 1 << LOW_BITS]>,
    /// The entries of both that are not 0, with their places.
    used_near: Vec<(u32, u32)>,
    used_far: Vec<(u32, u32, u32)>,
}

impl DistanceChooser {
    /// Chooses the parameters that make every `stride`-th of the distance
    /// `codes`, all with one prefix code, the smallest. The direct distances
    /// are tried in some steps, and then closer to the best one.
    /// Also returns the simplest parameters that cover every distance.
    pub(super) fn choose(&mut self, codes: &[u32], stride: usize) -> (DistanceCode, DistanceCode) {
        // With no direct codes, the last symbol reaches a distance of
        // (2^26 - 4) << postfix. A prefix may require more than zero
        // postfix bits. Check even the distances the sample skips.
        let largest = codes.iter().copied().max().unwrap_or(0);
        let mut simple = DistanceCode::default();
        while simple.symbol(largest) >= simple.symbols() {
            simple.postfix += 1;
        }
        self.count(codes, stride);
        let mut best = (u64::MAX, DistanceCode::default());
        let mut try_code = |postfix: u32, steps: u32| {
            let distance_code = DistanceCode {
                postfix,
                direct: steps << postfix,
            };
            let cost = self.cost(distance_code);
            if cost < best.0 {
                best = (cost, distance_code);
            }
            best.1
        };
        let mut found = DistanceCode::default();
        for postfix in simple.postfix..4 {
            for steps in [0, 3, 7, 11, 15] {
                found = try_code(postfix, steps);
            }
        }
        for change in [-2, -1, 1, 2] {
            let steps = (found.direct >> found.postfix).checked_add_signed(change);
            if let Some(steps @ 0..16) = steps {
                try_code(found.postfix, steps);
            }
        }
        (best.1, simple)
    }

    fn count(&mut self, codes: &[u32], stride: usize) {
        self.near.clear();
        self.near.resize(FAR as usize, 0);
        self.far.clear();
        self.far.resize(FAR_STEPS, [0; 1 << LOW_BITS]);
        for &code in codes.iter().step_by(stride) {
            if let Some(count) = self.near.get_mut(code as usize) {
                *count += 1;
                continue;
            }
            // A few direct distances hardly change the highest bits.
            let value = code - SHORT_CODES;
            let high = value.ilog2() - 1;
            let step = (2 * high + ((value >> high) & 1)) as usize % FAR_STEPS;
            self.far[step][value as usize % (1 << LOW_BITS)] += 1;
        }
        self.used_near.clear();
        let near = self.near.iter().zip(0..).filter(|&(&count, _)| count != 0);
        self.used_near
            .extend(near.map(|(&count, code)| (code, count)));
        self.used_far.clear();
        for (counts, step) in self.far.iter().zip(0..) {
            for (&count, low) in counts.iter().zip(0..) {
                if count != 0 {
                    self.used_far.push((step, low, count));
                }
            }
        }
    }

    /// The bits of the counted distances and their extra bits.
    fn cost(&self, distance_code: DistanceCode) -> u64 {
        let DistanceCode { postfix, .. } = distance_code;
        let mut counts = [0; DistanceCode::MAX_SYMBOLS];
        let counts = &mut counts[..distance_code.symbols()];
        for &(code, count) in &self.used_near {
            counts[distance_code.symbol(code)] += count;
        }
        let first = distance_code.first_with_extra();
        for &(step, low, count) in &self.used_far {
            let step = step - 2 * (postfix + 1);
            let symbol = first + (step << postfix) + (low & ((1 << postfix) - 1));
            counts[symbol as usize] += count;
        }
        let bits = distance_code.total_extra_bits(counts);
        bits * BIT + Stats::of(counts.iter().copied()).cost()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The distance of a symbol with its extra bits, after section 4.
    fn distance(code: DistanceCode, symbol: u32, extra: u32) -> u32 {
        let DistanceCode { postfix, direct } = code;
        if symbol < 16 + direct {
            return symbol - 15;
        }
        let bits = 1 + ((symbol - direct - 16) >> (postfix + 1));
        let high = (symbol - direct - 16) >> postfix;
        let low = (symbol - direct - 16) & ((1 << postfix) - 1);
        let offset = ((2 + (high & 1)) << bits) - 4;
        ((offset + extra) << postfix) + low + direct + 1
    }

    #[test]
    fn distances_come_back_with_every_parameter() {
        for postfix in 0..4 {
            for direct in 0..16 {
                let code = DistanceCode {
                    postfix,
                    direct: direct << postfix,
                };
                assert!(code.symbols() <= DistanceCode::MAX_SYMBOLS);
                for d in
                    (1..3000).chain((12..25).flat_map(|b| [(1 << b) - 1, 1 << b, (1 << b) + 1]))
                {
                    let symbol = code.symbol(d + SHORT_CODES - 1);
                    assert!(symbol < code.symbols());
                    let bits = code.extra_bits(symbol);
                    let extra = code.extra(d + SHORT_CODES - 1, bits);
                    assert!(extra >> bits == 0);
                    assert_eq!(distance(code, symbol as u32, extra as u32), d, "{code:?}");
                }
                for short in 0..SHORT_CODES {
                    assert_eq!(code.symbol(short), short as usize);
                    assert_eq!(code.extra_bits(short as usize), 0);
                }
            }
        }
    }

    #[test]
    fn a_distant_prefix_may_be_outside_the_sample() {
        let mut chooser = DistanceChooser::default();
        for d in [(1 << 26) - 4, (1 << 26) - 3, 1 << 27, (145 << 20)] {
            let far = d + SHORT_CODES - 1;
            for stride in [1, 2] {
                let (chosen, simple) = chooser.choose(&[17, far, 19], stride);
                for code in [chosen, simple] {
                    let symbol = code.symbol(far);
                    assert!(symbol < code.symbols());
                    let bits = code.extra_bits(symbol);
                    assert!(bits <= 24);
                    let extra = code.extra(far, bits);
                    assert_eq!(distance(code, symbol as u32, extra as u32), d);
                }
            }
        }
    }

    #[test]
    fn the_parameters_follow_the_distances() {
        let mut chooser = DistanceChooser::default();
        let mut choose = |distances: &mut dyn Iterator<Item = u32>| {
            let codes: Vec<u32> = distances.map(|d| d + SHORT_CODES - 1).collect();
            chooser.choose(&codes, 1).0
        };
        assert_eq!(choose(&mut core::iter::empty()), DistanceCode::default());
        // Multiples of 8 all have the same three low bits.
        let mut state = 1u32;
        let mut random = || {
            state = state.wrapping_mul(0x915f_77f5).wrapping_add(1);
            state >> 12
        };
        let chosen = choose(&mut (0..5000).map(|_| 8 * (1 + random())));
        assert_eq!(chosen.postfix, 3);
        // A few small distances get symbols of their own.
        let chosen = choose(&mut (0..5000).map(|i| [11, 11, 7, 13][i % 4]));
        assert!(chosen.direct >= 11, "{chosen:?}");
    }
}
