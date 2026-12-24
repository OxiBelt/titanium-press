//! The LZ4 frame encoder.
//!
//! The input is cut into segments of 1 MiB. At the start of each one the
//! parser starts over with the last 64 KiB as its history, and no match goes
//! past the end of a segment. So the matches in a segment depend only on
//! the segment and the 64 KiB before it, and encoders that each work on one
//! find the same matches as one that goes through the whole input. A block
//! of 4 MiB is made of several segments, a segment of several smaller
//! blocks. Independent blocks have no history before their start.

mod chain;
mod fast;
mod level;
mod optimal;
pub(super) mod sequence;
#[cfg(test)]
pub(super) mod tests;

use alloc::vec;
use alloc::vec::Vec;

use super::decode::STORED;
use super::{BlockSize, Header};
use crate::checksum::Xxh32;

use fast::Fast;
pub use level::Level;
use optimal::Optimal;
use sequence::{Sequences, bound, put_run};

/// The input after which the parser starts over. `cargo fuzz` builds with
/// `--cfg fuzzing`: then small inputs have several segments, too.
pub(super) const SEGMENT_LEN: usize = if cfg!(fuzzing) { 1 << 14 } else { 1 << 20 };
/// The history that the parser takes up then.
pub(super) const HISTORY_LEN: usize = 1 << 16;

/// How an input is encoded.
///
/// By default, the blocks hold up to 4 MiB and are independent of each other,
/// as those of the `lz4` tool, so any decoder can decode them on several
/// threads. Each block has a checksum. A content checksum can be added, but
/// is off: it goes through all of the data byte after byte, so it limits how
/// fast any number of threads can encode or decode a frame.
///
/// ```
/// use titanium_press::lz4::{EncodeOptions, Level, compress};
///
/// let options = EncodeOptions {
///     content_checksum: true,
///     ..EncodeOptions::from(Level::BEST)
/// };
/// let stream = compress(b"hello hello hello", &options);
/// assert_eq!(stream[..4], [0x04, 0x22, 0x4d, 0x18]);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EncodeOptions {
    /// How hard to search for matches.
    pub level: Level,
    /// The most input in a block (default 4 MiB). Smaller blocks compress a
    /// little worse. A frame whose input fits into a smaller block says so
    /// in its header.
    pub block_size: BlockSize,
    /// Let matches reach into earlier blocks (default `false`). Small blocks
    /// compress much better then, but only decoders that know how can
    /// decode them on several threads.
    pub linked_blocks: bool,
    /// Store a checksum of the bytes of each block (default `true`).
    pub block_checksums: bool,
    /// Store a checksum of all the data at the end (default `false`).
    pub content_checksum: bool,
    /// Store the size of the data in the header (default `true`). Only the
    /// one-shot functions know it: the streaming [`Encoder`] never does.
    pub content_size: bool,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self {
            level: Level::DEFAULT,
            block_size: BlockSize::MiB4,
            linked_blocks: false,
            block_checksums: true,
            content_checksum: false,
            content_size: true,
        }
    }
}

impl From<Level> for EncodeOptions {
    /// The default options at `level`.
    fn from(level: Level) -> Self {
        Self {
            level,
            ..Self::default()
        }
    }
}

impl EncodeOptions {
    /// The header of a frame, for `len` bytes of input if that is known.
    pub(super) fn header(&self, len: Option<u64>) -> Header {
        let mut block_size = self.block_size;
        for smaller in [BlockSize::MiB1, BlockSize::KiB256, BlockSize::KiB64] {
            if len.is_some_and(|len| len <= smaller.bytes() as u64) {
                block_size = block_size.min(smaller);
            }
        }
        Header {
            block_size,
            linked_blocks: self.linked_blocks,
            block_checksums: self.block_checksums,
            content_checksum: self.content_checksum,
            content_size: len.filter(|_| self.content_size),
        }
    }
}

/// A part of the data to parse. The matches in `start..end` may reach back
/// to `window`.
struct Span {
    window: usize,
    start: usize,
    end: usize,
}

