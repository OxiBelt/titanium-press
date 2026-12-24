//! What a segment does to the state of the encoder.
//!
//! The state behind a segment depends on the state before it, but a thread
//! can work out how without knowing that: a [`Map`]. Applying the maps one
//! after the other takes far less time than coding the segments does, and
//! gives the threads the states that they code the segments with.
//!
//! - *The probabilities.* Which bits the contexts get does not depend on
//!   their probabilities. A bit moves the probability of its context
//!   towards itself and never lets a larger one get below a smaller one. So
//!   if the lowest and the highest possible probability have become the
//!   same after some bits, all others have as well. The map follows these
//!   two. Most contexts that are used often end with a known probability.
//!   For the others the map has their bits.
//! - *The kinds of the latest tokens.* After three tokens they are known: a
//!   segment starts with a literal or a match whose distance is given,
//!   since its parser knows no earlier distance, and then all states lead
//!   to the same one. So only three tokens have to wait for the real state.
//! - *The latest distances.* The segment replaces them or moves them on.

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::model::{CONTEXTS, Model, Place, Sink, Token, adapt};
use super::parse::{Parsed, Run};
use super::range::{Carry, Reset};

/// The tokens after which the kind of the latest ones is known.
const WAITING: usize = 3;

/// The bits never move a probability out of these bounds.
pub(super) const LOWEST: u16 = 31;
pub(super) const HIGHEST: u16 = 2017;

/// The effect of a segment on the state.
pub(super) enum Map {
    /// The state starts over in the segment, so the end is known.
    Known(Model, Place),
    /// What the tokens after the first ones do.
    Tracks(Box<Tracks>),
}

/// Follows the lowest and the highest probability of each context.
pub(super) struct Tracks {
    low: [u16; CONTEXTS],
    high: [u16; CONTEXTS],
    /// The bits of the contexts where they still differ: the number of the
    /// context and, as the highest bit, the bit.
    log: Vec<u16>,
    /// The place at the end if the segment had started at [`NUMBERED`].
    place: Place,
}

/// Numbers in place of the distances before the segment. No distance is so
/// large.
const NUMBERED: Place = Place {
    state: 0,
    reps: [u32::MAX - 3, u32::MAX - 2, u32::MAX - 1, u32::MAX],
};

impl Sink for Tracks {
    #[inline(always)]
    fn bit(&mut self, context: usize, bit: u32) {
        let context = context % CONTEXTS;
        let (low, high) = (&mut self.low[context], &mut self.high[context]);
        if *low == *high {
            *low = adapt(*low, bit);
            *high = *low;
        } else {
            *low = adapt(*low, bit);
            *high = adapt(*high, bit);
            self.log.push(context as u16 | (bit as u16) << 15);
        }
    }

    #[inline(always)]
    fn direct(&mut self, _value: u32, _count: u32) {}
}

impl Map {
    /// The map of the segment from `at` on in `block`. That is not the first
    /// one: its tokens can repeat the distances that a block starts with.
    pub(super) fn new(block: &[u8], at: usize, parsed: &Parsed) -> Self {
        let runs = parsed.runs_from(at);
        if let Some(stored) = runs.iter().rposition(|&(_, run, _)| is_stored(run)) {
            let (mut model, mut place) = (Model::new(), Place::START);
            for &(at, _, tokens) in &runs[stored + 1..] {
                replay(&mut model, &mut place, block, at, tokens);
            }
            return Self::Known(model, place);
        }
        let mut tracks = Box::new(Tracks {
            low: [LOWEST; CONTEXTS],
            high: [HIGHEST; CONTEXTS],
            log: Vec::new(),
            place: NUMBERED,
        });
        // Without stored data there is at most one run.
        if let Some(&(mut at, _, tokens)) = runs.first() {
            let (first, rest) = tokens.split_at(tokens.len().min(WAITING));
            let mut place = NUMBERED;
            for &token in first {
                place.advance(token);
                at += token.len as usize;
            }
            replay(&mut *tracks, &mut place, block, at, rest);
            tracks.place = place;
            let Tracks { low, high, log, .. } = &mut *tracks;
            log.retain(|&entry| {
                let context = usize::from(entry) % CONTEXTS;
                low[context] != high[context]
            });
        }
        Self::Tracks(tracks)
    }

    /// Moves `carry` from the start of the segment, at `at` in `block`, to
    /// its end.
    pub(super) fn apply(&self, carry: &mut Carry, block: &[u8], at: usize, parsed: &Parsed) {
        for (_, run, tokens) in parsed.runs_from(at) {
            if is_stored(run) {
                carry.reset = carry.reset.after_stored();
            } else if !tokens.is_empty() {
                carry.reset = Reset::Nothing;
            }
        }
        match self {
            Self::Known(model, place) => {
                carry.model.table.copy_from_slice(&model.table[..]);
                carry.place = *place;
            }
            Self::Tracks(tracks) => tracks.apply(carry, block, at, &parsed.tokens),
        }
    }
}

impl Tracks {
    fn apply(&self, carry: &mut Carry, block: &[u8], at: usize, tokens: &[Token]) {
        let before = carry.place.reps;
        let first = &tokens[..tokens.len().min(WAITING)];
        replay(&mut carry.model, &mut carry.place, block, at, first);
        let tracks = self.low.iter().zip(&self.high);
        for (p, (&low, &high)) in carry.model.table.iter_mut().zip(tracks) {
            if low == high {
                *p = low;
            }
        }
        for &entry in &self.log {
            carry.model.bit(entry.into(), u32::from(entry >> 15));
        }
        if first.len() == WAITING {
            carry.place.state = self.place.state;
        }
        let number = |rep| NUMBERED.reps.iter().position(|&number| number == rep);
        carry.place.reps = self
            .place
            .reps
            .map(|rep| number(rep).map_or(rep, |number| before[number]));
    }
}

fn is_stored(run: Run) -> bool {
    matches!(run, Run::Stored(_))
}

/// Hands the bits of `tokens`, which start at `at`, to `sink`.
fn replay<S: Sink>(sink: &mut S, place: &mut Place, block: &[u8], mut at: usize, tokens: &[Token]) {
    // A copy, so that it can stay in registers.
    let mut now = *place;
    for &token in tokens {
        now.code(sink, block, at, token);
        at += token.len as usize;
    }
    *place = now;
}
