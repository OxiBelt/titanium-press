//! CRC-32 with the reflected polynomial `0xEDB88320` (ISO-HDLC), as gzip
//! uses it.
//!
//! Inputs of at least [`fold::MIN_LEN`] bytes are first folded modulo a
//! sparse multiple of the polynomial ([`fold`]); shorter ones, and what
//! the fold leaves, go through table-driven code ([`braid`]). Both are
//! plain safe Rust; the fold is vectorized by the compiler.
//!
//! Inputs of at least [`KERNEL_MIN_LEN`] bytes go to a kernel instead when
//! [`crate::accel`] selects one: carry-less multiplication on x86-64
//! (`x86_64`), the CRC-32 instructions on aarch64 (`aarch64`).

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
mod aarch64;
mod braid;
mod combine;
mod fold;
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
mod x86_64;

use crate::accel::{self, Backend, Candidate};

/// A kernel: feeds the bytes to the register (the complement of the CRC
/// value) and returns the new register. A kernel takes any length; short
/// inputs may go through the braid.
type Kernel = fn(u32, &[u8]) -> u32;

/// The kernels of this target, the best first.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
const CANDIDATES: &[Candidate<Kernel>] = &x86_64::CANDIDATES;
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
const CANDIDATES: &[Candidate<Kernel>] = &aarch64::CANDIDATES;
#[cfg(not(any(
    all(target_arch = "x86_64", target_feature = "sse2"),
    all(target_arch = "aarch64", target_feature = "neon")
)))]
const CANDIDATES: &[Candidate<Kernel>] = &[];

/// The shortest input given to a kernel; shorter ones, such as the bytes
/// of a gzip header, go through the braid without asking [`accel`].
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
const KERNEL_MIN_LEN: usize = x86_64::MIN_LEN;
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
const KERNEL_MIN_LEN: usize = aarch64::MIN_LEN;
#[cfg(not(any(
    all(target_arch = "x86_64", target_feature = "sse2"),
    all(target_arch = "aarch64", target_feature = "neon")
)))]
const KERNEL_MIN_LEN: usize = isize::MAX as usize;

/// The reflected CRC-32 polynomial.
const POLY: u32 = 0xEDB8_8320;

/// An incremental CRC-32 (the gzip member checksum, RFC 1952 section 8).
///
/// ```
/// use titanium_press::checksum::Crc32;
///
/// let mut crc = Crc32::new();
/// crc.update(b"1234");
/// crc.update(b"56789");
/// assert_eq!(crc.value(), 0xCBF4_3926);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Crc32 {
    /// The CRC of the bytes so far, before the final inversion.
    state: u32,
}

impl Crc32 {
    /// The CRC of the empty input.
    #[must_use]
    pub const fn new() -> Self {
        Self { state: 0 }
    }

    /// Continues from a finished CRC value, as [`Crc32::value`] gives it.
    #[must_use]
    pub const fn from_value(value: u32) -> Self {
        Self { state: value }
    }

    /// The CRC-32 of `data` in one call.
    #[must_use]
    pub fn checksum(data: &[u8]) -> u32 {
        let mut crc = Self::new();
        crc.update(data);
        crc.value()
    }

    /// Feeds `data`.
    pub fn update(&mut self, data: &[u8]) {
        let crc = !self.state;
        let kernel = if data.len() >= KERNEL_MIN_LEN {
            accel::select(CANDIDATES)
        } else {
            None
        };
        let crc = if let Some((_, kernel)) = kernel {
            kernel(crc, data)
        } else {
            update_portable(crc, data)
        };
        self.state = !crc;
    }

    /// Feeds `len` bytes of which only the CRC, `next`, is known, so that
    /// parts of a stream can be checksummed apart. The time grows with the
    /// logarithm of `len`.
    ///
    /// ```
    /// use titanium_press::checksum::Crc32;
    ///
    /// let mut crc = Crc32::new();
    /// crc.update(b"1234");
    /// let mut next = Crc32::new();
    /// next.update(b"56789");
    /// crc.append(next, 5);
    /// assert_eq!(crc.value(), Crc32::checksum(b"123456789"));
    /// ```
    pub fn append(&mut self, next: Self, len: u64) {
        self.state = combine::shift(self.state, len) ^ next.state;
    }

    /// The CRC of the bytes fed so far.
    #[must_use]
    pub const fn value(&self) -> u32 {
        self.state
    }
}

/// Feeds `data` to the register `crc` with the portable code.
fn update_portable(crc: u32, data: &[u8]) -> u32 {
    if data.len() >= fold::MIN_LEN {
        fold::update(crc, data)
    } else {
        braid::update(crc, data)
    }
}

/// The backend that [`Crc32::update`] uses now ([`crate::accel`]) for
/// inputs of at least [`KERNEL_MIN_LEN`] bytes.
pub(crate) fn backend() -> Backend {
    accel::select(CANDIDATES).map_or(Backend::PORTABLE, |(backend, _)| backend)
}

#[cfg(test)]
mod tests;
