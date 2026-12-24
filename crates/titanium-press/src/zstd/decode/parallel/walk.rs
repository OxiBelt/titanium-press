//! Goes through the blocks of a frame without decoding them, and makes
//! portions of them for the threads.
//!
//! What a block takes from the ones before it, apart from the output and the
//! repeat offsets, are its tables. The headers of the sections say which
//! block a table comes from, so a thread can start anywhere.

use alloc::vec::Vec;

use crate::zstd::FormatError;
use crate::zstd::decode::literals::{Code, Header as LiteralsHeader, Kind};
use crate::zstd::decode::sequences::{Header as SequencesHeader, Mode, Tables, most};
use crate::zstd::frame::{BLOCK_HEADER, Block, BlockKind};

/// The most blocks of a portion, however little they decode to.
const BLOCKS: usize = 1024;

/// Compressed blocks that the current tables come from.
#[derive(Clone, Copy, Default)]
pub(super) struct Sources<'i> {
    /// The one with the Huffman code.
    code: Option<&'i [u8]>,
    /// Those with the tables for literal lengths, offsets and match lengths.
    tables: [Option<&'i [u8]>; 3],
}

/// A place between two blocks of a frame.
#[derive(Clone, Copy)]
pub(in crate::zstd::decode) struct Walk<'i> {
    input: &'i [u8],
    /// Where the next block starts.
    pub(in crate::zstd::decode) at: usize,
    /// The most bytes of a block and of what it decodes to.
    pub(super) block_max: usize,
    pub(super) sources: Sources<'i>,
    /// The last block is before this place.
    pub(in crate::zstd::decode) ended: bool,
}

/// Blocks in a row, for one thread.
pub(super) struct Blocks<'i> {
    /// The place before them.
    pub(super) start: Walk<'i>,
    /// The headers and the contents.
    pub(super) blocks: Vec<(Block, &'i [u8])>,
}

impl<'i> Walk<'i> {
    /// The place before the first block of a frame, which starts at `at`.
    pub(in crate::zstd::decode) fn new(input: &'i [u8], at: usize, block_max: usize) -> Self {
        Self {
            input,
            at,
            block_max,
            sources: Sources::default(),
            ended: false,
        }
    }

    /// Takes the next blocks, which decode to about `size` bytes, or `None`
    /// if one is malformed.
    pub(super) fn next(&mut self, size: usize) -> Option<Blocks<'i>> {
        let start = *self;
        let mut blocks = Vec::new();
        let mut expected = 0;
        while !self.ended && expected < size && blocks.len() < BLOCKS {
            let (block, content, size) = self.one()?;
            expected += size;
            blocks.push((block, content));
        }
        Some(Blocks { start, blocks })
    }

    /// Takes the next block, and returns it with its content and about how
    /// many bytes it decodes to, or `None` if it is malformed.
    pub(in crate::zstd::decode) fn one(&mut self) -> Option<(Block, &'i [u8], usize)> {
        let (header, rest) = self.input.get(self.at..)?.split_first_chunk()?;
        let block = Block::read(*header, self.block_max).ok()?;
        let content = rest.get(..block.payload())?;
        let expected = match block.kind {
            BlockKind::Raw | BlockKind::Rle => block.size,
            BlockKind::Compressed => self.compressed(content)?,
        };
        self.at += BLOCK_HEADER + block.payload();
        self.ended = block.last;
        Some((block, content, expected))
    }

    /// Notes the tables of a compressed block, and returns about how many
    /// bytes it decodes to.
    fn compressed(&mut self, block: &'i [u8]) -> Option<usize> {
        let literals = LiteralsHeader::read(block).ok()?;
        let (_, section) = literals.split(block).ok()?;
        match literals.kind {
            Kind::Compressed => self.sources.code = Some(block),
            Kind::Treeless => _ = self.sources.code?,
            Kind::Raw | Kind::Rle => {}
        }
        let sequences = SequencesHeader::read(section).ok()?;
        for (mode, source) in sequences.modes.iter().zip(&mut self.sources.tables) {
            match mode {
                Mode::Repeat if sequences.count > 0 => _ = (*source)?,
                Mode::Repeat => {}
                _ => *source = Some(block),
            }
        }
        // A match has about eight bytes.
        let count = sequences.count.min(most(self.block_max));
        Some((literals.size + 8 * count).min(self.block_max))
    }
}

impl Sources<'_> {
    /// Reads the current Huffman code, if there is one.
    pub(in crate::zstd::decode) fn code(&self, code: &mut Code) -> Result<(), FormatError> {
        if let Some(block) = self.code {
            let (payload, _) = LiteralsHeader::read(block)?.split(block)?;
            code.table.read(payload)?;
            code.known = true;
        }
        Ok(())
    }

    /// Reads the current table of number `kind`, if there is one.
    pub(in crate::zstd::decode) fn table(
        &self,
        kind: usize,
        tables: &mut Tables,
    ) -> Result<(), FormatError> {
        if let Some(block) = self.tables[kind] {
            let (_, section) = LiteralsHeader::read(block)?.split(block)?;
            let header = SequencesHeader::read(section)?;
            tables.read_one(kind, header.modes, &section[header.len..])?;
        }
        Ok(())
    }
}
