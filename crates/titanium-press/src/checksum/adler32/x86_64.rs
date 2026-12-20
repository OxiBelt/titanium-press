//! Adler-32 kernels for x86-64: AVX2 on 32-byte vectors and AVX-512 on
//! 64-byte vectors, as in zlib-ng, simd-adler32 and libdeflate.
//!
//! # Method
//!
//! Over a block of `n` bytes taken `W` at a time (`W` the vector width),
//! `a` gains the plain sum of the bytes and `b` gains `n * a` plus each
//! byte `x[j]` weighted by `n - j` ([`super::after_block`]). Byte `i` of
//! vector `c` (of `C`) has the weight `n - (W * c + i)`, which is
//! `W * (C - 1 - c) + (W - i)`, so per vector the kernel adds
//!
//! - the plain byte sums to `s1` (`PSADBW` against zero, which sums each
//!   eight bytes into a 64-bit lane),
//! - `s1` as it was before the vector to `s1_sum`, which multiplied by `W`
//!   at the end of the block gives the first part of the weights,
//! - the bytes times `W - i` to `s2` (`PMADDUBSW` into 16-bit pairs, then
//!   `PMADDWD` by ones into 32-bit lanes; or `VPDPBUSD` with AVX512-VNNI).
//!
//! # Bounds
//!
//! A pair of `PMADDUBSW` is at most `255 * (W + W - 1)`, 32385 for
//! `W = 64`, below the 16-bit saturation at 32767. A block holds at most
//! [`super::NMAX`] bytes, so the sums of the block fit in 32 bits
//! ([`super::after_block`]); every lane is a part of them made of
//! non-negative terms (`s1_sum * W` included), so no lane wraps either.
//!
//! # Safety
//!
//! - The `#[target_feature]` functions are called only by the kernels in
//!   [`CANDIDATES`], each after `is_x86_feature_detected!` of every
//!   feature the called function enables, or by each other with a subset
//!   of the caller's features.
//! - Every load reads a whole `[u8; N]` array of the input, with `N` the
//!   width of the load, from a reference that lives across the load;
//!   unaligned loads are used throughout. Nothing is stored through a
//!   pointer.
#![allow(unsafe_code)]

use core::arch::x86_64::{
    __m256i, __m512i, _mm_add_epi32, _mm_cvtsi128_si32, _mm_shuffle_epi32, _mm256_add_epi8,
    _mm256_add_epi32, _mm256_castsi256_si128, _mm256_extracti128_si256, _mm256_loadu_si256,
    _mm256_madd_epi16, _mm256_maddubs_epi16, _mm256_sad_epu8, _mm256_set1_epi8, _mm256_set1_epi16,
    _mm256_setr_epi8, _mm256_setzero_si256, _mm256_slli_epi32, _mm512_add_epi32,
    _mm512_castsi256_si512, _mm512_dpbusd_epi32, _mm512_inserti64x4, _mm512_loadu_si512,
    _mm512_madd_epi16, _mm512_maddubs_epi16, _mm512_reduce_add_epi32, _mm512_sad_epu8,
    _mm512_set1_epi16, _mm512_setzero_si512, _mm512_slli_epi32,
};
use std::arch::is_x86_feature_detected;

use super::{Kernel, NMAX, after_block, update_portable};
use crate::accel::{Backend, Candidate, Kind};

/// The shortest input that [`super::Adler32::update`] gives to a kernel.
pub(super) const MIN_LEN: usize = 64;

/// The kernels, the best first.
pub(super) const CANDIDATES: [Candidate<Kernel>; 3] = [
    (
        Backend::new("x86-64 avx512 vnni", &[Kind::Simd]),
        has_avx512_vnni,
        avx512_vnni,
    ),
    (
        Backend::new("x86-64 avx512", &[Kind::Simd]),
        has_avx512,
        avx512,
    ),
    (Backend::new("x86-64 avx2", &[Kind::Simd]), has_avx2, avx2),
];

