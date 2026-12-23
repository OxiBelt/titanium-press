//! Level 1: greedy parsing with a hash table of two positions per
//! 4-byte hash.
//!
//! The table holds positions in the ring of the [`Window`]: the low 16
//! bits of stream offsets. Nothing slides within a segment. A table entry
//! may be older than the ring, and then names a position that holds other
//! bytes of the stream; like every candidate, it only counts when the
//! bytes there match and it is at most 32 KiB back.

use alloc::boxed::Box;
use alloc::vec;

use super::ring::{Ring, View};
use super::window::{BLOCK_SEQS, MAX_MATCH, Parser, WSIZE, Window};

const MIN_MATCH: usize = 4;
const HASH_BITS: u32 = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
/// The search stops at a match this long.
const NICE: usize = 32;

/// The hash of 4 bytes.
#[inline(always)]
fn hash(bytes: u32) -> usize {
    (bytes.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
}

/// The length of the common prefix of the bytes at the positions `a` and
/// `b` of `ring`, whose first 8 bytes are equal: at most `max_len`, or 8
/// if that is less.
#[inline(never)]
fn extend(ring: View<'_>, a: u16, b: u16, max_len: usize) -> usize {
    let (x, y) = (ring.span(a), ring.span(b));
    let max_len = max_len.min(MAX_MATCH);
    let mut len = 8;
    while len < max_len {
        let p: [u8; 8] = x[len..len + 8].try_into().unwrap_or([0; 8]);
        let q: [u8; 8] = y[len..len + 8].try_into().unwrap_or([0; 8]);
        let diff = u64::from_le_bytes(p) ^ u64::from_le_bytes(q);
        if diff != 0 {
            len += (diff.trailing_zeros() / 8) as usize;
            break;
        }
        len += 8;
    }
    len.min(max_len.max(8))
}

/// The level 1 parser.
#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct Fast {
    /// The two latest positions of each hash: the latest in the low half
    /// of the entry.
    table: Box<[u32; HASH_SIZE]>,
}

impl Fast {
    pub(super) fn new() -> Self {
        let table: Box<[u32]> = vec![0; HASH_SIZE].into_boxed_slice();
        Self {
            table: table
                .try_into()
                .unwrap_or_else(|_| Box::new([0; HASH_SIZE])),
        }
    }
}

impl Parser for Fast {
    /// A longest match and the 4 bytes that the hash of its last
    /// position covers.
    const LOOKAHEAD: usize = MAX_MATCH + MIN_MATCH;
    const BACK: usize = WSIZE;

    fn reset(&mut self) {
        self.table.fill(0);
    }

    #[cfg(feature = "std")]
    fn reset_short(&mut self, ring: &Ring, len: usize) {
        for p in 0..len {
            self.table[hash(ring.u32_at(p as u16)) % HASH_SIZE] = 0;
        }
    }

    fn prime(&mut self, ring: &Ring, len: usize) {
        for p in 0..len.saturating_sub(MIN_MATCH - 1) {
            let slot = &mut self.table[hash(ring.u32_at(p as u16)) % HASH_SIZE];
            *slot = *slot << 16 | p as u32 & 0xffff;
        }
    }

