//! The x86-64 kernels of the decoding loop: the fast loop of [`super`]
//! built with BMI1 and BMI2, which extract bit fields in one instruction
//! (`shrx`, `bzhi`) instead of shifting through `cl`, with unchecked
//! input loads and literal stores and, in the SSSE3 kernel, vector match
//! copies.
//!
//! The kernels decode exactly like the portable loop: the same tables,
//! the same checks in the same order, so the same output, errors and
//! state. They look up the next entry before refilling, and only stop
//! earlier, at their own margins, leaving the rest of the block to the
//! portable loops. After an error, the input consumed (the bit position)
//! is unspecified: it depends on which loop found the error, and every
//! decoder drops it then.
//!
//! # Safety invariants
//!
//! - [`fast_ssse3`] enables BMI1, BMI2 and SSSE3, and [`fast_bmi2`] BMI1
//!   and BMI2; [`ssse3`] and [`bmi2`] call them only after detecting
//!   those features ([`has_feature`]).
//! - Input: an iteration starts only while at least [`IN_MARGIN`] input
//!   bytes remain after `i`. It refills at most twice, each refill
//!   reading eight bytes at `i` and advancing `i` by at most seven, so
//!   every load stays inside `input`. The advance is computed from three
//!   bits of the count, so it is at most seven whatever the count holds.
//! - Output: an iteration starts only while at least [`OUT_MARGIN`] bytes
//!   of `out` remain after `o`. It writes at most three literals, or two
//!   literals and then a match, whose vector copy ([`copy_match`]) writes
//!   at most 31 bytes past the end of a match of at most [`MAX_MATCH`]
//!   bytes, and at most 48 bytes from its start. Longer matches cannot
//!   come out of the tables; the kernel checks anyway and gives such a
//!   match to the bounds-checked portable copy.
//! - Two planes: a kernel that writes to a second output makes sure at its
//!   start that this one is as long as `out`. It writes there at the same
//!   positions and reads from the same ones, so the bounds hold for both.
//! - A vector match copy reads `dist` bytes before what it writes, with
//!   `1 <= dist <= o` checked first, so its loads stay inside `out` too.
//!   Matches that reach into the window take the portable,
//!   bounds-checked copy, and so do all matches of the BMI2 kernel.
//! - Table lookups stay bounds-checked: the subtable indexes depend on
//!   the tables a block builds.
//! - Raw pointers come from `input` and `out` within one call and do not
//!   outlive it; `out` is not used through its reference while a pointer
//!   derived from it is live.

#![allow(unsafe_code)]

use core::arch::x86_64::{__m128i, _bzhi_u64, _mm_loadu_si128, _mm_shuffle_epi8, _mm_storeu_si128};

use super::super::DecodeError;
use super::super::huffman::{
    DIST_BITS, END_OF_BLOCK, EXCEPTIONAL, LITERAL, LITLEN_BITS, SUBTABLE, code_bits, mask, value,
};
use super::super::inflate::Core;
use super::super::window::Window;
use super::{Kernel, copy_chunked, copy_from_window};
use crate::accel::{Backend, Candidate, Kind, has_feature};

/// Input bytes an iteration needs: two refills of eight bytes, the first
/// of which advances by at most seven.
pub(super) const IN_MARGIN: usize = 15;
/// Output bytes an iteration needs: two literals, a match of
/// [`MAX_MATCH`] bytes and the 31 bytes its copy may write past its end.
pub(super) const OUT_MARGIN: usize = 2 + MAX_MATCH + 31;
/// The longest match of DEFLATE.
const MAX_MATCH: usize = 258;

/// The kernels of this architecture, the best first.
pub(super) const CANDIDATES: [Candidate<Kernel>; 2] = [
    (
        Backend::new("x86-64 bmi2 ssse3", &[Kind::Dedicated, Kind::Simd]),
        has_ssse3,
        Kernel {
            one: ssse3,
            #[cfg(feature = "std")]
            two: ssse3_planes,
        },
    ),
    (
        Backend::new("x86-64 bmi2", &[Kind::Dedicated]),
        has_bmi2,
        Kernel {
            one: bmi2,
            #[cfg(feature = "std")]
            two: bmi2_planes,
        },
    ),
];

/// Whether the processor has the instructions of [`fast_bmi2`].
fn has_bmi2() -> bool {
    has_feature!("bmi1") && has_feature!("bmi2")
}

/// Whether the processor has the instructions of [`fast_ssse3`].
fn has_ssse3() -> bool {
    has_bmi2() && has_feature!("ssse3")
}

