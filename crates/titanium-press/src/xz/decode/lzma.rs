//! The LZMA decoder: symbols, their models and the matches.
//!
//! A symbol is a literal byte or a match, whose distance is a new one or
//! one of the last four. Which models decode a symbol depends on the kinds
//! of the symbols before it (the state), the low bits of the position and,
//! for a literal, the high bits of the byte before it.
//!
//! [`Lzma::decode`] is the one routine that every decoder of this crate
//! uses. It has all the compressed data of a chunk in one slice, but may
//! stop at any byte of the output.

use alloc::boxed::Box;
use core::hint::select_unpredictable as select;

use super::range::{EVEN, Model, RangeDecoder, RangeState};
use crate::xz::FormatError;

/// The longest match.
const MAX_MATCH: usize = 273;

/// Matches are copied in steps of this many bytes.
const STEP: usize = 32;

/// How much a match may write from its start on, and read from its source:
/// the longest one in whole steps.
pub(super) const COPY_ROOM: usize = MAX_MATCH.next_multiple_of(STEP);

/// States below this one follow a literal.
const FIRST_MATCH_STATE: usize = 7;

/// The models of the length of a match.
#[derive(Clone, Copy)]
struct LengthModels {
    /// Whether the length is above the low range, and above the middle one.
    choice: [Model; 2],
    /// Lengths 2 to 9 and 10 to 17, by the low bits of the position.
    low: [[Model; 8]; 16],
    middle: [[Model; 8]; 16],
    /// Lengths 18 to 273.
    high: [Model; 256],
}

/// The models of all symbols. The states are 0 to 11; the arrays have 16
/// entries so that a masked index needs no bounds check.
#[derive(Clone, Copy)]
struct Models {
    is_match: [[Model; 16]; 16],
    is_repeat: [Model; 16],
    /// Which of the last four distances a match repeats.
    is_other: [Model; 16],
    is_third: [Model; 16],
    is_fourth: [Model; 16],
    /// Whether a match with the last distance is longer than one byte.
    is_long: [[Model; 16]; 16],
    /// The slot of a distance, by the length: its two highest bits and how
    /// many bits follow them.
    slot: [[Model; 64]; 4],
    /// The rest of the distances of the slots 4 to 13.
    middle: [Model; 128],
    /// The four lowest bits of longer distances.
    low: [Model; 16],
    new_length: LengthModels,
    repeat_length: LengthModels,
    /// Literals, by the byte before and the position. The first part is for
    /// the bits of a plain literal. After a match the next two are used
    /// while the literal is like the byte at the last distance, whose next
    /// bit is a zero or a one. The fourth part only makes the size a power
    /// of two.
    literal: [[[Model; 256]; 4]; 16],
}

const NEW_LENGTHS: LengthModels = LengthModels {
    choice: [EVEN; 2],
    low: [[EVEN; 8]; 16],
    middle: [[EVEN; 8]; 16],
    high: [EVEN; 256],
};

static NEW_MODELS: Models = Models {
    is_match: [[EVEN; 16]; 16],
    is_repeat: [EVEN; 16],
    is_other: [EVEN; 16],
    is_third: [EVEN; 16],
    is_fourth: [EVEN; 16],
    is_long: [[EVEN; 16]; 16],
    slot: [[EVEN; 64]; 4],
    middle: [EVEN; 128],
    low: [EVEN; 16],
    new_length: NEW_LENGTHS,
    repeat_length: NEW_LENGTHS,
    literal: [[[EVEN; 256]; 4]; 16],
};

/// Where the decoded bytes go, and what matches may refer to.
pub(super) struct Window<'a> {
    /// The bytes since the last dictionary reset, or a ring of the latest.
    pub(super) buffer: &'a mut [u8],
    /// Where the next byte goes.
    pub(super) position: usize,
    /// 0 until a ring has gone around. From then on, how far apart a byte
    /// and the one that takes its place are in the output. It is a multiple
    /// of 16 (the position selects models) and larger than the dictionary
    /// by at least [`COPY_ROOM`], and the bytes behind it repeat the first
    /// ones, so that no match wraps.
    pub(super) period: usize,
    /// The dictionary size.
    pub(super) dictionary: usize,
}

/// An LZMA decoder: what stays between the chunks of a block.
#[derive(Clone)]
pub(super) struct Lzma {
    models: Box<Models>,
    state: usize,
    /// The last four distances, less one, the latest first.
    distances: [u32; 4],
    /// How many high bits of the byte before a literal select its models.
    literal_context: u32,
    /// The bits of the position that select the models of a literal, and
    /// those that select other models.
    literal_mask: usize,
    place_mask: usize,
    /// The current chunk: the range decoder, the output still to come, and
    /// how much of that belongs to a match that has begun.
    range: RangeState,
    left: usize,
    pending: usize,
}