    #[inline(always)]
    fn run<const TAIL: bool>(&mut self, window: &mut Window, stop: usize) -> bool {
        let ring = window.ring.view();
        let table = &mut *self.table;
        let block = &mut window.block;
        let end = window.end;
        let block_end = window.block_end;
        let mut pos = window.pos;
        let mut run_start = window.run_start;
        let stop = stop.min(block_end - 1);
        let stop = if TAIL {
            // The hash covers 4 bytes.
            stop.min(end.saturating_sub(MIN_MATCH))
        } else {
            stop
        };
        let full = loop {
            if TAIL && end - pos < MIN_MATCH {
                // Too few bytes are left for a match.
                let (a, b) = window.ring.pieces(pos, end - pos);
                for &byte in a.iter().chain(b) {
                    block.count_literal(byte);
                }
                pos = end;
                break pos >= block_end;
            }
            let entry;
            (pos, entry) = scan(ring, table, block.literal_counts(), pos, stop);
            if pos > stop {
                if TAIL && pos < block_end {
                    continue;
                }
                break pos >= block_end;
            }
            let max_len = if TAIL {
                MAX_MATCH.min(end - pos)
            } else {
                MAX_MATCH
            };
            // The longer of the two candidates over their first 8 bytes,
            // the nearer one if they are equal, without a branch.
            let at = pos as u16;
            let here = ring.u64_at(at);
            let (c0, c1) = (entry as u16, (entry >> 16) as u16);
            let n0 = prefix_len(ring, at, c0, here);
            let n1 = prefix_len(ring, at, c1, here);
            let (mut len, mut from, other_len, other) = if n1 > n0 {
                (n1, c1, n0, c0)
            } else {
                (n0, c0, n1, c1)
            };
            if len == 8 {
                len = extend(ring, at, from, max_len);
                if other_len == 8 && len < NICE {
                    let other_len = extend(ring, at, other, max_len);
                    if other_len > len {
                        len = other_len;
                        from = other;
                    }
                }
            }
            if TAIL {
                // The bytes past the end do not count.
                len = len.min(max_len);
            }
            if len < MIN_MATCH {
                // The candidates were too far back.
                block.count_literal(here as u8);
                pos += 1;
                continue;
            }
            let dist = usize::from(at.wrapping_sub(from));
            block.seq(pos - run_start, len, dist);
            // Insert the positions inside the match.
            let last = if TAIL {
                (pos + len).min(end.saturating_sub(MIN_MATCH - 1))
            } else {
                pos + len
            };
            for p in pos + 1..last {
                let slot = &mut table[hash(ring.u32_at(p as u16)) % HASH_SIZE];
                *slot = *slot << 16 | p as u32 & 0xffff;
            }
            pos += len;
            run_start = pos;
            if block.seq_count() >= BLOCK_SEQS || pos >= block_end {
                break true;
            }
        };
        window.pos = pos;
        window.run_start = run_start;
        full
    }
}

/// The number of first bytes, up to 8, that the 8 bytes `here` at the
/// position `at` of `ring` share with those at the position `from`: 0
/// unless `from` is 1 to 32768 bytes before `at`.
#[inline(always)]
fn prefix_len(ring: View<'_>, at: u16, from: u16, here: u64) -> usize {
    let len = (ring.u64_at(from) ^ here).trailing_zeros() / 8;
    if usize::from(at.wrapping_sub(from).wrapping_sub(1)) < WSIZE {
        len as usize
    } else {
        0
    }
}

/// Inserts the positions from the stream offset `pos` into `table` until
/// one, at most `stop`, starts with the 4 bytes at one of the two
/// earlier positions of its hash; counts the literals before it in
/// `counts`. Returns that offset, or the first one past `stop`, and what
/// `table` had for it.
#[inline(never)]
fn scan(
    ring: View<'_>,
    table: &mut [u32; HASH_SIZE],
    counts: &mut [u32; 256],
    mut pos: usize,
    stop: usize,
) -> (usize, u32) {
    while pos <= stop {
        let at = pos as u16;
        let here = ring.u32_at(at);
        let slot = &mut table[hash(here) % HASH_SIZE];
        let entry = *slot;
        *slot = entry << 16 | u32::from(at);
        if ring.u32_at(entry as u16) == here || ring.u32_at((entry >> 16) as u16) == here {
            return (pos, entry);
        }
        counts[(here & 0xff) as usize] += 1;
        pos += 1;
    }
    (pos, 0)
}

#[cfg(test)]
mod tests {
    use super::super::window::Stream;
    use super::super::writer::BitWriter;
    use super::*;

