//! What tokens cost, in sixteenths of a bit.

use super::model::{
    CONTEXTS, DIST_ALIGN, DIST_SLOT, FIRST_DIRECT_SLOT, IS_REP0, IS_REP0_LONG, IS_REP1, IS_REP2,
    LEN_HIGH, LEN_LOW, LEN_MID, MATCH_LEN, MAX_TREE_LEN, MIN_MATCH, Model, REP_LEN, literal_set,
    slot, special,
};

/// The price of a 0 whose probability is 16 times the index, plus 8, in
/// units of 1/2048.
const PRICES: [u8; 128] = prices();

const fn prices() -> [u8; 128] {
    let mut prices = [0; 128];
    let mut index = 0;
    while index < 128 {
        // The logarithm to base 2 by squaring: four more bits of it after
        // the point, which leaves out what is below.
        let mut w = (index as u32) * 16 + 8;
        let mut bits = 0;
        let mut round = 0;
        while round < 4 {
            w *= w;
            bits <<= 1;
            while w >= 1 << 16 {
                w >>= 1;
                bits += 1;
            }
            round += 1;
        }
        prices[index] = ((11 << 4) - 15 - bits) as u8;
        index += 1;
    }
    prices
}

/// The price of a bit with this probability of a 0.
#[inline(always)]
pub(super) fn price(probability: u16, bit: u32) -> u32 {
    let index = (u32::from(probability) ^ (bit.wrapping_neg() & 0x7ff)) >> 4;
    u32::from(PRICES[index as usize % 128])
}

impl Model {
    /// The price of a bit in this context.
    #[inline(always)]
    pub(super) fn price(&self, context: usize, bit: u32) -> u32 {
        price(self.table[context % CONTEXTS], bit)
    }

    /// The price of the bits of a literal, without that of its kind.
    #[inline(always)]
    pub(super) fn literal_price(&self, before: u8, byte: u8) -> u32 {
        let set = literal_set(before);
        let mut node = usize::from(byte) | 0x100;
        let mut sum = 0;
        while node > 1 {
            let bit = node as u32 & 1;
            node >>= 1;
            sum += self.price(set + node, bit);
        }
        sum
    }

    /// The same after a match that `expected` would have continued.
    #[inline(always)]
    pub(super) fn matched_literal_price(&self, before: u8, byte: u8, expected: u8) -> u32 {
        let set = literal_set(before);
        let (byte, mut expected) = (usize::from(byte), usize::from(expected));
        let mut offset = 0x100;
        let mut node = 1;
        let mut sum = 0;
        for shift in (0..8).rev() {
            expected <<= 1;
            let expected_bit = expected & offset;
            let bit = byte >> shift & 1;
            sum += self.price(set + offset + expected_bit + node, bit as u32);
            node = node << 1 | bit;
            offset &= if bit == 0 { !expected } else { expected };
        }
        sum
    }

    /// The price of saying which repeat it is, for one of 2 bytes or more.
    #[inline(always)]
    pub(super) fn rep_price(&self, index: usize, state: usize, position: usize) -> u32 {
        if index == 0 {
            return self.price(IS_REP0 + state, 0)
                + self.price(IS_REP0_LONG + state * 4 + position, 1);
        }
        let price = self.price(IS_REP0 + state, 1);
        if index == 1 {
            return price + self.price(IS_REP1 + state, 0);
        }
        price + self.price(IS_REP1 + state, 1) + self.price(IS_REP2 + state, index as u32 - 2)
    }

    /// The price of a number of `bits` bits, the highest first.
    fn tree_price(&self, base: usize, bits: u32, number: usize) -> u32 {
        let mut node = number | 1 << bits;
        let mut sum = 0;
        while node > 1 {
            let bit = node as u32 & 1;
            node >>= 1;
            sum += self.price(base + node, bit);
        }
        sum
    }

    /// The price of a number of `bits` bits, the lowest first.
    fn reverse_tree_price(&self, base: usize, bits: u32, number: u32) -> u32 {
        let mut node = 1;
        let mut sum = 0;
        for shift in 0..bits {
            let bit = number >> shift & 1;
            sum += self.price(base + node, bit);
            node = node << 1 | bit as usize;
        }
        sum
    }
}

