//! Finds the copies that the data allows at every position of a segment.
//!
//! For each of several key lengths, a table has rows of the latest
//! positions whose next bytes have the same hash, newest first. Every
//! position enters every table, whatever the parse does with it, and a
//! candidate beyond the window does not count. So what a search finds
//! depends on the last window of data only, never on how the tables were
//! filled. The longer keys find the nearest long matches without a deep
//! search.

use alloc::vec;
use alloc::vec::Vec;

/// A copy that is possible at some position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Match {
    pub(super) distance: u32,
    /// The bytes that it makes, at most.
    pub(super) len: u32,
}

/// The length of a key in bytes, the entries of a row and the binary
/// logarithm of the most rows.
#[derive(Clone, Copy, Debug)]
pub(super) struct Shape {
    pub(super) key: usize,
    pub(super) ways: usize,
    pub(super) bits: u32,
}

/// The most entries of a row.
const MAX_WAYS: usize = 16;
/// The most tables.
const MAX_TABLES: usize = 10;

/// Rows of positions, as offsets from an origin, for one key length.
struct Table {
    shape: Shape,
    shift: u32,
    rows: Vec<u32>,
    /// The first position that is not entered.
    next: usize,
}

pub(super) struct Finder {
    tables: Vec<Table>,
    window: usize,
    /// An entry is a position minus this. Entries never repeat, except
    /// after a sweep, and 0 stands for no position.
    origin: i64,
    /// The end of the positions entered or searched so far.
    end: usize,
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

/// The hash of the `key` bytes at `at`.
#[inline(always)]
fn hash(data: &[u8], at: usize, key: usize) -> u64 {
    if key <= 8 {
        return (load(data, at) << (64 - 8 * key)).wrapping_mul(MUL);
    }
    let mut hash = load(data, at);
    let mut done = 8;
    while done < key {
        let next = load(data, at + (done.min(key - 8)));
        hash = (hash.wrapping_mul(MUL) ^ (hash >> 29)).wrapping_add(next);
        done += 8;
    }
    (hash ^ (hash >> 32)).wrapping_mul(MUL)
}

impl Table {
    fn new(shape: Shape, positions: usize) -> Self {
        // As many entries as positions, within the bounds of the shape.
        let need = positions.div_ceil(shape.ways).next_power_of_two();
        let bits = need.ilog2().clamp(6, shape.bits);
        Self {
            shape,
            shift: 64 - bits,
            rows: vec![0; shape.ways << bits],
            next: 0,
        }
    }

    #[inline(always)]
    fn row(&mut self, data: &[u8], at: usize) -> &mut [u32] {
        let row = (hash(data, at, self.shape.key) >> self.shift) as usize;
        let start = row * self.shape.ways;
        &mut self.rows[start..start + self.shape.ways]
    }

    /// Enters the positions up to `to` whose keys end by `end`.
    fn enter(&mut self, data: &[u8], to: usize, end: usize, origin: i64) {
        let to = to.min((end + 1).saturating_sub(self.shape.key));
        for at in self.next..to {
            let row = self.row(data, at);
            push(row, (at as i64 - origin) as u32);
        }
        self.next = self.next.max(to);
    }
}

/// Makes `entry` the first of a row and drops the last.
#[inline(always)]
fn push(row: &mut [u32], entry: u32) {
    let len = row.len();
    row.copy_within(..len - 1, 1);
    row[0] = entry;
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
        }
    }

    /// Forgets all positions: the next one to enter is 0.
    pub(super) fn reset(&mut self) {
        // Old entries stay, but a window or more before all new ones.
        self.origin -= (self.end + self.window) as i64;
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
        if self.end as i64 - self.origin <= i64::from(u32::MAX) {
            return;
        }
        // The new origin is a window before the first position that any
        // table can still enter.
        let first = self.tables.iter().map(|t| t.next).min().unwrap_or(0);
        let origin = first as i64 - self.window as i64 - 1;
        let by = u32::try_from(origin - self.origin).unwrap_or(u32::MAX);
        for table in &mut self.tables {
            for entry in &mut table.rows {
                *entry = entry.saturating_sub(by);
            }
        }
        self.origin = origin;
    }

    /// Enters the last window of positions in front of `end`, but for those
    /// it has.
    pub(super) fn prime(&mut self, data: &[u8], end: usize) {
        for table in &mut self.tables {
            table.next = table.next.max(end.saturating_sub(self.window));
        }
        self.reserve(end);
        for table in &mut self.tables {
            table.enter(data, end, end, self.origin);
        }
    }

    /// Gets ready to search the positions of a segment from `start` to
    /// `end`.
    pub(super) fn begin(&mut self, data: &[u8], start: usize, end: usize) {
        self.prime(data, start);
        self.reserve(end);
        for table in &mut self.tables {
            table.enter(data, start, end, self.origin);
        }
    }

    /// Enters the positions up to `to` without a search. The segment ends
    /// at `end`.
    pub(super) fn skip(&mut self, data: &[u8], to: usize, end: usize) {
        for table in &mut self.tables {
            table.enter(data, to, end, self.origin);
        }
    }

    /// Appends the nearest matches of each length at `at` to `matches`, by
    /// increasing length and distance, and enters the position. A match
    /// longer than `long` is the only one. No distance is over
    /// `max_distance`, and no match goes past `end`.
    #[inline]
    pub(super) fn search(
        &mut self,
        data: &[u8],
        at: usize,
        end: usize,
        max_distance: usize,
        long: usize,
        matches: &mut Vec<Match>,
    ) {
        let room = end - at;
        let entry = (at as i64 - self.origin) as u32;
        let limit = room.min(long + 1);
        // The matches of each table are nearer than those of the tables
        // with a longer key.
        let mut nearest = max_distance as u32 + 1;
        let mut found = [[Match::default(); MAX_WAYS]; MAX_TABLES];
        let mut counts = [0; MAX_TABLES];
        for (t, table) in self.tables.iter_mut().enumerate().rev() {
            let key = table.shape.key;
            if key > room {
                continue;
            }
            table.next = at + 1;
            let row = table.row(data, at);
            let mut best = key - 1;
            let mut first = nearest;
            for &candidate in row.iter() {
                let distance = entry - candidate;
                if distance >= nearest {
                    break;
                }
                let len = common_prefix(data, at - distance as usize, at, limit);
                if len > best {
                    if counts[t] == 0 {
                        first = distance;
                    }
                    found[t][counts[t]] = Match {
                        distance,
                        len: len as u32,
                    };
                    counts[t] += 1;
                    best = len;
                }
            }
            nearest = first;
            push(row, entry);
        }
        let mut best = 1;
        let start = matches.len();
        for (found, count) in found.iter().zip(counts) {
            for found in &found[..count] {
                if found.len > best {
                    best = found.len;
                    matches.push(*found);
                }
            }
        }
        if best as usize > long
            && let Some(last) = matches.pop()
        {
            matches.truncate(start);
            let from = at - last.distance as usize;
            let len = common_prefix(data, from, at, room) as u32;
            matches.push(Match { len, ..last });
        }
    }
}
