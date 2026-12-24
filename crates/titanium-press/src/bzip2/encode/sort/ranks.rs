//! The order of the stars by the places of later stars.
//!
//! Long repeats would take many looks at the text. But the stars of a group
//! have `depth` bits in common, in which other stars begin, and the order of
//! these is known in part. Say that two later stars of one member begin in
//! the common bits, each with the whole code of its first byte. Then all
//! members have a star at the first of these two places: a smaller byte than
//! the one before it, with a larger byte after its run. The larger byte is
//! in the common bits, too, because the run cannot go on to the second star,
//! which has a smaller byte than the one before it. As the members are equal
//! up to their stars at this place, they sort like these stars.
//!
//! The *rank* of a star is the place of the first star of its group in the
//! list, or its own place if it has no equal. Different ranks are in the
//! right order from the start on. So a group is sorted by the ranks of the
//! farthest stars that all members have at the same place. Members that stay
//! equal have the bits up to these stars in common, and then all the bits
//! that the group of these stars has in common.
//!
//! # The order of the work
//!
//! A sweep visits the stars from the end of the text to its start. It sorts
//! a group when its first member comes, the *leader*, and again until the
//! leader has no equal any more. The stars later in the text were visited
//! before and have their places, which tells the leader from any other
//! member at once, and mostly the other ones from each other. So a long
//! repeat takes one step for each star, from its end to its start. Only the
//! first stars of a sweep look over the end of the text at stars that were
//! not visited yet.
//!
//! # Why the work is bounded
//!
//! Let every group have at least v + 1 later stars in sight, v ≥ 1, when
//! a sweep begins. Members that stay equal when their group is sorted have
//! v stars up to the farthest one in common and v + 1 more after that, so
//! that v has doubled. Every sweep sorts every group that is left, and there
//! are less than 2^19 stars. After 20 sweeps a group sees all stars, that
//! is, it consists of equal rotations and needs no order. In a sweep, a star
//! is sorted [`TRIES`] times at most. What is left of its group then waits
//! for the next one.

use alloc::vec::Vec;

use super::keys::{Coded, MAX_LEN};
use super::stars::{key, number, with_key};
use super::{POS_BITS, at_least};

/// How often a star is sorted in one sweep. More than two times are rare.
const TRIES: usize = 8;

/// The stars during a sweep.
struct Sweep<'a> {
    stars: &'a mut [u64],
    coded: &'a Coded<'a>,
    ranks: &'a mut [u32],
    /// The leaders of the groups as bits, for this sweep and the next one.
    leaders: &'a mut [u64],
    later: &'a mut [u64],
    /// The last star in sight of the group before.
    last_seen: usize,
}

/// Sorts the stars of the `open` groups, each of which has two later stars
/// in sight.
///
/// The result is the sum of the lengths of all groups that were sorted.
pub(super) fn settle(
    stars: &mut [u64],
    coded: &Coded<'_>,
    open: &[u32],
    ranks: &mut Vec<u32>,
    leaders: &mut [Vec<u64>; 2],
) -> usize {
    let count = stars.len();
    let ranks = at_least(ranks, count);
    for (place, &star) in (0..).zip(&*stars) {
        ranks[number(star)] = place;
    }
    let [leaders, later] = leaders.each_mut().map(|leaders| {
        leaders.clear();
        leaders.resize(count / 64 + 1, 0);
        &mut leaders[..]
    });
    for &rank in open {
        let start = rank as usize;
        let len = key(stars[start + 1]);
        for &star in &stars[start..start + len] {
            ranks[number(star)] = rank;
        }
        let leader = number(stars[start]);
        leaders[leader / 64] |= 1 << (leader % 64);
    }

    let mut sweep = Sweep {
        stars,
        coded,
        ranks,
        leaders,
        later,
        last_seen: 0,
    };
    let mut work = 0;
    while sweep.leaders.iter().any(|&word| word != 0) {
        for at in 0..sweep.leaders.len() {
            // A leader comes again at once while it has equals.
            while sweep.leaders[at] != 0 {
                let leader = at * 64 + sweep.leaders[at].trailing_zeros() as usize;
                sweep.leaders[at] &= sweep.leaders[at] - 1;
                work += sweep.sort(leader);
            }
        }
        core::mem::swap(&mut sweep.leaders, &mut sweep.later);
    }
    work
}

