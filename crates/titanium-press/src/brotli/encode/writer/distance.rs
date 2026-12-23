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

    /// The extra bits of a distance code whose symbol has `bits` of them.
    #[inline(always)]
    pub(super) const fn extra(self, code: u32, bits: u32) -> u64 {
        let value = code.wrapping_sub(self.direct).wrapping_sub(SHORT_CODES);
        let value = value.wrapping_add(4 << self.postfix) >> self.postfix;
        value as u64 & ((1 << bits) - 1)
    }
}

/// The symbols of a distance code without direct distances: what the short
/// codes, 48 steps of the distance and 3 bits of a postfix need.
const FAR_SYMBOLS: usize = SHORT_CODES as usize + (48 << 3);
/// Distances from here on are counted by their symbols. The direct distances
/// move them by so little that it hardly changes the symbols.
const FAR: usize = 2048;

/// Finds the parameters for some distances.
#[derive(Clone, Debug, Default)]
pub(super) struct DistanceChooser {
    /// How often each distance code below [`FAR`] occurs.
    near: Vec<u32>,
    /// The other distances by their symbols with each postfix.
    far: Vec<[u32; FAR_SYMBOLS]>,
    /// The distance codes that occur below [`FAR`].
    used: Vec<(u32, u32)>,
}

impl DistanceChooser {
    /// Chooses the parameters that make every `stride`-th of the distance
    /// `codes`, all with one prefix code, the smallest.
    pub(super) fn choose(&mut self, codes: &[u32], stride: usize) -> DistanceCode {
        self.near.clear();
        self.near.resize(FAR, 0);
        self.far.clear();
        self.far.resize(4, [0; FAR_SYMBOLS]);
        for &code in codes.iter().step_by(stride) {
            if let Some(count) = self.near.get_mut(code as usize) {
                *count += 1;
                continue;
            }
            for (postfix, counts) in self.far.iter_mut().enumerate() {
                let distance_code = DistanceCode {
                    postfix: postfix as u32,
                    direct: 0,
                };
                counts[distance_code.symbol(code)] += 1;
            }
        }
        self.used.clear();
        let used = self
            .near
            .iter()
            .enumerate()
            .filter(|&(_, &count)| count != 0);
        self.used
            .extend(used.map(|(code, &count)| (code as u32, count)));
        let mut best = (u64::MAX, DistanceCode::default());
        for postfix in 0..4 {
            for steps in 0..16 {
                let distance_code = DistanceCode {
                    postfix,
                    direct: steps << postfix,
                };
                let cost = self.cost(distance_code);
                if cost < best.0 {
                    best = (cost, distance_code);
                }
            }
        }
        best.1
    }

    /// The bits of the counted distances and their extra bits.
    fn cost(&self, distance_code: DistanceCode) -> u64 {
        let mut counts = [0; DistanceCode::MAX_SYMBOLS];
        for &(code, count) in &self.used {
            counts[distance_code.symbol(code)] += count;
        }
        let direct = distance_code.direct as usize;
        let far = &self.far[distance_code.postfix as usize];
        for (count, &far) in counts[direct..].iter_mut().zip(far) {
            *count += far;
        }
        let extra = (counts.iter().enumerate())
            .map(|(symbol, &count)| u64::from(count) * u64::from(distance_code.extra_bits(symbol)));
        extra.sum::<u64>() * BIT + Stats::of(counts.iter().copied()).cost()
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
    fn the_parameters_follow_the_distances() {
        let mut chooser = DistanceChooser::default();
        let mut choose = |distances: &mut dyn Iterator<Item = u32>| {
            let codes: Vec<u32> = distances.map(|d| d + SHORT_CODES - 1).collect();
            chooser.choose(&codes, 1)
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
