//! Chooses the tokens that cost the least.
//!
//! The parser looks at many ways to divide the next bytes into tokens at
//! once: for every position it keeps the cheapest way there that it knows,
//! and tries each token from there on. It stops where all ways meet, or at
//! a match that is so long that nothing better can come. The prices are
//! those of a model that learns from the tokens chosen so far. This is the
//! method of the LZMA SDK and of liblzma.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ops::Range;

use super::matches::{Matches, Short, Source, older, repeats};
use super::model::{
    IS_MATCH, IS_REP, IS_REP0, IS_REP0_LONG, MAX_MATCH, MIN_MATCH, Model, Place, Token, slot_set,
};
use super::price::Prices;
use crate::trees::{Reader, common, unpack};

/// The most positions that the parser looks ahead.
const AHEAD: usize = 2048;

/// The prices of distances follow the model after this many matches, and
/// those of lengths after this many tokens with a length.
const MATCHES_PER_UPDATE: u32 = 128;
const LENGTHS_PER_UPDATE: u32 = 64;

/// The shortest match in the lists that a dry run which prefers literals
/// takes from anywhere.
const LEAST_FAR: usize = 8;

/// The most bytes that [`Optimal::next`] goes on.
pub(super) const MAX_STEP: usize = AHEAD + MAX_MATCH;

/// The cheapest way to a position that is known, with its last tokens: at
/// most a token, a literal and a repeat of the latest distance.
#[derive(Clone, Copy)]
struct Way {
    price: u32,
    last: Token,
    /// Whether there is a literal before the last token, and the token
    /// before that, with a length of 0 for none.
    literal: bool,
    first: Token,
    /// The place behind the last token.
    place: Place,
}

const NONE: Token = Token { back: 0, len: 0 };

impl Way {
    const UNREACHED: Self = Self {
        price: u32::MAX,
        last: NONE,
        literal: false,
        first: NONE,
        place: Place::START,
    };

    /// The bytes of the last tokens.
    fn len(&self) -> usize {
        (self.first.len + u32::from(self.literal) + self.last.len) as usize
    }
}

/// The parser with its memory.
pub(super) struct Optimal {
    ways: Box<[Way; AHEAD + 1]>,
    matches: Matches,
    /// Whether `matches` are those at the position to go on from.
    waiting: bool,
    prices: Prices,
    /// Tokens until the prices are worked out again.
    matches_left: u32,
    lengths_left: u32,
    model: Model,
    pub(super) place: Place,
    pub(super) short: Short,
    /// Positions that pass over the matches in the lists that are shorter
    /// than [`LEAST_FAR`] and go back to data before all of them.
    apart: Range<usize>,
}

impl Optimal {
    pub(super) fn new() -> Self {
        Self {
            ways: Box::new([Way::UNREACHED; AHEAD + 1]),
            matches: Matches::NONE,
            waiting: false,
            prices: Prices::new(),
            matches_left: 0,
            lengths_left: 0,
            model: Model::new(),
            place: Place::START,
            short: Short::new(),
            apart: 0..0,
        }
    }

    /// Starts over with a model that has not learned anything.
    pub(super) fn reset(&mut self) {
        self.model.reset();
        self.place = Place::START;
        self.matches_left = 0;
        self.lengths_left = 0;
        self.apart = 0..0;
    }

    /// Prepares a dry run from `start` to `end` that takes literals where
    /// one with a new model may not find out how cheap they are.
    ///
    /// A new model takes every literal for 8 bits. A short match far back
    /// costs less, and in the digits of hashes, for one, there is such a
    /// match nearly everywhere. A parser that takes these matches from the
    /// first byte on never learns that the literals cost only 4 bits each.
    /// So the model learns all bytes as literals here, and up to `middle`
    /// the parser passes over such matches.
    pub(super) fn prefer_literals(
        &mut self,
        block: &[u8],
        start: usize,
        middle: usize,
        end: usize,
    ) {
        let mut before = if start == 0 { 0 } else { block[start - 1] };
        for &byte in &block[start..end] {
            self.model.learn_literal(before, byte);
            before = byte;
        }
        self.apart = start..middle;
    }