/// Finds the matches of a level.
trait Parser {
    /// Forgets all candidates and takes up the history of the span.
    fn restart(&mut self, data: &[u8], span: &Span);

    /// Adds the matches in the span to `sequences`. Since the last restart,
    /// `span.window` is at the same byte, and the spans follow each other.
    fn parse(&mut self, data: &[u8], span: &Span, sequences: &mut Sequences<'_>);
}

/// The parsers of all levels.
#[derive(Clone)]
enum AnyParser {
    Fast(Fast<13>),
    Wide(Fast<16>),
    Optimal(Optimal),
}

impl AnyParser {
    fn new(level: Level) -> Self {
        match level.get() {
            1 => Self::Fast(Fast::new()),
            2 => Self::Wide(Fast::new()),
            level => Self::Optimal(Optimal::new(1 << (level - 2))),
        }
    }

    fn parser(&mut self) -> &mut dyn Parser {
        match self {
            Self::Fast(parser) => parser,
            Self::Wide(parser) => parser,
            Self::Optimal(parser) => parser,
        }
    }
}

/// Encodes one block after another.
#[derive(Clone)]
pub(super) struct BlockEncoder {
    parser: AnyParser,
    linked: bool,
    checksums: bool,
    /// The sequences of the current block are in `sequences[..len]`.
    sequences: Vec<u8>,
    len: usize,
    /// Where the literals after the last match start.
    anchor: usize,
}

impl BlockEncoder {
    pub(super) fn new(options: &EncodeOptions) -> Self {
        Self {
            parser: AnyParser::new(options.level),
            linked: options.linked_blocks,
            checksums: options.block_checksums,
            sequences: Vec::new(),
            len: 0,
            anchor: 0,
        }
    }

    /// Parses `data[start..end]`, which lies in one block and one segment.
    /// These start at `block` and `segment`; the span starts at one of them,
    /// or the span before it ends there.
    pub(super) fn parse(
        &mut self,
        data: &[u8],
        (block, segment): (usize, usize),
        (start, end): (usize, usize),
    ) {
        if start == block {
            self.len = 0;
            self.anchor = block;
        }
        let low = if self.linked { 0 } else { block };
        let span = Span {
            window: low.max(segment.saturating_sub(HISTORY_LEN)),
            start,
            end,
        };
        let parser = self.parser.parser();
        if start == segment || start == block && !self.linked {
            parser.restart(data, &span);
        }
        let room = self.len + bound(end - self.anchor);
        if self.sequences.len() < room {
            if self.len == 0 {
                self.sequences = vec![0; room];
            } else {
                self.sequences.resize(room, 0);
            }
        }
        let mut sequences = Sequences::new(data, self.anchor, &mut self.sequences, self.len);
        parser.parse(data, &span, &mut sequences);
        (self.anchor, self.len) = (sequences.anchor, sequences.len);
    }

    /// Writes the sequences of the segment `data[start..end]`, which is a
    /// part of the block at `block`, as if it was a block of its own. They
    /// are in `bytes`, which grows if it has to, up to the length that this
    /// returns, together with the number of literals after the last match.
    #[cfg(feature = "std")]
    pub(super) fn segment(
        &mut self,
        data: &[u8],
        block: usize,
        (start, end): (usize, usize),
        bytes: &mut Vec<u8>,
    ) -> (usize, usize) {
        core::mem::swap(bytes, &mut self.sequences);
        (self.len, self.anchor) = (0, start);
        self.parse(data, (block, start), (start, end));
        core::mem::swap(bytes, &mut self.sequences);
        (self.len, end - self.anchor)
    }

    /// Ends the block `data[block..end]` and appends it to `output`.
    pub(super) fn finish(&mut self, data: &[u8], block: usize, end: usize, output: &mut Vec<u8>) {
        let literals = &data[self.anchor..end];
        let data = &data[block..end];
        // The sequences that are not needed are not even completed.
        let len = if self.len + literals.len() < data.len() {
            put_run(&mut self.sequences, self.len, literals, 0)
        } else {
            data.len()
        };
        let (bit, bytes) = if len < data.len() {
            (0, &self.sequences[..len])
        } else {
            (STORED, data)
        };
        output.extend_from_slice(&(bytes.len() as u32 | bit).to_le_bytes());
        output.extend_from_slice(bytes);
        if self.checksums {
            output.extend_from_slice(&Xxh32::checksum(bytes).to_le_bytes());
        }
    }

