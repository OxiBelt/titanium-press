//! CRC-32 kernels for aarch64: the Armv8 CRC-32 instructions (`CRC32X`,
//! `CRC32B`, the gzip polynomial; not the `CRC32C*` ones), on one stream
//! or on three interleaved streams combined with carry-less
//! multiplication (PMULL).
//!
//! # Three streams
//!
//! A `CRC32X` instruction has a latency of several cycles but a
//! throughput of one per cycle on most cores, so a block of `3 * L` bytes
//! is split into three streams of `L` bytes whose registers are computed
//! side by side: the first from the incoming register, the other two from
//! zero. The CRC is linear, so the register after the block is
//!
//! ```text
//! r0 * x^(8 * 2L) + r1 * x^(8 * L) + r2   (mod P)
//! ```
//!
//! for the stream registers `r0`, `r1`, `r2`. Shifting a register `r` by
//! `n` bytes is a carry-less product and one more `CRC32X`. With
//! bit-reflected operands (bit `i` of a 64-bit word stands for
//! `x^(63 - i)`), `r` and a constant `k` in the low 32 bits of a word stand
//! for `r * x^32` and `k * x^32`; their carry-less product, read as 128
//! bits, stands for `r * k * x^65`. It has 63 bits, all in the low word,
//! which on its own stands for `r * k * x`. `CRC32X` from a zero
//! register multiplies a word by `x^32` modulo `P`, which gives
//! `r * k * x^33`. The constant for `n` bytes is therefore
//! `x^(8n - 33) mod P`, bit-reflected into 32 bits; the tests compute it
//! from the polynomial.
//!
//! # Safety
//!
//! - The `#[target_feature]` functions are called only by the kernels in
//!   [`CANDIDATES`], each after `is_aarch64_feature_detected!` of every
//!   feature the called function enables, or by each other with a subset
//!   of the caller's features.
//! - The kernels read the input only through slices and arrays; there is
//!   no pointer access, so the `unsafe` blocks are the calls of the
//!   `#[target_feature]` functions alone.
#![allow(unsafe_code)]

use core::arch::aarch64::{__crc32b, __crc32d, vmull_p64};
use std::arch::is_aarch64_feature_detected;

use super::{Kernel, braid};
use crate::accel::{Backend, Candidate, Kind};

/// The shortest input that [`super::Crc32::update`] gives to a kernel.
/// One `CRC32X` per eight bytes is faster than the tables from there on.
pub(super) const MIN_LEN: usize = 16;

/// The kernels, the best first.
pub(super) const CANDIDATES: [Candidate<Kernel>; 2] = [
    (
        Backend::new("aarch64 crc pmull", &[Kind::Dedicated]),
        has_crc_pmull,
        crc_pmull,
    ),
    (
        Backend::new("aarch64 crc", &[Kind::Dedicated]),
        has_crc,
        crc,
    ),
];

/// The stream length of the long blocks, and its shift constants
/// `x^(8n - 33)` for `n = L` and `n = 2L` bytes.
const LONG: usize = 1024;
const LONG_K: [u32; 2] = [0xBBF2_F6D6, 0x7B4A_A8B7];
/// The stream length of the short blocks, and its shift constants.
const SHORT: usize = 128;
const SHORT_K: [u32; 2] = [0x910E_EEC1, 0xE95C_1271];

fn has_crc() -> bool {
    is_aarch64_feature_detected!("crc")
}

fn has_crc_pmull() -> bool {
    has_crc() && is_aarch64_feature_detected!("aes")
}

/// Feeds `data` to the register `crc` with the CRC-32 instructions.
fn crc(crc: u32, data: &[u8]) -> u32 {
    if has_crc() {
        // SAFETY: the CRC-32 instructions were detected at run time.
        unsafe { update_crc(crc, data) }
    } else {
        braid::update(crc, data)
    }
}

/// Feeds `data` to the register `crc` with the CRC-32 instructions on
/// three streams and PMULL.
fn crc_pmull(crc: u32, data: &[u8]) -> u32 {
    if has_crc_pmull() {
        // SAFETY: the CRC-32 instructions and PMULL (feature `aes`) were
        // detected at run time.
        unsafe { update_crc_pmull(crc, data) }
    } else {
        braid::update(crc, data)
    }
}

/// One stream: a `CRC32X` per eight bytes, a `CRC32B` per byte left.
#[target_feature(enable = "crc")]
fn update_crc(mut crc: u32, data: &[u8]) -> u32 {
    let (words, rest) = data.as_chunks::<8>();
    for word in words {
        crc = __crc32d(crc, u64::from_le_bytes(*word));
    }
    for &byte in rest {
        crc = __crc32b(crc, byte);
    }
    crc
}

/// The register `crc` followed by `n` zero bytes, for the constant
/// `k = x^(8n - 33)` (module docs).
#[target_feature(enable = "crc,aes")]
#[inline]
fn shift(crc: u32, k: u32) -> u32 {
    let product = vmull_p64(u64::from(crc), u64::from(k));
    // The product of two 32-bit operands has 63 bits.
    __crc32d(0, product as u64)
}

/// Blocks of three streams of `len` bytes (a multiple of 8) with the
/// shift constants `k`; returns the register and what is left.
#[target_feature(enable = "crc,aes")]
#[inline]
fn three_streams(mut crc: u32, data: &[u8], len: usize, k: [u32; 2]) -> (u32, &[u8]) {
    let mut blocks = data.chunks_exact(3 * len);
    for block in &mut blocks {
        let (words, _) = block.as_chunks::<8>();
        let (first, rest) = words.split_at(len / 8);
        let (second, third) = rest.split_at(len / 8);
        let (mut r0, mut r1, mut r2) = (crc, 0, 0);
        for ((a, b), c) in first.iter().zip(second).zip(third) {
            r0 = __crc32d(r0, u64::from_le_bytes(*a));
            r1 = __crc32d(r1, u64::from_le_bytes(*b));
            r2 = __crc32d(r2, u64::from_le_bytes(*c));
        }
        crc = shift(r0, k[1]) ^ shift(r1, k[0]) ^ r2;
    }
    (crc, blocks.remainder())
}

/// Three streams of [`LONG`], then of [`SHORT`] bytes, then one stream.
#[target_feature(enable = "crc,aes")]
fn update_crc_pmull(crc: u32, data: &[u8]) -> u32 {
    let (crc, rest) = three_streams(crc, data, LONG, LONG_K);
    let (crc, rest) = three_streams(crc, rest, SHORT, SHORT_K);
    update_crc(crc, rest)
}

#[cfg(test)]
mod tests {
    use super::super::tests::shift_constant;
    use super::*;

    #[test]
    fn constants_follow_from_the_polynomial() {
        for (len, k) in [(LONG, LONG_K), (SHORT, SHORT_K)] {
            assert_eq!(k, [8 * len - 33, 16 * len - 33].map(shift_constant));
        }
    }
}
