//! The streaming encoder.

use alloc::vec::Vec;

use super::level::{Config, Level};
use super::segment::Segments;
use crate::checksum::Xxh64;
use crate::zstd::frame::BLOCK_MAX;

/// A streaming Zstandard encoder that writes one frame.
///
/// Input is compressed in blocks of 128 KiB, or less before a
/// [`flush`](Self::flush). If all input fits in one block, the output is that
/// of [`compress`](super::compress); otherwise the header of the frame does
/// not say how long its content is, because that is not known in time.
///
/// ```
/// use titanium_press::zstd::{DecodeOptions, Encoder, Level, decompress};
///
/// let mut frame = Vec::new();
/// let mut encoder = Encoder::builder().checksum(true).build(Level::DEFAULT);
/// encoder.write(b"hello, ", &mut frame);
/// encoder.write(b"world", &mut frame);
/// encoder.finish(&mut frame);
/// let content = decompress(&frame, &DecodeOptions::default())?;
/// assert_eq!(content, b"hello, world");
/// # Ok::<(), titanium_press::deflate::DecodeError>(())
/// ```
#[derive(Clone, Debug)]
pub struct Encoder {
    config: Config,
    checksum: Option<Xxh64>,
    /// Made with the first block.
    segments: Option<Segments>,
    /// The history of the segment and its input so far.
    buffer: Vec<u8>,
    /// Where the segment starts in the buffer.
    start: usize,
    /// Where the input starts that is not in a block yet.
    pending: usize,
    /// The segment is the first one of the frame.
    first: bool,
    total_in: u64,
}

/// The options of a Zstandard [`Encoder`].
///
/// ```
/// use titanium_press::zstd::{Encoder, Level};
///
/// let encoder = Encoder::builder().checksum(true).build(Level::BEST);
/// # let _ = encoder;
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EncoderBuilder {
    checksum: bool,
}

impl EncoderBuilder {
    /// The default options: no checksum.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a checksum of the content, the low half of its XXH64, to the end
    /// of the frame when `enabled`.
    #[must_use]
    pub const fn checksum(mut self, enabled: bool) -> Self {
        self.checksum = enabled;
        self
    }

    /// The encoder at `level` with these options.
    #[must_use]
    pub fn build(&self, level: Level) -> Encoder {
        Encoder {
            config: level.config(),
            checksum: self.checksum.then(Xxh64::new),
            segments: None,
            buffer: Vec::new(),
            start: 0,
            pending: 0,
            first: true,
            total_in: 0,
        }
    }
}

impl Encoder {
    /// An encoder at `level` with the default options (see
    /// [`EncoderBuilder::new`]).
    #[must_use]
    pub fn new(level: Level) -> Self {
        EncoderBuilder::new().build(level)
    }

    /// Sets options before the encoder is made.
    #[must_use]
    pub fn builder() -> EncoderBuilder {
        EncoderBuilder::new()
    }

    /// Compresses `input`, appending the bytes completed so far to
    /// `output`.
    pub fn write(&mut self, mut input: &[u8], output: &mut Vec<u8>) {
        if let Some(checksum) = &mut self.checksum {
            checksum.update(input);
        }
        self.total_in += input.len() as u64;
        while !input.is_empty() {
            // A full block waits for more input, because the last one has to
            // say that it is the last.
            let end = (self.pending + BLOCK_MAX).min(self.start + self.config.segment);
            if self.buffer.len() == end {
                self.block(false, output);
                continue;
            }
            let part;
            (part, input) = input.split_at(input.len().min(end - self.buffer.len()));
            self.reserve(part.len());
            self.buffer.extend_from_slice(part);
        }
    }

    /// Emits all input so far, in a block that may be shorter than others.
    pub fn flush(&mut self, output: &mut Vec<u8>) {
        if self.pending < self.buffer.len() {
            self.block(false, output);
        }
    }

    /// Ends the frame: the last block and the checksum, if there is one.
    pub fn finish(mut self, output: &mut Vec<u8>) {
        self.block(true, output);
        if let Some(checksum) = &self.checksum {
            output.extend_from_slice(&(checksum.value() as u32).to_le_bytes());
        }
    }

    /// The number of input bytes written so far.
    #[must_use]
    pub const fn total_in(&self) -> u64 {
        self.total_in
    }

    /// Makes room for `more` bytes. The buffer grows with the input, up to
    /// the size of a segment and its history.
    fn reserve(&mut self, more: usize) {
        let len = self.buffer.len() + more;
        if len > self.buffer.capacity() {
            let most = self.config.history + self.config.segment;
            let capacity = len.max(2 * self.buffer.capacity()).min(most);
            self.buffer.reserve_exact(capacity - self.buffer.len());
        }
    }

    /// Appends the block with the pending input.
    fn block(&mut self, last: bool, output: &mut Vec<u8>) {
        let mut follows = true;
        let segments = match &mut self.segments {
            Some(segments) => segments,
            none => {
                // The first block. If it is the last one as well, the size of
                // the content is known.
                let size = last.then_some(self.buffer.len());
                if let Some(size) = size {
                    self.config = self.config.for_len(size);
                }
                let size = size.map(|size| size as u64);
                let frame = self.config.frame(size, self.checksum.is_some());
                frame.write_header(output);
                follows = false;
                none.insert(Segments::new(self.config))
            }
        };
        if self.pending == self.start {
            segments.start(&self.buffer, self.start, self.first, follows);
        }
        segments.block(&self.buffer, self.pending, last, output);
        self.pending = self.buffer.len();
        if self.pending == self.start + self.config.segment {
            // The next segment starts here, with the end of this one as its
            // history.
            self.buffer.drain(..self.pending - self.config.history);
            self.start = self.buffer.len();
            self.pending = self.start;
            self.first = false;
        }
    }
}
