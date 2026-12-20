//! Match search kernel for aarch64: a copy of the parse whose [`Search`]
//! steps compare 16 bytes of a match at a time with Advanced SIMD (NEON)
//! and take the bound from 8 chain links at a time.
//!
//! The chain bound packs each live link `p` at offset `i` into the key
//! `(p - i) << 8 | i` in a 32-bit lane, so that the least key gives the
//! least `p - i` at the first offset that has it, as the portable loop
//! keeps it. The positions are below `BUF_SIZE` (64 KiB) and the offsets
//! below 256, so the keys and the sums `candidate + i` and `limit + i`
//! fit in the lanes.
//!
//! # Safety
//!
//! - The token [`Neon`] is built only by [`Neon::detect`], after
//!   `is_aarch64_feature_detected!("neon")`. Its [`Search`] methods, and
//!   the kernel in [`CANDIDATES`], call the `#[target_feature]` functions
//!   only with a token in hand.
//! - Every load reads a whole `[u8; N]` or `[u16; N]` array, of the width
//!   of the load, from a slice whose bounds were checked when it was
//!   taken and that lives across the load. Nothing is stored through a
//!   pointer.
#![allow(unsafe_code)]

use core::arch::aarch64::{
    uint32x4_t, vaddq_u32, vandq_u32, vceqq_u8, vcleq_u32, vcltq_u32, vcombine_u32, vcreate_u32,
    vdupq_n_u32, vget_lane_u64, vget_low_u16, vld1q_u8, vld1q_u16, vmaxvq_u32, vminq_u32,
    vminvq_u32, vmovl_high_u16, vmovl_u16, vmvnq_u8, vmvnq_u32, vorrq_u32, vreinterpret_u64_u8,
    vreinterpretq_u16_u8, vshlq_n_u32, vshrn_n_u16, vsubq_u32,
};
use std::arch::is_aarch64_feature_detected;

use super::{BUF_PADDED, BUF_SIZE, BitWriter, Kernel, Lz, Portable, Search, WSIZE};
use crate::accel::{Backend, Candidate, Kind};

/// The kernels, the best first.
pub(super) const CANDIDATES: [Candidate<Kernel>; 1] =
    [(Backend::new("aarch64 neon", &[Kind::Simd]), has_neon, neon)];

fn has_neon() -> bool {
    Neon::detect().is_some()
}

/// Proof that the processor has NEON: built only by [`Neon::detect`].
#[derive(Clone, Copy, Debug)]
pub(super) struct Neon(());

impl Neon {
    /// The token, if the processor has NEON.
    pub(super) fn detect() -> Option<Self> {
        is_aarch64_feature_detected!("neon").then_some(Self(()))
    }
}

/// Parses with the NEON steps, compiled for NEON.
fn neon(lz: &mut Lz, w: &mut BitWriter, out: &mut Vec<u8>, flush: bool) {
    match Neon::detect() {
        // SAFETY: the token proves that the processor has NEON.
        Some(search) => unsafe { parse_neon(lz, search, w, out, flush) },
        None => lz.parse_with(Portable, w, out, flush),
    }
}

#[target_feature(enable = "neon")]
fn parse_neon(lz: &mut Lz, search: Neon, w: &mut BitWriter, out: &mut Vec<u8>, flush: bool) {
    lz.parse_with(search, w, out, flush);
}

impl Search for Neon {
    #[inline(always)]
    fn common_prefix(self, buf: &[u8; BUF_PADDED], a: usize, b: usize, max_len: usize) -> usize {
        // SAFETY: the token proves that the processor has NEON.
        unsafe { common_prefix_neon(buf, a, b, max_len) }
    }

    #[inline(always)]
    fn chain_bound(
        self,
        prev: &[u16; WSIZE],
        candidate: usize,
        n: usize,
        limit: usize,
    ) -> Option<u32> {
        // SAFETY: the token proves that the processor has NEON.
        unsafe { chain_bound_neon(prev, candidate, n, limit) }
    }
}

/// [`Portable::common_prefix`], out of line: kernels fall back to it
/// for arguments they cannot take, which the parse never gives.
#[cold]
#[inline(never)]
fn common_prefix_portable(buf: &[u8; BUF_PADDED], a: usize, b: usize, max_len: usize) -> usize {
    Portable.common_prefix(buf, a, b, max_len)
}

/// [`Portable::chain_bound`], out of line, as [`common_prefix_portable`].
#[cold]
#[inline(never)]
fn chain_bound_portable(
    prev: &[u16; WSIZE],
    candidate: usize,
    n: usize,
    limit: usize,
) -> Option<u32> {
    Portable.chain_bound(prev, candidate, n, limit)
}