    /// Encodes the blocks of `size` bytes in `data[start..end]`, where
    /// `start` is the start of a block and of a segment.
    pub(super) fn blocks(
        &mut self,
        data: &[u8],
        (start, end): (usize, usize),
        size: usize,
        output: &mut Vec<u8>,
    ) {
        for block in (start..end).step_by(size) {
            let block_end = end.min(block + size);
            let mut at = block;
            while at < block_end {
                let segment = at - (at - start) % SEGMENT_LEN;
                let stop = block_end.min(segment + SEGMENT_LEN);
                self.parse(data, (block, segment), (at, stop));
                at = stop;
            }
            self.finish(data, block, block_end, output);
        }
    }
}

/// Compresses `input` into one LZ4 frame.
///
/// ```
/// use titanium_press::lz4::{DecodeOptions, EncodeOptions, compress, decompress};
///
/// let input = b"hello hello hello hello";
/// let stream = compress(input, &EncodeOptions::default());
/// let data = decompress(&stream, &DecodeOptions::default()).unwrap();
/// assert_eq!(data, input);
/// ```
#[must_use]
pub fn compress(input: &[u8], options: &EncodeOptions) -> Vec<u8> {
    let header = options.header(Some(input.len() as u64));
    let mut output = Vec::with_capacity(input.len() / 2 + 64);
    header.write(&mut output);
    let mut encoder = BlockEncoder::new(options);
    let size = header.block_size.bytes();
    encoder.blocks(input, (0, input.len()), size, &mut output);
    let hash = options.content_checksum.then(|| Xxh32::checksum(input));
    end_frame(hash, &mut output);
    output
}

/// Appends the end mark and the content checksum, if there is one.
pub(super) fn end_frame(hash: Option<u32>, output: &mut Vec<u8>) {
    output.extend_from_slice(&[0; 4]);
    if let Some(hash) = hash {
        output.extend_from_slice(&hash.to_le_bytes());
    }
}

/// A streaming encoder of one LZ4 frame.
///
/// The output is that of [`compress`] without a content size, however the
/// input is split. It comes a block at a time: the length of a block is
/// stored before it. So up to a block of input is buffered.
/// [`flush`](Encoder::flush) ends the block early.
///
/// ```
/// use titanium_press::lz4::{DecodeOptions, Encoder, Level, decompress};
///
/// let mut encoder = Encoder::new(Level::DEFAULT);
/// let mut stream = Vec::new();
/// encoder.write(b"hello, ", &mut stream);
/// encoder.write(b"world", &mut stream);
/// encoder.finish(&mut stream);
/// let data = decompress(&stream, &DecodeOptions::default()).unwrap();
/// assert_eq!(data, b"hello, world");
/// ```
#[derive(Clone)]
pub struct Encoder {
    options: EncodeOptions,
    blocks: BlockEncoder,
    /// The history, then the input of the current block.
    buffer: Vec<u8>,
    /// Where the current segment and block start in the buffer. A block of
    /// several segments counts as one that starts with the first.
    segment: usize,
    block: usize,
    /// The end of the input that has been parsed.
    parsed: usize,
    /// The header has been written.
    started: bool,
    hash: Xxh32,
    total_in: u64,
}

impl core::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Encoder")
            .field("options", &self.options)
            .field("total_in", &self.total_in)
            .finish_non_exhaustive()
    }
}

impl Encoder {
    /// An encoder with the default options at `level`.
    #[must_use]
    pub fn new(level: Level) -> Self {
        Self::with_options(level.into())
    }

