//! The inverse of the sorting step.
//!
//! The rows of a sorted block are the rotations of its text. Its last
//! column says what comes before each row. The k-th row that starts with
//! some byte is the one that has the k-th such byte in the last column
//! rotated by one place, so a table of links leads from each row to the
//! row of the next byte of the text, and to its first byte.
//!
//! Every step depends on the one before it and mostly misses the first
//! cache levels. So the text is cut into chains at rows that are spread
//! over the table. [`LANES`] of them are followed at the same time, and the
//! pieces are put in order at the end.

use alloc::vec::Vec;

use super::column::Run;

/// The chains that are followed at the same time.
const LANES: usize = 32;
/// The bytes of a lane that lie side by side. It is not a power of two, so
/// that the lanes do not compete for the same cache sets.
const SLAB: usize = 2048 + 64;
/// The mean length of a chain: short ones keep the lanes busy to the end.
const CHAIN: usize = 1024;
/// A shorter block is one chain.
const SMALL: usize = 1 << 13;

/// Marks the link of a row where a chain starts. The number of the chain
/// takes the place of the row.
const MARK: u32 = 1 << 31;

/// A piece of the text.
#[derive(Clone, Copy, Debug)]
struct Chain {
    /// The link of its first row.
    first: u32,
    /// The lane that followed it, and its bytes there.
    lane: usize,
    start: usize,
    end: usize,
    /// Whether it was followed to its end.
    is_whole: bool,
    /// What comes after these bytes: another chain, or a row of this one if
    /// it is not whole.
    next: usize,
}

/// The tables of the inverse transform, kept from one block to the next.
pub(super) struct Inverse {
    /// For each row, the next one above the low 8 bits, which are the first
    /// byte of the row.
    links: Vec<u32>,
    chains: Vec<Chain>,
    /// What the lanes found: a slab has [`SLAB`] bytes of each.
    slabs: Vec<u8>,
}

impl Inverse {
    pub(super) const fn new() -> Self {
        Self {
            links: Vec::new(),
            chains: Vec::new(),
            slabs: Vec::new(),
        }
    }

    /// Writes the text of the block whose last column is `runs` to `text`;
    /// `len` is its length and `origin` its own row, less than `len`.
    pub(super) fn text(&mut self, runs: &[Run], len: usize, origin: usize, text: &mut Vec<u8>) {
        text.clear();
        text.reserve(len);
        self.link(runs, len);
        if len < SMALL {
            let mut row = origin;
            text.extend((0..len).map(|_| {
                let link = self.links[row];
                row = (link >> 8) as usize;
                link as u8
            }));
        } else {
            self.follow(len, origin);
            self.join(len, text);
        }
    }

    /// Fills the table of links.
    #[inline(never)]
    fn link(&mut self, runs: &[Run], len: usize) {
        // One row more is used below.
        if self.links.len() <= len {
            self.links.resize(len + 1, 0);
        }
        // The next row that starts with each byte.
        let mut rows = [0u32; 256];
        for run in runs {
            rows[(run & 0xff) as usize] += run >> 8;
        }
        let mut ends = rows;
        let mut sum = 0;
        for (row, end) in rows.iter_mut().zip(&mut ends) {
            *row = sum;
            sum += *end;
            *end = sum;
        }
        let mut link = 0;
        for run in runs {
            let (byte, count) = (run & 0xff, run >> 8);
            let row = rows[byte as usize];
            rows[byte as usize] += count;
            let row_end = ends[byte as usize];
            // Eight links at a time, as long as those after the run are not
            // set yet.
            let room = if count <= 8 && row + 8 <= row_end {
                8
            } else {
                count
            };
            let links = &mut self.links[row as usize..(row + room) as usize];
            if let Some(links) = links.first_chunk_mut::<8>().filter(|_| room == 8) {
                for (i, slot) in (0..8).zip(links) {
                    *slot = link + (i << 8) + byte;
                }
            } else {
                for (i, slot) in (0..count).zip(links) {
                    *slot = link + (i << 8) + byte;
                }
            }
            link += count << 8;
        }
    }

