//! The headers of the xz container: streams, blocks and their numbers.

use super::filter::{Bcj, Chain, Filter};
use super::{Check, FormatError};
use crate::checksum::Crc32;

/// The first bytes of a stream.
pub(super) const MAGIC: [u8; 6] = [0xfd, b'7', b'z', b'X', b'Z', 0];

/// The last bytes of a stream.
pub(super) const FOOTER_MAGIC: [u8; 2] = *b"YZ";

/// The size of the stream header and of the footer.
pub(super) const STREAM_HEADER_SIZE: usize = 12;

/// The largest number: 63 bits, in 9 bytes of 7 bits.
const MAX_NUMBER: u64 = u64::MAX >> 1;

/// The largest size of a block without its padding.
pub(super) const MAX_UNPADDED: u64 = MAX_NUMBER & !3;

/// Filter IDs from here on are reserved by the format.
const FIRST_RESERVED_ID: u64 = 1 << 62;

/// The ID of the LZMA2 filter.
const LZMA2: u64 = 0x21;

/// The ID of the Delta filter.
const DELTA: u64 = 0x03;

/// A number whose bytes come one after the other: 7 bits each, the lowest
/// first, and the high bit set in all but the last.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Number {
    value: u64,
    bits: u32,
}

impl Number {
    /// Adds a byte. The result is the number when this byte ends it, and
    /// `Err` if it is longer than 9 bytes or than it needs to be.
    pub(super) fn push(&mut self, byte: u8) -> Result<Option<u64>, ()> {
        self.value |= u64::from(byte & 0x7f) << self.bits;
        self.bits += 7;
        if byte & 0x80 == 0 {
            return match byte {
                0 if self.bits > 7 => Err(()),
                _ => Ok(Some(self.value)),
            };
        }
        if self.bits == 63 { Err(()) } else { Ok(None) }
    }

    /// Takes a number from the front of `bytes`.
    fn take(bytes: &mut &[u8]) -> Result<u64, FormatError> {
        let mut number = Self::default();
        while let Some((&byte, rest)) = bytes.split_first() {
            *bytes = rest;
            match number.push(byte) {
                Ok(None) => {}
                Ok(Some(value)) => return Ok(value),
                Err(()) => break,
            }
        }
        Err(FormatError::InvalidBlockHeader)
    }
}

/// Compares the CRC-32 stored in a header with that of its contents.
pub(super) fn check_crc(stored: [u8; 4], actual: u32) -> Result<(), FormatError> {
    let expected = u32::from_le_bytes(stored);
    if expected == actual {
        Ok(())
    } else {
        Err(FormatError::HeaderChecksumMismatch { expected, actual })
    }
}

/// Reads the stream flags, which name the integrity check of the blocks.
fn stream_flags(flags: [u8; 2]) -> Result<Check, FormatError> {
    match flags {
        [0, id @ 0..0x10] => Check::from_id(id).ok_or(FormatError::UnsupportedCheck(id)),
        _ => Err(FormatError::ReservedFlags),
    }
}

/// Reads a stream header.
pub(super) fn stream_header(header: &[u8]) -> Result<Check, FormatError> {
    let Some((&MAGIC, &[f0, f1, c0, c1, c2, c3])) = header.split_first_chunk() else {
        return Err(FormatError::NotXz);
    };
    check_crc([c0, c1, c2, c3], Crc32::checksum(&[f0, f1]))?;
    stream_flags([f0, f1])
}

/// Checks the footer of a stream with this integrity check and size of the
/// index.
pub(super) fn stream_footer(footer: &[u8], check: Check, index: u64) -> Result<(), FormatError> {
    let &[c0, c1, c2, c3, ref fields @ .., m0, m1] = footer else {
        return Err(FormatError::InvalidFooter);
    };
    let &[s0, s1, s2, s3, f0, f1] = fields else {
        return Err(FormatError::InvalidFooter);
    };
    if [m0, m1] != FOOTER_MAGIC {
        return Err(FormatError::InvalidFooter);
    }
    check_crc([c0, c1, c2, c3], Crc32::checksum(fields))?;
    let size = (u64::from(u32::from_le_bytes([s0, s1, s2, s3])) + 1) * 4;
    if size != index || stream_flags([f0, f1]) != Ok(check) {
        return Err(FormatError::InvalidFooter);
    }
    Ok(())
}

/// The header of a block.
#[derive(Clone, Debug)]
pub(super) struct BlockHeader {
    /// The sizes of the compressed data and of the output, if the header
    /// has them.
    pub(super) packed: Option<u64>,
    pub(super) size: Option<u64>,
    /// The dictionary size.
    pub(super) dictionary: u32,
    /// The filters besides LZMA2.
    pub(super) filters: Chain,
}

