//! Match search kernels for x86-64: copies of the parse compiled for
//! AVX2 or AVX-512 (F and BW), whose [`Search`] steps compare 32 or 64
//! bytes of a match at a time and take the bound from 8 or 16 chain
//! links at a time.
//!
//! The chain bound packs each live link `p` at offset `i` into the key
//! `(p - i) << 8 | i` in a 32-bit lane, so that the least key gives the
//! least `p - i` at the first offset that has it, as the portable loop
//! keeps it. The positions are below `BUF_SIZE` (64 KiB) and the offsets
//! below 256, so the keys and the sums `candidate + i` and `limit + i`
//! fit in the lanes, compared as signed or unsigned alike.
//!
//! # Safety
//!
//! - A token ([`Avx2`], [`Avx512`]) is built only by its `detect`, after
//!   `is_x86_feature_detected!` of every feature that its functions
//!   enable. Its [`Search`] methods, and the kernels in [`CANDIDATES`],
//!   call the `#[target_feature]` functions only with a token in hand.
//! - Every load reads a whole `[u8; N]` or `[u16; N]` array, of the width
//!   of the load, from a slice whose bounds were checked when it was
//!   taken and that lives across the load; unaligned loads are used
//!   throughout. Nothing is stored through a pointer.
#![allow(unsafe_code)]

use core::arch::x86_64::{
    __m256i, _mm_cvtsi128_si32, _mm_loadu_si128, _mm_min_epu32, _mm_shuffle_epi32,
    _mm256_add_epi32, _mm256_and_si256, _mm256_andnot_si256, _mm256_castsi256_si128,
    _mm256_cmpeq_epi8, _mm256_cmpgt_epi32, _mm256_cvtepu16_epi32, _mm256_extracti128_si256,
    _mm256_loadu_si256, _mm256_min_epu32, _mm256_movemask_epi8, _mm256_or_si256, _mm256_set1_epi32,
    _mm256_setr_epi32, _mm256_setzero_si256, _mm256_slli_epi32, _mm256_sub_epi32,
    _mm256_testz_si256, _mm256_xor_si256, _mm512_add_epi32, _mm512_cmplt_epu32_mask,
    _mm512_cmpneq_epi8_mask, _mm512_cvtepu16_epi32, _mm512_loadu_si512,
    _mm512_mask_cmple_epu32_mask, _mm512_mask_cmplt_epu32_mask, _mm512_mask_min_epu32,
    _mm512_or_si512, _mm512_reduce_min_epu32, _mm512_set1_epi32, _mm512_setr_epi32,
    _mm512_slli_epi32, _mm512_sub_epi32,
};
use std::arch::is_x86_feature_detected;

use super::{BUF_PADDED, BUF_SIZE, BitWriter, Kernel, Lz, Portable, Search, WSIZE};
use crate::accel::{Backend, Candidate, Kind};

/// The kernels, the best first.
pub(super) const CANDIDATES: [Candidate<Kernel>; 2] = [
    (
        Backend::new("x86-64 avx512bw", &[Kind::Simd]),
        has_avx512,
        avx512,
    ),
    (Backend::new("x86-64 avx2", &[Kind::Simd]), has_avx2, avx2),
];

fn has_avx2() -> bool {
    Avx2::detect().is_some()
}

fn has_avx512() -> bool {
    Avx512::detect().is_some()
}

/// Proof that the processor has AVX2: built only by [`Avx2::detect`].
#[derive(Clone, Copy, Debug)]
pub(super) struct Avx2(());

impl Avx2 {
    /// The token, if the processor has AVX2.
    pub(super) fn detect() -> Option<Self> {
        is_x86_feature_detected!("avx2").then_some(Self(()))
    }
}

/// Proof that the processor has AVX-512 F and BW: built only by
/// [`Avx512::detect`].
#[derive(Clone, Copy, Debug)]
pub(super) struct Avx512(());

impl Avx512 {
    /// The token, if the processor has AVX-512 F and BW.
    pub(super) fn detect() -> Option<Self> {
        (is_x86_feature_detected!("avx512f") && is_x86_feature_detected!("avx512bw"))
            .then_some(Self(()))
    }
}

/// Parses with the AVX2 steps, compiled for AVX2.
fn avx2(lz: &mut Lz, w: &mut BitWriter, out: &mut Vec<u8>, flush: bool) {
    match Avx2::detect() {
        // SAFETY: the token proves that the processor has AVX2.
        Some(search) => unsafe { parse_avx2(lz, search, w, out, flush) },
        None => lz.parse_with(Portable, w, out, flush),
    }
}

/// Parses with the AVX-512 steps, compiled for AVX-512 F and BW.
fn avx512(lz: &mut Lz, w: &mut BitWriter, out: &mut Vec<u8>, flush: bool) {
    match Avx512::detect() {
        // SAFETY: the token proves that the processor has AVX-512 F and
        // BW.
        Some(search) => unsafe { parse_avx512(lz, search, w, out, flush) },
        None => lz.parse_with(Portable, w, out, flush),
    }
}