fn has_avx2() -> bool {
    is_x86_feature_detected!("avx2")
}

fn has_avx512() -> bool {
    has_avx2() && is_x86_feature_detected!("avx512f") && is_x86_feature_detected!("avx512bw")
}

fn has_avx512_vnni() -> bool {
    has_avx512() && is_x86_feature_detected!("avx512vnni")
}

/// Feeds `data` to the sums with AVX2.
fn avx2(a: u32, b: u32, data: &[u8]) -> (u32, u32) {
    if has_avx2() {
        // SAFETY: AVX2 was detected at run time.
        unsafe { update_avx2(a, b, data) }
    } else {
        update_portable(a, b, data)
    }
}

/// Feeds `data` to the sums with AVX-512.
fn avx512(a: u32, b: u32, data: &[u8]) -> (u32, u32) {
    if has_avx512() {
        // SAFETY: AVX-512F, AVX-512BW and AVX2 were detected at run time.
        unsafe { update_avx512(a, b, data) }
    } else {
        update_portable(a, b, data)
    }
}

/// Feeds `data` to the sums with AVX-512 and VNNI.
fn avx512_vnni(a: u32, b: u32, data: &[u8]) -> (u32, u32) {
    if has_avx512_vnni() {
        // SAFETY: AVX-512F, AVX-512BW, AVX512-VNNI and AVX2 were detected
        // at run time.
        unsafe { update_avx512_vnni(a, b, data) }
    } else {
        update_portable(a, b, data)
    }
}

/// 32 bytes, the first in the lowest byte.
#[target_feature(enable = "avx")]
#[inline]
fn load256(bytes: &[u8; 32]) -> __m256i {
    // SAFETY: `bytes` is 32 readable bytes and the load is unaligned.
    unsafe { _mm256_loadu_si256(bytes.as_ptr().cast()) }
}

/// 64 bytes, the first in the lowest byte.
#[target_feature(enable = "avx512f")]
#[inline]
fn load512(bytes: &[u8; 64]) -> __m512i {
    // SAFETY: `bytes` is 64 readable bytes and the load is unaligned.
    unsafe { _mm512_loadu_si512(bytes.as_ptr().cast()) }
}

/// The weights `32 - i` of the bytes `i` of a 32-byte vector.
#[target_feature(enable = "avx")]
#[inline]
fn weights256() -> __m256i {
    _mm256_setr_epi8(
        32, 31, 30, 29, 28, 27, 26, 25, 24, 23, 22, 21, 20, 19, 18, 17, 16, 15, 14, 13, 12, 11, 10,
        9, 8, 7, 6, 5, 4, 3, 2, 1,
    )
}

/// The sum of the 32-bit lanes of `v`, wrapping.
#[target_feature(enable = "avx2")]
#[inline]
fn sum256(v: __m256i) -> u32 {
    let s = _mm_add_epi32(_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v));
    let s = _mm_add_epi32(s, _mm_shuffle_epi32::<0b01_00_11_10>(s));
    let s = _mm_add_epi32(s, _mm_shuffle_epi32::<0b10_11_00_01>(s));
    _mm_cvtsi128_si32(s).cast_unsigned()
}

/// The AVX2 kernel, in blocks of at most [`NMAX`] bytes.
#[target_feature(enable = "avx2")]
fn update_avx2(mut a: u32, mut b: u32, data: &[u8]) -> (u32, u32) {
    let (vectors, tail) = data.as_chunks::<32>();
    let zero = _mm256_setzero_si256();
    let ones = _mm256_set1_epi16(1);
    let weights = weights256();
    for block in vectors.chunks(NMAX / 32) {
        let (mut s1, mut s1_sum, mut s2) = (zero, zero, zero);
        for vector in block {
            let v = load256(vector);
            s1_sum = _mm256_add_epi32(s1_sum, s1);
            s1 = _mm256_add_epi32(s1, _mm256_sad_epu8(v, zero));
            let pairs = _mm256_maddubs_epi16(v, weights);
            s2 = _mm256_add_epi32(s2, _mm256_madd_epi16(pairs, ones));
        }
        let s2 = _mm256_add_epi32(s2, _mm256_slli_epi32::<5>(s1_sum));
        (a, b) = after_block(a, b, 32 * block.len(), sum256(s1), sum256(s2));
    }
    update_portable(a, b, tail)
}

