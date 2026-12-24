//! XXH64, the checksum of Zstandard frames (RFC 8878 section 3.1.1).
//!
//! Four lanes each take eight bytes of a 32-byte stripe. What is left at
//! the end goes in eight, four and one bytes at a time. There is no way to
//! join the checksums of two parts, so this one is always computed from
//! the first byte to the last.

const PRIME_1: u64 = 0x9E37_79B1_85EB_CA87;
const PRIME_2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const PRIME_3: u64 = 0x1656_67B1_9E37_79F9;
const PRIME_4: u64 = 0x85EB_CA77_C2B2_AE63;
const PRIME_5: u64 = 0x27D4_EB2F_1656_67C5;

/// The bytes that the four lanes take at a time.
const STRIPE: usize = 32;

/// An incremental XXH64 with the seed 0. A Zstandard frame keeps the low 32
/// bits of it.
///
/// ```
/// use titanium_press::checksum::Xxh64;
///
/// let mut hash = Xxh64::new();
/// hash.update(b"Nobody inspects");
/// hash.update(b" the spammish repetition");
/// assert_eq!(hash.value(), 0xFBCE_A83C_8A37_8BF1);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Xxh64 {
    lanes: [u64; 4],
    /// The start of the next stripe, `len % 32` bytes of it.
    pending: [u8; STRIPE],
    /// The number of bytes so far.
    len: u64,
}

impl Default for Xxh64 {
    fn default() -> Self {
        Self::new()
    }
}

/// One lane takes eight bytes.
#[inline(always)]
const fn round(lane: u64, word: u64) -> u64 {
    lane.wrapping_add(word.wrapping_mul(PRIME_2))
        .rotate_left(31)
        .wrapping_mul(PRIME_1)
}

/// The lanes take whole stripes.
#[inline]
fn stripes(lanes: &mut [u64; 4], stripes: &[[u8; STRIPE]]) {
    let [mut a, mut b, mut c, mut d] = *lanes;
    for stripe in stripes {
        let [first, second, third, fourth] = *words(stripe);
        a = round(a, u64::from_le_bytes(first));
        b = round(b, u64::from_le_bytes(second));
        c = round(c, u64::from_le_bytes(third));
        d = round(d, u64::from_le_bytes(fourth));
    }
    *lanes = [a, b, c, d];
}

/// The four words of a stripe.
#[inline(always)]
fn words(stripe: &[u8; STRIPE]) -> &[[u8; 8]; 4] {
    match stripe.as_chunks().0.first_chunk() {
        Some(words) => words,
        // Not reached: 32 bytes are four words.
        None => &[[0; 8]; 4],
    }
}

