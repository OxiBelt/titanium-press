//! Writes the headers of the container.

use alloc::vec::Vec;

use crate::checksum::{Crc32, Crc64, Sha256};
use crate::xz::Check;
use crate::xz::header::{FOOTER_MAGIC, MAGIC};
use crate::xz::index::padding;

/// The ID of the LZMA2 filter.
const LZMA2: u8 = 0x21;

/// Appends a number: 7 bits in each byte, the lowest first, and the high
/// bit set in all but the last.
fn number(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Appends the CRC-32 of what `out` has from `start` on.
fn crc(start: usize, out: &mut Vec<u8>) {
    let crc = Crc32::checksum(&out[start..]);
    out.extend_from_slice(&crc.to_le_bytes());
}

/// Pads what `out` has from `start` on to a multiple of four bytes.
fn pad(start: usize, out: &mut Vec<u8>) {
    let len = out.len() + padding((out.len() - start) as u64);
    out.resize(len, 0);
}

/// Appends the header of a stream.
pub(super) fn stream_header(check: Check, out: &mut Vec<u8>) {
    out.extend_from_slice(&MAGIC);
    let start = out.len();
    out.extend_from_slice(&[0, check.id()]);
    crc(start, out);
}

/// The byte that stands for the smallest dictionary size of at least `len`
/// bytes, and that size.
pub(super) fn dictionary(len: u32) -> (u8, u32) {
    (0..40)
        .map(|bits| (bits, (2 | u32::from(bits) & 1) << (bits / 2 + 11)))
        .find(|&(_, size)| size >= len)
        .unwrap_or((40, u32::MAX))
}

/// The length of the header of a block, with the sizes if `size`, that of
/// the input, is given. It is known before the compressed size is: there
/// is room for any that the block can have.
pub(super) fn header_len(size: Option<u64>) -> usize {
    let digits = |value: u64| (64 - (value | 1).leading_zeros() as usize).div_ceil(7);
    let sizes = size.map_or(0, |size| digits(2 * size + 64) + digits(size));
    (2 + sizes + 3).next_multiple_of(4) + 4
}

/// Appends the header of a block, with the sizes of the compressed data and
/// of the input if they are given. Returns its length.
pub(super) fn block_header(dictionary: u8, sizes: Option<(u64, u64)>, out: &mut Vec<u8>) -> usize {
    let start = out.len();
    out.push(0);
    match sizes {
        Some((packed, size)) => {
            out.push(0xc0);
            number(packed, out);
            number(size, out);
        }
        None => out.push(0),
    }
    out.extend_from_slice(&[LZMA2, 1, dictionary]);
    let len = header_len(sizes.map(|(_, size)| size));
    out.resize(out.len().max(start + len - 4), 0);
    pad(start, out);
    let len = out.len() - start + 4;
    out[start] = (len / 4 - 1) as u8;
    crc(start, out);
    len
}

/// The blocks of a stream so far.
#[derive(Clone, Debug, Default)]
pub(super) struct Records {
    /// The size of each block without its padding, and of its input.
    sizes: Vec<(u64, u64)>,
}

impl Records {
    /// Adds a block whose header has `header` bytes and which has `packed`
    /// bytes of compressed data, with the end marker.
    pub(super) fn add(&mut self, header: usize, packed: u64, check: Check, size: u64) {
        let unpadded = header as u64 + packed + check.size() as u64;
        self.sizes.push((unpadded, size));
    }

    /// Adds the blocks of `next`.
    #[cfg(feature = "std")]
    pub(super) fn append(&mut self, next: Self) {
        self.sizes.extend(next.sizes);
    }

    /// Appends the index and the footer.
    pub(super) fn finish(&self, check: Check, out: &mut Vec<u8>) {
        let start = out.len();
        out.push(0);
        number(self.sizes.len() as u64, out);
        for &(unpadded, size) in &self.sizes {
            number(unpadded, out);
            number(size, out);
        }
        pad(start, out);
        crc(start, out);
        let words = ((out.len() - start) / 4 - 1) as u32;
        let fields = out.len();
        out.extend_from_slice(&words.to_le_bytes());
        out.extend_from_slice(&[0, check.id()]);
        let crc = Crc32::checksum(&out[fields..]);
        out.splice(fields..fields, crc.to_le_bytes());
        out.extend_from_slice(&FOOTER_MAGIC);
    }
}

/// The running check of the data of a block.
#[derive(Clone, Debug)]
pub(super) enum Digest {
    None,
    Crc32(Crc32),
    Crc64(Crc64),
    Sha256(Sha256),
}

impl Digest {
    pub(super) fn new(check: Check) -> Self {
        match check {
            Check::None => Self::None,
            Check::Crc32 => Self::Crc32(Crc32::new()),
            Check::Crc64 => Self::Crc64(Crc64::new()),
            Check::Sha256 => Self::Sha256(Sha256::new()),
        }
    }

    pub(super) fn update(&mut self, data: &[u8]) {
        match self {
            Self::None => {}
            Self::Crc32(crc) => crc.update(data),
            Self::Crc64(crc) => crc.update(data),
            Self::Sha256(hash) => hash.update(data),
        }
    }

    /// Goes on with the digest of the next `len` bytes alone, if these are
    /// CRCs.
    #[cfg(feature = "std")]
    pub(super) fn append(&mut self, next: Self, len: u64) {
        match (self, next) {
            (Self::Crc32(crc), Self::Crc32(next)) => crc.append(next, len),
            (Self::Crc64(crc), Self::Crc64(next)) => crc.append(next, len),
            _ => {}
        }
    }

    /// Appends the check.
    pub(super) fn write(&self, out: &mut Vec<u8>) {
        match self {
            Self::None => {}
            Self::Crc32(crc) => out.extend_from_slice(&crc.value().to_le_bytes()),
            Self::Crc64(crc) => out.extend_from_slice(&crc.value().to_le_bytes()),
            Self::Sha256(hash) => out.extend_from_slice(&hash.value()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dictionary_is_the_smallest_that_holds_the_data() {
        assert_eq!(dictionary(0), (0, 4096));
        assert_eq!(dictionary(4096), (0, 4096));
        assert_eq!(dictionary(4097), (1, 6144));
        assert_eq!(dictionary(8 << 20), (22, 8 << 20));
        assert_eq!(dictionary((8 << 20) + 1), (23, 12 << 20));
        assert_eq!(dictionary(3 << 30), (39, 3 << 30));
        assert_eq!(dictionary(u32::MAX), (40, u32::MAX));
    }

    #[test]
    fn numbers_have_seven_bits_in_a_byte() {
        for (value, bytes) in [
            (0, &[0][..]),
            (127, &[127]),
            (128, &[0x80, 1]),
            (300, &[0xac, 2]),
        ] {
            let mut out = Vec::new();
            number(value, &mut out);
            assert_eq!(out, bytes);
        }
    }

    #[test]
    fn a_block_header_counts_its_words() {
        let mut out = Vec::new();
        assert_eq!(block_header(22, None, &mut out), 12);
        assert_eq!(out[..8], [2, 0, 0x21, 1, 22, 0, 0, 0]);
        let mut out = Vec::new();
        let len = block_header(22, Some((1 << 40, 1 << 41)), &mut out);
        assert_eq!((len, out.len(), out[0]), (24, 24, 5));
        // The length does not depend on the compressed size.
        for size in [1, 63, 64, 127, 128, 8000, 8160, 8192, 1 << 20, 1 << 31] {
            for packed in [1, size / 2, size, size + size / 100 + 60] {
                let mut out = Vec::new();
                let len = block_header(22, Some((packed, size)), &mut out);
                assert_eq!(len, header_len(Some(size)));
                assert_eq!(len, out.len());
            }
        }
    }
}
