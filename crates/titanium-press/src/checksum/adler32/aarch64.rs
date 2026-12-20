//! Adler-32 kernel for aarch64 with Advanced SIMD (NEON), as in zlib-ng
//! and libdeflate.
//!
//! # Method
//!
//! Over a block of `n` bytes taken 32 at a time, `a` gains the plain sum
//! of the bytes and `b` gains `n * a` plus each byte `x[j]` weighted by
//! `n - j` ([`super::after_block`]). Byte `i` of vector `c` (of `C`) has
//! the weight `32 * (C - 1 - c) + (32 - i)`, so per vector the kernel
//! adds `s1` as it was before the vector to `s2` (times 32 at the end of
//! the block), the byte sums to `s1` (`UADDLP` and `UADALP` widening
//! pairwise additions), and each byte to the 16-bit column sum of its
//! position (`UADDW`); at the end of the block the columns are multiplied
//! by their weights `32 - i` into `s2` (`UMLAL`).
//!
//! # Bounds
//!
//! A block holds at most [`super::NMAX`] bytes, 173 vectors, so a column
//! sum is at most `173 * 255 = 44115`, below 2^16, and the sums of the
//! block fit in 32 bits ([`super::after_block`]); every 32-bit lane is a
//! part of them made of non-negative terms, so no lane wraps either.
//!
//! # Safety
//!
//! - The `#[target_feature]` function is called only by the kernel in
//!   [`CANDIDATES`], after `is_aarch64_feature_detected!("neon")`.
//! - Every load reads a whole `[u8; 16]` array of the input, from a
//!   reference that lives across the load. Nothing is stored through a
//!   pointer.
#![allow(unsafe_code)]

use core::arch::aarch64::{
    uint8x16_t, uint16x8_t, vaddq_u32, vaddvq_u32, vaddw_high_u8, vaddw_u8, vcombine_u16,
    vcreate_u16, vdupq_n_u16, vdupq_n_u32, vget_low_u8, vget_low_u16, vld1q_u8, vmlal_high_u16,
    vmlal_u16, vpadalq_u8, vpadalq_u16, vpaddlq_u8, vshlq_n_u32,
};
use std::arch::is_aarch64_feature_detected;

use super::{Kernel, NMAX, after_block, update_portable};
use crate::accel::{Backend, Candidate, Kind};

/// The shortest input that [`super::Adler32::update`] gives to a kernel.
pub(super) const MIN_LEN: usize = 64;

/// The kernels, the best first.
pub(super) const CANDIDATES: [Candidate<Kernel>; 1] =
    [(Backend::new("aarch64 neon", &[Kind::Simd]), has_neon, neon)];

fn has_neon() -> bool {
    is_aarch64_feature_detected!("neon")
}

/// Feeds `data` to the sums with NEON.
fn neon(a: u32, b: u32, data: &[u8]) -> (u32, u32) {
    if has_neon() {
        // SAFETY: NEON was detected at run time.
        unsafe { update_neon(a, b, data) }
    } else {
        update_portable(a, b, data)
    }
}

/// 16 bytes, the first in lane 0.
#[target_feature(enable = "neon")]
#[inline]
fn load(bytes: &[u8; 16]) -> uint8x16_t {
    // SAFETY: `bytes` is 16 readable bytes; `LD1` has no alignment
    // requirement for bytes.
    unsafe { vld1q_u8(bytes.as_ptr()) }
}

/// Eight 16-bit weights, from `first` down by one.
#[target_feature(enable = "neon")]
#[inline]
fn weights(first: u64) -> uint16x8_t {
    let lane = |i: u64| (first - i) << (16 * (i % 4));
    let low = (0..4).map(lane).fold(0, |x, y| x | y);
    let high = (4..8).map(lane).fold(0, |x, y| x | y);
    vcombine_u16(vcreate_u16(low), vcreate_u16(high))
}

/// The NEON kernel, in blocks of at most [`NMAX`] bytes.
#[target_feature(enable = "neon")]
fn update_neon(mut a: u32, mut b: u32, data: &[u8]) -> (u32, u32) {
    let (_, tail) = data.as_chunks::<32>();
    let (vectors, _) = data.as_chunks::<16>();
    let (vectors, _) = vectors.as_chunks::<2>();
    let w = [weights(32), weights(24), weights(16), weights(8)];
    for block in vectors.chunks(NMAX / 32) {
        let (mut s1, mut s2) = (vdupq_n_u32(0), vdupq_n_u32(0));
        let mut columns = [vdupq_n_u16(0); 4];
        for [low, high] in block {
            let (low, high) = (load(low), load(high));
            s2 = vaddq_u32(s2, s1);
            s1 = vpadalq_u16(s1, vpadalq_u8(vpaddlq_u8(low), high));
            columns[0] = vaddw_u8(columns[0], vget_low_u8(low));
            columns[1] = vaddw_high_u8(columns[1], low);
            columns[2] = vaddw_u8(columns[2], vget_low_u8(high));
            columns[3] = vaddw_high_u8(columns[3], high);
        }
        s2 = vshlq_n_u32::<5>(s2);
        for (column, w) in columns.iter().zip(&w) {
            s2 = vmlal_u16(s2, vget_low_u16(*column), vget_low_u16(*w));
            s2 = vmlal_high_u16(s2, *column, *w);
        }
        (a, b) = after_block(a, b, 32 * block.len(), vaddvq_u32(s1), vaddvq_u32(s2));
    }
    update_portable(a, b, tail)
}
