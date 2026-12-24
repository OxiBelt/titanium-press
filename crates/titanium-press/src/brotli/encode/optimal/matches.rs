//! Finds the copies that the data allows at every position of a segment.
//!
//! For each of several key lengths, a table has rows of the latest
//! positions whose next bytes have the same hash, newest first. Every
//! position enters every table, whatever the parse does with it, and a
//! candidate beyond the window does not count. So what a search finds
//! depends on the last window of data only, never on how the tables were
//! filled. The longer keys find the nearest long matches without a deep
//! search.

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

/// A copy that is possible at some position, of any length up to its own,
/// or a word of the static dictionary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Match {
    pub(super) distance: u32,
    /// The bytes that it makes, and above them the length of the word before
    /// its transform.
    len: u32,
}

impl Match {
    const OUTPUT_BITS: u32 = 24;

    /// A word of `word` bytes that makes `output` bytes.
    pub(super) const fn of_word(distance: u32, output: usize, word: u32) -> Self {
        Self {
            distance,
            len: word << Self::OUTPUT_BITS | output as u32,
        }
    }

    /// The bytes that it makes, at most.
    #[inline(always)]
    pub(super) const fn output(&self) -> usize {
        (self.len & ((1 << Self::OUTPUT_BITS) - 1)) as usize
    }

    /// The length of the word, or 0 for a copy.
    #[inline(always)]
    pub(super) const fn word(&self) -> u32 {
        self.len >> Self::OUTPUT_BITS
    }
}

/// A table: the length of its keys and the binary logarithm of the most
/// rows. Keys have 2 to 256 bytes.
#[derive(Clone, Copy, Debug)]
pub(super) struct Shape {
    pub(super) key: usize,
    pub(super) bits: u32,
}

/// The entries of a row.
const WAYS: usize = 8;

/// The latest positions with the same hash, newest first.
#[derive(Clone, Copy)]
#[repr(align(32))]
struct Row([u32; WAYS]);

/// An entry has a position, as an offset from an origin, and above it some
/// more bits of the hash. 0 stands for no position.
const POSITION_BITS: u32 = 25;
const POSITION: u32 = (1 << POSITION_BITS) - 1;
const TAG_BITS: u32 = 32 - POSITION_BITS;

/// The positions that enter the tables at once: so the accesses to a table
/// overlap.
const BATCH: usize = 256;
/// The longest key.
const MAX_KEY: usize = 256;

struct Table {
    key: usize,
    bits: u32,
    rows: Vec<Row>,
    /// The first position that is not entered.
    next: usize,
}

/// The most tables.
const MAX_TABLES: usize = 64 / WAYS;
/// The bits that stand for the entries of a row, the newest on top.
const BITS: [u32; WAYS] = [128, 64, 32, 16, 8, 4, 2, 1];

/// What the tables have for each position of a batch.
struct Batch {
    /// The entries of all rows that agree with the tag and lie in the
    /// window, as bits: the longest key on top, and its newest entry first.
    found: [u64; BATCH],
    /// How far back the entries of the row of each table are.
    distances: [[Row; BATCH]; MAX_TABLES],
}

/// The hashes of the keys of 8, 16, 32, 64 and 128 bytes from a position on.
type Hashes = [[u64; BATCH + MAX_KEY]; 5];

pub(super) struct Finder {
    tables: Vec<Table>,
    window: usize,
    /// An entry is a position minus this.
    origin: i64,
    /// The end of the positions entered so far.
    end: usize,
    hashes: Box<Hashes>,
    batch: Box<Batch>,
    /// The first position of the batch.
    batch_start: usize,
}

/// The 8 bytes of `data` at `at`, little-endian. Bytes behind the end count
/// as 0.
#[inline(always)]
pub(super) fn load(data: &[u8], at: usize) -> u64 {
    if let Some(bytes) = data.get(at..).and_then(|d| d.first_chunk::<8>()) {
        return u64::from_le_bytes(*bytes);
    }
    let mut bytes = [0; 8];
    for (to, from) in bytes.iter_mut().zip(data.get(at..).unwrap_or_default()) {
        *to = *from;
    }
    u64::from_le_bytes(bytes)
}

