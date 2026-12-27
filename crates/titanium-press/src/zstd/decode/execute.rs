//! Sequence execution (RFC 8878 section 3.1.1.4): copies the literals and
//! the matches of a block to the output.
//!
//! Most copies are short, so they go in chunks of 16 bytes that may write
//! past their end. What comes next overwrites that; after the end of the
//! block there has to be [`SLACK`] for it. Where a copy is too close to the
//! end of either side, it is exact instead.
//!
//! Kernels for some processors ([`crate::accel`], family `ZstdDecode`) run
//! most of the loop that decodes the sequences at the same time
//! ([`decode_and_execute`]). They do exactly the same.

use super::sequences::{Reader, Sequence};
use crate::accel::{self, Backend, Candidate};
use crate::deflate::DecodeError;

#[cfg(all(
    target_arch = "x86_64",
    target_feature = "sse2",
    not(titanium_press_force_soft)
))]
mod x86_64;

#[cfg(test)]
mod tests;

/// How many bytes after a block the output should have, which the copies
/// may overwrite. With less they are only slower.
pub(crate) const SLACK: usize = 32;

/// The size of a chunk, and of the half of one that a match takes if it
/// overlaps itself too soon.
const CHUNK: usize = 16;
const HALF: usize = 8;

/// From this length on, a copy that does not overlap goes in one piece.
const LONG: usize = 96;

/// The kernels of [`decode_and_execute`], the best first.
#[cfg(all(
    target_arch = "x86_64",
    target_feature = "sse2",
    not(titanium_press_force_soft)
))]
const CANDIDATES: &[Candidate<Kernel>] = &x86_64::CANDIDATES;
/// The kernels of [`decode_and_execute`], the best first.
#[cfg(not(all(
    target_arch = "x86_64",
    target_feature = "sse2",
    not(titanium_press_force_soft)
)))]
const CANDIDATES: &[Candidate<Kernel>] = &[];

/// Where [`decode_and_execute`] is in a block.
struct Progress {
    /// The number of sequences that are not decoded yet.
    left: usize,
    /// The end of the output so far.
    to: usize,
    /// The end of the literals that are used up.
    from: usize,
}

/// A kernel: decodes sequences and executes them, as many as it can, given
/// the literals and the output, each with [`SLACK`] at its end, and the size
/// of the window. It leaves the last one. If it cannot execute one that it
/// has decoded, it returns that one.
type Kernel = fn(&mut Reader<'_>, &mut Progress, &[u8], &mut [u8], usize) -> Option<Sequence>;

/// The kernel that [`accel`] selects, or `None` for the portable loop.
#[cfg(not(test))]
fn kernel() -> Option<Kernel> {
    accel::select(CANDIDATES).map(|(_, kernel)| kernel)
}

/// The kernel that [`accel`] selects, or the one this thread's test chose
/// ([`tests::FORCED`]).
#[cfg(test)]
fn kernel() -> Option<Kernel> {
    tests::FORCED
        .get()
        .unwrap_or_else(|| accel::select(CANDIDATES).map(|(_, kernel)| kernel))
}

/// The backend of [`decode_and_execute`] now ([`crate::accel`]).
pub(crate) fn backend() -> Backend {
    accel::select(CANDIDATES).map_or(Backend::PORTABLE, |(backend, _)| backend)
}

/// What a match can reach.
#[derive(Clone, Copy)]
pub(crate) struct History<'a> {
    /// The bytes before the start of the output: a dictionary, or the
    /// output before it that is kept elsewhere.
    pub(crate) before: &'a [u8],
    /// The size of the window.
    pub(crate) window: usize,
    /// Whether the output starts more than a window after the start of the
    /// frame. If not, it starts with the frame, and `before` is the
    /// dictionary.
    pub(crate) later: bool,
}

