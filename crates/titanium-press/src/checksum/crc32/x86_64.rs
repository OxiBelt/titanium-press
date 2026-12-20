//! CRC-32 kernels for x86-64: carry-less multiplication (PCLMULQDQ) on
//! 128-bit lanes, and VPCLMULQDQ on 256-bit (AVX2) or 512-bit (AVX-512)
//! vectors. The method is Intel's "Fast CRC Computation for Generic
//! Polynomials Using PCLMULQDQ Instruction" (Gopal et al., 2009) for the
//! bit-reflected CRC, as zlib-ng, crc32fast and libdeflate use it.
//!
//! # Representation
//!
//! The CRC is bit-reflected: a 128-bit lane `v` loaded little-endian
//! from 16 bytes stands for the polynomial `sum(v[m] * x^(127 - m))`, so
//! the first byte holds the highest powers. A 64-bit operand stands for
//! `sum(a[i] * x^(63 - i))`, and its carry-less product with another one,
//! as a 128-bit lane, stands for the product of the two polynomials times
//! `x` (the product has 127 bits, at the bottom of the lane).
//!
//! A constant `k(n)` is `x^n mod P` (degree 31), bit-reflected into 33
//! bits, which is the 32-bit reflection shifted left by one: as a 64-bit
//! operand it stands for `(x^n mod P) * x^31`. A product with `k(n)`
//! therefore stands for the other operand times `x^(n + 32)`, modulo `P`.
//!
//! # Folding
//!
//! The register after the input is `M * x^32 mod P` for the input `M`
//! with the initial register XORed into its first four bytes, so `M` may
//! be replaced by anything congruent to it modulo `P`. A lane `X = H *
//! x^64 + L` (`H` its low, earlier, 64 bits) that lies `d` bits before
//! another lane counts as `X * x^d = H * x^(d + 64) + L * x^d` there, and
//! the products `H * k(d + 32)` and `L * k(d - 32)` give exactly that, in
//! 96 bits that fit the other lane. Each lane is folded onto the lane `d`
//! bits ahead until one 128-bit lane `X` is left, then
//!
//! 1. `X * x^32` becomes `W`, 96 bits, with `H * k(96)` (`H * x^128`)
//!    XORed into `L * x^64` (the lane shifted right by 64 bits): `W` holds
//!    `X * x^64`, and its low 96 bits mean `X` again;
//! 2. the low 32 bits `W0` of `W` times `k(64)` XORed into `W` shifted
//!    right by 32 bits leave 64 bits `Y` that mean `X * x^32`, the
//!    register before its reduction modulo `P`;
//! 3. a Barrett reduction finds the quotient `q = floor(Y0 * mu / x^32)`
//!    of the high-degree half `Y0` of `Y` (its low 32 bits), with
//!    `mu = floor(x^64 / P)`, and `Y - q * P` is the register, in the high
//!    32 bits.
//!
//! The constants below are those of zlib-ng and crc32fast; the tests
//! compute them from the polynomial.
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
    __m128i, __m256i, __m512i, _mm_and_si128, _mm_clmulepi64_si128, _mm_cvtsi32_si128,
    _mm_extract_epi32, _mm_loadu_si128, _mm_set_epi32, _mm_set_epi64x, _mm_srli_si128,
    _mm_xor_si128, _mm256_broadcastsi128_si256, _mm256_castsi256_si128, _mm256_clmulepi64_epi128,
    _mm256_extracti128_si256, _mm256_loadu_si256, _mm256_xor_si256, _mm256_zextsi128_si256,
    _mm512_broadcast_i32x4, _mm512_clmulepi64_epi128, _mm512_extracti32x4_epi32,
    _mm512_loadu_si512, _mm512_ternarylogic_epi64, _mm512_xor_si512, _mm512_zextsi128_si512,
};
use std::arch::is_x86_feature_detected;

use super::{Kernel, braid};
use crate::accel::{Backend, Candidate, Kind};

/// The shortest input that [`super::Crc32::update`] gives to a kernel.
/// At 16 bytes the braid and the 128-bit fold with its reduction measured
/// about even; at 32 the fold was 1.6 times faster.
pub(super) const MIN_LEN: usize = 32;