impl Lzma {
    pub(super) fn new() -> Self {
        Self {
            models: Box::new(NEW_MODELS),
            state: 0,
            distances: [0; 4],
            literal_context: 0,
            literal_mask: 0,
            place_mask: 0,
            range: RangeState::default(),
            left: 0,
            pending: 0,
        }
    }

    /// Sets the properties lc, lp and pb from their byte in a chunk header.
    pub(super) fn set_properties(&mut self, byte: u8) -> Result<(), FormatError> {
        let byte = u32::from(byte);
        let (lc, lp, pb) = (byte % 9, byte / 9 % 5, byte / 45);
        if pb > 4 || lc + lp > 4 {
            return Err(FormatError::InvalidChunk);
        }
        self.literal_context = lc;
        self.literal_mask = (1 << lp) - 1;
        self.place_mask = (1 << pb) - 1;
        Ok(())
    }

    /// Resets the state: models, distances and the kinds of the last
    /// symbols.
    pub(super) fn reset(&mut self) {
        *self.models = NEW_MODELS;
        self.state = 0;
        self.distances = [0; 4];
    }

    /// Starts a chunk that decodes `input` to `size` bytes.
    pub(super) fn start(&mut self, input: &[u8], size: usize) -> Result<(), FormatError> {
        self.range = RangeState::start(input).ok_or(FormatError::InvalidData)?;
        self.left = size;
        self.pending = 0;
        Ok(())
    }

    /// Decodes the next `size` bytes of the chunk into `window`, whose
    /// buffer has room for them. `input` is the data of the chunk, the same
    /// for each call.
    ///
    /// The result does not depend on how the chunk is divided into calls: a
    /// distance is checked where the match begins, and everything else at
    /// the end of the chunk.
    pub(super) fn decode(
        &mut self,
        input: &[u8],
        window: &mut Window<'_>,
        size: usize,
    ) -> Result<(), FormatError> {
        let mut coder = RangeDecoder::resume(self.range, input);
        let result = self.symbols(&mut coder, window, size);
        // Where the data ends early, everything after it is made up.
        if coder.overrun() {
            return Err(FormatError::InvalidData);
        }
        result?;
        self.left -= size;
        if self.left == 0 && (self.pending > 0 || !coder.finished()) {
            return Err(FormatError::InvalidData);
        }
        self.range = coder.state();
        Ok(())
    }

    #[inline(always)]
    fn symbols(
        &mut self,
        coder: &mut RangeDecoder<'_>,
        window: &mut Window<'_>,
        size: usize,
    ) -> Result<(), FormatError> {
        let models = &mut *self.models;
        let (literal_context, literal_mask) = (self.literal_context, self.literal_mask);
        let place_mask = self.place_mask;
        let (period, dictionary) = (window.period, window.dictionary);
        let mut position = window.position;
        let end = position + size;
        let out = &mut *window.buffer;
        let mut state = self.state;
        let [mut d0, mut d1, mut d2, mut d3] = self.distances;
        if self.pending > 0 {
            let length = self.pending.min(size);
            copy_match(out, position, source(position, period, d0), length);
            position += length;
            self.pending -= length;
        }
        // The byte before the position, 0 at the start of the dictionary.
        let mut before = position.checked_sub(1).map_or(0, |at| out[at]);
        while position < end {
            let place = position & place_mask & 15;
            if !coder.bit(&mut models.is_match[state & 15][place]) {
                let context = (position & literal_mask) << literal_context
                    | usize::from(before) >> (8 - literal_context);
                let models = &mut models.literal[context & 15];
                before = if state < FIRST_MATCH_STATE {
                    state = state.saturating_sub(3);
                    coder.tree(&mut models[0]) as u8
                } else {
                    state -= if state < 10 { 3 } else { 6 };
                    let expected = out[source(position, period, d0)];
                    literal_after_match(coder, models, expected)
                };
                out[position] = before;
                position += 1;
                continue;
            }
            let after_literal = state < FIRST_MATCH_STATE;
            let length = if !coder.bit(&mut models.is_repeat[state & 15]) {
                state = if after_literal { 7 } else { 10 };
                let length = length(coder, &mut models.new_length, place);
                (d1, d2, d3) = (d0, d1, d2);
                d0 = distance(coder, models, length);
                length
            } else {
                if !coder.bit(&mut models.is_other[state & 15]) {
                    if !coder.bit(&mut models.is_long[state & 15][place]) {
                        state = if after_literal { 9 } else { 11 };
                        if d0 as usize >= reach(position, period, dictionary) {
                            return Err(FormatError::DistanceTooFarBack);
                        }
                        before = out[source(position, period, d0)];
                        out[position] = before;
                        position += 1;
                        continue;
                    }
                } else if !coder.bit(&mut models.is_third[state & 15]) {
                    (d0, d1) = (d1, d0);
                } else if !coder.bit(&mut models.is_fourth[state & 15]) {
                    (d0, d1, d2) = (d2, d0, d1);
                } else {
                    (d0, d1, d2, d3) = (d3, d0, d1, d2);
                }
                state = if after_literal { 8 } else { 11 };
                length(coder, &mut models.repeat_length, place)
            };
            if d0 as usize >= reach(position, period, dictionary) {
                return Err(FormatError::DistanceTooFarBack);
            }
            let from = source(position, period, d0);
            if d0 as usize + 1 >= length.min(STEP) && end - position >= COPY_ROOM {
                // No step needs what it writes. The last one may write more
                // than the match, which the next symbols replace.
                let mut done = 0;
                while done < length {
                    out.copy_within(from + done..from + done + STEP, position + done);
                    done += STEP;
                }
                position += length;
            } else {
                let now = length.min(end - position);
                copy_match(out, position, from, now);
                position += now;
                self.pending = length - now;
            }
            before = out[position - 1];
        }
        window.position = position;
        self.state = state;
        self.distances = [d0, d1, d2, d3];
        Ok(())
    }
}