/// How many bytes at `a` and `b` are equal, at most `limit`. Both have
/// `limit` bytes behind them.
#[inline(always)]
pub(super) fn common_prefix(data: &[u8], a: usize, b: usize, limit: usize) -> usize {
    let (Some(x), Some(y)) = (data.get(a..a + limit), data.get(b..b + limit)) else {
        return 0;
    };
    let mut len = 0;
    let (xs, x_tail) = x.as_chunks::<8>();
    let (ys, y_tail) = y.as_chunks::<8>();
    for (x, y) in xs.iter().zip(ys) {
        let diff = u64::from_le_bytes(*x) ^ u64::from_le_bytes(*y);
        if diff != 0 {
            return len + (diff.trailing_zeros() / 8) as usize;
        }
        len += 8;
    }
    for (x, y) in x_tail.iter().zip(y_tail) {
        if x != y {
            break;
        }
        len += 1;
    }
    len
}

const MUL: u64 = 0x9e37_79b9_7f4a_7c15;

/// The hash of two keys next to each other, or that overlap.
#[inline(always)]
fn join(a: u64, b: u64) -> u64 {
    (a.rotate_left(29) ^ b).wrapping_mul(MUL)
}

/// Sets the hashes for at most a batch of positions and for keys of up to
/// `longest` bytes. The last ones are not set or not of use.
fn hash(data: &[u8], positions: Range<usize>, longest: usize, hashes: &mut Hashes) {
    let count = positions.len() + longest;
    for (i, hash) in hashes[0][..count].iter_mut().enumerate() {
        *hash = load(data, positions.start + i).wrapping_mul(MUL);
    }
    let mut key = 8;
    for level in 1..hashes.len() {
        if 2 * key > longest {
            break;
        }
        let [half, whole] = &mut hashes[level - 1..=level] else {
            return;
        };
        let pairs = half[..count].iter().zip(&half[key..]);
        for (hash, (a, b)) in whole.iter_mut().zip(pairs) {
            *hash = join(*a, *b);
        }
        key *= 2;
    }
}

impl Table {
    fn new(shape: Shape, positions: usize) -> Self {
        // As many entries as positions, within the bounds of the shape.
        let need = positions.div_ceil(WAYS).next_power_of_two();
        let bits = need.ilog2().clamp(6, shape.bits);
        Self {
            key: shape.key,
            bits,
            rows: vec![Row([0; WAYS]); 1 << bits],
            next: 0,
        }
    }

    /// Enters positions, whose hashes are given, but for those that are
    /// entered and those whose keys do not end in the data. The first of the
    /// positions has the entry `first`. `visit` gets the number of each, its
    /// entry and what its row was before.
    #[inline(always)]
    fn enter(
        &mut self,
        data: &[u8],
        hashes: &Hashes,
        positions: Range<usize>,
        first: u32,
        visit: impl FnMut(usize, u32, Row),
    ) {
        let key = self.key;
        let from = positions.start;
        let to = positions.end.min((data.len() + 1).saturating_sub(key));
        let start = self.next.max(from);
        if start >= to {
            return;
        }
        self.next = to;
        let range = start - from..to - from;
        // A long key is two shorter ones that may overlap.
        let half = (key.next_power_of_two() / 2).max(8);
        let hashes = &hashes[(half / 8).ilog2() as usize];
        if key < 8 {
            let shift = 64 - 8 * key;
            let hash = |i: usize| (load(data, from + i) << shift).wrapping_mul(MUL);
            self.enter_all(hash, range, first, visit);
        } else if key == half {
            self.enter_all(|i| hashes[i], range, first, visit);
        } else {
            let hash = |i: usize| join(hashes[i], hashes[i + key - half]);
            self.enter_all(hash, range, first, visit);
        }
    }

