//! The x86-64 kernel of the loop that decodes sequences and executes them:
//! [`super::decode_and_execute`] built with BMI1 and BMI2, which take a
//! field out of the bits in two instructions (`shrx`, `bzhi`), with
//! unchecked loads and stores, and with a byte shuffle (SSSE3) for matches
//! that overlap themselves soon.
//!
//! It gives the same sequences and the same output as the portable loop. It
//! stops before the last sequence, near the start of the bitstream, and at a
//! sequence that it may not execute, which it hands over to that loop.
//!
//! # Safety invariants
//!
//! - [`run`] enables BMI1, BMI2 and SSSE3, and [`kernel`] calls it only
//!   after detecting them ([`has_feature`]).
//! - Bitstream: `at + 8 <= stream.len()` holds at the start, which is
//!   checked, and `at` only gets smaller. An iteration starts only with
//!   `at >= IN_MARGIN` and refills at most three times. Each refill moves
//!   `at` back by a number of four bits, at most 15, whatever the count of
//!   bits holds. So `at` never goes below 0, and the eight bytes there are
//!   in the stream.
//! - Literals: a sequence is executed only if they end `SLACK` bytes before
//!   the end of `literals`. A copy of `len` bytes, in steps of 32, reads less
//!   than 32 bytes past its end, or 32 if `len` is 0.
//! - Output: likewise, a sequence is executed only if it ends `SLACK` bytes
//!   before the end of `out`. The literals and the match are written in steps
//!   of up to 32 bytes, of which each starts before the end of the copy, or
//!   at it if there are no literals.
//! - A match reads from `offset` bytes before what it writes, and at most 32
//!   bytes at a time from there. That `1 <= offset <= start` is checked
//!   first, so it reads within `out`, at places before or at those that it
//!   writes.
//! - Table lookups take the state modulo the size of the table.
//! - Raw pointers come from `stream`, `literals` and `out` within one call
//!   and do not outlive it; `out` is not used through its reference while a
//!   pointer derived from it is live.

#![allow(unsafe_code)]

use core::arch::x86_64::{_bzhi_u64, _mm_loadu_si128, _mm_shuffle_epi8, _mm_storeu_si128};

use super::super::sequences::{Reader, Sequence, resolve};
use super::{CHUNK, Kernel, Progress, SLACK};
use crate::accel::{Backend, Candidate, Kind, has_feature};

/// How far the bitstream has to reach back before what an iteration starts
/// with: three refills.
const IN_MARGIN: usize = 3 * 15;

/// The kernels of this architecture.
pub(super) const CANDIDATES: [Candidate<Kernel>; 1] = [(
    Backend::new("x86-64 bmi2 ssse3", &[Kind::Dedicated, Kind::Simd]),
    supported,
    kernel,
)];

/// For each offset below 16, a shuffle that repeats that many bytes over a
/// chunk.
static REPEAT: [[u8; CHUNK]; CHUNK] = {
    let mut shuffles = [[0; CHUNK]; CHUNK];
    let mut offset = 1;
    while offset < CHUNK {
        let mut at = 0;
        while at < CHUNK {
            shuffles[offset][at] = (at % offset) as u8;
            at += 1;
        }
        offset += 1;
    }
    shuffles
};

/// For each offset below 16, the length of the whole periods in a chunk.
static STRIDE: [u8; CHUNK] = {
    let mut strides = [CHUNK as u8; CHUNK];
    let mut offset = 1;
    while offset < CHUNK {
        strides[offset] = (CHUNK - CHUNK % offset) as u8;
        offset += 1;
    }
    strides
};

/// Whether the processor has the instructions of [`run`].
fn supported() -> bool {
    has_feature!("bmi1") && has_feature!("bmi2") && has_feature!("ssse3")
}

/// [`run`] if the processor has its instructions, otherwise nothing.
fn kernel(
    reader: &mut Reader<'_>,
    progress: &mut Progress,
    literals: &[u8],
    out: &mut [u8],
    window: usize,
) -> Option<Sequence> {
    if !supported() {
        return None;
    }
    // SAFETY: BMI1, BMI2 and SSSE3 were detected just above.
    unsafe { run(reader, progress, literals, out, window) }
}

/// Copies 32 bytes, the second half after the first one.
///
/// # Safety
///
/// `from` has 32 readable bytes and `to` 32 writable ones. They may overlap;
/// then `from` is at least 16 bytes before `to`.
#[inline(always)]
unsafe fn copy_32(from: *const u8, to: *mut u8) {
    for half in [0, CHUNK] {
        let (from, to) = (from.wrapping_add(half), to.wrapping_add(half));
        // SAFETY: 16 bytes at 0 and at 16 are within the 32 that the caller
        // guarantees. The load needs no alignment.
        let chunk = unsafe { _mm_loadu_si128(from.cast()) };
        // SAFETY: as for the load.
        unsafe { _mm_storeu_si128(to.cast(), chunk) };
    }
}