#[target_feature(enable = "avx2")]
fn parse_avx2(lz: &mut Lz, search: Avx2, w: &mut BitWriter, out: &mut Vec<u8>, flush: bool) {
    lz.parse_with(search, w, out, flush);
}

#[target_feature(enable = "avx512f,avx512bw")]
fn parse_avx512(lz: &mut Lz, search: Avx512, w: &mut BitWriter, out: &mut Vec<u8>, flush: bool) {
    lz.parse_with(search, w, out, flush);
}

impl Search for Avx2 {
    #[inline(always)]
    fn common_prefix(self, buf: &[u8; BUF_PADDED], a: usize, b: usize, max_len: usize) -> usize {
        // SAFETY: the token proves that the processor has AVX2.
        unsafe { common_prefix_avx2(buf, a, b, max_len) }
    }

    #[inline(always)]
    fn chain_bound(
        self,
        prev: &[u16; WSIZE],
        candidate: usize,
        n: usize,
        limit: usize,
    ) -> Option<u32> {
        // SAFETY: the token proves that the processor has AVX2.
        unsafe { chain_bound_avx2(prev, candidate, n, limit) }
    }
}

impl Search for Avx512 {
    #[inline(always)]
    fn common_prefix(self, buf: &[u8; BUF_PADDED], a: usize, b: usize, max_len: usize) -> usize {
        // SAFETY: the token proves that the processor has AVX-512 F and
        // BW.
        unsafe { common_prefix_avx512(buf, a, b, max_len) }
    }