/// How many bytes back a match at `position` may reach.
#[inline(always)]
fn reach(position: usize, period: usize, dictionary: usize) -> usize {
    (position + period).min(dictionary)
}

/// Where in the buffer the byte is that lies `distance + 1` bytes before
/// `position`.
#[inline(always)]
fn source(position: usize, period: usize, distance: u32) -> usize {
    let distance = distance as usize;
    if distance < position {
        position - distance - 1
    } else {
        position + period - distance - 1
    }
}

/// Copies a match of `length` bytes that may overlap itself, and writes no
/// more than that.
fn copy_match(out: &mut [u8], position: usize, from: usize, length: usize) {
    let mut done = 0;
    while done < length {
        // What is there repeats with the distance as its period, so twice as
        // much can be copied each time. In a ring the source may be behind
        // the position; then it is far enough away.
        let step = match (position + done).checked_sub(from) {
            Some(distance) => distance.min(length - done),
            None => length - done,
        };
        out.copy_within(from..from + step, position + done);
        done += step;
    }
}

/// Decodes a literal that follows a match. It is likely to differ from the
/// byte `expected` at the last distance, or the match would be longer.
#[inline(always)]
fn literal_after_match(
    coder: &mut RangeDecoder<'_>,
    models: &mut [[Model; 256]; 4],
    expected: u8,
) -> u8 {
    let expected = usize::from(expected);
    // All ones while the byte is as expected, 0 after that.
    let mut same = usize::MAX;
    let mut byte = 1;
    let mut part = 1 + (expected >> 7);
    let mut model = models[part & 3][1];
    for shift in (0..8).rev() {
        let next = expected >> shift & 1;
        // Again the models for the bit after this one are loaded ahead, for
        // the case that this one is `next` and for the other.
        let as_expected = (1 + ((expected << 1) >> shift & 1)) & same;
        let at = 2 * byte;
        let like = models[as_expected & 3][(at + next) & 0xff];
        let unlike = models[0][(at + 1 - next) & 0xff];
        let bit = coder.digit(&mut model);
        models[part & 3][byte & 0xff] = model;
        byte = at + bit;
        let is_next = bit == next;
        same = select(is_next, same, 0);
        part = select(is_next, as_expected, 0);
        model = select(is_next, like, unlike);
    }
    byte as u8
}

#[inline(always)]
fn length(coder: &mut RangeDecoder<'_>, models: &mut LengthModels, place: usize) -> usize {
    if !coder.bit(&mut models.choice[0]) {
        coder.tree(&mut models.low[place & 15]) - 8 + 2
    } else if !coder.bit(&mut models.choice[1]) {
        coder.tree(&mut models.middle[place & 15]) - 8 + 10
    } else {
        coder.tree(&mut models.high) - 256 + 18
    }
}

/// Decodes the distance of a new match, less one.
#[inline(always)]
fn distance(coder: &mut RangeDecoder<'_>, models: &mut Models, length: usize) -> u32 {
    let slot = coder.tree(&mut models.slot[(length - 2).min(3)]) - 64;
    if slot < 4 {
        return slot as u32;
    }
    let bits = slot as u32 / 2 - 1;
    let high = 2 | (slot as u32 & 1);
    if slot < 14 {
        let high = high << bits;
        // The models of the slots lie one after the other.
        let first = high as usize - slot;
        return high + coder.reverse_tree(&mut models.middle, first, bits);
    }
    let high = coder.direct(high, bits - 4);
    high << 4 | coder.reverse_tree(&mut models.low, 0, 4)
}