/// The kernels, the best first.
pub(super) const CANDIDATES: [Candidate<Kernel>; 3] = [
    (
        Backend::new("x86-64 avx512 vpclmulqdq", &[Kind::Simd, Kind::Dedicated]),
        has_avx512,
        avx512,
    ),
    (
        Backend::new("x86-64 avx2 vpclmulqdq", &[Kind::Simd, Kind::Dedicated]),
        has_avx2,
        avx2,
    ),
    (
        Backend::new("x86-64 pclmulqdq", &[Kind::Dedicated]),
        has_pclmul,
        pclmul,
    ),
];

/// Folding constants for a distance of `d` bits: `[k(d + 32), k(d - 32)]`,
/// the multipliers of a lane's low and high 64 bits (module docs).
const K128: [u64; 2] = [0x1_7519_97D0, 0x0_CCAA_009E];
const K256: [u64; 2] = [0x0_F1DA_05AA, 0x1_5A54_6366];
const K384: [u64; 2] = [0x0_3DB1_ECDC, 0x1_7435_9406];
const K512: [u64; 2] = [0x1_5444_2BD4, 0x1_C6E4_1596];
const K768: [u64; 2] = [0x0_DF06_8DC2, 0x1_8CB4_4E58];
const K1024: [u64; 2] = [0x1_E88E_F372, 0x1_4A7F_E880];
const K1536: [u64; 2] = [0x1_821D_8BC0, 0x1_2E95_8AC4];
const K2048: [u64; 2] = [0x1_1542_778A, 0x1_322D_1430];

/// `k(96)`, the first step of the final reduction (it is `K128[1]`).
const K96: u64 = K128[1];
/// `k(64)`, the second step of the final reduction.
const K64: u64 = 0x1_63CD_6124;
/// `mu = floor(x^64 / P)` (degree 32), reflected into 33 bits.
const MU: u64 = 0x1_F701_1641;
/// `P` itself (degree 32), reflected into 33 bits.
const P33: u64 = 0x1_DB71_0641;

fn has_pclmul() -> bool {
    is_x86_feature_detected!("sse4.1") && is_x86_feature_detected!("pclmulqdq")
}

fn has_avx2() -> bool {
    has_pclmul() && is_x86_feature_detected!("avx2") && is_x86_feature_detected!("vpclmulqdq")
}

fn has_avx512() -> bool {
    has_avx2() && is_x86_feature_detected!("avx512f")
}

/// Feeds `data` to the register `crc` with PCLMULQDQ.
fn pclmul(crc: u32, data: &[u8]) -> u32 {
    if has_pclmul() {
        // SAFETY: SSE4.1 and PCLMULQDQ were detected at run time.
        unsafe { update_128(crc, data) }
    } else {
        braid::update(crc, data)
    }
}

/// Feeds `data` to the register `crc` with AVX2 and VPCLMULQDQ.
fn avx2(crc: u32, data: &[u8]) -> u32 {
    if has_avx2() {
        // SAFETY: AVX2, VPCLMULQDQ, SSE4.1 and PCLMULQDQ were detected at
        // run time.
        unsafe { update_256(crc, data) }
    } else {
        braid::update(crc, data)
    }
}

/// Feeds `data` to the register `crc` with AVX-512 and VPCLMULQDQ.
fn avx512(crc: u32, data: &[u8]) -> u32 {
    if has_avx512() {
        // SAFETY: AVX-512F, AVX2, VPCLMULQDQ, SSE4.1 and PCLMULQDQ were
        // detected at run time.
        unsafe { update_512(crc, data) }
    } else {
        braid::update(crc, data)
    }
}