    #[inline(always)]
    fn enter_all(
        &mut self,
        hash: impl Fn(usize) -> u64,
        range: Range<usize>,
        first: u32,
        mut visit: impl FnMut(usize, u32, Row),
    ) {
        let shift = 64 - self.bits - TAG_BITS;
        let mask = self.rows.len() - 1;
        let rows = &mut self.rows[..=mask];
        for i in range {
            let hash = hash(i) >> shift;
            let row = &mut rows[(hash >> TAG_BITS) as usize & mask];
            let entry = (first + i as u32) | (hash as u32) << POSITION_BITS;
            let before = *row;
            row.0.copy_within(..WAYS - 1, 1);
            row.0[0] = entry;
            visit(i, entry, before);
        }
    }
}

impl Finder {
    /// Tables of these shapes, by increasing key length, for a window of
    /// `window` bytes, with as few rows as `positions` bytes of input need.
    pub(super) fn new(shapes: &[Shape], window: usize, positions: usize) -> Self {
        debug_assert!(shapes.len() <= MAX_TABLES);
        Self {
            tables: shapes
                .iter()
                .map(|&shape| Table::new(shape, positions.min(window)))
                .collect(),
            window,
            origin: -1,
            end: 0,
            hashes: Box::new([[0; BATCH + MAX_KEY]; 5]),
            batch: Box::new(Batch {
                found: [0; BATCH],
                distances: [[Row([0; WAYS]); BATCH]; MAX_TABLES],
            }),
            batch_start: 0,
        }
    }

    /// Forgets all positions: the next one to enter is 0.
    pub(super) fn reset(&mut self) {
        // Old entries stay, but in front of the data, where no distance
        // leads.
        self.origin -= self.end as i64;
        self.end = 0;
        for table in &mut self.tables {
            table.next = 0;
        }
    }

    /// Moves all positions down by `by`.
    pub(super) fn rebase(&mut self, by: usize) {
        self.origin -= by as i64;
        self.end = self.end.saturating_sub(by);
        for table in &mut self.tables {
            table.next = table.next.saturating_sub(by);
        }
    }

    /// Makes sure that the positions up to `end` have entries.
    fn reserve(&mut self, end: usize) {
        self.end = self.end.max(end);
        if self.end as i64 - self.origin <= i64::from(POSITION) {
            return;
        }
        // The new origin is a window before the first position that any
        // table can still enter. No entry of a position before that comes
        // back: it would be more than a window before all others.
        let first = self.tables.iter().map(|table| table.next).min();
        let origin = first.unwrap_or(0) as i64 - self.window as i64 - 1;
        let by = u32::try_from(origin - self.origin).unwrap_or(POSITION);
        for table in &mut self.tables {
            for entry in table.rows.iter_mut().flat_map(|row| &mut row.0) {
                *entry = (*entry & !POSITION) | (*entry & POSITION).saturating_sub(by);
            }
        }
        self.origin = origin;
    }

    /// Enters the last `history` positions in front of `end`, but for those
    /// that are entered.
    fn prime(&mut self, data: &[u8], end: usize, history: usize) {
        for table in &mut self.tables {
            table.next = table.next.max(end.saturating_sub(history));
        }
        self.reserve(end);
        self.enter(&data[..end], end);
    }

    /// Gets ready to search the positions from `start` to the end of the
    /// data, among the last `history` positions in front of `start` and those
    /// behind it.
    pub(super) fn begin(&mut self, data: &[u8], start: usize, history: usize) {
        self.prime(data, start, history);
        self.reserve(data.len());
        // The keys that go on behind `start`.
        self.enter(data, start);
        self.batch_start = start.wrapping_sub(BATCH);
    }

