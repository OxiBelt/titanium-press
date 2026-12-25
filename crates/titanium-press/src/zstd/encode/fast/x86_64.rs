//! The x86-64 kernel of the fastest parser: [`Fast::portable`] built with
//! BMI1 and BMI2, which shift without going through a fixed register
//! (`shrx`, `shlx`), and with unchecked loads and stores.
//!
//! It gives the same literals and sequences, and leaves the same table.
//!
//! # Safety invariants
//!
//! - [`run`] enables BMI1 and BMI2, and [`kernel`] calls it only after
//!   detecting them ([`has_feature`]). `kernel` also checks, before `run`
//!   starts, that the table has `1 << log` entries with a `log` from 1 to
//!   30, that the steps start with [`STEP_MAX`] at most, that
//!   `low <= start <= data.len()`, and that no known offset is larger than
//!   `start`.
//! - A hash has `log` bits, so it is an index into the table.
//! - A position `at` that is looked at is from `start` on and before
//!   `limit`, which is [`LOAD`] bytes, those of one load, before the end of
//!   the data. This is checked for the furthest one of each step, `at + step
//!   + 1`.
//! - What the table holds is not trusted: a candidate is used only if it is
//!   in `low..at`. So it is also before `limit`.
//! - Offsets are the ones from the start, or lead from a position to such a
//!   candidate. As positions only grow, an offset never leads to before the
//!   data.
//! - A match is made longer to the end of the data at most, and backwards to
//!   the end of the last match and to `low` at most.

#![allow(unsafe_code)]

use super::super::Sequence;
use super::super::matches::{FOUND_MIN, LOAD, Parse, hash};
use super::{Fast, Kernel, STEPS};
use crate::accel::{Backend, Candidate, Kind, has_feature};

/// How many bytes of literals are copied at once.
const CHUNK: usize = 16;

/// The longest step at first, so that no sum of positions and steps overflows,
/// also with 32 bits.
const STEP_MAX: usize = 1 << 20;

/// The kernels of this architecture.
pub(super) const CANDIDATES: [Candidate<Kernel>; 1] = [(
    Backend::new("x86-64 bmi2", &[Kind::Dedicated]),
    supported,
    kernel,
)];

/// Whether the processor has the instructions of [`run`].
fn supported() -> bool {
    has_feature!("bmi1") && has_feature!("bmi2")
}

/// [`run`] with hashes of `bytes` bytes, if the processor has its
/// instructions and what it relies on holds.
fn kernel(
    fast: &mut Fast,
    bytes: u32,
    data: &[u8],
    start: usize,
    low: usize,
    parse: &mut Parse,
) -> bool {
    let known = parse.offsets.0.iter().all(|&first| first as usize <= start);
    let table = (1..=30).contains(&fast.log) && fast.table.len() == 1 << fast.log;
    let step = fast.step <= STEP_MAX;
    if !supported() || !known || !table || !step || low > start || start > data.len() {
        return false;
    }
    match bytes {
        // SAFETY: BMI1 and BMI2 were detected just above, and the rest was
        // checked.
        5 => unsafe { run::<5>(fast, data, start, low, parse) },
        // SAFETY: as above.
        6 => unsafe { run::<6>(fast, data, start, low, parse) },
        // SAFETY: as above.
        7 => unsafe { run::<7>(fast, data, start, low, parse) },
        _ => return false,
    }
    true
}

/// Loads four little-endian bytes at `at`.
///
/// # Safety
///
/// `at + 4 <= data.len()`.
#[inline(always)]
unsafe fn load_u32(data: &[u8], at: usize) -> u32 {
    debug_assert!(at + 4 <= data.len());
    let p = data.as_ptr().wrapping_add(at).cast::<u32>();
    // SAFETY: the caller guarantees four readable bytes at `at`;
    // `read_unaligned` needs no alignment.
    u32::from_le(unsafe { p.read_unaligned() })
}

/// Loads eight little-endian bytes at `at`.
///
/// # Safety
///
/// `at + 8 <= data.len()`.
#[inline(always)]
unsafe fn load_u64(data: &[u8], at: usize) -> u64 {
    debug_assert!(at + 8 <= data.len());
    let p = data.as_ptr().wrapping_add(at).cast::<u64>();
    // SAFETY: as in `load_u32`, with eight bytes.
    u64::from_le(unsafe { p.read_unaligned() })
}

