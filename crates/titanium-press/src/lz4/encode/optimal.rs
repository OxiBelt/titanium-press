//! Levels 3 to 12: the smallest sequences for the longest matches that the
//! hash chains find.
//!
//! A match is taken as it is if no other one overlaps its end. Else all
//! matches of such a cluster are found first. The distance of a match always
//! takes two bytes, so for each position only the match that ends last is
//! worth knowing: it can be cut to any length. Then the parser goes backward
//! through the cluster. For each position it finds the size of the rest of
//! the cluster, for the best way to go on after a literal or a match.

use alloc::vec;
use alloc::vec::Vec;

use super::chain::Chains;
use super::sequence::{LAST_LITERALS, MATCH_MARGIN, Sequences, common, common_before, u32_at};
use super::{Parser, Span};
use crate::lz4::block::{MAX_CODE, MAX_DISTANCE, MIN_MATCH};

/// The most positions of a cluster.
const CLUSTER: usize = 1 << 12;
/// A match at least this long is taken as it is. The length of a shorter one
/// fits in a byte.
const NICE: usize = 256;
/// The shortest match, and the longest one whose length is in the token.
const MIN: u8 = MIN_MATCH as u8;
const SHORT: u8 = (MIN_MATCH + MAX_CODE - 1) as u8;
/// So many bytes that are compared count as another candidate.
const WORK: usize = 64;

/// A match of `len` bytes at `start`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Match {
    start: usize,
    len: usize,
    distance: usize,
}

impl Match {
    const fn end(&self) -> usize {
        self.start + self.len
    }
}

/// The positions that a search looks at.
struct Search<'a> {
    window: &'a [u8],
    /// The start of the cluster. No match starts before it.
    low: usize,
    /// No match goes beyond this position.
    end: usize,
}

/// What the parser knows of a position.
#[derive(Clone, Copy, Default)]
struct Node {
    /// The bytes from here to the end of the match that ends last, which are
    /// no match if they are too few. Then the length of the best step: of a
    /// match, or 0 for a literal.
    len: u8,
    distance: u16,
}

/// The parser of levels 3 to 12.
#[derive(Clone)]
pub(super) struct Optimal {
    chains: Chains,
    /// The most candidates of a search. Those with many equal bytes count
    /// as several, so no input makes a search much longer.
    depth: usize,
    nodes: Vec<Node>,
    /// The size of the rest of the cluster from each position on. What comes
    /// after the cluster is taken to cost nothing.
    sizes: Vec<u16>,
}

impl Optimal {
    pub(super) fn new(depth: usize) -> Self {
        Self {
            chains: Chains::new(),
            depth,
            nodes: Vec::new(),
            sizes: Vec::new(),
        }
    }

    /// The longest match at `at`.
    #[inline(always)]
    fn longest(&self, search: &Search<'_>, at: usize) -> Option<Match> {
        let &Search { window, end, .. } = search;
        let first = u32_at(window, at);
        let mut from = self.chains.last(first)?;
        let (mut len, mut distance) = (MIN_MATCH - 1, 0);
        // The 4 bytes that end with the one behind the longest match.
        let mut last = first;
        let mut tries = self.depth;
        while at - from <= MAX_DISTANCE {
            if u32_at(window, from + len - 3) == last && u32_at(window, from) == first {
                let found = MIN_MATCH + common(window, from + MIN_MATCH, at + MIN_MATCH, end);
                if found > len {
                    (len, distance) = (found, at - from);
                    if at + len >= end {
                        break;
                    }
                    last = u32_at(window, at + len - 3);
                }
                tries = tries.saturating_sub(found / WORK);
            }
            if tries <= 1 {
                break;
            }
            tries -= 1;
            match self.chains.before(from) {
                Some(before) => from = before,
                None => break,
            }
        }
        (len >= MIN_MATCH).then_some(Match {
            start: at,
            len,
            distance,
        })
    }

    /// Looks for the matches with the 4 bytes at `at` and notes those that
    /// end later than all before, for the positions up to `at`. Returns the
    /// one that ends last, or a long one.
    #[inline(always)]
    fn around(&mut self, search: &Search<'_>, at: usize) -> Option<Match> {
        let &Search { window, low, end } = search;
        let first = u32_at(window, at);
        let mut from = self.chains.last(first)?;
        let mut best: Option<Match> = None;
        let mut tries = self.depth;
        while at - from <= MAX_DISTANCE {
            if u32_at(window, from) == first {
                let distance = at - from;
                let start = at - common_before(window, from, at, low);
                tries = tries.saturating_sub((at - start) / WORK);
                let nodes = &mut self.nodes[start - low..=at - low];
                // It only helps if it has the byte behind the match that is
                // known for its start.
                let behind = start + usize::from(nodes[0].len);
                if window[behind - distance] == window[behind] {
                    let after = common(window, from + MIN_MATCH, at + MIN_MATCH, end);
                    let found = Match {
                        start,
                        len: at + MIN_MATCH + after - start,
                        distance,
                    };
                    if found.len >= NICE {
                        return Some(found);
                    }
                    for (i, node) in nodes.iter_mut().enumerate() {
                        if usize::from(node.len) >= found.len - i {
                            break;
                        }
                        node.len = (found.len - i) as u8;
                        node.distance = distance as u16;
                    }
                    if best.is_none_or(|best| found.end() > best.end()) {
                        best = Some(found);
                    }
                    tries = tries.saturating_sub((found.end() - at) / WORK);
                }
            }
            if tries <= 1 {
                break;
            }
            tries -= 1;
            match self.chains.before(from) {
                Some(before) => from = before,
                None => break,
            }
        }
        best
    }