impl History<'_> {
    /// Whether a match at `at` may start `offset` bytes before it. The
    /// frame reaches a dictionary until the output is longer than the
    /// window (section 5, "Content").
    pub(super) fn allows(&self, at: usize, offset: usize) -> bool {
        let most = if self.later || at > self.window {
            self.window
        } else {
            at + self.before.len()
        };
        offset <= most && offset - at.min(offset) <= self.before.len()
    }
}

/// Loads a chunk.
#[inline(always)]
fn load(from: &[u8], at: usize) -> [u8; CHUNK] {
    from[at..].first_chunk().copied().unwrap_or_default()
}

/// Copies `len` bytes in chunks. Both sides have [`SLACK`] after them.
#[inline(always)]
pub(super) fn copy_literals(from: &[u8], at: usize, out: &mut [u8], to: usize, len: usize) {
    out[to..to + CHUNK].copy_from_slice(&load(from, at));
    if len > CHUNK {
        if len >= LONG {
            out[to..to + len].copy_from_slice(&from[at..at + len]);
            return;
        }
        let mut done = CHUNK;
        while done < len {
            out[to + done..to + done + CHUNK].copy_from_slice(&load(from, at + done));
            done += CHUNK;
        }
    }
}

/// Copies a match within `out`, which has [`SLACK`] after it.
#[inline(always)]
pub(super) fn copy_match(out: &mut [u8], at: usize, offset: usize, len: usize) {
    let end = at + len;
    let (mut from, mut to) = (at - offset, at);
    if offset >= CHUNK {
        if len >= LONG && offset >= len {
            out.copy_within(from..from + len, to);
            return;
        }
        loop {
            let chunk = load(out, from);
            out[to..to + CHUNK].copy_from_slice(&chunk);
            from += CHUNK;
            to += CHUNK;
            if to >= end {
                break;
            }
        }
    } else if offset >= HALF {
        loop {
            let half: [u8; HALF] = out[from..].first_chunk().copied().unwrap_or_default();
            out[to..to + HALF].copy_from_slice(&half);
            from += HALF;
            to += HALF;
            if to >= end {
                break;
            }
        }
    } else if offset == 1 && len >= LONG {
        let byte = out[from];
        out[to..end].fill(byte);
    } else {
        // The last `offset` bytes, repeated over a word. It has whole
        // periods in its first `stride` bytes.
        let last: [u8; HALF] = out[from..].first_chunk().copied().unwrap_or_default();
        let (mask, periods, stride) = PATTERNS[offset];
        let word = (u64::from_le_bytes(last) & mask).wrapping_mul(periods);
        loop {
            out[to..to + HALF].copy_from_slice(&word.to_le_bytes());
            to += stride;
            if to >= end {
                break;
            }
        }
    }
}

/// For each offset below 8, a mask for that many bytes, a factor that
/// repeats them over a word, and the length of the whole periods in a word.
const PATTERNS: [(u64, u64, usize); HALF] = {
    let mut patterns = [(0, 0, HALF); HALF];
    let mut offset = 1;
    while offset < HALF {
        let mut at = 0;
        while at < HALF {
            patterns[offset].1 |= 1 << (8 * at);
            at += offset;
        }
        patterns[offset].0 = (1 << (8 * offset)) - 1;
        patterns[offset].2 = HALF - HALF % offset;
        offset += 1;
    }
    patterns
};

/// Copies a match exactly. Its start may be in `before`, which ends where
/// `out` starts.
#[cold]
#[inline(never)]
fn copy_exactly(before: &[u8], out: &mut [u8], at: usize, offset: usize, len: usize) {
    let mut done = 0;
    if offset > at {
        let back = offset - at;
        done = back.min(len);
        let start = before.len() - back;
        out[at..at + done].copy_from_slice(&before[start..start + done]);
    }
    // What is left repeats with the period `offset`, so each copy can take
    // more than the one before.
    let mut period = offset;
    while done < len {
        let to = at + done;
        let count = period.min(len - done);
        out.copy_within(to - period..to - period + count, to);
        done += count;
        if period <= done {
            period *= 2;
        }
    }
}