/// Puts `entry` into the table, and returns what was there.
///
/// # Safety
///
/// `hash < table.len()`.
#[inline(always)]
unsafe fn replace(table: &mut [u32], hash: usize, entry: usize) -> usize {
    debug_assert!(hash < table.len());
    // SAFETY: the caller guarantees `hash < table.len()`.
    let slot = unsafe { table.get_unchecked_mut(hash) };
    core::mem::replace(slot, entry as u32) as usize
}

/// As [`common`](super::super::matches::common).
///
/// # Safety
///
/// `earlier <= at <= data.len()`.
#[inline(always)]
unsafe fn common(data: &[u8], earlier: usize, at: usize) -> usize {
    debug_assert!(earlier <= at && at <= data.len());
    let mut len = 0;
    while at + len + 8 <= data.len() {
        // SAFETY: the loop's condition, and `earlier <= at`.
        let before = unsafe { load_u64(data, earlier + len) };
        // SAFETY: the loop's condition.
        let difference = before ^ unsafe { load_u64(data, at + len) };
        if difference != 0 {
            return len + (difference.trailing_zeros() / 8) as usize;
        }
        len += 8;
    }
    while at + len < data.len() && data[earlier + len] == data[at + len] {
        len += 1;
    }
    len
}

/// As [`common_before`](super::super::matches::common_before).
///
/// # Safety
///
/// `low <= earlier <= at <= data.len()`.
#[inline(always)]
unsafe fn common_before(data: &[u8], earlier: usize, at: usize, low: usize, most: usize) -> usize {
    debug_assert!(low <= earlier && earlier <= at && at <= data.len());
    let most = most.min(earlier - low);
    let mut len = 0;
    if earlier >= 8 {
        // SAFETY: `earlier` is at least 8 and within the data.
        let before = unsafe { load_u64(data, earlier - 8) };
        // SAFETY: as above, for `at`, which is not before `earlier`.
        let difference = before ^ unsafe { load_u64(data, at - 8) };
        len = (difference.leading_zeros() / 8) as usize;
        if len < 8 || most <= 8 {
            return len.min(most);
        }
    }
    while len < most && data[earlier - len - 1] == data[at - len - 1] {
        len += 1;
    }
    len
}

/// As [`Parse::push`], for literals of any number.
///
/// # Safety
///
/// `from <= at <= data.len()`.
#[inline(always)]
unsafe fn push(parse: &mut Parse, data: &[u8], from: usize, at: usize, offset: usize, len: usize) {
    debug_assert!(from <= at && at <= data.len());
    let count = at - from;
    let start = parse.len;
    if at + CHUNK <= data.len() && start + count + CHUNK <= parse.bytes.len() {
        let source = data.as_ptr().wrapping_add(from);
        let target = parse.bytes.as_mut_ptr().wrapping_add(start);
        let mut done = 0;
        loop {
            debug_assert!(from + done + CHUNK <= data.len());
            debug_assert!(start + done + CHUNK <= parse.bytes.len());
            let (source, target) = (source.wrapping_add(done), target.wrapping_add(done));
            // SAFETY: `done` is at most `count`, so what is read ends at
            // `at + CHUNK` at most, and what is written at `start + count +
            // CHUNK`, which was checked for both. They are different
            // allocations.
            unsafe { target.copy_from_nonoverlapping(source, CHUNK) };
            done += CHUNK;
            if done >= count {
                break;
            }
        }
    } else {
        parse.bytes[start..start + count].copy_from_slice(&data[from..at]);
    }
    parse.len += count;
    let offset_value = parse.offsets.take(offset as u32, count);
    parse.sequences.push(Sequence {
        literals: count as u32,
        offset_value,
        match_len: len as u32,
    });
}