    /// Forgets the matches that were read ahead, before the parser goes on
    /// somewhere else.
    pub(super) fn stop(&mut self) {
        self.waiting = false;
    }

    /// Reads the matches at `at`.
    #[inline(always)]
    fn read(&mut self, source: Source<'_>, reader: &mut Reader<'_>, at: usize) {
        let block = source.block;
        let avail = (source.end - at).min(MAX_MATCH);
        self.matches.start(self.short.find(block, at), avail);
        let far = if at < self.apart.end {
            at - self.apart.start
        } else {
            usize::MAX
        };
        for &word in reader.matches(source.base + at as u32) {
            let (len, distance) = unpack(word);
            // A block starts with an empty dictionary, and the lists go on
            // from the matches in the block to those before it.
            if distance as usize >= at {
                break;
            }
            if distance as usize >= far && len < LEAST_FAR {
                continue;
            }
            if len >= avail {
                self.matches.push(avail, distance);
                break;
            }
            let len = if len == source.nice {
                common(block, at - distance as usize - 1, at, len, avail)
            } else {
                len
            };
            self.matches.push(len, distance);
        }
    }

    /// Passes over the positions after a long match.
    fn skip(&mut self, source: Source<'_>, reader: &mut Reader<'_>, from: usize, to: usize) {
        for at in from..to {
            self.short.insert(source.block, at);
            reader.matches(source.base + at as u32);
        }
    }

    /// Takes a token and lets the model learn from it.
    #[inline(always)]
    fn take(&mut self, block: &[u8], at: usize, token: Token, tokens: &mut Vec<Token>) {
        self.place.code(&mut self.model, block, at, token);
        if !token.is_literal() {
            self.lengths_left = self.lengths_left.saturating_sub(1);
            if token.back >= 4 {
                self.matches_left = self.matches_left.saturating_sub(1);
            }
        }
        tokens.push(token);
    }

    /// Adds the tokens for the next bytes from `at` on, which must be before
    /// the end. Returns where it goes on.
    pub(super) fn next(
        &mut self,
        source: Source<'_>,
        reader: &mut Reader<'_>,
        at: usize,
        tokens: &mut Vec<Token>,
    ) -> usize {
        if self.matches_left == 0 {
            self.prices.update_distances(&self.model);
            self.matches_left = MATCHES_PER_UPDATE;
        }
        if self.lengths_left == 0 {
            self.prices.update_lengths(&self.model);
            self.lengths_left = LENGTHS_PER_UPDATE;
        }
        if !self.waiting {
            self.read(source, reader, at);
        }
        self.waiting = false;

        // A long match is taken without a look at anything else.
        let block = source.block;
        let limit = (source.end - at).min(MAX_MATCH);
        let (longest, distance) = self.matches.longest();
        let mut best = (0, 0);
        for (index, &rep) in self.place.reps.iter().enumerate() {
            let len = repeats(block, at, rep, limit);
            if len > best.0 {
                best = (len, index);
            }
        }
        let long = if best.0 >= source.nice {
            Some((best.0, best.1 as u32))
        } else if longest >= source.nice {
            Some((longest, distance + 4))
        } else {
            None
        };
        if let Some((len, back)) = long {
            let token = Token {
                back,
                len: len as u32,
            };
            self.take(block, at, token, tokens);
            self.skip(source, reader, at + 1, at + len);
            return at + len;
        }
        if best.0 < MIN_MATCH
            && longest < MIN_MATCH
            && older(at, self.place.reps[0]).is_none_or(|older| block[older] != block[at])
        {
            self.take(block, at, Token::LITERAL, tokens);
            return at + 1;
        }

        // Find the cheapest way to the first position where all ways meet.
        let limit = (source.end - at).min(AHEAD);
        self.ways[0].price = 0;
        self.ways[0].place = self.place;
        let mut end = 0;
        let mut now = 0;
        loop {
            self.extend(source, at, now, limit, &mut end);
            now += 1;
            if now == end {
                break;
            }
            self.read(source, reader, at + now);
            if self.matches.longest().0 >= source.nice {
                self.waiting = true;
                break;
            }
            self.arrive(now);
        }

        // Turn the way back into its tokens.
        let mut to = now;
        let mut next = Way::UNREACHED;
        while to != 0 {
            let from = to - self.ways[to].len();
            core::mem::swap(&mut self.ways[to], &mut next);
            // `next` is now the way to `to`; it is stored where it starts.
            to = from;
        }
        self.ways[0] = next;
        let mut from = 0;
        while from != now {
            let way = self.ways[from];
            let to = from + way.len();
            let mut at = at + from;
            if way.first.len != 0 {
                self.take(block, at, way.first, tokens);
                at += way.first.len as usize;
            }
            if way.literal {
                self.take(block, at, Token::LITERAL, tokens);
                at += 1;
            }
            self.take(block, at, way.last, tokens);
            from = to;
        }
        at + now
    }

