//! The streaming encoder.

use alloc::vec::Vec;
use core::num::NonZeroU64;

use super::frame_limit;
use super::level::{Config, Level};
use super::segment::Segments;
use crate::checksum::Xxh64;
use crate::zstd::frame::BLOCK_MAX;

/// The largest frame size with which frames say how long their content is.
/// Until its end, the encoder holds back the output of such a frame.
const MAX_HELD: u64 = 1 << 27;

/// A streaming Zstandard encoder that writes one frame, or a new one after
/// every [`frame_size`](EncoderBuilder::frame_size) bytes of input.
///
/// Input is compressed in blocks of 128 KiB, or less before a
/// [`flush`](Self::flush). If all input fits in one block, the output is that
/// of [`compress`](super::compress). Otherwise the header of a single frame
/// does not say how long its content is, because that is not known in time.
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
    /// The most input of a frame, `u64::MAX` without a limit.
    frame_size: u64,
    /// The input of the frame so far.
    frame_in: u64,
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
    /// The header of the frame is written.
    started: bool,
    /// The blocks of the frame, if its header waits for the length of the
    /// content.
    held: Vec<u8>,
    /// The last byte of the frame before.
    tail: Option<u8>,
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
    frame_size: Option<NonZeroU64>,
}

impl EncoderBuilder {
    /// The default options: no checksum, and one frame.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a checksum of the content, the low half of its XXH64, to the end
    /// of each frame when `enabled`.
    #[must_use]
    pub const fn checksum(mut self, enabled: bool) -> Self {
        self.checksum = enabled;
        self
    }

    /// Starts a new frame after every `size` bytes of input, as
    /// [`EncodeOptions::frame_size`](super::EncodeOptions::frame_size).
    ///
    /// The header of each frame says how long its content is, for decoders
    /// that work on several frames at the same time. So the encoder holds the
    /// output of a frame back until its end, which can take twice the memory
    /// of that output. The headers do without the length after a
    /// [`flush`](Encoder::flush) in the frame, and if `size` is over 128 MiB.
    ///
    /// The last byte of a frame waits for the next one, for a flush or for
    /// the end. Without it, output that ends too early is not taken for a
    /// whole stream. After a flush at the end of a frame it is whole until
    /// more comes out.
    ///
    /// ```
    /// use std::num::NonZeroU64;
    /// use titanium_press::zstd::{Encoder, Level, compress};
    ///
    /// let level = Level::DEFAULT;
    /// let builder = Encoder::builder().frame_size(NonZeroU64::new(5));
    /// let mut frames = Vec::new();
    /// let mut encoder = builder.build(level);
    /// encoder.write(b"hello, world", &mut frames);
    /// encoder.finish(&mut frames);
    /// let expected = [&b"hello"[..], b", wor", b"ld"].map(|part| compress(part, level));
    /// assert_eq!(frames, expected.concat());
    /// ```
    #[must_use]
    pub const fn frame_size(mut self, size: Option<NonZeroU64>) -> Self {
        self.frame_size = size;
        self
    }

    /// The encoder at `level` with these options.
    #[must_use]
    pub fn build(&self, level: Level) -> Encoder {
        let frame_size = frame_limit(self.frame_size);
        let longest = usize::try_from(frame_size).unwrap_or(usize::MAX);
        Encoder {
            config: level.config().for_len(longest),
            frame_size,
            frame_in: 0,
            checksum: self.checksum.then(Xxh64::new),
            segments: None,
            buffer: Vec::new(),
            start: 0,
            pending: 0,
            first: true,
            started: false,
            held: Vec::new(),
            tail: None,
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
        self.total_in += input.len() as u64;
        while !input.is_empty() {
            // A full block waits for more input, because the last one has to
            // say that it is the last.
            let end = (self.pending + BLOCK_MAX).min(self.start + self.config.segment);
            if self.buffer.len() == end {
                self.block(false, output);
                continue;
            }
            let room = (end - self.buffer.len()) as u64;
            let room = room.min(self.frame_size - self.frame_in) as usize;
            let part;
            (part, input) = input.split_at(input.len().min(room));
            self.reserve(part.len());
            self.buffer.extend_from_slice(part);
            if let Some(checksum) = &mut self.checksum {
                checksum.update(part);
            }
            self.frame_in += part.len() as u64;
            if self.frame_in == self.frame_size {
                self.end_frame(output);
                self.tail = output.pop();
            }
        }
    }

    /// Emits all input so far, in a block that may be shorter than others.
    pub fn flush(&mut self, output: &mut Vec<u8>) {
        output.extend(self.tail.take());
        if self.pending < self.buffer.len() {
            self.header(None, output);
            self.block(false, output);
        }
    }

    /// Ends the output: the last block and the checksum, if there is one.
    pub fn finish(mut self, output: &mut Vec<u8>) {
        output.extend(self.tail.take());
        // Without any input, there is an empty frame.
        if self.frame_in > 0 || self.total_in == 0 {
            self.end_frame(output);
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

    /// Ends the frame. More input starts the next one.
    fn end_frame(&mut self, output: &mut Vec<u8>) {
        if self.first && self.pending == 0 {
            // It is a single block, so a short frame gets small tables.
            self.config = self.config.for_len(self.buffer.len());
        }
        self.header(Some(self.frame_in), output);
        self.block(true, output);
        if let Some(checksum) = &mut self.checksum {
            output.extend_from_slice(&(checksum.value() as u32).to_le_bytes());
            *checksum = Xxh64::new();
        }
        self.buffer.clear();
        (self.start, self.pending) = (0, 0);
        (self.first, self.started) = (true, false);
        self.frame_in = 0;
    }

    /// Writes the header of the frame, with the size of the content if that
    /// is known, and the blocks that waited for it. Does nothing if the
    /// header is written.
    fn header(&mut self, size: Option<u64>, output: &mut Vec<u8>) {
        if !self.started {
            if !self.held.is_empty() {
                // With room for the next block, the headers and the checksum,
                // or the output may double for them.
                let pending = self.buffer.len() - self.pending;
                output.reserve(self.held.len() + pending + 32);
            }
            output.extend(self.tail.take());
            let frame = self.config.frame(size, self.checksum.is_some());
            frame.write_header(output);
            output.append(&mut self.held);
            self.started = true;
        }
    }

    /// Compresses the pending input to a block.
    fn block(&mut self, last: bool, output: &mut Vec<u8>) {
        if self.frame_size > MAX_HELD {
            // The end of the frame is too far away, or not known.
            self.header(None, output);
        }
        let segments = Segments::reuse(&mut self.segments, self.config);
        if self.pending == self.start {
            segments.start(&self.buffer, self.start, self.first, !self.first);
        }
        let output = if self.started { output } else { &mut self.held };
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