    /// An encoder with `options`.
    #[must_use]
    pub fn with_options(options: EncodeOptions) -> Self {
        Self {
            options,
            blocks: BlockEncoder::new(&options),
            buffer: Vec::new(),
            segment: 0,
            block: 0,
            parsed: 0,
            started: false,
            hash: Xxh32::new(),
            total_in: 0,
        }
    }

    /// The number of input bytes written so far.
    #[must_use]
    pub fn total_in(&self) -> u64 {
        self.total_in
    }

    /// Compresses `input`, appending the blocks completed so far to
    /// `output`.
    pub fn write(&mut self, mut input: &[u8], output: &mut Vec<u8>) {
        self.total_in += input.len() as u64;
        if self.options.content_checksum {
            self.hash.update(input);
        }
        while !input.is_empty() {
            let block_end = self.block + self.options.block_size.bytes();
            let stop = block_end.min(self.segment + SEGMENT_LEN);
            let take = input.len().min(stop - self.buffer.len());
            self.make_room(take);
            let (part, rest) = input.split_at(take);
            self.buffer.extend_from_slice(part);
            input = rest;
            if self.buffer.len() == stop {
                self.parse();
                if stop == block_end {
                    self.start(None, output);
                    self.end_block(output);
                }
            }
        }
    }

    /// Makes room for `more` bytes in the buffer. It doubles as vectors do,
    /// but not beyond what it can ever hold.
    fn make_room(&mut self, more: usize) {
        let len = self.buffer.len();
        if self.buffer.capacity() - len >= more {
            return;
        }
        let block_end = self.block + self.options.block_size.bytes();
        let most = if self.options.linked_blocks {
            block_end.max(self.segment + SEGMENT_LEN)
        } else {
            block_end
        };
        let room = (2 * self.buffer.capacity()).min(most).max(len + more);
        self.buffer.reserve_exact(room - len);
    }

    /// Ends the current block, so that a decoder can decode all input so
    /// far.
    ///
    /// Without linked blocks, the data after it cannot refer to the data
    /// before it. With them, the encoder reads the last 64 KiB again, which
    /// takes far longer than to compress a few bytes.
    pub fn flush(&mut self, output: &mut Vec<u8>) {
        self.start(None, output);
        if self.buffer.len() > self.block {
            self.parse();
            self.segment = self.buffer.len();
            self.end_block(output);
        }
    }

    /// Ends the frame, appending the rest of it to `output`.
    pub fn finish(mut self, output: &mut Vec<u8>) {
        self.start(Some(self.total_in), output);
        if self.buffer.len() > self.block {
            self.parse();
            self.end_block(output);
        }
        let hash = self.options.content_checksum.then(|| self.hash.value());
        end_frame(hash, output);
    }

    /// Writes the header if that is still to be done. `len` is the length of
    /// the input if it is known.
    fn start(&mut self, len: Option<u64>, output: &mut Vec<u8>) {
        if !self.started {
            self.started = true;
            let mut header = self.options.header(len);
            header.content_size = None;
            header.write(output);
        }
    }

    /// Parses the input that has not been parsed yet.
    fn parse(&mut self) {
        let end = self.buffer.len();
        if self.parsed < end {
            let starts = (self.block, self.segment);
            self.blocks.parse(&self.buffer, starts, (self.parsed, end));
            self.parsed = end;
        }
        if end == self.segment + SEGMENT_LEN {
            self.segment = end;
        }
    }

    /// Appends the current block to `output` and starts the next one.
    fn end_block(&mut self, output: &mut Vec<u8>) {
        let end = self.buffer.len();
        self.blocks.finish(&self.buffer, self.block, end, output);
        self.block = end;
        // The parser counts from the history before the segment, so that
        // stays as long as the segment.
        if !self.options.linked_blocks {
            self.segment = end;
        }
        if self.segment == end {
            let keep = if self.options.linked_blocks {
                end.min(HISTORY_LEN)
            } else {
                0
            };
            self.buffer.copy_within(end - keep.., 0);
            self.buffer.truncate(keep);
            (self.segment, self.block, self.parsed) = (keep, keep, keep);
        }
    }
}