    /// Works out the place behind the cheapest way to position `now`.
    #[inline(always)]
    fn arrive(&mut self, now: usize) {
        let way = self.ways[now];
        let mut place = self.ways[now - way.len()].place;
        if way.literal {
            if way.first.len != 0 {
                place.advance(way.first);
            }
            place.advance(Token::LITERAL);
        }
        place.advance(way.last);
        self.ways[now].place = place;
    }

    /// Reaches positions up to `to`.
    #[inline(always)]
    fn reach(&mut self, end: &mut usize, to: usize) {
        while *end < to {
            *end += 1;
            self.ways[*end].price = u32::MAX;
        }
    }

    /// Keeps a way to `to` if it is the cheapest one.
    #[inline(always)]
    fn offer(&mut self, to: usize, price: u32, last: Token, literal: bool, first: Token) {
        let way = &mut self.ways[to];
        if price < way.price {
            way.price = price;
            way.last = last;
            way.literal = literal;
            way.first = first;
        }
    }

    /// Tries every token from the position `now` after `at` on.
    #[inline(always)]
    fn extend(
        &mut self,
        source: Source<'_>,
        start: usize,
        now: usize,
        limit: usize,
        end: &mut usize,
    ) {
        let block = source.block;
        let at = start + now;
        let position = at % 4;
        let Way { price, place, .. } = self.ways[now];
        let state = usize::from(place.state);
        let avail = limit - now;
        self.reach(end, now + 1);

        // A literal.
        let byte = block[at];
        let before = if at == 0 { 0 } else { block[at - 1] };
        let expected = older(at, place.reps[0]).map(|older| block[older]);
        let kind = IS_MATCH + state * 4 + position;
        let literal = price
            + self.model.price(kind, 0)
            + match expected {
                Some(expected) if state >= 7 => {
                    self.model.matched_literal_price(before, byte, expected)
                }
                _ => self.model.literal_price(before, byte),
            };
        let mut single = literal < self.ways[now + 1].price;
        self.offer(now + 1, literal, Token::LITERAL, false, NONE);

        // A repeat of one byte.
        let any_match = price + self.model.price(kind, 1);
        let any_rep = any_match + self.model.price(IS_REP + state, 1);
        if expected == Some(byte) {
            let price = any_rep
                + self.model.price(IS_REP0 + state, 0)
                + self.model.price(IS_REP0_LONG + state * 4 + position, 0);
            if price <= self.ways[now + 1].price {
                self.ways[now + 1].price = u32::MAX;
                self.offer(now + 1, price, Token { back: 0, len: 1 }, false, NONE);
                single = true;
            }
        }
        if avail < MIN_MATCH {
            return;
        }

        // A literal and a repeat after it.
        if !single && expected.is_some_and(|expected| expected != byte) {
            let rep = place.reps[0];
            let state = Place::after_literal(place.state);
            let len = repeats(block, at + 1, rep, (avail - 1).min(source.nice));
            if len >= MIN_MATCH {
                self.offer_repeat(at + 1, now + 1, literal, state, len, NONE, end);
            }
        }

        // Repeats of the latest distances.
        let short = avail.min(source.nice);
        let mut shortest = MIN_MATCH;
        for (index, &rep) in place.reps.iter().enumerate() {
            let len = repeats(block, at, rep, short);
            if len < MIN_MATCH {
                continue;
            }
            self.reach(end, now + len);
            let price = any_rep + self.model.rep_price(index, state, position);
            for len in MIN_MATCH..=len {
                let price = price + self.prices.rep_len(position, len);
                let last = Token {
                    back: index as u32,
                    len: len as u32,
                };
                self.offer(now + len, price, last, false, NONE);
            }
            if index == 0 {
                shortest = len + 1;
            }
            let first = Token {
                back: index as u32,
                len: len as u32,
            };
            let price = price + self.prices.rep_len(position, len);
            let state = Place::after_rep(place.state);
            self.extend_copy(source, at, now, avail, rep, first, price, state, end);
        }

        // Matches.
        let count = self.matches.count();
        let any_match = any_match + self.model.price(IS_REP + state, 0);
        let mut len = shortest;
        for index in 0..count {
            let (longest, distance) = self.matches.get(index);
            let longest = longest.min(short);
            if longest < len {
                continue;
            }
            self.reach(end, now + longest);
            let far = any_match + self.prices.distance(distance, 3);
            while len <= longest {
                let price = self.prices.match_len(position, len)
                    + if len < MIN_MATCH + 3 {
                        any_match + self.prices.distance(distance, slot_set(len))
                    } else {
                        far
                    };
                let last = Token {
                    back: distance + 4,
                    len: len as u32,
                };
                self.offer(now + len, price, last, false, NONE);
                len += 1;
            }
            let first = Token {
                back: distance + 4,
                len: longest as u32,
            };
            let price = any_match
                + self.prices.match_len(position, longest)
                + self.prices.distance(distance, slot_set(longest));
            let state = Place::after_match(place.state);
            self.extend_copy(source, at, now, avail, distance, first, price, state, end);
        }
    }

