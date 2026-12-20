//! CRC-32 with the reflected polynomial `0xEDB88320` (ISO-HDLC), as gzip
//! uses it, computed by slicing by 16 bytes.

/// The reflected CRC-32 polynomial.
const POLY: u32 = 0xEDB8_8320;

/// The slicing tables: `TABLES[0]` is the classic byte table, and
/// `TABLES[k][b]` is the CRC of byte `b` followed by `k` zero bytes.
static TABLES: [[u32; 256]; 16] = build_tables();

const fn build_tables() -> [[u32; 256]; 16] {
    let mut tables = [[0u32; 256]; 16];
    let mut b = 0;
    while b < 256 {
        let mut crc = b as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ POLY
            } else {
                crc >> 1
            };
            bit += 1;
        }
        tables[0][b] = crc;
        b += 1;
    }
    let mut k = 1;
    while k < 16 {
        let mut b = 0;
        while b < 256 {
            let prev = tables[k - 1][b];
            tables[k][b] = (prev >> 8) ^ tables[0][(prev & 0xff) as usize];
            b += 1;
        }
        k += 1;
    }
    tables
}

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
        let mut crc = !self.state;
        let (chunks, rest) = data.as_chunks::<16>();
        for chunk in chunks {
            let low = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) ^ crc;
            let t = &TABLES;
            crc = t[15][(low & 0xff) as usize]
                ^ t[14][((low >> 8) & 0xff) as usize]
                ^ t[13][((low >> 16) & 0xff) as usize]
                ^ t[12][(low >> 24) as usize]
                ^ t[11][usize::from(chunk[4])]
                ^ t[10][usize::from(chunk[5])]
                ^ t[9][usize::from(chunk[6])]
                ^ t[8][usize::from(chunk[7])]
                ^ t[7][usize::from(chunk[8])]
                ^ t[6][usize::from(chunk[9])]
                ^ t[5][usize::from(chunk[10])]
                ^ t[4][usize::from(chunk[11])]
                ^ t[3][usize::from(chunk[12])]
                ^ t[2][usize::from(chunk[13])]
                ^ t[1][usize::from(chunk[14])]
                ^ t[0][usize::from(chunk[15])];
        }
        for &byte in rest {
            crc = (crc >> 8) ^ TABLES[0][((crc ^ u32::from(byte)) & 0xff) as usize];
        }
        self.state = !crc;
    }

    /// The CRC of the bytes fed so far.
    #[must_use]
    pub const fn value(&self) -> u32 {
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bit-by-bit definition, as the reference.
    fn reference(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ POLY
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn check_values() {
        assert_eq!(Crc32::checksum(b""), 0);
        assert_eq!(Crc32::checksum(b"a"), 0xE8B7_BE43);
        assert_eq!(Crc32::checksum(b"123456789"), 0xCBF4_3926);
        let fox = b"The quick brown fox jumps over the lazy dog";
        assert_eq!(Crc32::checksum(fox), 0x414F_A339);
    }

    #[test]
    fn matches_reference_for_every_length_and_split() {
        let data: Vec<u8> = (0u32..300).map(|i| (i * 7 + i / 3) as u8).collect();
        for len in 0..data.len() {
            let want = reference(&data[..len]);
            assert_eq!(Crc32::checksum(&data[..len]), want, "length {len}");
            for split in [0, 1, len / 2, len.saturating_sub(1)] {
                let split = split.min(len);
                let mut crc = Crc32::new();
                crc.update(&data[..split]);
                let mut crc = Crc32::from_value(crc.value());
                crc.update(&data[split..len]);
                assert_eq!(crc.value(), want, "length {len} split {split}");
            }
        }
    }
}
