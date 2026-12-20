//! CRC-32 with the reflected polynomial `0xEDB88320` (ISO-HDLC), as gzip
//! uses it.
//!
//! Inputs of at least [`fold::MIN_LEN`] bytes are first folded modulo a
//! sparse multiple of the polynomial ([`fold`]); shorter ones, and what
//! the fold leaves, go through table-driven code ([`braid`]). Both are
//! plain safe Rust; the fold is vectorized by the compiler.

mod braid;
mod fold;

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
        let crc = if data.len() >= fold::MIN_LEN {
            fold::update(crc, data)
        } else {
            braid::update(crc, data)
        };
        self.state = !crc;
    }

    /// The CRC of the bytes fed so far.
    #[must_use]
    pub const fn value(&self) -> u32 {
        self.state
    }
}

/// The backend that [`Crc32::update`] uses now ([`crate::accel`]).
pub(crate) fn backend() -> crate::accel::Backend {
    crate::accel::select::<()>(&[]).map_or(crate::accel::Backend::PORTABLE, |(b, ())| b)
}

#[cfg(test)]
mod tests;