    fn rng(seed: u32) -> impl FnMut() -> u32 {
        let mut state = seed | 1;
        move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        }
    }

    #[test]
    fn extend_counts_the_common_bytes() {
        let mut ring = Ring::new();
        let mut data = vec![7u8; 2000];
        ring.write(0, &data);
        // Equal up to every length, then different.
        for common in (8..=270).chain([400]) {
            data[1000 + common] = 8;
            ring.write(0, &data);
            for max_len in [0, 7, 8, 9, 100, MAX_MATCH, 300] {
                let expected = common.min(max_len.clamp(8, MAX_MATCH));
                let len = extend(ring.view(), 0, 1000, max_len);
                assert_eq!(len, expected, "{common} {max_len}");
            }
            data[1000 + common] = 7;
        }
    }

    #[test]
    fn a_prefix_counts_only_in_the_window() {
        let mut ring = Ring::new();
        ring.write(0, &vec![1u8; RING]);
        let view = ring.view();
        let here = view.u64_at(40_000);
        for (dist, len) in [(0, 0), (1, 8), (WSIZE - 1, 8), (WSIZE, 8), (WSIZE + 1, 0)] {
            let from = 40_000u16.wrapping_sub(dist as u16);
            assert_eq!(prefix_len(view, 40_000, from, here), len, "{dist}");
            // Positions are taken around the ring.
            let at = 100u16;
            let from = at.wrapping_sub(dist as u16);
            assert_eq!(prefix_len(view, at, from, here), len, "{dist}");
        }
        // And shorter ones by their bytes.
        let mut bytes = vec![1u8; 100];
        bytes[13] = 2;
        ring.write(0, &bytes);
        assert_eq!(prefix_len(ring.view(), 50, 10, here), 3);
    }

    const RING: usize = super::super::ring::RING_SIZE;

    #[test]
    fn scan_stops_at_the_first_candidate() {
        let mut next = rng(3);
        let mut data: Vec<u8> = (0..5000).map(|_| next() as u8 | 1).collect();
        data[3000..3004].copy_from_slice(b"\0\0\0\0");
        data[4000..4004].copy_from_slice(b"\0\0\0\0");
        let mut ring = Ring::new();
        ring.write(0, &data);
        let mut fast = Fast::new();
        let mut counts = [0u32; 256];
        // Every position up to the stop is entered and counted. (The
        // empty table names position 0, which the scan starts after.)
        let (pos, _) = scan(ring.view(), &mut fast.table, &mut counts, 1, 3500);
        assert_eq!(pos, 3501);
        assert_eq!(counts.iter().sum::<u32>(), 3500);
        assert_eq!(counts[0], 4);
        // The scan stops where the 4 bytes of an entered position repeat.
        let (pos, entry) = scan(ring.view(), &mut fast.table, &mut counts, 3501, 4900);
        assert_eq!(pos, 4000);
        assert!(entry as u16 == 3000 || (entry >> 16) as u16 == 3000);
        assert_eq!(counts.iter().sum::<u32>(), 3999);
    }

    #[test]
    fn any_table_contents_are_safe() {
        // Once the ring is full, whatever the table holds, the output
        // decodes to the input. (Before that, the table only names
        // positions that the input has reached.)
        let mut next = rng(11);
        let input: Vec<u8> = (0..300_000)
            .map(|i| b"abcd\0"[(next() % 5) as usize] ^ (i / 50_000) as u8)
            .collect();
        for round in 0..4 {
            let mut stream = Stream::new(Fast::new());
            let mut w = BitWriter::new();
            let mut out = Vec::new();
            for piece in input.chunks(70_000) {
                stream.write(piece, &mut w, &mut out);
                for entry in stream.parser_mut().table.iter_mut() {
                    *entry = next() >> (8 * round);
                }
            }
            stream.finish(&mut w, &mut out);
            let options = crate::deflate::InflateOptions::default();
            let decoded = crate::deflate::inflate(&out, &options);
            assert!(decoded.is_ok_and(|d| d == input), "{round}");
        }
    }
}