/// Decodes and executes sequences while [`IN_MARGIN`] allows. If it returns
/// a sequence, it has decoded that one, but not executed it: it ends too
/// close to the end of the literals or of the output, or its match does not
/// start in `out` and in the window.
///
/// # Safety
///
/// The processor has BMI1, BMI2 and SSSE3.
#[target_feature(enable = "bmi1,bmi2,ssse3")]
unsafe fn run(
    reader: &mut Reader<'_>,
    progress: &mut Progress,
    literals: &[u8],
    out: &mut [u8],
    window: usize,
) -> Option<Sequence> {
    let stream = reader.bits.stream();
    let mut at = reader.bits.at();
    let literals_end = literals.len().checked_sub(SLACK)?;
    let out_end = out.len().checked_sub(SLACK)?;
    if at.checked_add(8)? > stream.len() {
        return None;
    }
    // Bounds that cannot overflow below.
    if progress.to > out.len() || progress.from > literals.len() {
        return None;
    }
    let ll_cells = &reader.ll_table.cells;
    let of_cells = &reader.of_table.cells;
    let ml_cells = &reader.ml_table.cells;
    let (mut ll_state, mut of_state) = (reader.ll_state, reader.of_state);
    let mut ml_state = reader.ml_state;
    let mut offsets = reader.offsets;
    let Progress {
        mut left,
        mut to,
        mut from,
    } = *progress;
    let out_len = out.len();
    let (input, source, target) = (stream.as_ptr(), literals.as_ptr(), out.as_mut_ptr());
    // The bits that are left in `word`, the lowest ones. A refill makes them
    // at least 57.
    let mut rest = 64_u32.wrapping_sub(reader.bits.used());
    let mut word;
    let mut pending = None;

    macro_rules! refill {
        () => {
            let bytes = 64_u32.wrapping_sub(rest) >> 3 & 15;
            at -= bytes as usize;
            rest = rest.wrapping_add(8 * bytes);
            debug_assert!(at + 8 <= stream.len());
            // SAFETY: `at` only got smaller since `at + 8` was at most the
            // length of the stream, and not below 0: the iteration started
            // with `IN_MARGIN`, and this is one of three refills of at most
            // 15 bytes. The load needs no alignment.
            word = u64::from_le(unsafe { input.wrapping_add(at).cast::<u64>().read_unaligned() });
        };
    }
    macro_rules! read {
        ($count:expr) => {{
            let count = $count;
            rest = rest.wrapping_sub(count);
            // Without any bits to read, the shift may be by 64, which is the
            // same as 0, and `bzhi` still gives 0.
            _bzhi_u64(word.wrapping_shr(rest), count)
        }};
    }

    while left > 1 && at >= IN_MARGIN {
        let ll = ll_cells[ll_state % ll_cells.len()];
        let of = of_cells[of_state % of_cells.len()];
        let ml = ml_cells[ml_state % ml_cells.len()];
        // As in the portable loop: there are at most 31 extra bits and 26 for
        // the next states, or both apart if the extra bits are more.
        let extra = ll.extra() + of.extra() + ml.extra();
        refill!();
        let value = of.base() + read!(of.extra()) as u32;
        if extra > 31 {
            refill!();
        }
        let match_len = ml.base() + read!(ml.extra()) as u32;
        let len = ll.base() + read!(ll.extra()) as u32;
        if extra > 31 {
            refill!();
        }
        ll_state = ll.next() + read!(ll.bits()) as usize;
        ml_state = ml.next() + read!(ml.bits()) as usize;
        of_state = of.next() + read!(of.bits()) as usize;
        let offset = resolve(&mut offsets, value, len);
        left -= 1;

        let sequence = Sequence {
            literals: len,
            match_len,
            offset,
        };
        let (len, offset) = (len as usize, offset as usize);
        let start = to + len;
        let end = start + match_len as usize;
        // An offset of 0 wraps around, and is too far.
        if end > out_end || from + len > literals_end || offset.wrapping_sub(1) >= start.min(window)
        {
            pending = Some(sequence);
            break;
        }

        let (source, room) = (source.wrapping_add(from), target.wrapping_add(to));
        debug_assert!(from + len + 2 * CHUNK <= literals.len());
        debug_assert!(end + 2 * CHUNK <= out_len && (1..=start).contains(&offset));
        // SAFETY: `from + len + 32 <= literals.len()`, and `to + len + 32` is
        // at most `end + 32`, so at most `out.len()`. The two are different
        // slices.
        unsafe { copy_32(source, room) };
        let mut done = 2 * CHUNK;
        while done < len {
            // SAFETY: as above, since this step starts before `len`.
            unsafe { copy_32(source.wrapping_add(done), room.wrapping_add(done)) };
            done += 2 * CHUNK;
        }

        let mut done = start;
        if offset >= CHUNK {
            loop {
                let (from, to) = (
                    target.wrapping_add(done - offset),
                    target.wrapping_add(done),
                );
                // SAFETY: `done` is at most `end`, and `end + 32` at most
                // `out.len()`. What is read starts at least 16 bytes
                // earlier, and not before `out`, as `offset <= start`.
                unsafe { copy_32(from, to) };
                done += 2 * CHUNK;
                if done >= end {
                    break;
                }
            }
        } else {
            let stride = usize::from(STRIDE[offset]);
            let last = target.wrapping_add(start - offset);
            // SAFETY: as above, `offset <= start` and `start + 32` is at
            // most `out.len()`.
            let last = unsafe { _mm_loadu_si128(last.cast()) };
            // SAFETY: the shuffle is an array of 16 bytes.
            let shuffle = unsafe { _mm_loadu_si128(REPEAT[offset].as_ptr().cast()) };
            let pattern = _mm_shuffle_epi8(last, shuffle);
            loop {
                let to = target.wrapping_add(done);
                // SAFETY: as above, `done` is at most `end`.
                unsafe { _mm_storeu_si128(to.cast(), pattern) };
                done += stride;
                if done >= end {
                    break;
                }
            }
        }
        from += len;
        to = end;
    }

    reader.bits.move_to(at, 64_u32.wrapping_sub(rest));
    (reader.ll_state, reader.of_state) = (ll_state, of_state);
    reader.ml_state = ml_state;
    reader.offsets = offsets;
    *progress = Progress { left, to, from };
    pending
}
