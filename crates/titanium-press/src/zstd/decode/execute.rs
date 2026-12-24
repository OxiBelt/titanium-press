//! Sequence execution (RFC 8878 section 3.1.1.4): copies the literals and
//! the matches of a block to the output.
//!
//! Most copies are short, so they go in chunks of 16 bytes that may write
//! past their end. What comes next overwrites that; after the end of the
//! block there has to be [`SLACK`] for it. Where a copy is too close to the
//! end of either side, it is exact instead.

use super::sequences::{Reader, Sequence};
use crate::deflate::DecodeError;

/// How many bytes after a block the output should have, which the copies
/// may overwrite. With less they are only slower.
pub(crate) const SLACK: usize = 32;

/// The size of a chunk, and of the half of one that a match takes if it
/// overlaps itself too soon.
const CHUNK: usize = 16;
const HALF: usize = 8;

/// From this length on, a copy that does not overlap goes in one piece.
const LONG: usize = 96;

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
    fn allows(&self, at: usize, offset: usize) -> bool {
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
    let mut to = start;
    let mut from = 0;
    for left in (0..count).rev() {
        let sequence = reader.next(left == 0);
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
        from += len;
        to = end;
    }
    let offsets = reader.finish().ok()?;
    let rest = &literals[from..lits];
    let end = to + rest.len();
    if end > limit {
        return None;
    }
    out[to..end].copy_from_slice(rest);
    Some((end, offsets))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Executes one byte at a time.
    fn simple(sequences: &[Sequence], literals: &[u8], before: &[u8], out: &mut Vec<u8>) {
        let mut literals = literals.iter();
        for sequence in sequences {
            out.extend(literals.by_ref().take(sequence.literals as usize));
            for _ in 0..sequence.match_len {
                let (at, offset) = (out.len(), sequence.offset as usize);
                out.push(if offset <= at {
                    out[at - offset]
                } else {
                    before[before.len() + at - offset]
                });
            }
        }
        out.extend(literals);
    }

    #[test]
    fn copies_do_what_single_bytes_do() {
        let literals: Vec<u8> = (0..4000u32).map(|i| ((i * i) >> 3) as u8).collect();
        let before: Vec<u8> = (0..500u32).map(|i| (i * 7 + 13) as u8).collect();
        let lens = [0, 1, 5, 15, 16, 17, 33, 95, 96, 97, 130];
        let offsets = [
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 31, 40, 100, 200, 400,
        ];
        for (turn, &offset) in offsets.iter().enumerate() {
            for match_len in 3..140 {
                let sequences: Vec<Sequence> = (0..12)
                    .map(|i| Sequence {
                        literals: lens[(turn + match_len as usize + i) % lens.len()],
                        match_len: if i % 3 == 0 { 3 + i as u32 } else { match_len },
                        offset: if i % 4 == 1 { 1 + i as u32 } else { offset },
                    })
                    .collect();
                let count: u32 = sequences.iter().map(|sequence| sequence.literals).sum();
                let count = count as usize + 9;
                let mut expected = Vec::new();
                simple(&sequences, &literals[..count], &before, &mut expected);
                // With and without room after either side.
                for (more, slack) in [(0, 0), (0, SLACK), (SLACK, 0), (SLACK, SLACK), (9, 7)] {
                    let mut out = vec![0; expected.len() + slack];
                    let history = History {
                        before: &before,
                        window: 1 << 20,
                        later: false,
                    };
                    execute(
                        &sequences,
                        &literals[..count + more],
                        count,
                        &mut out,
                        0,
                        history,
                    )
                    .unwrap();
                    assert_eq!(out[..expected.len()], expected, "{offset} {match_len}");
                }
            }
        }
    }

    #[test]
    fn matches_stay_within_the_window() {
        let run = |at: u32, offset: u32, before: &[u8], later: bool| {
            let sequence = Sequence {
                literals: at,
                match_len: 3,
                offset,
            };
            let history = History {
                before,
                window: 100,
                later,
            };
            let literals = [7; 200];
            let mut out = [0; 300];
            execute(&[sequence], &literals, at as usize, &mut out, 0, history)
        };
        let far = Err(DecodeError::DistanceTooFarBack);
        // At the start of a frame: all of the output, then the window.
        assert_eq!(run(50, 50, &[], false), Ok(()));
        assert_eq!(run(50, 51, &[], false), far);
        assert_eq!(run(150, 100, &[], false), Ok(()));
        assert_eq!(run(150, 101, &[], false), far);
        // A dictionary is in reach until more than a window is done.
        let dictionary = [1; 60];
        assert_eq!(run(50, 110, &dictionary, false), Ok(()));
        assert_eq!(run(50, 111, &dictionary, false), far);
        assert_eq!(run(100, 160, &dictionary, false), Ok(()));
        assert_eq!(run(101, 101, &dictionary, false), far);
        // Later in the frame there is always a window.
        assert_eq!(run(50, 100, &dictionary, true), Ok(()));
        assert_eq!(run(50, 101, &dictionary, true), far);
        // Not reached: a window that is not all there is still no panic.
        assert_eq!(run(10, 100, &dictionary, true), far);
    }
}
