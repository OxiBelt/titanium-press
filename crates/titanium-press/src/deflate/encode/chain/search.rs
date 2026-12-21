//! Search a four-hop chain, optionally switching to a more selective
//! key once a substantial prefix is known.

use super::{Heads, MAX_MATCH, MIN_MATCH, NEAR, Refs, View, WSIZE, extend, hashes, u32_in};

/// Switch only in a deep search (levels 8 and 9). The first four
/// links give the recent candidates priority without any extra probes.
const DEEP: u32 = 32;
const RECENT: u32 = 4;

#[derive(Clone, Copy)]
struct Search<'a> {
    ring: View<'a>,
    pos: usize,
    nice: usize,
}

impl<const N: usize> Refs<'_, N> {
    /// Return the best improvement or the original length and zero.
    /// The length floor is at least two. Each depth unit allows one
    /// four-position link, including links after a change of key.
    #[inline(always)]
    pub(super) fn longest_match<const LONG: bool>(
        &self,
        ring: View<'_>,
        pos: usize,
        heads: Heads,
        mut best: usize,
        depth: u32,
        nice: usize,
    ) -> (usize, u16) {
        let at = pos as u16;
        let mut dist = 0;
        if best < MIN_MATCH {
            let d = at.wrapping_sub(heads.near);
            if usize::from(d.wrapping_sub(1)) < NEAR
                && (ring.u32_at(heads.near) ^ ring.u32_at(at)) << 8 == 0
            {
                best = MIN_MATCH;
                dist = d;
            }
        }
        let search = Search { ring, pos, nice };
        if LONG {
            self.walk::<false>(search, heads.link, best, dist, depth, 0)
        } else {
            self.walk::<true>(search, heads.link, best, dist, depth, 0)
        }
    }

    #[inline(always)]
    fn walk<const PRIMARY: bool>(
        &self,
        search: Search<'_>,
        mut link: u64,
        mut best: usize,
        mut best_dist: u16,
        mut depth: u32,
        shift: u16,
    ) -> (usize, u16) {
        let at = search.pos as u16;
        let x = search.ring.span(at);
        let here = u32_in(x, 0);
        let budget = depth;
        // Before the first wrap, unshifted positions come only from
        // history or zero. Subtracting a shift from a small position
        // can point before the start of the stream.
        let history = if PRIMARY {
            WSIZE
        } else {
            search.pos.min(WSIZE)
        };
        let mut tail = best.saturating_sub(3).min(MAX_MATCH - 3);
        let mut want = u32_in(x, tail);
        'walk: while depth != 0 {
            depth -= 1;
            let link_after = self.link((link >> 48) as u16);
            for hop in 0..4 {
                let key = (link >> (16 * hop)) as u16;
                let dist = at.wrapping_add(shift).wrapping_sub(key);
                if usize::from(dist.wrapping_sub(1)) >= history {
                    break 'walk;
                }
                let y = search.ring.span(key.wrapping_sub(shift));
                // A longer match shares the four bytes ending one
                // past the current best, as well as its first four.
                if u32_in(y, tail) == want && u32_in(y, 0) == here {
                    let len = extend(x, y, 4);
                    if len > best {
                        best = len;
                        best_dist = dist;
                        if len >= search.nice {
                            break 'walk;
                        }
                        tail = (len - 3).min(MAX_MATCH - 3);
                        want = u32_in(x, tail);
                    }
                }
            }
            // In particular, an empty chain can be all zeroes. Its
            // successor would repeat only candidates just examined.
            if link == link_after {
                break;
            }
            link = link_after;
            if PRIMARY && budget >= DEEP && depth == budget - RECENT && best >= 7 {
                return self.refine(search, link, best, best_dist, depth);
            }
        }
        (best, best_dist)
    }

    /// Any improvement must match the four-byte keys halfway through
    /// and at the end of the required prefix. Prefer the chain whose
    /// head skips the most recent history. This is a heuristic with
    /// stale or mixed-width chains. The byte checks remain mandatory.
    #[inline(never)]
    fn refine(
        &self,
        search: Search<'_>,
        mut link: u64,
        best: usize,
        dist: u16,
        depth: u32,
    ) -> (usize, u16) {
        let at = search.pos as u16;
        let x = search.ring.span(at);
        let mut shift = 0;
        let mut far = at.wrapping_sub(link as u16);
        for offset in [(best - 3) / 2, best - 3] {
            let (_, hash) = hashes(u32_in(x, offset));
            let head = self.head4[usize::from(hash)];
            let distance = at.wrapping_add(offset as u16).wrapping_sub(head);
            if distance > far {
                shift = offset as u16;
                far = distance;
                link = self.link(head) << 16 | u64::from(head);
            }
        }
        self.walk::<false>(search, link, best, dist, depth, shift)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deflate::Level;
    use crate::deflate::encode::chain::{
        BEYOND, Chain, PROBE_INTERVAL, RING_SIZE, Ring, SWEEP_INTERVAL, WSIZE,
    };

    #[test]
    fn a_shifted_empty_head_cannot_reach_before_the_stream() {
        let mut chain = Chain::new(Level::BEST.config());
        let tables = chain.tables.refs();
        // Everything in the ring matches, including the padding. A
        // shifted head of zero looks like a source at a negative offset.
        let ring = Ring::new();
        let search = Search {
            ring: ring.view(),
            pos: 19,
            nice: MAX_MATCH,
        };
        assert_eq!(tables.refine(search, 18, 8, 7, 16), (8, 7));
        // With a full history the same wrapped source is legitimate.
        let wrapped = Search {
            pos: RING_SIZE + search.pos,
            ..search
        };
        assert_eq!(tables.refine(wrapped, 18, 8, 7, 16), (MAX_MATCH, 24));
    }

    #[test]
    fn a_shifted_match_may_reach_exactly_one_window_back() {
        let mut chain = Chain::new(Level::BEST.config());
        let tables = chain.tables.refs();
        let ring = Ring::new();
        let search = Search {
            ring: ring.view(),
            pos: RING_SIZE + 4,
            nice: MAX_MATCH,
        };
        for distance in [WSIZE - 1, WSIZE, WSIZE + 1] {
            let key = (search.pos + 7 - distance) as u16;
            let result = tables.walk::<false>(search, u64::from(key), 10, 0, 1, 7);
            let expected = if distance <= WSIZE {
                (MAX_MATCH, distance as u16)
            } else {
                (10, 0)
            };
            assert_eq!(result, expected);
        }
    }

    #[test]
    fn a_zero_link_can_still_find_position_zero() {
        let mut chain = Chain::new(Level::BEST.config());
        let tables = chain.tables.refs();
        let mut ring = Ring::new();
        ring.write(0, b"abcdefghi!abcdefghi?");
        let got =
            tables.longest_match::<false>(ring.view(), 10, Heads::default(), 2, 128, MAX_MATCH);
        assert_eq!(got, (9, 10));
    }

    #[test]
    fn a_sweep_keeps_every_head_less_than_a_ring_size_back() {
        let mut chain = Chain::new(Level::BEST.config());
        let tables = &mut chain.tables;
        let pos = 50_000u16;
        let ages = [0, 1, WSIZE as u16, BEYOND, BEYOND + 1, 60_000, u16::MAX];
        for (head, &age) in tables.head4.iter_mut().zip(&ages) {
            *head = pos.wrapping_sub(age);
        }
        tables.sweep(pos);
        for (&head, &age) in tables.head4.iter().zip(&ages) {
            assert_eq!(pos.wrapping_sub(head), age.min(BEYOND), "{age}");
        }
    }

    #[test]
    fn streaming_keeps_every_head_less_than_a_ring_size_back() {
        use crate::deflate::encode::window::Stream;
        use crate::deflate::encode::writer::BitWriter;
        // A head is read at most this far behind the input written so
        // far: the sweep bound and the lookahead the parse leaves.
        let bound = usize::from(BEYOND) + SWEEP_INTERVAL + PROBE_INTERVAL + MAX_MATCH + 300;
        assert!(bound < RING_SIZE);
        let mut state = 17u32;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let input: Vec<u8> = (0..400_000)
            .map(|i| match (i / 20_000) % 3 {
                0 => b"acgt"[(next() % 4) as usize],
                1 => next() as u8,
                _ => b"the cat sat on a mat "[i % 21],
            })
            .collect();
        for level in [2, 6, 9] {
            let level = Level::new(level).unwrap_or_default();
            let mut stream = Stream::new(Chain::new(level.config()));
            let mut w = BitWriter::new();
            let mut out = Vec::new();
            let mut written = 0;
            for piece in input.chunks(7001) {
                stream.write(piece, &mut w, &mut out);
                written += piece.len();
                let end = written as u16;
                let heads = &stream.parser_mut().tables.head4;
                let oldest = heads
                    .iter()
                    .map(|&h| usize::from(end.wrapping_sub(h)))
                    .max();
                if written > 2 * RING_SIZE {
                    assert!(
                        oldest.is_some_and(|age| age <= bound),
                        "{level:?} {written}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_link_ends_just_outside_the_window() {
        let mut chain = Chain::new(Level::BEST.config());
        let mut tables = chain.tables.refs();
        let at = 40_000u16;
        let end = at.wrapping_sub(BEYOND);
        // The head's age, and the first position of the new link.
        for (age, first) in [
            (1, at - 1),
            (WSIZE as u16, at - WSIZE as u16),
            (BEYOND, end),
        ]
        .into_iter()
        .chain([(0, end), (60_000, end)])
        {
            tables.head4[3] = at.wrapping_sub(age);
            let link = tables.push(at, 3, 0).link;
            assert_eq!(link as u16, first, "{age}");
            if first == end {
                assert_eq!(link, u64::from(end) * 0x0001_0001_0001_0001, "{age}");
            }
        }
    }

    #[test]
    fn a_chain_ends_at_a_head_more_than_a_window_back() {
        // One chain, oldest first: a head 40,000 positions back, then
        // three positions that each extend it. The oldest is more than
        // a ring size before the last and would read as 5,464 back,
        // where the bytes match.
        let last = 4 * RING_SIZE + 31_000;
        let nodes = [last - 71_000, last - 31_000, last - 1000, last];
        let mut state = 11u32;
        let mut data: Vec<u8> = (0..RING_SIZE)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();
        let (from, to) = ((last - 5464) % RING_SIZE, last % RING_SIZE);
        data.copy_within(to..to + 20, from);
        let mut ring = Ring::new();
        ring.write(0, &data);
        let view = ring.view();
        let mut chain = Chain::new(Level::BEST.config());
        let mut tables = chain.tables.refs();
        tables.head4[7] = nodes[0] as u16;
        let mut heads = Heads::default();
        for &p in &nodes[1..] {
            heads = tables.push(p as u16, 7, 0);
        }
        let found = tables.longest_match::<false>(view, last, heads, 2, 10, MAX_MATCH);
        assert_eq!(found, (2, 0));
        // A head at most a window back still starts the chain.
        tables.head4[7] = (last - 5464) as u16;
        let heads = tables.push(last as u16, 7, 0);
        let found = tables.longest_match::<false>(view, last, heads, 2, 10, MAX_MATCH);
        assert!(found.0 >= 20 && found.1 == 5464, "{found:?}");
    }
}