    #[inline(always)]
    fn chain_bound(
        self,
        prev: &[u16; WSIZE],
        candidate: usize,
        n: usize,
        limit: usize,
    ) -> Option<u32> {
        // SAFETY: the token proves that the processor has AVX-512 F and
        // BW.
        unsafe { chain_bound_avx512(prev, candidate, n, limit) }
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

/// `buf[at..]` cut to `len` bytes, if it has them.
#[inline(always)]
fn window<T>(buf: &[T], at: usize, len: usize) -> Option<&[T]> {
    buf.get(at..).and_then(|rest| rest.get(..len))
}

/// Whether the chain bound kernels can take these arguments: the keys
/// and sums fit in their lanes (module docs). Otherwise they leave the
/// work to the portable loop.
#[inline(always)]
fn lanes_fit(candidate: usize, n: usize, limit: usize) -> bool {
    n <= 255 && candidate < BUF_SIZE && limit < BUF_SIZE
}

/// [`Search::common_prefix`], 32 bytes at a time.
#[target_feature(enable = "avx2")]
#[inline]
fn common_prefix_avx2(buf: &[u8; BUF_PADDED], a: usize, b: usize, max_len: usize) -> usize {
    let len = max_len.next_multiple_of(32);
    let (Some(x), Some(y)) = (window(buf, a, len), window(buf, b, len)) else {
        return common_prefix_portable(buf, a, b, max_len);
    };
    let pairs = x.as_chunks::<32>().0.iter().zip(y.as_chunks::<32>().0);
    for (i, (x, y)) in pairs.enumerate() {
        // SAFETY: `x` is 32 readable bytes.
        let vx = unsafe { _mm256_loadu_si256(x.as_ptr().cast()) };
        // SAFETY: `y` is 32 readable bytes.
        let vy = unsafe { _mm256_loadu_si256(y.as_ptr().cast()) };
        let equal = _mm256_movemask_epi8(_mm256_cmpeq_epi8(vx, vy)).cast_unsigned();
        if equal != u32::MAX {
            return (i * 32 + (!equal).trailing_zeros() as usize).min(max_len);
        }
    }
    max_len
}

/// [`Search::common_prefix`], 64 bytes at a time.
#[target_feature(enable = "avx512f,avx512bw")]
#[inline]
fn common_prefix_avx512(buf: &[u8; BUF_PADDED], a: usize, b: usize, max_len: usize) -> usize {
    let len = max_len.next_multiple_of(64);
    let (Some(x), Some(y)) = (window(buf, a, len), window(buf, b, len)) else {
        return common_prefix_portable(buf, a, b, max_len);
    };
    let pairs = x.as_chunks::<64>().0.iter().zip(y.as_chunks::<64>().0);
    for (i, (x, y)) in pairs.enumerate() {
        // SAFETY: `x` is 64 readable bytes.
        let vx = unsafe { _mm512_loadu_si512(x.as_ptr().cast()) };
        // SAFETY: `y` is 64 readable bytes.
        let vy = unsafe { _mm512_loadu_si512(y.as_ptr().cast()) };
        let differ = _mm512_cmpneq_epi8_mask(vx, vy);
        if differ != 0 {
            return (i * 64 + differ.trailing_zeros() as usize).min(max_len);
        }
    }
    max_len
}

/// [`Search::chain_bound`], 8 links at a time.
#[target_feature(enable = "avx2")]
#[inline]
fn chain_bound_avx2(prev: &[u16; WSIZE], candidate: usize, n: usize, limit: usize) -> Option<u32> {
    let links = window(prev, candidate % WSIZE, n.next_multiple_of(8));
    let Some(links) = links.filter(|_| lanes_fit(candidate, n, limit)) else {
        return chain_bound_portable(prev, candidate, n, limit);
    };
    let ones = _mm256_set1_epi32(-1);
    let candidate = _mm256_set1_epi32(candidate as i32);
    let limit = _mm256_set1_epi32(limit as i32);
    let n = _mm256_set1_epi32(n as i32);
    let mut offsets = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
    let mut best = ones;
    let mut outside = _mm256_setzero_si256();
    for chunk in links.as_chunks::<8>().0 {
        // SAFETY: `chunk` is 16 readable bytes.
        let p = _mm256_cvtepu16_epi32(unsafe { _mm_loadu_si128(chunk.as_ptr().cast()) });
        // The live links: below `candidate + i`, at an offset below `n`.
        let live = _mm256_and_si256(
            _mm256_cmpgt_epi32(_mm256_add_epi32(candidate, offsets), p),
            _mm256_cmpgt_epi32(n, offsets),
        );
        let inside = _mm256_cmpgt_epi32(p, _mm256_add_epi32(limit, offsets));
        outside = _mm256_or_si256(outside, _mm256_andnot_si256(inside, live));
        let key = _mm256_or_si256(
            _mm256_slli_epi32::<8>(_mm256_sub_epi32(p, offsets)),
            offsets,
        );
        // The other lanes hold `u32::MAX`.
        best = _mm256_min_epu32(best, _mm256_or_si256(key, _mm256_xor_si256(live, ones)));
        offsets = _mm256_add_epi32(offsets, _mm256_set1_epi32(8));
    }
    if _mm256_testz_si256(outside, outside) == 0 {
        return None;
    }
    Some(min_epu32(best))
}

/// The least of the eight `u32` lanes of `v`.
#[target_feature(enable = "avx2")]
#[inline]
fn min_epu32(v: __m256i) -> u32 {
    let m = _mm_min_epu32(_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v));
    let m = _mm_min_epu32(m, _mm_shuffle_epi32::<0b01_00_11_10>(m));
    let m = _mm_min_epu32(m, _mm_shuffle_epi32::<0b10_11_00_01>(m));
    _mm_cvtsi128_si32(m).cast_unsigned()
}

/// [`Search::chain_bound`], 16 links at a time.
#[target_feature(enable = "avx512f,avx512bw")]
#[inline]
fn chain_bound_avx512(
    prev: &[u16; WSIZE],
    candidate: usize,
    n: usize,
    limit: usize,
) -> Option<u32> {
    let links = window(prev, candidate % WSIZE, n.next_multiple_of(16));
    let Some(links) = links.filter(|_| lanes_fit(candidate, n, limit)) else {
        return chain_bound_portable(prev, candidate, n, limit);
    };
    let candidate = _mm512_set1_epi32(candidate as i32);
    let limit = _mm512_set1_epi32(limit as i32);
    let n = _mm512_set1_epi32(n as i32);
    let mut offsets = _mm512_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
    let mut best = _mm512_set1_epi32(-1);
    let mut outside = 0;
    for chunk in links.as_chunks::<16>().0 {
        // SAFETY: `chunk` is 32 readable bytes.
        let p = _mm512_cvtepu16_epi32(unsafe { _mm256_loadu_si256(chunk.as_ptr().cast()) });
        // The live links: below `candidate + i`, at an offset below `n`.
        let lanes = _mm512_cmplt_epu32_mask(offsets, n);
        let live = _mm512_mask_cmplt_epu32_mask(lanes, p, _mm512_add_epi32(candidate, offsets));
        outside |= _mm512_mask_cmple_epu32_mask(live, p, _mm512_add_epi32(limit, offsets));
        let key = _mm512_or_si512(
            _mm512_slli_epi32::<8>(_mm512_sub_epi32(p, offsets)),
            offsets,
        );
        best = _mm512_mask_min_epu32(best, live, best, key);
        offsets = _mm512_add_epi32(offsets, _mm512_set1_epi32(16));
    }
    if outside != 0 {
        return None;
    }
    Some(_mm512_reduce_min_epu32(best))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_steps_match_the_portable_ones() {
        if let Some(search) = Avx2::detect() {
            super::super::tests::check_search(search);
        }
        if let Some(search) = Avx512::detect() {
            super::super::tests::check_search(search);
        }
    }
}
