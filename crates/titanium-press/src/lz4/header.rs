//! The headers of LZ4 frames and of skippable frames.

use alloc::vec::Vec;

use super::{BlockSize, FormatError};
use crate::checksum::Xxh32;
use crate::deflate::DecodeError;

/// The magic number of an LZ4 frame, as it is stored.
pub(super) const MAGIC: [u8; 4] = 0x184D_2204u32.to_le_bytes();
/// The first of the 16 magic numbers of skippable frames.
const SKIPPABLE: [u8; 4] = 0x184D_2A50u32.to_le_bytes();
/// The longest header: magic number, FLG, BD, content size, dictionary
/// identifier and header checksum.
const MAX_LEN: usize = 4 + 2 + 8 + 4 + 1;

/// The FLG byte: the version of the format (bits 6 and 7) and flags.
const VERSION: u8 = 0b0100_0000;
const VERSION_MASK: u8 = 0b1100_0000;
const INDEPENDENT_BLOCKS: u8 = 1 << 5;
const BLOCK_CHECKSUMS: u8 = 1 << 4;
const CONTENT_SIZE: u8 = 1 << 3;
const CONTENT_CHECKSUM: u8 = 1 << 2;
const FLG_RESERVED: u8 = 1 << 1;
const DICTIONARY_ID: u8 = 1;
/// The bits of the BD byte that have to be zero.
const BD_RESERVED: u8 = 0b1000_1111;

/// The header of an LZ4 frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Header {
    /// The most bytes that a block decodes to.
    pub block_size: BlockSize,
    /// Matches may reach into earlier blocks.
    pub linked_blocks: bool,
    /// Every block has a checksum of its stored bytes.
    pub block_checksums: bool,
    /// The frame ends with a checksum of the decoded data.
    pub content_checksum: bool,
    /// The size of the decoded data, if the frame stores it.
    pub content_size: Option<u64>,
}

impl Header {
    /// Appends the header with its magic number and checksum.
    pub(super) fn write(&self, output: &mut Vec<u8>) {
        output.extend_from_slice(&MAGIC);
        let start = output.len();
        let flag = |set: bool, bit: u8| if set { bit } else { 0 };
        output.push(
            VERSION
                | flag(!self.linked_blocks, INDEPENDENT_BLOCKS)
                | flag(self.block_checksums, BLOCK_CHECKSUMS)
                | flag(self.content_size.is_some(), CONTENT_SIZE)
                | flag(self.content_checksum, CONTENT_CHECKSUM),
        );
        output.push(self.block_size.code() << 4);
        if let Some(size) = self.content_size {
            output.extend_from_slice(&size.to_le_bytes());
        }
        output.push(checksum(&output[start..]));
    }
}

/// The checksum of a frame descriptor, from its FLG byte on.
fn checksum(descriptor: &[u8]) -> u8 {
    (Xxh32::checksum(descriptor) >> 8) as u8
}

/// A header that has been read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Start {
    /// Of an LZ4 frame.
    Frame(Header),
    /// Of a skippable frame with so many bytes of data.
    Skippable(u32),
}

/// Reads the header of a frame in pieces of any size.
#[derive(Clone, Debug)]
pub(super) struct HeaderParser {
    bytes: [u8; MAX_LEN],
    have: usize,
}

impl HeaderParser {
    pub(super) const fn new() -> Self {
        Self {
            bytes: [0; MAX_LEN],
            have: 0,
        }
    }

    /// Reads on from `input[*ip..]`. Returns the header once it is
    /// complete, and `None` if it needs more input. If the input is no
    /// frame, the error is `other`.
    ///
    /// Every byte is checked when it arrives, so the first wrong one gives
    /// the error, however the input is split.
    pub(super) fn feed(
        &mut self,
        input: &[u8],
        ip: &mut usize,
        other: DecodeError,
    ) -> Result<Option<Start>, DecodeError> {
        while let Some(&byte) = input.get(*ip) {
            let at = self.have;
            self.bytes[at] = byte;
            self.have += 1;
            *ip += 1;
            let skippable = self.bytes[0] != MAGIC[0];
            if at < 4 {
                let expected = match (skippable, at) {
                    (true, 0) => SKIPPABLE[0] | (byte & 0x0F),
                    (true, _) => SKIPPABLE[at],
                    (false, _) => MAGIC[at],
                };
                if byte != expected {
                    return Err(other);
                }
            } else if skippable {
                if self.have == 8 {
                    return Ok(Some(Start::Skippable(self.word(4))));
                }
            } else if let Some(header) = self.descriptor(at)? {
                return Ok(Some(Start::Frame(header)));
            }
        }
        Ok(None)
    }

    /// The little-endian 32-bit word at `at`.
    fn word(&self, at: usize) -> u32 {
        let mut word = [0; 4];
        word.copy_from_slice(&self.bytes[at..at + 4]);
        u32::from_le_bytes(word)
    }

    /// Checks the byte at `at` of the descriptor of an LZ4 frame, which has
    /// just been read. Returns the header after the last one.
    fn descriptor(&self, at: usize) -> Result<Option<Header>, DecodeError> {
        let (flg, bd) = (self.bytes[4], self.bytes[5]);
        if at == 4 {
            if flg & VERSION_MASK != VERSION {
                return Err(FormatError::UnsupportedVersion.into());
            }
            if flg & FLG_RESERVED != 0 {
                return Err(FormatError::ReservedBits.into());
            }
            return Ok(None);
        }
        if at == 5 && bd & BD_RESERVED != 0 {
            return Err(FormatError::ReservedBits.into());
        }
        let block_size = BlockSize::from_code(bd >> 4).ok_or(FormatError::InvalidBlockSize)?;
        let sized = flg & CONTENT_SIZE != 0;
        let dictionary = flg & DICTIONARY_ID != 0;
        let end = 6 + if sized { 8 } else { 0 } + if dictionary { 4 } else { 0 };
        if at < end {
            return Ok(None);
        }
        let (expected, actual) = (self.bytes[end], checksum(&self.bytes[4..end]));
        if expected != actual {
            return Err(FormatError::HeaderChecksumMismatch { expected, actual }.into());
        }
        if dictionary {
            let id = self.word(end - 4);
            return Err(DecodeError::DictionaryRequired { id });
        }
        let size = || u64::from(self.word(10)) << 32 | u64::from(self.word(6));
        Ok(Some(Header {
            block_size,
            linked_blocks: flg & INDEPENDENT_BLOCKS == 0,
            block_checksums: flg & BLOCK_CHECKSUMS != 0,
            content_checksum: flg & CONTENT_CHECKSUM != 0,
            content_size: sized.then(size),
        }))
    }
}