/// The weights `64 - i` of the bytes `i` of a 64-byte vector.
#[target_feature(enable = "avx512f")]
#[inline]
fn weights512() -> __m512i {
    let low = weights256();
    let high = _mm256_add_epi8(low, _mm256_set1_epi8(32));
    _mm512_inserti64x4::<1>(_mm512_castsi256_si512(high), low)
}

/// The AVX-512 kernel, in blocks of at most [`NMAX`] bytes, with the
/// last bytes (fewer than 64) through [`update_avx2`]; `weigh` adds the
/// weighted bytes of a vector to `s2`.
#[target_feature(enable = "avx512f,avx512bw,avx2")]
#[inline]
fn update_avx512_with<F>(mut a: u32, mut b: u32, data: &[u8], weigh: F) -> (u32, u32)
where
    F: Fn(__m512i, __m512i, __m512i) -> __m512i,
{
    let (vectors, tail) = data.as_chunks::<64>();
    let zero = _mm512_setzero_si512();
    let weights = weights512();
    for block in vectors.chunks(NMAX / 64) {
        // `s2` is split over four sums, which the vectors take in turn, so
        // that `VPDPBUSD` (latency 5) does not wait for the previous one.
        let (mut s1, mut s1_sum, mut s2) = (zero, zero, [zero; 4]);
        let (groups, rest) = block.as_chunks::<4>();
        for group in groups {
            for (s2, vector) in s2.iter_mut().zip(group) {
                let v = load512(vector);
                s1_sum = _mm512_add_epi32(s1_sum, s1);
                s1 = _mm512_add_epi32(s1, _mm512_sad_epu8(v, zero));
                *s2 = weigh(*s2, v, weights);
            }
        }
        for (s2, vector) in s2.iter_mut().zip(rest) {
            let v = load512(vector);
            s1_sum = _mm512_add_epi32(s1_sum, s1);
            s1 = _mm512_add_epi32(s1, _mm512_sad_epu8(v, zero));
            *s2 = weigh(*s2, v, weights);
        }
        let s2 = _mm512_add_epi32(
            _mm512_add_epi32(s2[0], s2[1]),
            _mm512_add_epi32(s2[2], s2[3]),
        );
        let s2 = _mm512_add_epi32(s2, _mm512_slli_epi32::<6>(s1_sum));
        let sum_a = _mm512_reduce_add_epi32(s1).cast_unsigned();
        let sum_b = _mm512_reduce_add_epi32(s2).cast_unsigned();
        (a, b) = after_block(a, b, 64 * block.len(), sum_a, sum_b);
    }
    update_avx2(a, b, tail)
}

/// The AVX-512 kernel with `PMADDUBSW` and `PMADDWD`.
#[target_feature(enable = "avx512f,avx512bw,avx2")]
fn update_avx512(a: u32, b: u32, data: &[u8]) -> (u32, u32) {
    let ones = _mm512_set1_epi16(1);
    update_avx512_with(a, b, data, |s2, v, weights| {
        let pairs = _mm512_maddubs_epi16(v, weights);
        _mm512_add_epi32(s2, _mm512_madd_epi16(pairs, ones))
    })
}

/// The AVX-512 kernel with `VPDPBUSD`.
#[target_feature(enable = "avx512f,avx512bw,avx512vnni,avx2")]
fn update_avx512_vnni(a: u32, b: u32, data: &[u8]) -> (u32, u32) {
    update_avx512_with(a, b, data, |s2, v, weights| {
        _mm512_dpbusd_epi32(s2, v, weights)
    })
}
