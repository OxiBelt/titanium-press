//! The bzip2 encoder.
//!
//! It takes the input in tokens for the runs of a byte ([`runs`]) until a
//! block is full. The bytes of the block are sorted by what follows them
//! ([`sort`]), written as places in a list of the byte values ([`symbols`])
//! and coded with two to six Huffman tables ([`codes`]). [`block`] does all
//! this for one block. No block needs another one.

pub(super) mod block;
mod codes;
mod level;
pub(super) mod runs;
mod sort;
mod symbols;
#[cfg(test)]
mod tests;
pub(super) mod writer;

use alloc::vec::Vec;

pub use level::Level;

use super::crc::combine;
use super::{MAGIC, STREAM_END};
use block::Compressor;
use runs::{Block, Runs, share};
use writer::Bits;

/// A streaming bzip2 encoder.
///
/// [`Encoder::write`] takes input in pieces of any size and appends the
/// blocks completed so far. The output depends only on the input and the
/// level, never on how the input is split between calls, unless
/// [`Encoder::flush`] is called. [`Encoder::finish`] ends the stream. At
/// level 9 the encoder takes up to 20 MB of memory, and in proportion less
/// at the others or if the input is shorter than a block.
///
/// ```
/// use titanium_press::bzip2::{Encoder, Level, compress};
///
/// let mut out = Vec::new();
/// let mut encoder = Encoder::new(Level::DEFAULT);
/// encoder.write(b"hello, ", &mut out);
/// encoder.write(b"world", &mut out);
/// assert_eq!(encoder.total_in(), 12);
/// encoder.finish(&mut out);
/// assert_eq!(out[..4], *b"BZh9");
/// assert_eq!(out, compress(b"hello, world", Level::DEFAULT));
/// ```
#[derive(Clone)]
pub struct Encoder {
    level: Level,
    runs: Runs<Block>,
    compressor: Compressor,
    /// The end of the stream that does not fill a byte yet.
    bits: Bits,
    /// The checksum of the blocks so far.
    crc: u32,
    stage: Stage,
    total_in: u64,
}

/// Where the output ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Before the first stream.
    Start,
    /// In a stream.
    Stream,
    /// After a stream.
    End,
}

impl core::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Encoder")
            .field("level", &self.level)
            .field("stage", &self.stage)
            .field("total_in", &self.total_in)
            .finish_non_exhaustive()
    }
}

impl Encoder {
    /// An encoder at `level`.
    #[must_use]
    pub fn new(level: Level) -> Self {
        Self {
            level,
            runs: Runs::new(Block::new(), share(level)),
            compressor: Compressor::new(),
            bits: Bits::new(),
            crc: 0,
            stage: Stage::Start,
            total_in: 0,
        }
    }

    /// Compresses `input`, appending the bytes completed so far to
    /// `output`: those of the blocks that are full.
    pub fn write(&mut self, mut input: &[u8], output: &mut Vec<u8>) {
        self.total_in += input.len() as u64;
        while !input.is_empty() {
            if self.stage != Stage::Stream {
                self.write_header(output);
            }
            let taken = self.runs.feed(input);
            input = &input[taken..];
            if self.runs.is_full() {
                let excess = self.runs.excess();
                self.write_block(output);
                self.runs.restart(share(self.level) - excess);
            }
        }
    }

    /// Emits all input so far.
    ///
    /// A bzip2 stream has no point where a decoder has all input so far but
    /// its end. So this ends the stream, and more input starts another one
    /// behind it, which decoders read as one with the first. That takes 14
    /// bytes, the start of a new block and the compression between the two.
    /// Without input after the last flush, nothing is written.
    pub fn flush(&mut self, output: &mut Vec<u8>) {
        if self.stage == Stage::Stream {
            self.runs.end_run();
            if !self.runs.text.bytes.is_empty() {
                self.write_block(output);
            }
            self.runs.restart(share(self.level));
            self.write_trailer(output);
        }
    }

    /// Ends the stream.
    pub fn finish(mut self, output: &mut Vec<u8>) {
        if self.stage == Stage::Start {
            self.write_header(output);
        }
        self.flush(output);
    }

    /// The number of input bytes written so far.
    #[must_use]
    pub const fn total_in(&self) -> u64 {
        self.total_in
    }

    fn write_header(&mut self, output: &mut Vec<u8>) {
        output.extend_from_slice(&header(self.level));
        self.stage = Stage::Stream;
    }

    /// Compresses the text of the block, which is not empty.
    fn write_block(&mut self, output: &mut Vec<u8>) {
        let text = &mut self.runs.text;
        let crc = text.crc.value();
        self.crc = combine(self.crc, crc);
        self.compressor
            .write(&text.bytes, crc, &mut self.bits, output);
        text.clear();
    }

    fn write_trailer(&mut self, output: &mut Vec<u8>) {
        write_trailer(self.crc, &mut self.bits, output);
        self.crc = 0;
        self.stage = Stage::End;
    }
}

/// The header of a stream.
pub(super) const fn header(level: Level) -> [u8; 4] {
    let [b, z, h] = MAGIC;
    [b, z, h, b'0' + level.get()]
}

/// Ends a stream whose blocks have the checksum `crc` together.
pub(super) fn write_trailer(crc: u32, bits: &mut Bits, output: &mut Vec<u8>) {
    bits.put(output, STREAM_END, 48);
    bits.put(output, crc.into(), 32);
    bits.align(output);
}

/// Compresses `input` into a bzip2 stream in one call.
///
/// ```
/// use titanium_press::bzip2::{Level, compress};
///
/// // The end of a stream without blocks: the digits of the square root of
/// // pi, a checksum of nothing and the rest of the last byte.
/// let stream = compress(b"", Level::DEFAULT);
/// assert_eq!(stream[..4], *b"BZh9");
/// assert_eq!(stream[4..], [0x17, 0x72, 0x45, 0x38, 0x50, 0x90, 0, 0, 0, 0]);
/// ```
#[must_use]
pub fn compress(input: &[u8], level: Level) -> Vec<u8> {
    let mut output = Vec::with_capacity(input.len() / 3 + 64);
    let mut encoder = Encoder::new(level);
    encoder.write(input, &mut output);
    encoder.finish(&mut output);
    output
}
