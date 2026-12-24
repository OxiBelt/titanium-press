//! The range encoder and the LZMA2 chunks that its output goes into.

use alloc::vec::Vec;

use super::model::{Model, PROPERTIES, Place, Sink, Token, adapt};

/// The range is kept at or above this, one byte of output at a time.
const TOP: u32 = 1 << 24;

/// The most compressed bytes of a chunk.
const MAX_PACKED: usize = if cfg!(fuzzing) { 1 << 9 } else { 1 << 16 };

/// More bytes than a token takes, with those that end the range coder. A
/// token has at most 22 bits with a context, of at most 6.1 bits of output
/// each, and 22 direct bits.
const TOKEN_ROOM: usize = 32;

/// The most bytes of a stored chunk.
pub(super) const MAX_STORED: usize = if cfg!(fuzzing) { 1 << 12 } else { 1 << 16 };

/// What the next LZMA chunk has to reset, which its control byte says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Reset {
    Nothing,
    /// The model and the place. All encoders do that after stored data.
    State,
    /// The state, and the properties have to be given again.
    Properties,
    /// The dictionary as well, at the start of a block.
    Dictionary,
}

impl Reset {
    /// What is left to reset after a stored chunk that had this to do.
    pub(super) fn after_stored(self) -> Self {
        match self {
            // The stored chunk has reset the dictionary itself.
            Self::Dictionary | Self::Properties => Self::Properties,
            Self::State | Self::Nothing => Self::State,
        }
    }
}

/// The state of LZMA2 behind the last chunk of a block.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Carry {
    pub(super) model: Model,
    pub(super) place: Place,
    pub(super) reset: Reset,
}

impl Carry {
    /// At the start of a block.
    pub(super) fn new() -> Self {
        Self {
            model: Model::new(),
            place: Place::START,
            reset: Reset::Dictionary,
        }
    }

    /// Starts another block.
    pub(super) fn start_block(&mut self) {
        self.model.reset();
        self.place = Place::START;
        self.reset = Reset::Dictionary;
    }

    /// Passes over stored data.
    pub(super) fn pass_stored(&mut self) {
        self.model.reset();
        self.place = Place::START;
        self.reset = self.reset.after_stored();
    }
}

/// Codes bits into bytes with the probabilities of a model.
struct RangeEncoder<'a> {
    model: &'a mut Model,
    out: &'a mut Vec<u8>,
    low: u64,
    range: u32,
    /// The last byte, which a carry may still change, and how many bytes
    /// wait for that: it and the 0xff bytes after it.
    last: u8,
    waiting: usize,
}

impl<'a> RangeEncoder<'a> {
    fn new(model: &'a mut Model, out: &'a mut Vec<u8>) -> Self {
        Self {
            model,
            out,
            low: 0,
            range: u32::MAX,
            last: 0,
            waiting: 1,
        }
    }

    /// Moves the highest byte of `low` out.
    #[inline(always)]
    fn shift(&mut self) {
        if (self.low as u32) < 0xff00_0000 || self.low > u64::from(u32::MAX) {
            let carry = (self.low >> 32) as u8;
            self.out.push(self.last.wrapping_add(carry));
            for _ in 1..self.waiting {
                self.out.push(0xff_u8.wrapping_add(carry));
            }
            self.waiting = 0;
            self.last = (self.low >> 24) as u8;
        }
        self.waiting += 1;
        self.low = u64::from((self.low as u32) << 8);
    }

    /// Writes out what is left.
    fn finish(mut self) {
        for _ in 0..5 {
            self.shift();
        }
    }
}

impl Sink for RangeEncoder<'_> {
    #[inline(always)]
    fn bit(&mut self, context: usize, bit: u32) {
        let probability = self.model.get(context);
        self.model.table[context % super::model::CONTEXTS] = adapt(probability, bit);
        let bound = (self.range >> 11) * u32::from(probability);
        let mask = bit.wrapping_neg();
        self.low += u64::from(bound & mask);
        self.range = bound.wrapping_add((self.range.wrapping_sub(bound.wrapping_mul(2))) & mask);
        if self.range < TOP {
            self.range <<= 8;
            self.shift();
        }
    }

    #[inline(always)]
    fn direct(&mut self, value: u32, count: u32) {
        for shift in (0..count).rev() {
            self.range >>= 1;
            let bit = value >> shift & 1;
            self.low += u64::from(self.range & bit.wrapping_neg());
            if self.range < TOP {
                self.range <<= 8;
                self.shift();
            }
        }
    }
}

