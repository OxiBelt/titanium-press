//! The CRC of a concatenation from the CRCs of its parts.
//!
//! A register is a polynomial over GF(2) of degree below 32, with the
//! coefficient of `x^31` in bit 0. Feeding a zero byte multiplies it by
//! `x^8` modulo the CRC polynomial. The register after `a` and then `b`
//! is the register after `a`, moved on by as many zero bytes as `b` has,
//! plus the register after `b` alone from a zero register. The initial
//! value of `b`'s own CRC and the two final inversions cancel, so the same
//! holds for the CRC values.

use super::POLY;

/// `x^(8 * 2^k)` modulo the CRC polynomial for `k` from 0 to 63.
const POWERS: [u32; 64] = powers();

/// The product of two registers modulo the CRC polynomial.
const fn multiply(a: u32, mut b: u32) -> u32 {
    let mut product = 0;
    let mut bit = 32;
    while bit > 0 {
        bit -= 1;
        // `b` is the second factor times `x^(31 - bit)`; bit `bit` of `a`
        // is the coefficient of that power.
        product ^= b & (a >> bit & 1).wrapping_neg();
        b = (b >> 1) ^ (POLY & (b & 1).wrapping_neg());
    }
    product
}

/// Squares `x^8` again and again.
const fn powers() -> [u32; 64] {
    let mut powers = [0; 64];
    let mut power = 1 << 23;
    let mut k = 0;
    while k < 64 {
        powers[k] = power;
        power = multiply(power, power);
        k += 1;
    }
    powers
}

/// The register `crc` after `len` more zero bytes.
pub(super) fn shift(mut crc: u32, mut len: u64) -> u32 {
    while len != 0 {
        crc = multiply(POWERS[len.trailing_zeros() as usize], crc);
        len &= len - 1;
    }
    crc
}