/// Decodes the sequences of a block to `out[start..]`, and the literals
/// that are left after them. `out` starts with the frame or as `history`
/// says.
///
/// The first `count` bytes of `literals` are the literals of the block; if
/// there are more bytes, it is faster. The sequences do not take more
/// literals than there are, and `out` has room for the whole block.
///
/// # Errors
///
/// [`DecodeError::DistanceTooFarBack`] for a match that starts before what
/// `history` allows.
pub(crate) fn execute(
    sequences: &[Sequence],
    literals: &[u8],
    count: usize,
    out: &mut [u8],
    start: usize,
    history: History<'_>,
) -> Result<(), DecodeError> {
    let mut to = start;
    let mut from = 0;
    for sequence in sequences {
        let len = sequence.literals as usize;
        let match_len = sequence.match_len as usize;
        let offset = sequence.offset as usize;
        let at = to + len;
        let end = at + match_len;
        let near = offset <= at.min(history.window);
        if !near && !history.allows(at, offset) {
            return Err(DecodeError::DistanceTooFarBack);
        }
        if end + SLACK <= out.len() && from + len + SLACK <= literals.len() {
            copy_literals(literals, from, out, to, len);
            if near {
                copy_match(out, at, offset, match_len);
            } else {
                copy_exactly(history.before, out, at, offset, match_len);
            }
        } else {
            out[to..at].copy_from_slice(&literals[from..from + len]);
            copy_exactly(history.before, out, at, offset, match_len);
        }
        from += len;
        to = end;
    }
    let rest = &literals[from..count];
    out[to..to + rest.len()].copy_from_slice(rest);
    Ok(())
}

/// Decodes `count` sequences of a block and executes them at once, which is
/// faster than one after the other. Returns the end of the block and the
/// repeat offsets after it, or `None` if anything is not as it should be, or
/// if a copy is too close to the end of either side. Then the block has to
/// be decoded again, step by step.
///
/// The first `lits` bytes of `literals` are the literals of the block. The
/// block must end [`SLACK`] before the end of `out`.
pub(crate) fn decode_and_execute(
    mut reader: Reader<'_>,
    count: usize,
    literals: &[u8],
    lits: usize,
    out: &mut [u8],
    start: usize,
    history: History<'_>,
) -> Option<(usize, [u32; 3])> {
    let limit = out.len().checked_sub(SLACK)?;
    if literals.len() < lits + SLACK {
        return None;
    }
    let with_slack = &literals[..lits + SLACK];
    let mut kernel = kernel();
    let mut progress = Progress {
        left: count,
        to: start,
        from: 0,
    };
    while progress.left > 0 {
        let pending = kernel
            .and_then(|kernel| kernel(&mut reader, &mut progress, with_slack, out, history.window));
        let sequence = pending.unwrap_or_else(|| {
            // The end of the block is near, so the rest goes without it.
            kernel = None;
            progress.left -= 1;
            reader.next(progress.left == 0)
        });
        let Progress { to, from, .. } = progress;
        let len = sequence.literals as usize;
        let match_len = sequence.match_len as usize;
        let offset = sequence.offset as usize;
        let at = to + len;
        let end = at + match_len;
        if end > limit || from + len > lits {
            return None;
        }
        copy_literals(literals, from, out, to, len);
        // An offset of 0 wraps around, and is too far.
        if offset.wrapping_sub(1) < at.min(history.window) {
            copy_match(out, at, offset, match_len);
        } else {
            if offset == 0 || !history.allows(at, offset) {
                return None;
            }
            copy_exactly(history.before, out, at, offset, match_len);
        }
        progress.from += len;
        progress.to = end;
    }
    let Progress { to, from, .. } = progress;
    let offsets = reader.finish().ok()?;
    let rest = &literals[from..lits];
    let end = to + rest.len();
    if end > limit {
        return None;
    }
    out[to..end].copy_from_slice(rest);
    Some((end, offsets))
}
