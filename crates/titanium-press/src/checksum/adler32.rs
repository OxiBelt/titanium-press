//! Adler-32 (RFC 1950 section 8.2).

/// The modulus: the largest prime below 2^16.
const BASE: u32 = 65_521;

/// The block length of zlib's `NMAX`: the per-lane sums of a block stay far
/// below 2^32.
const NMAX: usize = 5_552;

/// An incremental Adler-32 (the zlib stream checksum, RFC 1950).
///
/// ```
/// use titanium_press::checksum::Adler32;
///
/// let mut adler = Adler32::new();
/// adler.update(b"Wiki");
/// adler.update(b"pedia");
/// assert_eq!(adler.value(), 0x11E6_0398);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Adler32 {
    /// The sum of the bytes plus one, modulo [`BASE`].
    a: u32,
    /// The sum of the successive values of `a`, modulo [`BASE`].
    b: u32,
}

impl Default for Adler32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Adler32 {
    /// The Adler-32 of the empty input, 1.
    #[must_use]
    pub const fn new() -> Self {
        Self { a: 1, b: 0 }
    }

    /// Continues from a finished Adler-32 value, as [`Adler32::value`]
    /// gives it.
    #[must_use]
    pub const fn from_value(value: u32) -> Self {
        Self {
            a: value & 0xffff,
            b: value >> 16,
        }
    }

    /// The Adler-32 of `data` in one call.
    #[must_use]
    pub fn checksum(data: &[u8]) -> u32 {
        let mut adler = Self::new();
        adler.update(data);
        adler.value()
    }

    /// Feeds `data`.
    pub fn update(&mut self, data: &[u8]) {
        let (mut a, mut b) = (self.a, self.b);
        for block in data.chunks(NMAX) {
            // Four interleaved lanes: lane `i` sums bytes `i`, `i + 4`, ...
            // `b` gains `4 * a_before` per group plus the weighted bytes.
            let mut lanes_a = [0u32; 4];
            let mut lanes_b = [0u32; 4];
            let (groups, rest) = block.as_chunks::<4>();
            let mut count: u32 = 0;
            for group in groups {
                for i in 0..4 {
                    lanes_a[i] += u32::from(group[i]);
                    lanes_b[i] += lanes_a[i];
                }
                count += 1;
            }
            // Recombine. Over the `n = 4 * count` grouped bytes, `b` gains
            // `n * a` plus `(n - j) * x[j]` for the byte `x[j]`, and with
            // `j = 4 * g + i` that weight is `4 * (count - g) - i`: lane `i`
            // contributes `4 * lanes_b[i] - i * lanes_a[i]`.
            let sum_a: u32 = lanes_a.iter().sum();
            let mut weighted: u64 = 0;
            for (i, (&la, &lb)) in lanes_a.iter().zip(&lanes_b).enumerate() {
                weighted += 4 * u64::from(lb) - (i as u64) * u64::from(la);
            }
            let base = u64::from(BASE);
            let b64 = u64::from(b) + 4 * u64::from(count) * u64::from(a) + weighted;
            let mut b64 = b64;
            let mut a64 = u64::from(a) + u64::from(sum_a);
            for &byte in rest {
                a64 += u64::from(byte);
                b64 += a64;
            }
            a = (a64 % base) as u32;
            b = (b64 % base) as u32;
        }
        self.a = a;
        self.b = b;
    }

    /// The Adler-32 of the bytes fed so far.
    #[must_use]
    pub const fn value(&self) -> u32 {
        (self.b << 16) | self.a
    }
}

/// The backend that [`Adler32::update`] uses now ([`crate::accel`]).
pub(crate) fn backend() -> crate::accel::Backend {
    crate::accel::select::<()>(&[]).map_or(crate::accel::Backend::PORTABLE, |(b, ())| b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(data: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in data {
            a = (a + u32::from(byte)) % BASE;
            b = (b + a) % BASE;
        }
        (b << 16) | a
    }

    #[test]
    fn check_values() {
        assert_eq!(Adler32::checksum(b""), 1);
        assert_eq!(Adler32::checksum(b"Wikipedia"), 0x11E6_0398);
        assert_eq!(
            Adler32::checksum(&[0xff; NMAX * 3 + 5]),
            reference(&[0xff; NMAX * 3 + 5])
        );
    }

    #[test]
    fn matches_reference_for_every_length_and_split() {
        let data: Vec<u8> = (0u32..12_000).map(|i| (i * 31 + i / 7) as u8).collect();
        for len in (0..300).chain([NMAX - 1, NMAX, NMAX + 1, 11_999]) {
            let want = reference(&data[..len]);
            assert_eq!(Adler32::checksum(&data[..len]), want, "length {len}");
            for split in [1, len / 3, len.saturating_sub(2)] {
                let split = split.min(len);
                let mut adler = Adler32::new();
                adler.update(&data[..split]);
                let mut adler = Adler32::from_value(adler.value());
                adler.update(&data[split..len]);
                assert_eq!(adler.value(), want, "length {len} split {split}");
            }
        }
    }
}