impl Sweep<'_> {
    /// Sorts the group of `leader` and returns its length.
    #[inline(always)]
    fn sort(&mut self, leader: usize) -> usize {
        let start = self.ranks[leader] as usize;
        let depth = key(self.stars[start]);
        // The key of the second star holds the tries, too.
        let about = key(self.stars[start + 1]);
        let len = about & ((1 << POS_BITS) - 1);
        let tries = (about >> POS_BITS) + 1;
        if len == 2 && self.sort_pair(start) {
            return len;
        }

        let end = start + len;
        let (skip, offset) = self.farthest(leader, depth);
        for star in &mut self.stars[start..end] {
            let later = match number(*star).checked_sub(skip) {
                Some(later) => later,
                None => number(*star) + self.ranks.len() - skip,
            };
            *star = with_key(*star, self.ranks[later] as usize);
        }
        sort_group(&mut self.stars[start..end]);
        let mut from = start;
        while from < end {
            // The stars with the same key stay together.
            let rank = key(self.stars[from]);
            let mut to = from;
            while to < end && key(self.stars[to]) == rank {
                self.ranks[number(self.stars[to])] = from as u32;
                to += 1;
            }
            if to - from > 1 {
                let more = if rank == start {
                    depth
                } else {
                    key(self.stars[rank])
                };
                self.open(from, to - from, depth.max(offset + more), tries);
            }
            from = to;
        }
        len
    }

    /// Sorts a pair by the next stars, which are at hand, and returns whether
    /// that was enough, as it mostly is.
    #[inline(always)]
    fn sort_pair(&mut self, start: usize) -> bool {
        let [a, b] = [start, start + 1].map(|place| number(self.stars[place]));
        if a == 0 {
            return false;
        }
        let (x, y) = (self.ranks[a - 1], self.ranks[b - 1]);
        let pair = if x < y { [a, b] } else { [b, a] };
        if x != y {
            for (place, star) in (start..).zip(pair) {
                self.stars[place] = star as u64;
                self.ranks[star] = place as u32;
            }
        }
        x != y
    }

    /// Notes a group that was sorted `tries` times in this sweep.
    #[inline(always)]
    fn open(&mut self, start: usize, len: usize, depth: usize, tries: usize) {
        let (leaders, tries) = match tries {
            TRIES => (&mut *self.later, 0),
            _ => (&mut *self.leaders, tries),
        };
        let leader = number(self.stars[start]);
        self.stars[start] = with_key(self.stars[start], depth);
        self.stars[start + 1] = with_key(self.stars[start + 1], tries << POS_BITS | len);
        if depth < self.coded.end {
            leaders[leader / 64] |= 1 << (leader % 64);
        }
    }

    /// The farthest star that all stars which share the first `depth` bits
    /// of `star` have at the same place: how many stars and how many bits
    /// later it is.
    ///
    /// In a long repeat, the last star in sight is the same one again and
    /// again, so that of the last call is tried first.
    #[inline(always)]
    fn farthest(&mut self, star: usize, depth: usize) -> (usize, usize) {
        let coded = self.coded;
        let seen = |skip: usize| {
            skip < coded.spots.len() && coded.distance(star, skip) + MAX_LEN as usize <= depth
        };
        let mut skip = star.saturating_sub(self.last_seen);
        if !seen(skip) || seen(skip + 1) {
            skip = 0;
            let mut step = 1;
            while seen(skip + step) {
                skip += step;
                step *= 2;
            }
            while step > 1 {
                step /= 2;
                if seen(skip + step) {
                    skip += step;
                }
            }
            self.last_seen = star.saturating_sub(skip);
        }
        // The last one in sight may not be a star in the text of all others.
        let skip = skip.saturating_sub(1);
        (skip, coded.distance(star, skip))
    }
}

/// Sorts the stars of a group, which are in the order of their numbers, by
/// their new keys.
///
/// In a text that repeats a short piece again and again, all but the first
/// ones of a large group often have the same key, that of the group itself.
/// These are not sorted again.
fn sort_group(stars: &mut [u64]) {
    if stars.len() > 50 {
        let descent = stars.windows(2).rposition(|pair| pair[0] > pair[1]);
        let same = descent.map_or(0, |at| at + 1);
        let first = stars[same];
        if key(first) == key(stars[stars.len() - 1]) {
            stars[..same].sort_unstable();
            let below = stars[..same].partition_point(|&star| star < first);
            stars[below..].rotate_left(same - below);
            return;
        }
    }
    stars.sort_unstable();
}