/// Distances below this, less one, have a price of their own.
const FULL: usize = 128;

/// The slots of distances up to 64 MiB.
const SLOTS: usize = 52;

/// The prices of lengths and distances. They follow the model only from
/// time to time, because it takes a while to work them out.
pub(super) struct Prices {
    /// For each position and length.
    match_len: [[u32; MAX_TREE_LEN + 1]; 4],
    rep_len: [[u32; MAX_TREE_LEN + 1]; 4],
    /// For each set of slots: the slot with its direct bits.
    slots: [[u32; SLOTS]; 4],
    full: [[u32; FULL]; 4],
    align: [u32; 16],
}

impl Prices {
    pub(super) fn new() -> Self {
        Self {
            match_len: [[0; MAX_TREE_LEN + 1]; 4],
            rep_len: [[0; MAX_TREE_LEN + 1]; 4],
            slots: [[0; SLOTS]; 4],
            full: [[0; FULL]; 4],
            align: [0; 16],
        }
    }

    /// Works out the prices of lengths again.
    pub(super) fn update_lengths(&mut self, model: &Model) {
        for (base, tables) in [
            (MATCH_LEN, &mut self.match_len),
            (REP_LEN, &mut self.rep_len),
        ] {
            let low = model.price(base, 0);
            let mid = model.price(base, 1) + model.price(base + 1, 0);
            let high = model.price(base, 1) + model.price(base + 1, 1);
            for (position, table) in tables.iter_mut().enumerate() {
                for (len, entry) in table.iter_mut().enumerate().skip(MIN_MATCH) {
                    let len = len - MIN_MATCH;
                    *entry = if len < 8 {
                        low + model.tree_price(base + LEN_LOW + position * 8, 3, len)
                    } else if len < 16 {
                        mid + model.tree_price(base + LEN_MID + position * 8, 3, len - 8)
                    } else if position == 0 {
                        high + model.tree_price(base + LEN_HIGH, 8, len - 16)
                    } else {
                        0
                    };
                }
            }
            // The long lengths do not depend on the position.
            let (first, others) = tables.split_at_mut(1);
            for table in others {
                table[MIN_MATCH + 16..].copy_from_slice(&first[0][MIN_MATCH + 16..]);
            }
        }
    }

    /// Works out the prices of distances again.
    pub(super) fn update_distances(&mut self, model: &Model) {
        for set in 0..4 {
            let slots = &mut self.slots[set];
            for (number, entry) in slots.iter_mut().enumerate() {
                *entry = model.tree_price(DIST_SLOT + set * 64, 6, number);
                if number as u32 >= FIRST_DIRECT_SLOT {
                    *entry += (number as u32 / 2 - 1 - 4) << 4;
                }
            }
            let slots = &self.slots[set];
            self.full[set][..4].copy_from_slice(&slots[..4]);
        }
        for distance in 4..FULL as u32 {
            let slot = slot(distance);
            let bits = slot / 2 - 1;
            let rest = distance - ((2 | slot & 1) << bits);
            let low = model.reverse_tree_price(special(slot), bits, rest);
            for set in 0..4 {
                self.full[set][distance as usize] = self.slots[set][slot as usize] + low;
            }
        }
        for (low, entry) in self.align.iter_mut().enumerate() {
            *entry = model.reverse_tree_price(DIST_ALIGN, 4, low as u32);
        }
    }

    /// The price of the length of a match of at most [`MAX_TREE_LEN`].
    #[inline(always)]
    pub(super) fn match_len(&self, position: usize, len: usize) -> u32 {
        self.match_len[position % 4][len]
    }

    /// The price of the length of a repeat of at most [`MAX_TREE_LEN`].
    #[inline(always)]
    pub(super) fn rep_len(&self, position: usize, len: usize) -> u32 {
        self.rep_len[position % 4][len]
    }

