//! Compressed blocks (RFC 8878 section 3.1.1.3).
//!
//! A block is decoded in two ways. The fast one decodes a sequence and
//! copies at once ([`BlockDecoder::run`]). It needs room for the largest
//! block, and gives up at anything unusual. The other one decodes all
//! sequences first ([`BlockDecoder::sequences`]), which tells the exact size
//! of the block or its first error, and then copies
//! ([`BlockDecoder::finish`]).

use alloc::vec::Vec;

use super::execute::{History, decode_and_execute, execute};
use super::literals::{Code, Header as LiteralsHeader, Kind};
use super::sequences::{FIRST_OFFSETS, Header as SequencesHeader, Sequence, Tables, most};
use crate::deflate::DecodeError;
use crate::zstd::FormatError;

/// Decodes compressed blocks: the memory for that, and what one block
/// leaves for the next one of the frame.
pub(crate) struct BlockDecoder {
    code: Code,
    tables: Tables,
    /// The repeat offsets.
    offsets: [u32; 3],
    /// The literals of the block, unless they are raw.
    literals: Vec<u8>,
    sequences: Vec<Sequence>,
}

/// A block whose literals and tables are decoded.
pub(crate) struct Prepared<'a> {
    /// The literals if they are raw, and what follows them.
    raw: Option<&'a [u8]>,
    /// The number of literals.
    literals: usize,
    /// The number of sequences.
    count: usize,
    /// The bits of the sequences.
    stream: &'a [u8],
}

/// What a dictionary gives to the first block of a frame.
#[derive(Clone)]
pub(crate) struct Start {
    pub(crate) code: Code,
    pub(crate) tables: Tables,
    pub(crate) offsets: [u32; 3],
}

impl BlockDecoder {
    pub(crate) const fn new() -> Self {
        Self {
            code: Code::new(),
            tables: Tables::new(),
            offsets: FIRST_OFFSETS,
            literals: Vec::new(),
            sequences: Vec::new(),
        }
    }

    /// Forgets the earlier blocks, for a new frame.
    pub(crate) fn start(&mut self, start: Option<&Start>) {
        if let Some(start) = start {
            self.code.clone_from(&start.code);
            self.tables.clone_from(&start.tables);
            self.offsets = start.offsets;
        } else {
            self.code.known = false;
            self.tables.clear();
            self.offsets = FIRST_OFFSETS;
        }
    }

    /// The repeat offsets for the next block.
    #[cfg(feature = "std")]
    pub(crate) const fn offsets(&self) -> [u32; 3] {
        self.offsets
    }

    /// Decodes the literals and the tables of `block`, which may decode to
    /// `size_max` bytes at most.
    pub(crate) fn prepare<'a>(
        &mut self,
        block: &'a [u8],
        size_max: usize,
    ) -> Result<Prepared<'a>, FormatError> {
        let header = LiteralsHeader::read(block)?;
        if header.size > size_max {
            return Err(FormatError::BlockTooLarge);
        }
        let (payload, section) = header.split(block)?;
        let raw = if header.kind == Kind::Raw {
            Some(&block[header.len..])
        } else {
            self.code.decode(&header, payload, &mut self.literals)?;
            None
        };

        let sequences = SequencesHeader::read(section)?;
        if sequences.count > most(size_max) {
            return Err(FormatError::BlockTooLarge);
        }
        let mut stream = &section[sequences.len..];
        if sequences.count > 0 {
            stream = &stream[self.tables.read(sequences.modes, stream)?..];
        }
        Ok(Prepared {
            raw,
            literals: header.size,
            count: sequences.count,
            stream,
        })
    }

    /// Writes the block to `out[start..]`, which has room for the largest
    /// block that is allowed and [`SLACK`](super::execute::SLACK). Returns
    /// the end of the block, or `None` if that was not possible: then the
    /// block has to be decoded the other way, which starts over.
    pub(crate) fn run(
        &mut self,
        block: &Prepared<'_>,
        out: &mut [u8],
        start: usize,
        history: History<'_>,
    ) -> Option<usize> {
        if block.count == 0 {
            return None;
        }
        let reader = self.tables.start(block.stream, self.offsets).ok()?;
        let literals = block.raw.unwrap_or(&self.literals);
        let (end, offsets) = decode_and_execute(
            reader,
            block.count,
            literals,
            block.literals,
            out,
            start,
            history,
        )?;
        self.offsets = offsets;
        Some(end)
    }

    /// Decodes the sequences of the block, and returns the number of bytes
    /// that the block decodes to. If the output has room for them,
    /// [`BlockDecoder::finish`] is next.
    pub(crate) fn sequences(
        &mut self,
        block: &Prepared<'_>,
        size_max: usize,
    ) -> Result<usize, FormatError> {
        let size = block.literals;
        if block.count == 0 {
            self.sequences.clear();
            return Ok(size);
        }
        let (literals, matches) = self.tables.decode(
            block.stream,
            block.count,
            &mut self.offsets,
            &mut self.sequences,
        )?;
        if literals > size as u64 {
            return Err(FormatError::LiteralLength);
        }
        if matches > (size_max - size) as u64 {
            return Err(FormatError::BlockTooLarge);
        }
        Ok(size + matches as usize)
    }

    /// Writes the block to `out[start..]`, which has room for its size.
    pub(crate) fn finish(
        &self,
        block: &Prepared<'_>,
        out: &mut [u8],
        start: usize,
        history: History<'_>,
    ) -> Result<(), DecodeError> {
        let literals = block.raw.unwrap_or(&self.literals);
        execute(
            &self.sequences,
            literals,
            block.literals,
            out,
            start,
            history,
        )
    }
}