    /// Enters the positions up to `to` whose keys end in the data.
    fn enter(&mut self, data: &[u8], to: usize) {
        let first = self.tables.iter().map(|table| table.next).min();
        let mut from = first.unwrap_or(to);
        while from < to {
            let next = to.min(from + BATCH);
            self.enter_batch::<false>(data, from..next);
            from = next;
        }
    }

    /// Enters at most a batch of positions. With `FIND` it also keeps what
    /// the tables have for each of them.
    fn enter_batch<const FIND: bool>(&mut self, data: &[u8], positions: Range<usize>) {
        let longest = self.tables.last().map_or(0, |table| table.key);
        hash(data, positions.clone(), longest, &mut self.hashes);
        let window = self.window as u32;
        let Batch { found, distances } = &mut *self.batch;
        if FIND {
            found.fill(0);
            self.batch_start = positions.start;
        }
        let first = (positions.start as i64 - self.origin) as u32;
        for (t, (table, distances)) in self.tables.iter_mut().zip(distances).enumerate() {
            let visit = |i: usize, entry: u32, row: Row| {
                if FIND {
                    // An entry with another tag gives a large number.
                    let row = row.0.map(|candidate| entry.wrapping_sub(candidate));
                    let mut near = 0;
                    for (&distance, bit) in row.iter().zip(BITS) {
                        near |= if distance <= window { bit } else { 0 };
                    }
                    found[i % BATCH] |= u64::from(near) << (WAYS * t);
                    distances[i % BATCH] = Row(row);
                }
            };
            table.enter(data, &self.hashes, positions.clone(), first, visit);
        }
    }

    /// Appends the nearest matches of each length at `at` to `matches`, by
    /// increasing length and distance, and returns the length of the longest
    /// one, or 1. No distance is over `max_distance`. If the longest match
    /// is longer than `long`, it is the only one. Each call has the next
    /// position or a later one.
    #[inline]
    pub(super) fn search(
        &mut self,
        data: &[u8],
        at: usize,
        max_distance: usize,
        long: usize,
        matches: &mut Vec<Match>,
    ) -> usize {
        while at.wrapping_sub(self.batch_start) >= BATCH {
            let from = self.batch_start.wrapping_add(BATCH);
            self.enter_batch::<true>(data, from..data.len().min(from + BATCH));
        }
        let first = matches.len();
        self.collect(data, at, max_distance, long + 1, matches);
        // A table can miss a match that one with a shorter key has.
        let found = &mut matches[first..];
        found.sort_unstable_by_key(|found| found.distance);
        let mut kept = 0;
        for i in 0..found.len() {
            if kept == 0 || found[i].len > found[kept - 1].len {
                found[kept] = found[i];
                kept += 1;
            }
        }
        matches.truncate(first + kept);
        let Some(&longest) = matches.get(first..).and_then(<[Match]>::last) else {
            return 1;
        };
        if longest.output() <= long {
            return longest.output();
        }
        // Up to here no match is followed for longer.
        let distance = longest.distance;
        let len = common_prefix(data, at - distance as usize, at, data.len() - at);
        matches.truncate(first);
        matches.push(Match::of_word(distance, len, 0));
        len
    }

