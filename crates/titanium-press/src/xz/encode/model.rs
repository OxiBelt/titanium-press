//! The probability model of LZMA and the bits of its tokens.
//!
//! LZMA codes every token as a series of bits, each with a context that
//! says how likely a 0 is. [`Place::code`] breaks a token down into these
//! bits and hands them to a [`Sink`]. So there is one description of the
//! format for everything that needs the bits: the range encoder, the model
//! behind the prices, the estimate of a size, and the maps that carry the
//! model from segment to segment.

use alloc::boxed::Box;

/// The properties byte for lc = 3, lp = 0 and pb = 2.
pub(super) const PROPERTIES: u8 = (2 * 5) * 9 + 3;

/// The shortest and the longest match.
pub(super) const MIN_MATCH: usize = 2;
pub(super) const MAX_MATCH: usize = 273;

/// The longest match that the optimal parser weighs against others; it
/// takes longer ones at once.
pub(super) const MAX_TREE_LEN: usize = 65;

/// The contexts of the model, all in one table: 12 states, 4 positions.
pub(super) const IS_MATCH: usize = 0;
pub(super) const IS_REP: usize = 48;
pub(super) const IS_REP0: usize = 60;
pub(super) const IS_REP1: usize = 72;
pub(super) const IS_REP2: usize = 84;
pub(super) const IS_REP0_LONG: usize = 96;
/// Four trees of 6 bits, by the length of the match.
pub(super) const DIST_SLOT: usize = 144;
/// The low bits of the distances of slots 4 to 13.
pub(super) const DIST_SPECIAL: usize = 400;
/// The lowest 4 bits of the larger distances.
pub(super) const DIST_ALIGN: usize = 528;
/// The lengths of matches and of repeats: two choices, two sets of four
/// trees of 3 bits, and one of 8 bits.
pub(super) const MATCH_LEN: usize = 544;
pub(super) const REP_LEN: usize = 866;
pub(super) const LEN_LOW: usize = 2;
pub(super) const LEN_MID: usize = 34;
pub(super) const LEN_HIGH: usize = 66;
/// Eight sets of three trees of 8 bits, by the byte before the literal.
pub(super) const LITERAL: usize = 2048;
const LITERAL_SET: usize = 0x300;

/// The size of the table. It is a power of two, so that a masked index
/// needs no bounds check.
pub(super) const CONTEXTS: usize = 8192;

/// The probability of a 0 in units of 1/2048 that a context starts with.
const START: u16 = 1024;

/// The distances of slot 14 and more have direct bits.
pub(super) const FIRST_DIRECT_SLOT: u32 = 14;

/// The probabilities of all contexts.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Model {
    pub(super) table: Box<[u16; CONTEXTS]>,
}

impl Model {
    pub(super) fn new() -> Self {
        Self {
            table: Box::new([START; CONTEXTS]),
        }
    }

    pub(super) fn reset(&mut self) {
        self.table.fill(START);
    }

    /// Learns the bits of a literal, but not that it is one, as if the byte
    /// `before` it were a literal as well.
    #[inline(always)]
    pub(super) fn learn_literal(&mut self, before: u8, byte: u8) {
        tree(self, literal_set(before), 8, byte.into());
    }

    /// The probability of a 0 in `context`.
    #[inline(always)]
    pub(super) fn get(&self, context: usize) -> u16 {
        self.table[context % CONTEXTS]
    }
}

/// Moves the probability of a 0 towards what the bit was.
#[inline(always)]
pub(super) fn adapt(probability: u16, bit: u32) -> u16 {
    // For a 1: p - p / 32. For a 0: p + (2048 - p) / 32, written as
    // p - (p - 2048 + 31) / 32 rounded down, so that there is no branch.
    let offset = (31 - 2048) & (bit as i32 - 1);
    let p = i32::from(probability);
    (p - ((p + offset) >> 5)) as u16
}

/// Takes the bits of tokens.
pub(super) trait Sink {
    /// A bit with this context.
    fn bit(&mut self, context: usize, bit: u32);
    /// The lowest `count` bits of `value`, the highest first, each as
    /// likely 0 as 1.
    fn direct(&mut self, value: u32, count: u32);
}

