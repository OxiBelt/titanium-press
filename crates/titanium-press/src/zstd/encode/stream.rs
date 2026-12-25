//! The streaming encoder.

use alloc::vec::Vec;
use core::num::NonZeroU64;

use super::frame_limit;
use super::level::{Config, Level};
use super::segment::Segments;
use crate::checksum::Xxh64;

/// The largest frame size with which frames say how long their content is.
/// Until its end, the encoder holds back the output of such a frame.
const MAX_HELD: u64 = 1 << 27;

/// A streaming Zstandard encoder that writes one frame, or a new one after
/// every [`frame_size`](EncoderBuilder::frame_size) bytes of input.
///
/// Input is compressed in blocks of 128 KiB, or less before a
/// [`flush`](Self::flush), and from level 16 on in parts of 1 or 2 MiB at
/// once. If all input fits in one of these, the output is that of
/// [`compress`](super::compress). Otherwise the length of a single frame is
/// not known in time. So the header does not have it, and the blocks may
/// differ, because `compress` makes smaller tables for a short input.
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
    /// The settings of the level, and those for the frame.
    level: Config,
    config: Config,
    /// The most input of a frame, `u64::MAX` without a limit.
    frame_size: u64,
    /// The input of the frame so far.
    frame_in: u64,
    checksum: Option<Xxh64>,
    /// Made with the first block.
    segments: Option<Segments>,
    /// The history of the segment and its input so far. More of the input
    /// before may be there, too.
    buffer: Vec<u8>,
    /// Where the segment starts in the buffer, and in the frame.
    start: usize,
    offset: u64,
    /// Where the input starts that is not in a block yet.
    pending: usize,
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
    /// The blocks of a last frame that is shorter than the others may differ
    /// from those of `compress_with`, as for a single frame.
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
        let level = level.config();
        Encoder {
            level,
            config: level.for_len(longest),
            frame_size,
            frame_in: 0,
            checksum: self.checksum.then(Xxh64::new),
            segments: None,
            buffer: Vec::new(),
            start: 0,
            offset: 0,
            pending: 0,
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
            // A full part waits for more input, because the last block has to
            // say that it is the last.
            let end = self.part_end() + self.config.lookahead();
            if self.buffer.len() >= end {
                self.part(false, output);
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

    /// Emits all input so far, in blocks that may be shorter than others.
    pub fn flush(&mut self, output: &mut Vec<u8>) {
        output.extend(self.tail.take());
        if self.pending < self.buffer.len() {
            self.header(None, output);
        }
        while self.pending < self.buffer.len() {
            self.part(false, output);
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
            let most = self.config.history + self.slack();
            let most = most + self.config.segment + self.config.lookahead();
            let capacity = len.max(2 * self.buffer.capacity()).min(most);
            self.buffer.reserve_exact(capacity - self.buffer.len());
        }
    }

    /// Ends the frame. More input starts the next one.
    fn end_frame(&mut self, output: &mut Vec<u8>) {
        if self.offset == 0 && self.pending == 0 {
            // It is a single part, so a short frame gets small tables.
            self.config = self.level.for_len(self.buffer.len());
        }
        self.header(Some(self.frame_in), output);
        loop {
            self.part(true, output);
            if self.pending == self.buffer.len() {
                break;
            }
        }
        if let Some(checksum) = &mut self.checksum {
            output.extend_from_slice(&(checksum.value() as u32).to_le_bytes());
            *checksum = Xxh64::new();
        }
        self.buffer.clear();
        (self.start, self.offset, self.pending) = (0, 0, 0);
        self.started = false;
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

    /// Up to where the encoder takes the pending input at once.
    fn part_end(&self) -> usize {
        (self.pending + self.config.part()).min(self.start + self.config.segment)
    }

    /// How much more than the history of a segment may stay in the buffer. If
    /// that is long, it should not be moved for every segment.
    fn slack(&self) -> usize {
        if self.config.lookahead() > 0 {
            self.config.history / 4
        } else {
            0
        }
    }

    /// Compresses the first part of the pending input. `whole` says that the
    /// frame ends with the input so far.
    fn part(&mut self, whole: bool, output: &mut Vec<u8>) {
        if self.frame_size > MAX_HELD {
            // The end of the frame is too far away, or not known.
            self.header(None, output);
        }
        let from = self.start.saturating_sub(self.config.history);
        let (data, start) = (&self.buffer[from..], self.start - from);
        let end = self.part_end().min(self.buffer.len());
        let segments = Segments::reuse(&mut self.segments, self.config);
        if self.pending == self.start {
            segments.start(data, start, self.offset, self.offset > 0);
        }
        let output = if self.started { output } else { &mut self.held };
        segments.part(data, [self.pending - from, end - from], whole, output);
        self.pending = end;
        if end == self.start + self.config.segment {
            // The next segment starts here, with the end of this one as its
            // history.
            self.offset += self.config.segment as u64;
            self.start = end;
            let gone = end.saturating_sub(self.config.history);
            if gone > self.slack() {
                self.buffer.drain(..gone);
                self.start -= gone;
                self.pending = self.start;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::segment::tests::{configs, frame, sample};
    use super::*;
    use crate::zstd::{DecodeOptions, decompress};

    /// The blocks of a frame, from the segments on several parts each.
    #[test]
    fn pieces_of_the_input_do_not_change_the_blocks() {
        let input = sample(323_456);
        for config in configs().skip(8).step_by(3) {
            let one = frame(config, &input);
            for lens in [&[323_456][..], &[50_000], &[49_999, 300, 1], &[7000]] {
                let mut encoder = Encoder::new(Level::DEFAULT);
                (encoder.level, encoder.config) = (config, config);
                let (mut out, mut at) = (Vec::new(), 0);
                for len in lens.iter().cycle() {
                    let end = input.len().min(at + len);
                    encoder.write(&input[at..end], &mut out);
                    at = end;
                    if at == input.len() {
                        break;
                    }
                }
                encoder.finish(&mut out);
                // The first header does not have the size.
                assert!(one.ends_with(&out[6..]), "{config:?} {lens:?}");
                assert!(one.len() - out.len() <= 4);
            }
        }
    }

    /// The trees get the last positions before a flush with the next segment
    /// only, and its data do not go back a whole window from these.
    #[test]
    fn a_flush_shortly_before_the_end_of_a_segment() {
        for period in [19_800, 19_999] {
            let input = sample(period).repeat(9);
            for config in configs().filter(|config| config.lookahead() > 0) {
                // The window has to be as large as the blocks. The second
                // segment does not start the positions anew.
                let config = Config {
                    segment: 30_000,
                    window: 17,
                    ..config
                };
                for ends in [
                    [30_000, 30_001],
                    [29_900, 30_100],
                    [29_990, 60_000],
                    [30_000, 160_000],
                ] {
                    let mut encoder = Encoder::new(Level::DEFAULT);
                    (encoder.level, encoder.config) = (config, config);
                    let (mut out, mut at) = (Vec::new(), 0);
                    for end in ends {
                        encoder.write(&input[at..end], &mut out);
                        encoder.flush(&mut out);
                        at = end;
                    }
                    encoder.finish(&mut out);
                    let output = decompress(&out, &DecodeOptions::default());
                    assert!(output.as_deref() == Ok(&input[..at]), "{config:?} {ends:?}");
                }
            }
        }
    }
}