    /// Tries a literal and a repeat of the same distance behind a copy,
    /// which goes on so if a single byte has changed.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn extend_copy(
        &mut self,
        source: Source<'_>,
        at: usize,
        now: usize,
        avail: usize,
        distance: u32,
        first: Token,
        price: u32,
        state: u8,
        end: &mut usize,
    ) {
        let block = source.block;
        let len = first.len as usize;
        if avail < len + 1 + MIN_MATCH {
            return;
        }
        let limit = (avail - len - 1).min(source.nice);
        let more = repeats(block, at + len + 1, distance, limit);
        if more < MIN_MATCH {
            return;
        }
        let at = at + len;
        let expected = block[at - distance as usize - 1];
        let price = price
            + self
                .model
                .price(IS_MATCH + usize::from(state) * 4 + at % 4, 0)
            + self
                .model
                .matched_literal_price(block[at - 1], block[at], expected);
        let state = Place::after_literal(state);
        self.offer_repeat(at + 1, now + len + 1, price, state, more, first, end);
    }

    /// Offers a way that ends with a literal, to `now`, and a repeat of the
    /// latest distance.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn offer_repeat(
        &mut self,
        at: usize,
        now: usize,
        price: u32,
        state: u8,
        len: usize,
        first: Token,
        end: &mut usize,
    ) {
        let (state, position) = (usize::from(state), at % 4);
        let price = price
            + self.model.price(IS_MATCH + state * 4 + position, 1)
            + self.model.price(IS_REP + state, 1)
            + self.model.rep_price(0, state, position)
            + self.prices.rep_len(position, len);
        self.reach(end, now + len);
        let last = Token {
            back: 0,
            len: len as u32,
        };
        self.offer(now + len, price, last, true, first);
    }
}