/// 16 bytes, the first in the lowest byte.
#[target_feature(enable = "sse2")]
#[inline]
fn load128(bytes: &[u8; 16]) -> __m128i {
    // SAFETY: `bytes` is 16 readable bytes and the load is unaligned.
    unsafe { _mm_loadu_si128(bytes.as_ptr().cast()) }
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

/// A pair of constants as a lane, `k[0]` in the low 64 bits.
#[target_feature(enable = "sse2")]
#[inline]
fn pair(k: [u64; 2]) -> __m128i {
    _mm_set_epi64x(k[1].cast_signed(), k[0].cast_signed())
}

/// The register as a lane, to XOR into the first four bytes.
#[target_feature(enable = "sse2")]
#[inline]
fn register(crc: u32) -> __m128i {
    _mm_cvtsi32_si128(crc.cast_signed())
}

/// `x` folded by the distance of the constants `k`, without the lane it
/// lands on.
#[target_feature(enable = "pclmulqdq")]
#[inline]
fn fold128(x: __m128i, k: __m128i) -> __m128i {
    _mm_xor_si128(
        _mm_clmulepi64_si128::<0x00>(x, k),
        _mm_clmulepi64_si128::<0x11>(x, k),
    )
}

/// `x` folded onto every chunk in turn, 128 bits at a time.
#[target_feature(enable = "pclmulqdq")]
#[inline]
fn fold_chunks(mut x: __m128i, chunks: &[[u8; 16]]) -> __m128i {
    let k = pair(K128);
    for chunk in chunks {
        x = _mm_xor_si128(fold128(x, k), load128(chunk));
    }
    x
}

/// The register for the folded lane `x` (module docs, steps 1 to 3).
#[target_feature(enable = "sse4.1,pclmulqdq")]
#[inline]
fn reduce(x: __m128i) -> u32 {
    let low32 = _mm_set_epi32(0, 0, 0, -1);
    // 1: W = H * k(96) + (X >> 64).
    let k = _mm_set_epi64x(0, K96.cast_signed());
    let w = _mm_xor_si128(_mm_clmulepi64_si128::<0x00>(x, k), _mm_srli_si128::<8>(x));
    // 2: Y = W0 * k(64) + (W >> 32).
    let k = _mm_set_epi64x(0, K64.cast_signed());
    let y = _mm_xor_si128(
        _mm_clmulepi64_si128::<0x00>(_mm_and_si128(w, low32), k),
        _mm_srli_si128::<4>(w),
    );
    // 3: q = floor(Y0 * mu / x^32) lands in the low 32 bits of `t1`, and
    // `q * P` cancels the high-degree half of `Y`.
    let barrett = _mm_set_epi64x(P33.cast_signed(), MU.cast_signed());
    let t1 = _mm_clmulepi64_si128::<0x00>(_mm_and_si128(y, low32), barrett);
    let t2 = _mm_clmulepi64_si128::<0x10>(_mm_and_si128(t1, low32), barrett);
    _mm_extract_epi32::<1>(_mm_xor_si128(y, t2)).cast_unsigned()
}

/// The 128-bit kernel: four lanes 512 bits apart while at least eight
/// chunks of 16 bytes remain, then one.
#[target_feature(enable = "sse4.1,pclmulqdq")]
fn update_128(crc: u32, data: &[u8]) -> u32 {
    let (chunks, tail) = data.as_chunks::<16>();
    let x = if chunks.len() >= 8 {
        let (groups, rest) = chunks.as_chunks::<4>();
        let Some((first, groups)) = groups.split_first() else {
            return braid::update(crc, data);
        };
        let mut x = first.map(|chunk| load128(&chunk));
        x[0] = _mm_xor_si128(x[0], register(crc));
        let k = pair(K512);
        for group in groups {
            for (x, chunk) in x.iter_mut().zip(group) {
                *x = _mm_xor_si128(fold128(*x, k), load128(chunk));
            }
        }
        let x = _mm_xor_si128(
            _mm_xor_si128(fold128(x[0], pair(K384)), fold128(x[1], pair(K256))),
            _mm_xor_si128(fold128(x[2], pair(K128)), x[3]),
        );
        fold_chunks(x, rest)
    } else {
        let Some((first, rest)) = chunks.split_first() else {
            return braid::update(crc, data);
        };
        fold_chunks(_mm_xor_si128(load128(first), register(crc)), rest)
    };
    braid::update(reduce(x), tail)
}

/// `x` folded by the distance of the constants `k` in each 128-bit lane.
#[target_feature(enable = "avx2,vpclmulqdq")]
#[inline]
fn fold256(x: __m256i, k: __m256i) -> __m256i {
    _mm256_xor_si256(
        _mm256_clmulepi64_epi128::<0x00>(x, k),
        _mm256_clmulepi64_epi128::<0x11>(x, k),
    )
}

/// The AVX2 kernel: four 256-bit vectors 1024 bits apart, from 256 bytes
/// on (below, the 128-bit kernel measured faster); shorter inputs go to
/// [`update_128`].
#[target_feature(enable = "avx2,vpclmulqdq,sse4.1,pclmulqdq")]
fn update_256(crc: u32, data: &[u8]) -> u32 {
    let (blocks, rest) = data.as_chunks::<32>();
    if blocks.len() < 8 {
        return update_128(crc, data);
    }
    let (groups, blocks) = blocks.as_chunks::<4>();
    let Some((first, groups)) = groups.split_first() else {
        return update_128(crc, data);
    };
    let mut x = first.map(|block| load256(&block));
    x[0] = _mm256_xor_si256(x[0], _mm256_zextsi128_si256(register(crc)));
    let k = _mm256_broadcastsi128_si256(pair(K1024));
    for group in groups {
        for (x, block) in x.iter_mut().zip(group) {
            *x = _mm256_xor_si256(fold256(*x, k), load256(block));
        }
    }
    let k = |k| _mm256_broadcastsi128_si256(pair(k));
    let mut y = _mm256_xor_si256(
        _mm256_xor_si256(fold256(x[0], k(K768)), fold256(x[1], k(K512))),
        _mm256_xor_si256(fold256(x[2], k(K256)), x[3]),
    );
    for block in blocks {
        y = _mm256_xor_si256(fold256(y, k(K256)), load256(block));
    }
    let x = _mm_xor_si128(
        fold128(_mm256_castsi256_si128(y), pair(K128)),
        _mm256_extracti128_si256::<1>(y),
    );
    let (chunks, tail) = rest.as_chunks::<16>();
    braid::update(reduce(fold_chunks(x, chunks)), tail)
}

/// `x` folded by the distance of the constants `k` in each 128-bit lane,
/// and XORed into `next`.
#[target_feature(enable = "avx512f,vpclmulqdq")]
#[inline]
fn fold512_into(x: __m512i, k: __m512i, next: __m512i) -> __m512i {
    _mm512_ternarylogic_epi64::<0x96>(
        _mm512_clmulepi64_epi128::<0x00>(x, k),
        _mm512_clmulepi64_epi128::<0x11>(x, k),
        next,
    )
}

/// The AVX-512 kernel: four 512-bit vectors 2048 bits apart, from 256
/// bytes on; shorter inputs go to [`update_256`].
#[target_feature(enable = "avx512f,avx2,vpclmulqdq,sse4.1,pclmulqdq")]
fn update_512(crc: u32, data: &[u8]) -> u32 {
    let (blocks, rest) = data.as_chunks::<64>();
    if blocks.len() < 4 {
        return update_256(crc, data);
    }
    let (groups, blocks) = blocks.as_chunks::<4>();
    let Some((first, groups)) = groups.split_first() else {
        return update_256(crc, data);
    };
    let mut x = first.map(|block| load512(&block));
    x[0] = _mm512_xor_si512(x[0], _mm512_zextsi128_si512(register(crc)));
    let k = _mm512_broadcast_i32x4(pair(K2048));
    for group in groups {
        for (x, block) in x.iter_mut().zip(group) {
            *x = fold512_into(*x, k, load512(block));
        }
    }
    let k = |k| _mm512_broadcast_i32x4(pair(k));
    let y = fold512_into(x[0], k(K1536), fold512_into(x[1], k(K1024), x[3]));
    let mut y = fold512_into(x[2], k(K512), y);
    for block in blocks {
        y = fold512_into(y, k(K512), load512(block));
    }
    let x = _mm_xor_si128(
        _mm_xor_si128(
            fold128(_mm512_extracti32x4_epi32::<0>(y), pair(K384)),
            fold128(_mm512_extracti32x4_epi32::<1>(y), pair(K256)),
        ),
        _mm_xor_si128(
            fold128(_mm512_extracti32x4_epi32::<2>(y), pair(K128)),
            _mm512_extracti32x4_epi32::<3>(y),
        ),
    );
    let (chunks, tail) = rest.as_chunks::<16>();
    braid::update(reduce(fold_chunks(x, chunks)), tail)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{barrett_mu, fold_constant};
    use super::*;

    #[test]
    fn constants_follow_from_the_polynomial() {
        let pairs = [
            (128, K128),
            (256, K256),
            (384, K384),
            (512, K512),
            (768, K768),
            (1024, K1024),
            (1536, K1536),
            (2048, K2048),
        ];
        for (d, k) in pairs {
            assert_eq!(k, [fold_constant(d + 32), fold_constant(d - 32)], "{d}");
        }
        assert_eq!(K96, fold_constant(96));
        assert_eq!(K64, fold_constant(64));
        assert_eq!(MU, barrett_mu());
        assert_eq!(P33, (u64::from(super::super::POLY) << 1) | 1);
    }
}