/// The model alone, which only learns.
impl Sink for Model {
    #[inline(always)]
    fn bit(&mut self, context: usize, bit: u32) {
        let p = &mut self.table[context % CONTEXTS];
        *p = adapt(*p, bit);
    }

    #[inline(always)]
    fn direct(&mut self, _value: u32, _count: u32) {}
}

/// A step of the parse: a literal, or a copy of earlier data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Token {
    /// [`Token::LITERAL`], or which distance: below 4 the one of that
    /// number among the latest ones, else the distance plus 3.
    pub(super) back: u32,
    /// The bytes it stands for. A repeat of the latest distance may have a
    /// length of 1.
    pub(super) len: u32,
}

impl Token {
    const NO_BACK: u32 = u32::MAX;
    pub(super) const LITERAL: Self = Self {
        back: Self::NO_BACK,
        len: 1,
    };

    pub(super) fn is_literal(self) -> bool {
        self.back == Self::NO_BACK
    }
}

/// What the format remembers of the latest tokens, besides the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Place {
    /// Which kinds the latest tokens had: a number below 12.
    pub(super) state: u8,
    /// The latest four distances, less one.
    pub(super) reps: [u32; 4],
}

/// The states from here on follow a match.
pub(super) const FIRST_MATCH_STATE: u8 = 7;

/// A distance that nothing can have, for one that is not known.
pub(super) const UNKNOWN: u32 = u32::MAX;

impl Place {
    /// At the start of a block and after a reset of the state.
    pub(super) const START: Self = Self {
        state: 0,
        reps: [0; 4],
    };

    /// What a parser knows that starts in the middle of a block.
    pub(super) const UNKNOWN: Self = Self {
        state: 0,
        reps: [UNKNOWN; 4],
    };

    #[inline(always)]
    pub(super) fn after_literal(state: u8) -> u8 {
        match state {
            0..4 => 0,
            4..10 => state - 3,
            _ => state - 6,
        }
    }

    #[inline(always)]
    pub(super) fn after_match(state: u8) -> u8 {
        if state < FIRST_MATCH_STATE { 7 } else { 10 }
    }

    #[inline(always)]
    pub(super) fn after_rep(state: u8) -> u8 {
        if state < FIRST_MATCH_STATE { 8 } else { 11 }
    }

    #[inline(always)]
    pub(super) fn after_short_rep(state: u8) -> u8 {
        if state < FIRST_MATCH_STATE { 9 } else { 11 }
    }

    /// Moves on by a token without coding it.
    #[inline(always)]
    pub(super) fn advance(&mut self, token: Token) {
        if token.is_literal() {
            self.state = Self::after_literal(self.state);
        } else if token.back >= 4 {
            self.state = Self::after_match(self.state);
            self.reps = [token.back - 4, self.reps[0], self.reps[1], self.reps[2]];
        } else if token.len == 1 {
            self.state = Self::after_short_rep(self.state);
        } else {
            self.state = Self::after_rep(self.state);
            let index = token.back as usize % 4;
            let distance = self.reps[index];
            self.reps.copy_within(0..index, 1);
            self.reps[0] = distance;
        }
    }

    /// Hands the bits of `token` to `sink` and moves on. The token is for
    /// the bytes of `block` from `at` on.
    #[inline(always)]
    pub(super) fn code<S: Sink>(&mut self, sink: &mut S, block: &[u8], at: usize, token: Token) {
        let state = usize::from(self.state);
        let position = at % 4;
        if token.is_literal() {
            sink.bit(IS_MATCH + state * 4 + position, 0);
            let byte = block[at];
            let before = if at == 0 { 0 } else { block[at - 1] };
            let set = literal_set(before);
            if self.state < FIRST_MATCH_STATE {
                tree(sink, set, 8, byte.into());
            } else {
                matched_literal(sink, set, byte, block[at - self.reps[0] as usize - 1]);
            }
        } else {
            sink.bit(IS_MATCH + state * 4 + position, 1);
            if token.back >= 4 {
                sink.bit(IS_REP + state, 0);
                length_bits(sink, MATCH_LEN, position, token.len as usize);
                distance_bits(sink, token.back - 4, token.len as usize);
            } else {
                sink.bit(IS_REP + state, 1);
                if token.back == 0 {
                    sink.bit(IS_REP0 + state, 0);
                    let long = u32::from(token.len > 1);
                    sink.bit(IS_REP0_LONG + state * 4 + position, long);
                } else {
                    sink.bit(IS_REP0 + state, 1);
                    sink.bit(IS_REP1 + state, u32::from(token.back > 1));
                    if token.back > 1 {
                        sink.bit(IS_REP2 + state, token.back - 2);
                    }
                }
                if token.len > 1 {
                    length_bits(sink, REP_LEN, position, token.len as usize);
                }
            }
        }
        self.advance(token);
    }
}