/// `buf[at..]` cut to `len` items, if it has them.
#[inline(always)]
fn window<T>(buf: &[T], at: usize, len: usize) -> Option<&[T]> {
    buf.get(at..).and_then(|rest| rest.get(..len))
}

/// [`Search::common_prefix`], 16 bytes at a time.
#[target_feature(enable = "neon")]
#[inline]
fn common_prefix_neon(buf: &[u8; BUF_PADDED], a: usize, b: usize, max_len: usize) -> usize {
    let len = max_len.next_multiple_of(16);
    let (Some(x), Some(y)) = (window(buf, a, len), window(buf, b, len)) else {
        return common_prefix_portable(buf, a, b, max_len);
    };
    let pairs = x.as_chunks::<16>().0.iter().zip(y.as_chunks::<16>().0);
    for (i, (x, y)) in pairs.enumerate() {
        // SAFETY: `x` is 16 readable bytes.
        let vx = unsafe { vld1q_u8(x.as_ptr()) };
        // SAFETY: `y` is 16 readable bytes.
        let vy = unsafe { vld1q_u8(y.as_ptr()) };
        let differ = vmvnq_u8(vceqq_u8(vx, vy));
        // Four bits for each byte, the first byte lowest.
        let nibbles = vshrn_n_u16::<4>(vreinterpretq_u16_u8(differ));
        let mask = vget_lane_u64::<0>(vreinterpret_u64_u8(nibbles));
        if mask != 0 {
            return (i * 16 + (mask.trailing_zeros() / 4) as usize).min(max_len);
        }
    }
    max_len
}

/// The running state of [`chain_bound_neon`].
struct Bound {
    candidate: uint32x4_t,
    limit: uint32x4_t,
    n: uint32x4_t,
    best: uint32x4_t,
    outside: uint32x4_t,
}

impl Bound {
    /// Takes the links `p` at the offsets `offsets`.
    #[target_feature(enable = "neon")]
    #[inline]
    fn step(&mut self, p: uint32x4_t, offsets: uint32x4_t) {
        // The live links: below `candidate + i`, at an offset below `n`.
        let live = vandq_u32(
            vcltq_u32(p, vaddq_u32(self.candidate, offsets)),
            vcltq_u32(offsets, self.n),
        );
        let outside = vandq_u32(live, vcleq_u32(p, vaddq_u32(self.limit, offsets)));
        self.outside = vorrq_u32(self.outside, outside);
        let key = vorrq_u32(vshlq_n_u32::<8>(vsubq_u32(p, offsets)), offsets);
        // The other lanes hold `u32::MAX`.
        self.best = vminq_u32(self.best, vorrq_u32(key, vmvnq_u32(live)));
    }
}

/// [`Search::chain_bound`], 8 links at a time.
#[target_feature(enable = "neon")]
#[inline]
fn chain_bound_neon(prev: &[u16; WSIZE], candidate: usize, n: usize, limit: usize) -> Option<u32> {
    let links = window(prev, candidate % WSIZE, n.next_multiple_of(8));
    let fit = n <= 255 && candidate < BUF_SIZE && limit < BUF_SIZE;
    let Some(links) = links.filter(|_| fit) else {
        return chain_bound_portable(prev, candidate, n, limit);
    };
    let mut bound = Bound {
        candidate: vdupq_n_u32(candidate as u32),
        limit: vdupq_n_u32(limit as u32),
        n: vdupq_n_u32(n as u32),
        best: vdupq_n_u32(u32::MAX),
        outside: vdupq_n_u32(0),
    };
    let mut low = vcombine_u32(vcreate_u32(1 << 32), vcreate_u32(3 << 32 | 2));
    let mut high = vaddq_u32(low, vdupq_n_u32(4));
    for chunk in links.as_chunks::<8>().0 {
        // SAFETY: `chunk` is 16 readable bytes.
        let p = unsafe { vld1q_u16(chunk.as_ptr()) };
        bound.step(vmovl_u16(vget_low_u16(p)), low);
        bound.step(vmovl_high_u16(p), high);
        low = vaddq_u32(low, vdupq_n_u32(8));
        high = vaddq_u32(high, vdupq_n_u32(8));
    }
    if vmaxvq_u32(bound.outside) != 0 {
        return None;
    }
    Some(vminvq_u32(bound.best))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_steps_match_the_portable_ones() {
        if let Some(search) = Neon::detect() {
            super::super::tests::check_search(search);
        }
    }
}