impl BlockHeader {
    /// The size of the header that starts with this byte, which is not 0
    /// (that is the start of the index).
    pub(super) fn len(first: u8) -> usize {
        (usize::from(first) + 1) * 4
    }

    /// Reads a whole header of a block that ends with `check`.
    pub(super) fn parse(header: &[u8], check: Check) -> Result<Self, FormatError> {
        let Some((contents, &crc)) = header.split_last_chunk() else {
            return Err(FormatError::InvalidBlockHeader);
        };
        check_crc(crc, Crc32::checksum(contents))?;
        let &[_, flags, ref fields @ ..] = contents else {
            return Err(FormatError::InvalidBlockHeader);
        };
        if flags & 0x3c != 0 {
            return Err(FormatError::ReservedFlags);
        }
        let mut fields = fields;
        let mut size = |bit| match flags & bit {
            0 => Ok(None),
            _ => Number::take(&mut fields).map(Some),
        };
        let (packed, size) = (size(0x40)?, size(0x80)?);
        if let Some(packed) = packed {
            let around = (header.len() + check.size()) as u64;
            if packed == 0 || packed > MAX_UNPADDED - around {
                return Err(FormatError::InvalidBlockHeader);
            }
        }
        let mut filters = Chain::default();
        for _ in 0..flags & 3 {
            filters.push(filter(&mut fields)?);
        }
        let dictionary = lzma2(&mut fields)?;
        if fields.iter().any(|&byte| byte != 0) {
            return Err(FormatError::InvalidBlockHeader);
        }
        Ok(Self {
            packed,
            size,
            dictionary,
            filters,
        })
    }
}

/// Takes the ID and the properties of a filter.
fn filter_fields<'a>(fields: &mut &'a [u8]) -> Result<(u64, &'a [u8]), FormatError> {
    let id = Number::take(fields)?;
    if id >= FIRST_RESERVED_ID {
        return Err(FormatError::InvalidBlockHeader);
    }
    let size = usize::try_from(Number::take(fields)?);
    let Some((properties, rest)) = size.ok().and_then(|size| fields.split_at_checked(size)) else {
        return Err(FormatError::InvalidBlockHeader);
    };
    *fields = rest;
    Ok((id, properties))
}

/// Takes a filter that is not the last one.
fn filter(fields: &mut &[u8]) -> Result<Filter, FormatError> {
    let (id, properties) = filter_fields(fields)?;
    if id == LZMA2 {
        return Err(FormatError::InvalidFilters);
    }
    if id == DELTA {
        return match *properties {
            [distance] => Ok(Filter::delta(distance)),
            _ => Err(FormatError::InvalidFilters),
        };
    }
    let bcj = Bcj::from_id(id).ok_or(FormatError::UnsupportedFilter(id))?;
    let start = match *properties {
        [] => 0,
        [s0, s1, s2, s3] => u32::from_le_bytes([s0, s1, s2, s3]),
        _ => return Err(FormatError::InvalidFilters),
    };
    if !start.is_multiple_of(bcj.alignment()) {
        return Err(FormatError::InvalidFilters);
    }
    Ok(Filter::bcj(bcj, start))
}

/// Takes the last filter, which must be LZMA2; returns its dictionary size.
fn lzma2(fields: &mut &[u8]) -> Result<u32, FormatError> {
    let (id, properties) = filter_fields(fields)?;
    if id != LZMA2 {
        return Err(match id {
            DELTA => FormatError::InvalidFilters,
            _ if Bcj::from_id(id).is_some() => FormatError::InvalidFilters,
            _ => FormatError::UnsupportedFilter(id),
        });
    }
    match *properties {
        [40] => Ok(u32::MAX),
        [bits @ 0..40] => Ok((2 | u32::from(bits) & 1) << (bits / 2 + 11)),
        _ => Err(FormatError::InvalidFilters),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(mut bytes: &[u8]) -> Result<u64, FormatError> {
        let number = Number::take(&mut bytes)?;
        assert!(bytes.is_empty());
        Ok(number)
    }

    #[test]
    fn numbers_have_one_form_of_at_most_nine_bytes() {
        assert_eq!(number(&[0]), Ok(0));
        assert_eq!(number(&[0x7f]), Ok(127));
        assert_eq!(number(&[0x80, 0x01]), Ok(128));
        assert_eq!(number(&[0xe5, 0x8e, 0x26]), Ok(624_485));
        let mut largest = [0xff; 9];
        largest[8] = 0x7f;
        assert_eq!(number(&largest), Ok(MAX_NUMBER));
        for bytes in [
            &[][..],
            &[0x80],
            &[0x80, 0x00],
            &[0xff, 0x80, 0x00],
            &[0xff; 9],
            &[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01],
        ] {
            assert_eq!(number(bytes), Err(FormatError::InvalidBlockHeader));
        }
    }
}