/// The contexts of a literal after the byte `before`.
#[inline(always)]
pub(super) fn literal_set(before: u8) -> usize {
    LITERAL + LITERAL_SET * usize::from(before >> 5)
}

/// Codes a number of `bits` bits, the highest first.
#[inline(always)]
fn tree<S: Sink>(sink: &mut S, base: usize, bits: u32, number: u32) {
    let mut node = 1;
    for shift in (0..bits).rev() {
        let bit = number >> shift & 1;
        sink.bit(base + node, bit);
        node = node << 1 | bit as usize;
    }
}

/// Codes a number of `bits` bits, the lowest first.
#[inline(always)]
fn reverse_tree<S: Sink>(sink: &mut S, base: usize, bits: u32, number: u32) {
    let mut node = 1;
    for shift in 0..bits {
        let bit = number >> shift & 1;
        sink.bit(base + node, bit);
        node = node << 1 | bit as usize;
    }
}

/// Codes a literal after a match, whose contexts also depend on the byte
/// that would have continued the match, until the two differ.
#[inline(always)]
fn matched_literal<S: Sink>(sink: &mut S, set: usize, byte: u8, expected: u8) {
    let (byte, mut expected) = (usize::from(byte), usize::from(expected));
    let mut offset = 0x100;
    let mut node = 1;
    for shift in (0..8).rev() {
        expected <<= 1;
        let expected_bit = expected & offset;
        let bit = byte >> shift & 1;
        sink.bit(set + offset + expected_bit + node, bit as u32);
        node = node << 1 | bit;
        offset &= if bit == 0 { !expected } else { expected };
    }
}

/// Codes the length of a match or repeat of at least 2 bytes.
#[inline(always)]
pub(super) fn length_bits<S: Sink>(sink: &mut S, base: usize, position: usize, len: usize) {
    let len = (len - MIN_MATCH) as u32;
    if len < 8 {
        sink.bit(base, 0);
        tree(sink, base + LEN_LOW + position * 8, 3, len);
    } else if len < 16 {
        sink.bit(base, 1);
        sink.bit(base + 1, 0);
        tree(sink, base + LEN_MID + position * 8, 3, len - 8);
    } else {
        sink.bit(base, 1);
        sink.bit(base + 1, 1);
        tree(sink, base + LEN_HIGH, 8, len - 16);
    }
}

/// Which of the four slot trees the distance of a match has.
#[inline(always)]
pub(super) fn slot_set(len: usize) -> usize {
    (len - MIN_MATCH).min(3)
}

/// The slot of a distance less one: twice the position of its highest bit
/// plus the bit after that.
#[inline(always)]
pub(super) fn slot(distance: u32) -> u32 {
    if distance < 4 {
        distance
    } else {
        let high = distance.ilog2();
        high * 2 + (distance >> (high - 1) & 1)
    }
}

/// Codes a distance less one.
#[inline(always)]
pub(super) fn distance_bits<S: Sink>(sink: &mut S, distance: u32, len: usize) {
    let slot = slot(distance);
    tree(sink, DIST_SLOT + slot_set(len) * 64, 6, slot);
    if slot >= 4 {
        let bits = slot / 2 - 1;
        let base = (2 | slot & 1) << bits;
        let rest = distance - base;
        if slot < FIRST_DIRECT_SLOT {
            reverse_tree(sink, special(slot), bits, rest);
        } else {
            sink.direct(rest >> 4, bits - 4);
            reverse_tree(sink, DIST_ALIGN, 4, rest & 15);
        }
    }
}

/// Where the tree for the low bits of a slot from 4 to 13 starts.
#[inline(always)]
pub(super) fn special(slot: u32) -> usize {
    let base = (2 | slot & 1) << (slot / 2 - 1);
    DIST_SPECIAL + (base - slot) as usize - 1
}
