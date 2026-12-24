//! The index of a stream: a record of the sizes of each block.
//!
//! The decoders do not need it to decode, but the format promises that it
//! is right, so they compare it with the blocks. Its length is up to the
//! stream, so the records are not stored: two running summaries, one of the
//! blocks and one of the records, must turn out equal.

use super::FormatError;
use super::header::{MAX_UNPADDED, Number, check_crc};
use crate::checksum::{Crc32, Sha256};

/// The number, order and sizes of blocks. The hash covers all of that; it is
/// a cryptographic one because no weaker sum tells lists apart that somebody
/// made to look alike.
#[derive(Clone, Debug, Default)]
struct Summary {
    blocks: u64,
    hash: Sha256,
}

impl Summary {
    fn add(&mut self, unpadded: u64, size: u64) {
        self.blocks += 1;
        self.hash.update(&unpadded.to_le_bytes());
        self.hash.update(&size.to_le_bytes());
    }
}

/// What the next number of the index is.
#[derive(Clone, Copy, Debug, Default)]
enum Field {
    #[default]
    Count,
    /// The size of a block without its padding.
    Unpadded,
    /// The size of its output; the other size comes with it.
    Size(u64),
}

/// The blocks of a stream, and the index that lists them as it is read.
#[derive(Clone, Debug, Default)]
pub(super) struct Index {
    found: Summary,
    listed: Summary,
    field: Field,
    number: Number,
    /// The bytes read so far.
    len: u64,
    crc: Crc32,
}

impl Index {
    /// Adds a block of the stream.
    pub(super) fn add_block(&mut self, unpadded: u64, size: u64) {
        self.found.add(unpadded, size);
    }

    /// Starts to read the index behind its first byte, a zero in the place
    /// of a block header.
    pub(super) fn start(&mut self) {
        self.crc.update(&[0]);
        self.len = 1;
    }

    /// Reads records from the front of `input` and moves past them. Returns
    /// whether that was the last one: the padding and the CRC-32 follow.
    pub(super) fn read(&mut self, input: &mut &[u8]) -> Result<bool, FormatError> {
        let before = *input;
        let mut done = false;
        while !done && let Some((&byte, rest)) = input.split_first() {
            *input = rest;
            let number = self.number.push(byte);
            if let Some(number) = number.map_err(|()| FormatError::InvalidIndex)? {
                self.number = Number::default();
                done = self.add_number(number)?;
            }
        }
        let read = &before[..before.len() - input.len()];
        self.crc.update(read);
        self.len += read.len() as u64;
        Ok(done)
    }

    fn add_number(&mut self, number: u64) -> Result<bool, FormatError> {
        match self.field {
            // The count comes first, so a wrong one does not cost the time
            // to read that many records.
            Field::Count if number != self.found.blocks => return Err(FormatError::IndexMismatch),
            Field::Count => self.field = Field::Unpadded,
            Field::Unpadded if !(5..=MAX_UNPADDED).contains(&number) => {
                return Err(FormatError::InvalidIndex);
            }
            Field::Unpadded => {
                self.field = Field::Size(number);
                return Ok(false);
            }
            Field::Size(unpadded) => {
                self.listed.add(unpadded, number);
                self.field = Field::Unpadded;
            }
        }
        Ok(self.listed.blocks == self.found.blocks)
    }

    /// The size of the padding and the CRC-32 that end the index.
    pub(super) fn end_len(&self) -> usize {
        padding(self.len) + 4
    }

    /// Reads the end of the index, of that size. Returns the size of the
    /// whole index.
    pub(super) fn end(&mut self, end: &[u8]) -> Result<u64, FormatError> {
        let Some((padding, &crc)) = end.split_last_chunk() else {
            return Err(FormatError::InvalidIndex);
        };
        self.crc.update(padding);
        check_crc(crc, self.crc.value())?;
        if padding.iter().any(|&byte| byte != 0) {
            return Err(FormatError::InvalidIndex);
        }
        if self.listed.hash.value() != self.found.hash.value() {
            return Err(FormatError::IndexMismatch);
        }
        Ok(self.len + end.len() as u64)
    }
}

/// How many bytes pad a part of the stream to a multiple of four.
pub(super) fn padding(len: u64) -> usize {
    (len.wrapping_neg() % 4) as usize
}
