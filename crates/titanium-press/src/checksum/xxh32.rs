//! xxHash32 with the seed 0, as LZ4 frames use it.
//!
//! The algorithm is specified in the [xxHash fast digest
//! algorithm](https://github.com/Cyan4973/xxHash/blob/dev/doc/xxhash_spec.md).
//! It keeps four lanes, each of which takes every fourth 32-bit word of the
//! input. The checksums of two parts of an input cannot be joined into that
//! of the whole input, unlike those of CRC-32 and Adler-32: a lane has to
//! go through its words one after the other.

const PRIME_1: u32 = 0x9E37_79B1;
const PRIME_2: u32 = 0x85EB_CA77;
const PRIME_3: u32 = 0xC2B2_AE3D;
const PRIME_4: u32 = 0x27D4_EB2F;
const PRIME_5: u32 = 0x1656_67B1;

/// The input that the four lanes take at a time.
const STRIPE: usize = 16;

/// An incremental xxHash32 with the seed 0 (the checksum of LZ4 frames).
///
/// ```
/// use titanium_press::checksum::Xxh32;
///
/// let mut hash = Xxh32::new();
/// hash.update(b"1234");
/// hash.update(b"56789");
/// assert_eq!(hash.value(), 0x937B_AD67);
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Xxh32 {
    lanes: [u32; 4],
    /// The input after the last whole stripe, `len % STRIPE` bytes.
    rest: [u8; STRIPE],
    /// The length of the input.
    len: u64,
}

impl Default for Xxh32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Xxh32 {
    /// The hash of the empty input.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            lanes: [
                PRIME_1.wrapping_add(PRIME_2),
                PRIME_2,
                0,
                0u32.wrapping_sub(PRIME_1),
            ],
            rest: [0; STRIPE],
            len: 0,
        }
    }

    /// The xxHash32 of `data` in one call.
    #[must_use]
    pub fn checksum(data: &[u8]) -> u32 {
        let mut hash = Self::new();
        hash.update(data);
        hash.value()
    }

    /// Feeds `data`.
    pub fn update(&mut self, mut data: &[u8]) {
        let have = (self.len % STRIPE as u64) as usize;
        self.len = self.len.wrapping_add(data.len() as u64);
        if have > 0 {
            let take = data.len().min(STRIPE - have);
            let (head, tail) = data.split_at(take);
            self.rest[have..have + take].copy_from_slice(head);
            if have + take < STRIPE {
                return;
            }
            self.lanes = stripes(self.lanes, &[self.rest]);
            data = tail;
        }
        let (whole, rest) = data.as_chunks();
        self.lanes = stripes(self.lanes, whole);
        self.rest[..rest.len()].copy_from_slice(rest);
    }

    /// The xxHash32 of the bytes so far.
    #[must_use]
    pub fn value(&self) -> u32 {
        let [a, b, c, d] = self.lanes;
        let mut hash = if self.len < STRIPE as u64 {
            PRIME_5
        } else {
            a.rotate_left(1)
                .wrapping_add(b.rotate_left(7))
                .wrapping_add(c.rotate_left(12))
                .wrapping_add(d.rotate_left(18))
        };
        hash = hash.wrapping_add(self.len as u32);
        let have = (self.len % STRIPE as u64) as usize;
        let (words, bytes) = self.rest[..have].as_chunks();
        for &word in words {
            hash = hash
                .wrapping_add(u32::from_le_bytes(word).wrapping_mul(PRIME_3))
                .rotate_left(17)
                .wrapping_mul(PRIME_4);
        }
        for &byte in bytes {
            hash = hash
                .wrapping_add(u32::from(byte).wrapping_mul(PRIME_5))
                .rotate_left(11)
                .wrapping_mul(PRIME_1);
        }
        hash ^= hash >> 15;
        hash = hash.wrapping_mul(PRIME_2);
        hash ^= hash >> 13;
        hash = hash.wrapping_mul(PRIME_3);
        hash ^ (hash >> 16)
    }
}

/// Feeds whole stripes to the lanes.
fn stripes(lanes: [u32; 4], stripes: &[[u8; STRIPE]]) -> [u32; 4] {
    let step = |lane: u32, word: u32| {
        lane.wrapping_add(word.wrapping_mul(PRIME_2))
            .rotate_left(13)
            .wrapping_mul(PRIME_1)
    };
    let [mut a, mut b, mut c, mut d] = lanes;
    for stripe in stripes {
        // Two words to a load: the compiler would otherwise put the lanes
        // into one vector, whose multiplications are slower.
        let [low, high] = [0, 8].map(|at| {
            let mut half = [0; 8];
            half.copy_from_slice(&stripe[at..at + 8]);
            u64::from_le_bytes(half)
        });
        a = step(a, low as u32);
        b = step(b, (low >> 32) as u32);
        c = step(c, high as u32);
        d = step(d, (high >> 32) as u32);
    }
    [a, b, c, d]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values of the reference implementation for the bytes 0, 1, 2 ...
    const VALUES: [(usize, u32); 10] = [
        (4, 0x8069_1E66),
        (15, 0x57C0_1ECE),
        (16, 0xB728_37F4),
        (17, 0x7C77_ADC2),
        (31, 0xEF24_F709),
        (32, 0x8307_41C1),
        (63, 0x4C80_747B),
        (64, 0x3112_0435),
        (255, 0xB4D5_8730),
        (256, 0x5944_1253),
    ];

    /// The values of the reference implementation, version 0.6.5.
    #[test]
    fn known_values() {
        assert_eq!(Xxh32::checksum(b""), 0x02CC_5D05);
        assert_eq!(Xxh32::checksum(b"a"), 0x550D_7456);
        assert_eq!(Xxh32::checksum(b"abc"), 0x32D1_53FF);
        assert_eq!(
            Xxh32::checksum(b"Nobody inspects the spammish repetition"),
            0xE229_3B2F
        );
        let bytes: Vec<u8> = (0..=255).collect();
        for (len, expected) in VALUES {
            assert_eq!(Xxh32::checksum(&bytes[..len]), expected, "{len}");
        }
    }

    #[test]
    fn any_split_gives_the_same_value() {
        let bytes: Vec<u8> = (0..200u32).map(|i| (i * i / 7) as u8).collect();
        let whole = Xxh32::checksum(&bytes);
        for size in 1..bytes.len() {
            let mut hash = Xxh32::default();
            for part in bytes.chunks(size) {
                hash.update(part);
                hash.update(b"");
            }
            assert_eq!(hash.value(), whole, "{size}");
        }
    }
}