    /// Notes `found` for its positions from `at` on.
    #[inline(always)]
    fn note(&mut self, low: usize, at: usize, found: &Match) {
        let end = found.end();
        let nodes = &mut self.nodes[at - low..end - low];
        for (i, node) in nodes.iter_mut().enumerate() {
            node.len = (end - at - i) as u8;
            node.distance = found.distance as u16;
        }
    }

    /// Finds the matches that overlap `first`, and those that overlap them.
    /// Adds the best way to use them to `sequences`, whose data starts `base`
    /// bytes before the window. No match in it starts at `stop` or later.
    /// Returns the end of the last one.
    fn cluster(
        &mut self,
        search: &Search<'_>,
        stop: usize,
        first: Match,
        base: usize,
        sequences: &mut Sequences<'_>,
    ) -> usize {
        let low = search.low;
        // Beyond this position, no more matches are looked for.
        let far = stop.min(low + CLUSTER - NICE);
        let mut found = first;
        let mut single = true;
        'grow: while found.len < NICE && found.end() < search.end {
            // A match that ends later has the byte behind this one, so it
            // is around one of the last 3 bytes or starts there.
            let end = found.end();
            for at in end - 3..end.min(far) {
                self.chains.insert(search.window, at);
                let next = if at == end - 3 {
                    if single {
                        self.note(low, low, &found);
                    }
                    self.around(search, at)
                } else {
                    self.longest(search, at)
                };
                if let Some(next) = next {
                    if next.len < NICE {
                        self.note(low, at, &next);
                    }
                    found = next;
                    single = false;
                    continue 'grow;
                }
            }
            break;
        }
        if single {
            sequences.push(base + low, found.distance, found.len);
            return found.end();
        }
        let end = if found.len < NICE {
            found.end()
        } else {
            found.start
        };
        // A match goes on at each position up to its end, but none may start
        // so late.
        if stop < end {
            self.nodes[stop - low..end - low].fill(Node::default());
        }
        self.choose(end - low);
        let mut at = low;
        while at < end {
            let node = self.nodes[at - low];
            if node.len > 0 {
                sequences.push(base + at, node.distance.into(), node.len.into());
                at += usize::from(node.len);
            } else {
                at += 1;
            }
        }
        // The match before a long one may have a part of it.
        if at < stop && at + MIN_MATCH <= found.end() {
            sequences.push(base + at, found.distance, found.end() - at);
            at = found.end();
        }
        at
    }

    /// Finds the best step for each of `count` positions.
    fn choose(&mut self, count: usize) {
        // There is room for the longest step from the last position.
        self.sizes[count..count + NICE].fill(0);
        // The literals from here on, and when their length takes another
        // byte.
        let mut run = 0;
        let mut more = MAX_CODE;
        for i in (0..count).rev() {
            let Some(sizes) = self.sizes[i..].first_chunk::<NICE>() else {
                return;
            };
            // The size with a step of a length, and then the length, so that
            // the longest of the best steps is the least number.
            let step = |len: u8, size: u32| {
                (u32::from(sizes[usize::from(len)]) + size) << 8 | u32::from(u8::MAX - len)
            };
            run += 1;
            let mut best = step(1, 1);
            if run == more {
                best += 1 << 8;
                more += 255;
            }
            let longest = self.nodes[i].len;
            let mut len = 0;
            if longest >= MIN {
                // What is left of a match is a match too, if it has 4
                // bytes. So a shorter length only pays if that leaves
                // enough of another match, or if it takes a byte less.
                let take = |len: u8| step(len, 3 + u32::from(len > SHORT));
                let mut shortest = take(longest)
                    .min(take((longest - 1).max(MIN)))
                    .min(take((longest - 2).max(MIN)))
                    .min(take((longest - 3).max(MIN)));
                if longest > SHORT + 3 {
                    shortest = shortest.min(take(SHORT));
                }
                if shortest >> 8 < best >> 8 {
                    best = shortest;
                    len = u8::MAX - best as u8;
                    run = 0;
                    more = MAX_CODE;
                }
            }
            self.sizes[i] = (best >> 8) as u16;
            self.nodes[i].len = len;
        }
    }
}

impl Parser for Optimal {
    fn restart(&mut self, _: &[u8], _: &Span) {
        // The first search adds the history.
        self.chains.restart();
    }

    fn parse(&mut self, data: &[u8], span: &Span, sequences: &mut Sequences<'_>) {
        let base = span.window;
        let window = &data[base..span.end];
        let start = span.start - base;
        if window.len() - start <= MATCH_MARGIN {
            return;
        }
        if self.nodes.is_empty() {
            self.nodes = vec![Node::default(); CLUSTER];
            self.sizes = vec![0; CLUSTER + NICE];
        }
        // The first position that no match starts at.
        let stop = window.len() - MATCH_MARGIN + 1;
        let mut search = Search {
            window,
            low: start,
            end: window.len() - LAST_LITERALS,
        };
        while search.low < stop {
            self.chains.insert(window, search.low);
            search.low = match self.longest(&search, search.low) {
                Some(found) => self.cluster(&search, stop, found, base, sequences),
                None => search.low + 1,
            };
        }
    }
}
