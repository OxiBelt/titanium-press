//! Chooses tokens by rules of thumb, for the fast levels.
//!
//! The rules are those of the fast mode of the LZMA SDK and of liblzma. A
//! repeat of a recent distance is worth a match that is a little longer. A
//! nearer match is worth one that is a byte longer and much farther back.
//! And a match has to wait if the next position has a better one.

use super::chains::Chains;
use super::matches::{Matches, Short, Source, repeats};
use super::model::{MAX_MATCH, MIN_MATCH, Place, Token};

/// The most bytes that [`Fast::next`] goes on.
pub(super) const MAX_STEP: usize = MAX_MATCH;

/// The parser with its memory.
pub(super) struct Fast {
    matches: Matches,
    /// Whether `matches` are those at the position to go on from.
    waiting: bool,
    pub(super) place: Place,
    pub(super) short: Short,
}

/// Whether the second distance is so much larger that it costs more than a
/// byte of length.
#[inline(always)]
fn much_farther(near: u32, far: u32) -> bool {
    far >> 7 > near
}

impl Fast {
    pub(super) fn new() -> Self {
        Self {
            matches: Matches::NONE,
            waiting: false,
            place: Place::START,
            short: Short::new(),
        }
    }

    /// Forgets the matches that were read ahead, before the parser goes on
    /// somewhere else.
    pub(super) fn stop(&mut self) {
        self.waiting = false;
    }

    /// Finds the matches at `at`.
    #[inline(always)]
    fn search(&mut self, source: Source<'_>, chains: &Chains<'_>, at: usize) {
        let limit = (source.end - at).min(MAX_MATCH);
        self.matches.start(self.short.find(source.block, at), limit);
        chains.search(source, at, limit, &mut self.matches);
    }

    #[inline(always)]
    fn take(&mut self, token: Token, emit: &mut impl FnMut(Token)) {
        self.place.advance(token);
        emit(token);
    }

    /// Takes a match whose positions up to `known` the tables have already.
    #[inline(always)]
    fn copy(
        &mut self,
        source: Source<'_>,
        at: usize,
        token: Token,
        known: usize,
        emit: &mut impl FnMut(Token),
    ) -> usize {
        self.take(token, emit);
        let end = at + token.len as usize;
        for at in known + 1..end {
            self.short.insert(source.block, at);
        }
        end
    }

    /// Chooses the token for the next bytes from `at` on, which must be
    /// before the end. Returns where it goes on.
    #[inline(always)]
    pub(super) fn next(
        &mut self,
        source: Source<'_>,
        chains: &Chains<'_>,
        at: usize,
        emit: &mut impl FnMut(Token),
    ) -> usize {
        if !self.waiting {
            self.search(source, chains, at);
        }
        self.waiting = false;
        let block = source.block;
        let limit = (source.end - at).min(MAX_MATCH);

        let mut best = (0, 0);
        for (index, &rep) in self.place.reps.iter().enumerate() {
            let len = repeats(block, at, rep, limit);
            if len > best.0 {
                best = (len, index as u32);
                if len >= source.nice {
                    break;
                }
            }
        }
        let rep = Token {
            back: best.1,
            len: best.0 as u32,
        };
        if best.0 >= source.nice {
            return self.copy(source, at, rep, at, emit);
        }
        let mut count = self.matches.count();
        let (mut len, mut distance) = self.matches.longest();
        if len < source.nice && len >= MIN_MATCH {
            while count > 1 {
                let (shorter, nearer) = self.matches.get(count - 2);
                if len != shorter + 1 || !much_farther(nearer, distance) {
                    break;
                }
                (len, distance) = (shorter, nearer);
                count -= 1;
            }
            if len == 2 && distance >= 0x80 {
                len = 1;
            }
        }
        let long = len >= source.nice;
        if !long
            && best.0 >= MIN_MATCH
            && (best.0 + 1 >= len
                || (best.0 + 2 >= len && distance > 1 << 9)
                || (best.0 + 3 >= len && distance > 1 << 15))
        {
            return self.copy(source, at, rep, at, emit);
        }
        let token = Token {
            back: distance.wrapping_add(4),
            len: len as u32,
        };
        if long {
            return self.copy(source, at, token, at, emit);
        }
        if len < MIN_MATCH || limit <= MIN_MATCH {
            self.take(Token::LITERAL, emit);
            return at + 1;
        }

        // Look at the next position.
        self.search(source, chains, at + 1);
        self.waiting = true;
        let (next, next_distance) = self.matches.longest();
        let better = next >= MIN_MATCH
            && ((next >= len && next_distance < distance)
                || (next == len + 1 && !much_farther(distance, next_distance))
                || next > len + 1
                || (next + 1 >= len && len >= 3 && much_farther(next_distance, distance)));
        // `len` and 3 are at most `limit`, so this stays before the end.
        let enough = (len - 1).max(MIN_MATCH);
        let better = better
            || self
                .place
                .reps
                .iter()
                .any(|&rep| repeats(block, at + 1, rep, enough) == enough);
        if better {
            self.take(Token::LITERAL, emit);
            return at + 1;
        }
        self.waiting = false;
        self.copy(source, at, token, at + 1, emit)
    }
}