/// The BMI2 and SSSE3 kernel: [`fast_ssse3`] if the processor has its
/// instructions, otherwise the portable loop.
fn ssse3(
    core: &mut Core,
    input: &[u8],
    ip: &mut usize,
    out: &mut [u8],
    op: &mut usize,
    window: &Window,
) -> Result<bool, DecodeError> {
    if !has_ssse3() {
        return core.fast::<false, false>(input, ip, out, &mut [], op, window);
    }
    // SAFETY: BMI1, BMI2 and SSSE3 were detected just above.
    unsafe { fast_ssse3(core, input, ip, out, op, window) }
}

/// [`ssse3`] into two planes.
#[cfg(feature = "std")]
fn ssse3_planes(
    core: &mut Core,
    input: &[u8],
    ip: &mut usize,
    low: &mut [u8],
    high: &mut [u8],
    op: &mut usize,
) -> Result<bool, DecodeError> {
    if !has_ssse3() {
        return core.fast::<false, true>(input, ip, low, high, op, &Window::EMPTY);
    }
    // SAFETY: BMI1, BMI2 and SSSE3 were detected just above.
    unsafe { planes_ssse3(core, input, ip, low, high, op) }
}

/// The BMI2 kernel: [`fast_bmi2`] if the processor has its instructions,
/// otherwise the portable loop.
fn bmi2(
    core: &mut Core,
    input: &[u8],
    ip: &mut usize,
    out: &mut [u8],
    op: &mut usize,
    window: &Window,
) -> Result<bool, DecodeError> {
    if !has_bmi2() {
        return core.fast::<false, false>(input, ip, out, &mut [], op, window);
    }
    // SAFETY: BMI1 and BMI2 were detected just above.
    unsafe { fast_bmi2(core, input, ip, out, op, window) }
}

/// [`bmi2`] into two planes.
#[cfg(feature = "std")]
fn bmi2_planes(
    core: &mut Core,
    input: &[u8],
    ip: &mut usize,
    low: &mut [u8],
    high: &mut [u8],
    op: &mut usize,
) -> Result<bool, DecodeError> {
    if !has_bmi2() {
        return core.fast::<false, true>(input, ip, low, high, op, &Window::EMPTY);
    }
    // SAFETY: BMI1 and BMI2 were detected just above.
    unsafe { planes_bmi2(core, input, ip, low, high, op) }
}

/// Loads eight little-endian bytes at `at`.
///
/// # Safety
///
/// `at + 8 <= input.len()`.
#[inline(always)]
unsafe fn load_u64(input: &[u8], at: usize) -> u64 {
    debug_assert!(at + 8 <= input.len());
    let p = input.as_ptr().wrapping_add(at).cast::<u64>();
    // SAFETY: the caller guarantees eight readable bytes at `at`;
    // `read_unaligned` needs no alignment.
    u64::from_le(unsafe { p.read_unaligned() })
}

/// Stores a literal at `out[at]`.
///
/// # Safety
///
/// `at < out.len()`.
#[inline(always)]
unsafe fn put(out: &mut [u8], at: usize, byte: u8) {
    debug_assert!(at < out.len());
    // SAFETY: the caller guarantees `at < out.len()`.
    *unsafe { out.get_unchecked_mut(at) } = byte;
}