/// Appends the chunks of `tokens`, which stand for the bytes of `block`
/// from `at` on, to `out`.
pub(super) fn code_tokens(
    carry: &mut Carry,
    block: &[u8],
    mut at: usize,
    tokens: &[Token],
    out: &mut Vec<u8>,
) {
    let mut tokens = tokens.iter();
    while !tokens.as_slice().is_empty() {
        let header = out.len();
        let control = match carry.reset {
            Reset::Nothing => 0x80,
            Reset::State => 0xa0,
            Reset::Properties => 0xc0,
            Reset::Dictionary => 0xe0,
        };
        out.extend_from_slice(&[control, 0, 0, 0, 0]);
        if carry.reset >= Reset::Properties {
            out.push(PROPERTIES);
        }
        carry.reset = Reset::Nothing;
        let packed = out.len();
        let start = at;
        let mut coder = RangeEncoder::new(&mut carry.model, out);
        let mut place = carry.place;
        while coder.out.len() - packed + coder.waiting <= MAX_PACKED - TOKEN_ROOM
            && let Some(&token) = tokens.next()
        {
            place.code(&mut coder, block, at, token);
            at += token.len as usize;
        }
        coder.finish();
        carry.place = place;
        let size = (at - start - 1) as u32;
        let packed = (out.len() - packed - 1) as u16;
        out[header] |= (size >> 16) as u8;
        out[header + 1..header + 3].copy_from_slice(&(size as u16).to_be_bytes());
        out[header + 3..header + 5].copy_from_slice(&packed.to_be_bytes());
    }
}

/// Appends a stored chunk with at most [`MAX_STORED`] bytes to `out`.
pub(super) fn store(carry: &mut Carry, data: &[u8], out: &mut Vec<u8>) {
    out.push(match carry.reset {
        Reset::Dictionary => 1,
        _ => 2,
    });
    out.extend_from_slice(&((data.len() - 1) as u16).to_be_bytes());
    out.extend_from_slice(data);
    carry.pass_stored();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Makes every bit as expensive as it can be.
    struct Worst<'a>(&'a mut Model);

    impl Sink for Worst<'_> {
        fn bit(&mut self, context: usize, bit: u32) {
            self.0.table[context] = if bit == 0 { 31 } else { 2017 };
        }

        fn direct(&mut self, _value: u32, _count: u32) {}
    }

    #[test]
    fn a_token_fits_into_the_room_for_it() {
        let block = b"abababab";
        let far = Token {
            back: u32::MAX - 3,
            len: 273,
        };
        let special = Token {
            back: 131,
            len: 273,
        };
        let rep = Token { back: 3, len: 273 };
        for token in [far, special, rep, Token::LITERAL] {
            for state in [0, 10] {
                let mut carry = Carry::new();
                carry.place.state = state;
                let mut place = carry.place;
                place.code(&mut Worst(&mut carry.model), block, 5, token);
                let mut out = Vec::new();
                code_tokens(&mut carry, block, 5, &[token], &mut out);
                assert!(out.len() - 6 <= TOKEN_ROOM, "{token:?}: {}", out.len());
            }
        }
    }

    #[test]
    fn chunks_say_what_they_reset() {
        let mut carry = Carry::new();
        let mut controls = Vec::new();
        let mut code = |carry: &mut Carry, stored: bool| {
            let mut out = Vec::new();
            if stored {
                store(carry, b"ab", &mut out);
            } else {
                code_tokens(carry, b"ab", 0, &[Token::LITERAL], &mut out);
            }
            controls.push(out[0]);
        };
        for stored in [true, true, false, false, true, false] {
            code(&mut carry, stored);
        }
        carry.start_block();
        for stored in [false, false, true, false] {
            code(&mut carry, stored);
        }
        assert_eq!(controls, [1, 2, 0xc0, 0x80, 2, 0xa0, 0xe0, 0x80, 2, 0xa0]);
    }
}