/// Parses the block `data[start..]` as [`Fast::portable`] does, step by step
/// in the same order.
///
/// # Safety
///
/// The processor has BMI1 and BMI2. `fast.table` has `1 << fast.log` entries,
/// with a `log` from 1 to 30, and `fast.step <= STEP_MAX`.
/// `low <= start <= data.len()`, and no offset of `parse` is larger than
/// `start`.
#[target_feature(enable = "bmi1,bmi2")]
unsafe fn run<const BYTES: u32>(
    fast: &mut Fast,
    data: &[u8],
    start: usize,
    low: usize,
    parse: &mut Parse,
) {
    let limit = data.len().saturating_sub(LOAD);
    let log = fast.log;
    let table = fast.table.as_mut_slice();

    // The word at a position before `limit`.
    macro_rules! word {
        ($at:expr) => {{
            let at = $at;
            debug_assert!(at < limit);
            // SAFETY: each use is with a position before `limit`, which is 8
            // bytes before the end.
            unsafe { load_u64(data, at) }
        }};
    }
    // Four bytes at a position before `limit`.
    macro_rules! half {
        ($at:expr) => {{
            let at = $at;
            debug_assert!(at < limit);
            // SAFETY: as for `word!`.
            unsafe { load_u32(data, at) }
        }};
    }
    // Puts a position into the table, and gives the entry that was there.
    macro_rules! insert {
        ($hash:expr, $at:expr) => {{
            let (hash, at) = ($hash, $at);
            // SAFETY: a hash is below `1 << log`, the length of the table.
            unsafe { replace(table, hash, at + 1) }
        }};
    }

    let mut from = start;
    let mut at = start;
    'all: while at + fast.step + 1 < limit {
        let first = parse.offsets.0[0] as usize;
        let mut step = fast.step;
        let mut longer = at + (STEPS << 1);
        let mut words = [word!(at), word!(at + 1)];
        let mut hashes = words.map(|word| hash::<BYTES>(word, log));
        let (candidate, before) = loop {
            // Here `at + step + 1 < limit`.
            let next = at + step;
            let after = word!(next);
            let entry = insert!(hashes[0], at);
            // `first` is at most `start`, or led from an earlier position to
            // one in the data.
            if first != 0 && half!(next - first) == after as u32 {
                insert!(hashes[1], at + 1);
                at = next;
                break (next - first, (next - from).min(1));
            }
            // An entry is a position plus 1, and used if it is in `low..at`.
            if entry > low && entry <= at && half!(entry - 1) == words[0] as u32 {
                insert!(hashes[1], at + 1);
                break (entry - 1, at - from);
            }
            at += 1;
            let entry = insert!(hashes[1], at);
            if entry > low && entry <= at && half!(entry - 1) == words[1] as u32 {
                break (entry - 1, at - from);
            }
            at = next;
            if at >= longer {
                step += 1;
                longer += STEPS;
            }
            if at + step + 1 >= limit {
                break 'all;
            }
            words = [after, word!(at + 1)];
            hashes = words.map(|word| hash::<BYTES>(word, log));
        };

        // SAFETY: `candidate < at`, and `at + 4` is within the data, as `at`
        // is before `limit`.
        let more = unsafe { common(data, candidate + FOUND_MIN, at + FOUND_MIN) };
        // SAFETY: `candidate < at`. It is not before `low` either, but for
        // one that comes from `first` nobody promises that, hence the `min`.
        let before = unsafe { common_before(data, candidate, at, low.min(candidate), before) };
        let found = at - before;
        // SAFETY: `before` is at most `at - from`.
        unsafe {
            push(
                parse,
                data,
                from,
                found,
                at - candidate,
                FOUND_MIN + more + before,
            )
        };
        at += FOUND_MIN + more;
        from = at;
        if at >= limit {
            break;
        }
        insert!(hash::<BYTES>(word!(found + 2), log), found + 2);
        insert!(hash::<BYTES>(word!(at - 2), log), at - 2);
        // The second offset often goes on right after a match.
        while at < limit {
            let second = parse.offsets.0[1] as usize;
            // As `first`, `second` does not lead to before the data.
            if second == 0 || half!(at - second) != half!(at) {
                break;
            }
            // SAFETY: `second` is not 0, and `at` is before `limit`.
            let more = unsafe { common(data, at - second + FOUND_MIN, at + FOUND_MIN) };
            insert!(hash::<BYTES>(word!(at), log), at);
            // SAFETY: `at` is before `limit`.
            unsafe { push(parse, data, at, at, second, FOUND_MIN + more) };
            at += FOUND_MIN + more;
            from = at;
        }
    }
    parse.push_literals(data, from, data.len());
}