/// Decodes like [`Core::fast`] without `EXACT`, while at least
/// [`IN_MARGIN`] input and [`OUT_MARGIN`] output bytes remain; with
/// vector match copies if `SIMD`, and into two planes, `out` and `high`,
/// if `TWO`. Inlined into the functions that build it with their
/// instructions, such as [`fast_ssse3`].
///
/// # Safety
///
/// The processor has BMI1 and BMI2, and SSSE3 if `SIMD`.
#[inline(always)]
unsafe fn run<const SIMD: bool, const TWO: bool>(
    core: &mut Core,
    input: &[u8],
    ip: &mut usize,
    out: &mut [u8],
    high: &mut [u8],
    op: &mut usize,
    window: &Window,
) -> Result<bool, DecodeError> {
    if TWO {
        // What holds for a position in `out` then holds in `high`.
        assert!(high.len() == out.len());
    }
    let litlen = &core.tables.litlen;
    let dists = &core.tables.dist;
    let ceiling = core.ceiling;
    let history = window.len();
    let mut bits = core.bits;
    let mut count = core.count;
    let mut i = *ip;
    let mut o = *op;
    let first = i;

    // Refills to at least 56 bits, like the portable loop; the advance is
    // at most seven and the shift below 64 whatever `count` holds.
    macro_rules! refill {
        () => {
            // SAFETY: an iteration starts with `IN_MARGIN` bytes after
            // `i` and refills at most twice, each advancing `i` by at
            // most seven: `i + 8 <= input.len()`.
            bits |= unsafe { load_u64(input, i) } << (count & 63);
            i += (7 - ((count >> 3) & 7)) as usize;
            count |= 56;
        };
    }
    macro_rules! consume {
        ($n:expr) => {
            let n = $n;
            bits >>= n;
            count = count.wrapping_sub(n);
        };
    }
    // Consumes the bits of an entry: its low byte. The shift takes it
    // modulo 64 and only the low byte of `count` counts, so the whole
    // entry goes in, which saves extracting the byte.
    macro_rules! take {
        ($entry:expr) => {
            bits = bits.wrapping_shr($entry);
            count = count.wrapping_sub($entry);
        };
    }
    // The extra bits of a length or distance entry, from the bits before
    // it was taken: below its total bits, above its code bits. Bits
    // 12..=13 of such an entry are clear, so the shift by `entry >> 8`
    // (modulo 64) is by the code length.
    macro_rules! extra {
        ($saved:expr, $entry:expr) => {
            // SAFETY: the caller has BMI2.
            unsafe { _bzhi_u64($saved, $entry) }.wrapping_shr($entry >> 8) as usize
        };
    }
    macro_rules! literal {
        ($entry:expr) => {
            // SAFETY: an iteration starts with `OUT_MARGIN` bytes after
            // `o` and writes at most three literals.
            unsafe { put(out, o, value($entry) as u8) };
            if TWO {
                // SAFETY: `high` is as long as `out`.
                unsafe { put(high, o, 0) };
            }
            o += 1;
        };
    }

    // Each iteration starts with an entry looked up before its refill:
    // a refill only adds bits above the valid ones, and at least
    // `LITLEN_BITS` input bits are in `bits` (some maybe above `count`)
    // when the entry is looked up, so the lookup does not wait for the
    // refill. After a refill all 64 bits of `bits` are input bits; an
    // iteration consumes at most 22 bits of literals, refills, and then
    // at most 48 bits of a match, which leaves 16. The first entry needs
    // a refill before it.
    if input.len() - i < IN_MARGIN || out.len() - o < OUT_MARGIN {
        return Ok(false);
    }
    refill!();
    let mut entry = litlen[(bits & mask(LITLEN_BITS)) as usize];
    let result = loop {
        if input.len() - i < IN_MARGIN || out.len() - o < OUT_MARGIN {
            break Ok(false);
        }
        refill!();
        if entry & LITERAL != 0 {
            take!(entry);
            literal!(entry);
            entry = litlen[(bits & mask(LITLEN_BITS)) as usize];
            if entry & LITERAL != 0 {
                take!(entry);
                literal!(entry);
                entry = litlen[(bits & mask(LITLEN_BITS)) as usize];
                if entry & LITERAL != 0 {
                    take!(entry);
                    literal!(entry);
                    entry = litlen[(bits & mask(LITLEN_BITS)) as usize];
                    continue;
                }
            }
            refill!();
        }
        if entry & EXCEPTIONAL != 0 {
            if entry & SUBTABLE != 0 {
                consume!(LITLEN_BITS);
                let start = value(entry) as usize;
                entry = litlen[start + (bits & mask(code_bits(entry))) as usize];
                if entry & LITERAL != 0 {
                    take!(entry);
                    literal!(entry);
                    entry = litlen[(bits & mask(LITLEN_BITS)) as usize];
                    continue;
                }
            }
            if entry & END_OF_BLOCK != 0 {
                consume!(code_bits(entry));
                break Ok(true);
            }
            if entry & EXCEPTIONAL != 0 {
                break Err(DecodeError::InvalidLiteralLength);
            }
        }
        // A length: its code and extra bits in one shift.
        let saved = bits;
        take!(entry);
        let len = value(entry) as usize + extra!(saved, entry);

        let mut d = dists[(bits & mask(DIST_BITS)) as usize];
        if d & EXCEPTIONAL != 0 {
            if d & SUBTABLE == 0 {
                break Err(DecodeError::InvalidDistance);
            }
            consume!(DIST_BITS);
            let start = value(d) as usize;
            d = dists[start + (bits & mask(code_bits(d))) as usize];
            if d & EXCEPTIONAL != 0 {
                break Err(DecodeError::InvalidDistance);
            }
        }
        let saved = bits;
        take!(d);
        let dist = value(d) as usize + extra!(saved, d);
        entry = litlen[(bits & mask(LITLEN_BITS)) as usize];

        if dist <= o {
            if dist > ceiling {
                break Err(DecodeError::DistanceTooFarBack);
            }
            if SIMD && dist > 0 && len <= MAX_MATCH {
                // SAFETY: with `SIMD` the caller has SSSE3.
                // `1 <= dist <= o`, and `o` is at most two literals
                // past the start of the iteration, so
                // `o + MAX_MATCH + 31 <= out.len()` (OUT_MARGIN).
                unsafe { copy_match(out, o, dist, len) };
                if TWO {
                    // SAFETY: as above, since `high` is as long as `out`.
                    unsafe { copy_match(high, o, dist, len) };
                }
            } else {
                copy_chunked(out, o, dist, len);
                if TWO {
                    copy_chunked(high, o, dist, len);
                }
            }
        } else {
            // Two planes have no window: no match gets past this.
            if dist > ceiling || dist - o > history {
                break Err(DecodeError::DistanceTooFarBack);
            }
            copy_from_window(out, o, dist, len, window);
        }
        o += len;
    };

    // Only the low byte of `count` counts.
    count &= 0xff;
    // Give back the whole bytes read ahead in this run; they are the
    // most recent bits.
    let back = ((count >> 3) as usize).min(i - first);
    i -= back;
    count -= (back as u32) << 3;
    bits &= mask(count);
    core.bits = bits;
    core.count = count;
    *ip = i;
    *op = o;
    result
}