    /// Appends the entries for `at` that are matches, each as long as it is
    /// but at most `limit` bytes, without those that an earlier one makes
    /// useless.
    #[inline(always)]
    fn collect(
        &self,
        data: &[u8],
        at: usize,
        max_distance: usize,
        limit: usize,
        matches: &mut Vec<Match>,
    ) {
        let i = at - self.batch_start;
        let limit = limit.min(data.len() - at);
        let here = load(data, at);
        // Behind the table with the longest key, only what is nearer than
        // the matches so far can be of use.
        let mut beyond = max_distance as u32 + 1;
        let mut nearest = beyond;
        let mut last_table = MAX_TABLES;
        let mut best = 0;
        let mut found = self.batch.found[i];
        while found != 0 {
            let bit = found.ilog2() as usize;
            found ^= 1 << bit;
            let table = bit / WAYS;
            if table != last_table {
                last_table = table;
                best = self.tables[table].key - 1;
                beyond = nearest;
            }
            let distance = self.batch.distances[table][i].0[WAYS - 1 - bit % WAYS];
            if distance >= beyond || best >= limit {
                continue;
            }
            let from = at - distance as usize;
            if data[from + best] != data[at + best] {
                continue;
            }
            let differ = load(data, from) ^ here;
            let len = if differ == 0 {
                common_prefix(data, from, at, limit)
            } else {
                limit.min((differ.trailing_zeros() / 8) as usize)
            };
            if len > best {
                best = len;
                nearest = nearest.min(distance);
                matches.push(Match::of_word(distance, len, 0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHAPES: [Shape; 3] = [
        Shape { key: 3, bits: 8 },
        Shape { key: 8, bits: 9 },
        Shape { key: 20, bits: 9 },
    ];

    /// How far in front of `end` the entries of each row are that lie in the
    /// window and in the data.
    fn entries(finder: &Finder, end: usize) -> Vec<Vec<i64>> {
        let last = end as i64 - finder.origin;
        let rows = finder.tables.iter().flat_map(|table| &table.rows);
        let row = |row: &Row| {
            let positions = row.0.iter().map(|entry| i64::from(entry & POSITION));
            positions
                .filter(|&position| position != 0)
                .map(|position| last - position)
                .filter(|&distance| distance <= finder.window.min(end) as i64)
                .collect()
        };
        rows.map(row).collect()
    }

    fn data(seed: usize, len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| ((i * i / 7 + seed) % 61 % 5) as u8)
            .collect()
    }

    #[test]
    fn old_entries_stay_in_front_of_the_data_when_the_positions_run_out() {
        let window = (1 << 20) - 16;
        let new = || Finder::new(&SHAPES, window, 2000);
        let mut old = new();
        for round in 0..30 {
            if round % 10 == 3 {
                // Room for this round, but not for the next one.
                old.origin = 5000 - i64::from(POSITION);
            }
            let data = data(round, 1500 + round);
            let mut fresh = new();
            fresh.prime(&data, data.len(), window);
            old.reset();
            old.prime(&data, data.len(), window);
            assert!(entries(&old, data.len()) == entries(&fresh, data.len()));
        }
    }

    #[test]
    fn entries_stay_when_the_origin_moves() {
        let window = 1000;
        let data = data(3, 9000);
        let mut old = Finder::new(&SHAPES, window, data.len());
        // Some position between 2000 and 3000 is the first without an entry.
        old.origin -= i64::from(POSITION) - 2500;
        let mut dropped = 0;
        for end in (500..data.len()).step_by(500) {
            old.prime(&data[dropped..], end - dropped, window);
            let mut fresh = Finder::new(&SHAPES, window, data.len());
            fresh.prime(&data, end, window);
            assert!(entries(&old, end - dropped) == entries(&fresh, end));
            if end > dropped + 2 * window {
                old.rebase(window);
                dropped += window;
            }
        }
    }

    #[test]
    fn a_search_finds_the_nearest_match_of_each_length() {
        let data = data(1, 1200);
        // The rows have room for all positions with the same key.
        let shapes = [Shape { key: 3, bits: 16 }];
        let mut finder = Finder::new(&shapes, 100, 1 << 19);
        finder.begin(&data, 0, 0);
        for at in 0..data.len() {
            let mut found = Vec::new();
            let longest = finder.search(&data, at, at.min(100), 40, &mut found);
            let mut best = 2;
            let mut expected = Vec::new();
            for distance in 1..=at.min(100) {
                let len = common_prefix(&data, at - distance, at, data.len() - at);
                if len > best {
                    best = len;
                    expected.push(Match::of_word(distance as u32, len, 0));
                }
            }
            assert_eq!(longest, if best > 2 { best } else { 1 });
            if best > 40 {
                expected.drain(..expected.len() - 1);
            }
            assert_eq!(found, expected, "{at}");
        }
    }
}