impl Xxh64 {
    /// The XXH64 of the empty input.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            lanes: [
                PRIME_1.wrapping_add(PRIME_2),
                PRIME_2,
                0,
                PRIME_1.wrapping_neg(),
            ],
            pending: [0; STRIPE],
            len: 0,
        }
    }

    /// The XXH64 of `data` in one call.
    #[must_use]
    pub fn checksum(data: &[u8]) -> u64 {
        let mut hash = Self::new();
        hash.update(data);
        hash.value()
    }

    /// Feeds `data`.
    pub fn update(&mut self, mut data: &[u8]) {
        let have = (self.len % STRIPE as u64) as usize;
        self.len = self.len.wrapping_add(data.len() as u64);
        if have != 0 {
            let take = (STRIPE - have).min(data.len());
            let (now, rest) = data.split_at(take);
            self.pending[have..have + take].copy_from_slice(now);
            if have + take < STRIPE {
                return;
            }
            let pending = self.pending;
            stripes(&mut self.lanes, &[pending]);
            data = rest;
        }
        let (whole, rest) = data.as_chunks();
        stripes(&mut self.lanes, whole);
        self.pending[..rest.len()].copy_from_slice(rest);
    }

    /// The XXH64 of the bytes so far.
    #[must_use]
    pub fn value(&self) -> u64 {
        let [a, b, c, d] = self.lanes;
        let mut hash = if self.len >= STRIPE as u64 {
            let mut hash = a
                .rotate_left(1)
                .wrapping_add(b.rotate_left(7))
                .wrapping_add(c.rotate_left(12))
                .wrapping_add(d.rotate_left(18));
            for lane in self.lanes {
                hash = (hash ^ round(0, lane))
                    .wrapping_mul(PRIME_1)
                    .wrapping_add(PRIME_4);
            }
            hash
        } else {
            PRIME_5
        };
        hash = hash.wrapping_add(self.len);

        let rest = &self.pending[..(self.len % STRIPE as u64) as usize];
        let (words, rest) = rest.as_chunks();
        for word in words {
            hash = (hash ^ round(0, u64::from_le_bytes(*word)))
                .rotate_left(27)
                .wrapping_mul(PRIME_1)
                .wrapping_add(PRIME_4);
        }
        let (halves, rest) = rest.as_chunks();
        for half in halves {
            hash = (hash ^ u64::from(u32::from_le_bytes(*half)).wrapping_mul(PRIME_1))
                .rotate_left(23)
                .wrapping_mul(PRIME_2)
                .wrapping_add(PRIME_3);
        }
        for &byte in rest {
            hash = (hash ^ u64::from(byte).wrapping_mul(PRIME_5))
                .rotate_left(11)
                .wrapping_mul(PRIME_1);
        }

        hash = (hash ^ hash >> 33).wrapping_mul(PRIME_2);
        hash = (hash ^ hash >> 29).wrapping_mul(PRIME_3);
        hash ^ hash >> 32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bytes of the reference implementation's self-test.
    fn sample(len: usize) -> Vec<u8> {
        let mut state = 2_654_435_761_u64;
        (0..len)
            .map(|_| {
                let byte = (state >> 56) as u8;
                state = state.wrapping_mul(0x9E37_79B1_85EB_CA8D);
                byte
            })
            .collect()
    }

    #[test]
    fn known_values() {
        assert_eq!(Xxh64::checksum(b""), 0xEF46_DB37_51D8_E999);
        assert_eq!(Xxh64::checksum(b"a"), 0xD24E_C4F1_A98C_6E5B);
        assert_eq!(Xxh64::checksum(b"abc"), 0x44BC_2CF5_AD77_0999);
        let text = b"The quick brown fox jumps over the lazy dog";
        assert_eq!(Xxh64::checksum(text), 0x0B24_2D36_1FDA_71BC);
    }

    #[test]
    fn values_of_every_kind_of_rest() {
        // From the reference implementation.
        let cases = [
            (1, 0xE934_A84A_DB05_2768),
            (4, 0x9136_A0DC_A574_57EE),
            (14, 0x8282_DCC4_994E_35C8),
            (31, 0x299B_39A2_90E6_D783),
            (32, 0x18B2_1649_2BB4_4B70),
            (33, 0x55C8_DC3E_578F_5B59),
            (63, 0xA9EF_BE0F_A0F3_F4E7),
            (64, 0xEF55_8F8A_CAC2_B5CD),
            (100, 0x4BFE_019C_D91D_9EA4),
            (222, 0xB641_AE8C_B691_C174),
            (300, 0x27D0_E073_EC12_824F),
        ];
        for (len, value) in cases {
            assert_eq!(Xxh64::checksum(&sample(len)), value, "{len}");
        }
    }

    #[test]
    fn splitting_changes_nothing() {
        let data = sample(300);
        for len in (0..100).chain([255, 256, 257, 300]) {
            let whole = Xxh64::checksum(&data[..len]);
            for step in [1, 3, 8, 31, 32, 33, 64] {
                let mut hash = Xxh64::new();
                for part in data[..len].chunks(step) {
                    hash.update(part);
                }
                assert_eq!(hash.value(), whole, "{len} {step}");
            }
        }
    }
}