/// [`run`] with BMI1, BMI2 and SSSE3: vector match copies.
#[target_feature(enable = "bmi1,bmi2,ssse3")]
fn fast_ssse3(
    core: &mut Core,
    input: &[u8],
    ip: &mut usize,
    out: &mut [u8],
    op: &mut usize,
    window: &Window,
) -> Result<bool, DecodeError> {
    // SAFETY: this function enables BMI1, BMI2 and SSSE3.
    unsafe { run::<true, false>(core, input, ip, out, &mut [], op, window) }
}

/// [`fast_ssse3`] into two planes.
#[cfg(feature = "std")]
#[target_feature(enable = "bmi1,bmi2,ssse3")]
fn planes_ssse3(
    core: &mut Core,
    input: &[u8],
    ip: &mut usize,
    low: &mut [u8],
    high: &mut [u8],
    op: &mut usize,
) -> Result<bool, DecodeError> {
    // SAFETY: this function enables BMI1, BMI2 and SSSE3.
    unsafe { run::<true, true>(core, input, ip, low, high, op, &Window::EMPTY) }
}

/// [`run`] with BMI1 and BMI2: the portable match copies.
#[target_feature(enable = "bmi1,bmi2")]
fn fast_bmi2(
    core: &mut Core,
    input: &[u8],
    ip: &mut usize,
    out: &mut [u8],
    op: &mut usize,
    window: &Window,
) -> Result<bool, DecodeError> {
    // SAFETY: this function enables BMI1 and BMI2.
    unsafe { run::<false, false>(core, input, ip, out, &mut [], op, window) }
}

/// [`fast_bmi2`] into two planes.
#[cfg(feature = "std")]
#[target_feature(enable = "bmi1,bmi2")]
fn planes_bmi2(
    core: &mut Core,
    input: &[u8],
    ip: &mut usize,
    low: &mut [u8],
    high: &mut [u8],
    op: &mut usize,
) -> Result<bool, DecodeError> {
    // SAFETY: this function enables BMI1 and BMI2.
    unsafe { run::<false, true>(core, input, ip, low, high, op, &Window::EMPTY) }
}

/// Shuffle masks that repeat the first `dist` bytes of a vector, for
/// `dist` in 1..16 (row 0 is unused).
static REPEAT: [[u8; 16]; 16] = repeat_masks();

/// The stride at which a pattern of `dist` bytes repeats within 16
/// bytes: the largest multiple of `dist` up to 16.
static STRIDE: [u8; 16] = strides();

const fn repeat_masks() -> [[u8; 16]; 16] {
    let mut t = [[0u8; 16]; 16];
    let mut dist = 1;
    while dist < 16 {
        let mut k = 0;
        while k < 16 {
            t[dist][k] = (k % dist) as u8;
            k += 1;
        }
        dist += 1;
    }
    t
}