    /// Follows chains from many rows, `origin` first, until every one of
    /// them has come to the start of another one.
    #[inline(never)]
    fn follow(&mut self, len: usize, origin: usize) {
        let count = (len / CHAIN).max(LANES);
        let step = len / count;
        self.chains.clear();
        self.chains.extend((0..count).map(|i| {
            let link = &mut self.links[(origin + i * step) % len];
            let first = core::mem::replace(link, MARK | (i as u32) << 8);
            Chain {
                first,
                lane: 0,
                start: 0,
                end: 0,
                is_whole: false,
                next: (first >> 8) as usize,
            }
        }));
        // A lane without a chain stays at the row after the last one.
        self.links[len] = (len as u32) << 8;
        let idle = len as u32;
        // The lanes stop when they could have taken one and a half times as
        // many steps as there are rows. No row is in two chains, so by then
        // some lane has found no more chains to start: only chains much
        // longer than the others are left, and `join` finishes them.
        let most = (len + len / 2).div_ceil(LANES * SLAB);

        let links = &self.links[..=len];
        let mut rows = [idle; LANES];
        let mut current = [0; LANES];
        let mut started = 0;
        let mut walking = LANES;
        for slab in 0..most {
            let start = slab * SLAB;
            if self.slabs.len() < (slab + 1) * LANES * SLAB {
                self.slabs.resize((slab + 1) * LANES * SLAB, 0);
            }
            let Some(bytes) =
                self.slabs[slab * LANES * SLAB..].first_chunk_mut::<{ LANES * SLAB }>()
            else {
                break;
            };
            for at in 0..SLAB {
                let mut all = 0;
                if slab + at > 0 {
                    for lane in 0..LANES {
                        let link = links[rows[lane] as usize];
                        bytes[lane * SLAB + at] = link as u8;
                        rows[lane] = link >> 8;
                        all |= link;
                    }
                }
                if all & MARK == 0 && slab + at > 0 {
                    continue;
                }
                // Some lanes came to the start of another chain.
                for lane in 0..LANES {
                    if slab + at > 0 {
                        if rows[lane] & MARK >> 8 == 0 {
                            continue;
                        }
                        let chain = &mut self.chains[current[lane]];
                        chain.end = start + at;
                        chain.next = (rows[lane] ^ MARK >> 8) as usize;
                        chain.is_whole = true;
                    }
                    if let Some(chain) = self.chains.get_mut(started) {
                        chain.lane = lane;
                        chain.start = start + at;
                        bytes[lane * SLAB + at] = chain.first as u8;
                        rows[lane] = chain.first >> 8;
                        current[lane] = started;
                        started += 1;
                    } else {
                        rows[lane] = idle;
                        walking -= 1;
                    }
                }
                if walking == 0 {
                    return;
                }
            }
        }
        for lane in 0..LANES {
            if rows[lane] != idle {
                let chain = &mut self.chains[current[lane]];
                chain.end = most * SLAB;
                chain.next = rows[lane] as usize;
            }
        }
    }

    /// Puts the chains in order, from the first one until it comes again.
    fn join(&self, len: usize, text: &mut Vec<u8>) {
        let mut number = 0;
        loop {
            let chain = self.chains[number];
            let mut at = chain.start;
            while at < chain.end {
                let end = chain.end.min((at / SLAB + 1) * SLAB);
                let offset = (at / SLAB * LANES + chain.lane) * SLAB + at % SLAB;
                text.extend_from_slice(&self.slabs[offset..offset + end - at]);
                at = end;
            }
            number = chain.next;
            if !chain.is_whole {
                number = loop {
                    let link = self.links[number];
                    if link & MARK != 0 {
                        break ((link ^ MARK) >> 8) as usize;
                    }
                    text.push(link as u8);
                    number = (link >> 8) as usize;
                };
            }
            if number == 0 {
                break;
            }
        }
        // The rows of a text that repeats itself are more than one cycle,
        // and those of damaged data can be.
        while text.len() < len {
            let more = text.len().min(len - text.len());
            text.extend_from_within(..more);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The definition: one step after the other, as many as there are bytes.
    fn walk(last: &[u8], origin: usize) -> Vec<u8> {
        let mut links: Vec<usize> = (0..last.len()).collect();
        links.sort_by_key(|&row| last[row]);
        let mut row = links[origin];
        let step = |_| {
            let byte = last[row];
            row = links[row];
            byte
        };
        (0..last.len()).map(step).collect()
    }

    /// Compares the texts of a last column from some rows. It need not be the
    /// column of a text: then the rows are in several cycles.
    fn check(inverse: &mut Inverse, last: &[u8]) {
        let runs = last.chunk_by(|a, b| a == b);
        let runs: Vec<Run> = runs
            .map(|run| (run.len() as u32) << 8 | u32::from(run[0]))
            .collect();
        let len = last.len();
        for origin in [0, len / 3, len - 1] {
            let mut text = b"before".to_vec();
            inverse.text(&runs, len, origin, &mut text);
            assert!(text == walk(last, origin), "{len} {origin}");
        }
    }

    #[test]
    fn every_column_gives_its_text() {
        let mut state = 1u32;
        let mut noise = move || {
            state = state.wrapping_mul(0x9e37_79b1).wrapping_add(0x7f4a_7c15);
            state >> 15
        };
        let mut inverse = Inverse::new();
        let mut left = 0;
        let sizes = [
            1,
            2,
            SMALL - 1,
            SMALL,
            LANES * SLAB,
            CHAIN * (LANES + 1),
            60_000,
            SMALL + 1,
        ];
        for len in sizes {
            for values in [2, 5, 256] {
                let last: Vec<u8> = (0..len).map(|_| (noise() % values) as u8).collect();
                check(&mut inverse, &last);
                left += inverse.chains.iter().filter(|c| !c.is_whole).count();
                // Long runs, and one cycle for each row.
                let mut sorted = last;
                sorted.sort_unstable();
                check(&mut inverse, &sorted);
                // Rows that follow one another.
                sorted.rotate_right(1);
                check(&mut inverse, &sorted);
                sorted.reverse();
                check(&mut inverse, &sorted);
            }
        }
        // Some chains were so long that they were not finished with others.
        assert!(left > 0);
    }
}