    /// The price of a distance less one, for a match with this set of
    /// slots.
    #[inline(always)]
    pub(super) fn distance(&self, distance: u32, set: usize) -> u32 {
        if (distance as usize) < FULL {
            self.full[set % 4][distance as usize]
        } else {
            self.slots[set % 4][slot(distance) as usize] + self.align[distance as usize % 16]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::{Place, Sink, Token, distance_bits, length_bits};
    use super::*;

    /// Adds up the prices of bits.
    struct Sum<'a>(&'a Model, u32);

    impl Sink for Sum<'_> {
        fn bit(&mut self, context: usize, bit: u32) {
            self.1 += self.0.price(context, bit);
        }
        fn direct(&mut self, _value: u32, count: u32) {
            self.1 += count << 4;
        }
    }

    /// A model that has learned something, so that no two prices are equal
    /// by chance.
    fn trained() -> Model {
        let mut model = Model::new();
        let mut state = 0x9E37_79B9_u32;
        for _ in 0..200_000 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let context = state as usize % CONTEXTS;
            model.bit(context, u32::from(state >> 20 & 7 > context as u32 % 7));
        }
        model
    }

    #[test]
    fn a_bit_costs_the_logarithm_of_its_probability() {
        for probability in 31..=2017_u16 {
            for bit in 0..2 {
                let p = if bit == 0 {
                    probability
                } else {
                    2048 - probability
                };
                let exact = -(f64::from(p) / 2048.0).log2() * 16.0;
                let rounded = f64::from(price(probability, bit));
                // The table has one entry for 16 probabilities.
                let error = if p < 128 { 12.0 } else { 3.0 };
                assert!((exact - rounded).abs() < error, "{p}: {exact} {rounded}");
            }
        }
    }

    #[test]
    fn the_tables_agree_with_the_bits_of_the_tokens() {
        let model = trained();
        let mut prices = Prices::new();
        prices.update_lengths(&model);
        prices.update_distances(&model);
        for len in MIN_MATCH..=MAX_TREE_LEN {
            for position in 0..4 {
                let mut sum = Sum(&model, 0);
                length_bits(&mut sum, MATCH_LEN, position, len);
                assert_eq!(prices.match_len(position, len), sum.1, "{position} {len}");
                let mut sum = Sum(&model, 0);
                length_bits(&mut sum, REP_LEN, position, len);
                assert_eq!(prices.rep_len(position, len), sum.1, "{position} {len}");
            }
        }
        let far = (0..26).flat_map(|k| [1 << k, (1 << k) + 5, (2 << k) - 1]);
        for distance in (0..300).chain(far) {
            for len in 2..7 {
                let mut sum = Sum(&model, 0);
                distance_bits(&mut sum, distance, len);
                let set = super::super::model::slot_set(len);
                assert_eq!(prices.distance(distance, set), sum.1, "{distance} {len}");
            }
        }
    }

    #[test]
    fn literals_and_repeats_cost_their_bits() {
        let model = trained();
        for (before, expected, byte) in (0..=255).map(|b: u8| (b.wrapping_mul(37), b, b ^ b >> 3)) {
            let block = [expected, before, byte];
            for state in 0..12 {
                let mut place = Place {
                    state,
                    reps: [1, 1, 1, 1],
                };
                let mut sum = Sum(&model, 0);
                let kind = model.price(usize::from(state) * 4 + 2, 0);
                place.code(&mut sum, &block, 2, Token::LITERAL);
                let price = if state < 7 {
                    model.literal_price(before, byte)
                } else {
                    model.matched_literal_price(before, byte, expected)
                };
                assert_eq!(sum.1, kind + price);
            }
        }
        let block = [0; 16];
        for back in 0..4 {
            for state in 0..12_u8 {
                let mut place = Place {
                    state,
                    reps: [0; 4],
                };
                let mut sum = Sum(&model, 0);
                place.code(&mut sum, &block, 5, Token { back, len: 2 });
                let mut expected = Sum(&model, 0);
                length_bits(&mut expected, REP_LEN, 1, 2);
                let state = usize::from(state);
                let kind = model.price(state * 4 + 1, 1)
                    + model.price(super::super::model::IS_REP + state, 1);
                let price = model.rep_price(back as usize, state, 1);
                assert_eq!(sum.1, kind + price + expected.1);
            }
        }
    }
}