const fn strides() -> [u8; 16] {
    let mut t = [16u8; 16];
    let mut dist = 1;
    while dist < 16 {
        t[dist] = (16 - 16 % dist) as u8;
        dist += 1;
    }
    t
}

/// Copies 16 bytes from `base + src` to `base + dst`.
///
/// # Safety
///
/// Both ranges of 16 bytes lie in the allocation of `base`.
#[inline(always)]
unsafe fn copy16(base: *mut u8, src: usize, dst: usize) {
    // SAFETY: the caller guarantees 16 readable bytes at `src`.
    let v = unsafe { _mm_loadu_si128(base.wrapping_add(src).cast::<__m128i>()) };
    // SAFETY: the caller guarantees 16 writable bytes at `dst`.
    unsafe { _mm_storeu_si128(base.wrapping_add(dst).cast::<__m128i>(), v) };
}

/// Stores `v` at `base + dst`.
///
/// # Safety
///
/// The 16 bytes at `dst` lie in the allocation of `base`.
#[inline(always)]
unsafe fn store16(base: *mut u8, dst: usize, v: __m128i) {
    // SAFETY: the caller guarantees 16 writable bytes at `dst`.
    unsafe { _mm_storeu_si128(base.wrapping_add(dst).cast::<__m128i>(), v) };
}

/// Copies a match within `out` (`1 <= dist <= op`) in 16-byte chunks,
/// writing past its end, which later output overwrites: up to
/// `op + max(48, len + 31)`.
///
/// # Safety
///
/// `1 <= dist <= op`, `len <= MAX_MATCH` and
/// `op + MAX_MATCH + 31 <= out.len()`.
#[inline]
#[target_feature(enable = "ssse3")]
unsafe fn copy_match(out: &mut [u8], op: usize, dist: usize, len: usize) {
    debug_assert!(1 <= dist && dist <= op && len <= MAX_MATCH);
    debug_assert!(op + MAX_MATCH + 31 <= out.len());
    // Every chunk below starts at `d >= op` and, but for the first ones,
    // below `end`: it ends by `op + 48` or `end + 31`, both at most
    // `op + MAX_MATCH + 31 <= out.len()`. It reads at `d - dist >= 0`.
    let base = out.as_mut_ptr();
    let end = op + len;
    let mut d = op;
    if dist >= 16 {
        // Each chunk reads 16 bytes `dist >= 16` before what it writes,
        // so it never reads its own output. Three chunks cover most
        // matches.
        // SAFETY: `op - dist..op + 16` lies in `out` (see above).
        unsafe { copy16(base, d - dist, d) };
        // SAFETY: `op + 16 - dist..op + 32` lies in `out`.
        unsafe { copy16(base, d + 16 - dist, d + 16) };
        // SAFETY: `op + 32 - dist..op + 48` lies in `out`.
        unsafe { copy16(base, d + 32 - dist, d + 32) };
        d += 48;
        while d < end {
            // SAFETY: `d < end`, so `d - dist..d + 16` lies in `out`.
            unsafe { copy16(base, d - dist, d) };
            // SAFETY: `d + 16 - dist..d + 32` ends by `end + 31`.
            unsafe { copy16(base, d + 16 - dist, d + 16) };
            d += 32;
        }
    } else {
        // Repeat the `dist` bytes before `op` over a vector (the shuffle
        // drops the lanes past them, which may be stale output) and
        // store it with the stride of the largest multiple of `dist` up
        // to 16.
        // SAFETY: `op - dist..op - dist + 16` lies in `out`, since
        // `op + 16 <= out.len()`.
        let src = unsafe { _mm_loadu_si128(base.wrapping_add(op - dist).cast::<__m128i>()) };
        // SAFETY: a row of `REPEAT` is 16 readable bytes.
        let mask = unsafe { _mm_loadu_si128(REPEAT[dist].as_ptr().cast::<__m128i>()) };
        let v = _mm_shuffle_epi8(src, mask);
        let stride = usize::from(STRIDE[dist]);
        // SAFETY: `op..op + 16` lies in `out`.
        unsafe { store16(base, d, v) };
        d += stride;
        // SAFETY: `stride <= 16`, so this store ends by `op + 32`.
        unsafe { store16(base, d, v) };
        d += stride;
        while d < end {
            // SAFETY: `d < end`, so the store ends by `end + 15`.
            unsafe { store16(base, d, v) };
            d += stride;
        }
    }
}
