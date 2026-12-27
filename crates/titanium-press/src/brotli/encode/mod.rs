//! The Brotli encoder.
//!
//! The input is divided into segments of the same length. For each of them
//! a parse makes [`command::Command`]s: levels 0 to 9 with [`finder`],
//! levels 10 and 11 with [`optimal`]. The [`writer`] puts them into one
//! meta-block. [`segment`] does both, and it can start with any segment.
//!
//! Some segments in a row are a stripe. No copy goes back over the start of
//! a stripe, so that a decoder can start there as well
//! ([`marker`](super::marker)).

mod command;
mod finder;
mod level;
mod optimal;
#[cfg(feature = "std")]
mod parallel;
mod parse;
mod segment;
#[cfg(test)]
pub(super) mod tests;
mod words;
mod writer;

use crate::dictionary::PreparedDictionary;
use alloc::vec::Vec;
use segment::Context;

#[cfg(all(test, feature = "std"))]
pub(super) use command::Command;
pub use level::Level;
#[cfg(feature = "std")]
pub use parallel::compress_parallel;
#[cfg(feature = "std")]
pub(crate) use parallel::compress_prefixed;
pub(super) use segment::{Coder, Layout};

/// Space for the transport header, raw segments and their framing.
pub(crate) fn prefixed_bound(level: Level, len: usize) -> usize {
    let size = Layout::for_dcb(level).segment;
    len.saturating_add(36).saturating_add(
        len.div_ceil(size)
            .max(1)
            .saturating_mul(segment::SEGMENT_OVERHEAD),
    )
}

/// A streaming Brotli encoder.
///
/// [`Encoder::write`] takes input in pieces of any size and appends the
/// compressed bytes completed so far. The output depends only on the input
/// and the level, never on how the input is split between calls, unless
/// [`Encoder::flush`] is called. [`Encoder::finish`] ends the stream.
///
/// ```
/// use titanium_press::brotli::{Encoder, Level, compress};
///
/// let mut out = Vec::new();
/// let mut encoder = Encoder::new(Level::DEFAULT);
/// encoder.write(b"hello, ", &mut out);
/// encoder.write(b"hello, hello", &mut out);
/// assert_eq!(encoder.total_in(), 19);
/// encoder.finish(&mut out);
/// assert_eq!(out, compress(b"hello, hello, hello", Level::DEFAULT));
/// ```
///
/// # Stripes
///
/// Long input is divided into stripes of 16 to 64 MiB, as the table of
/// [`Level`] shows. The copies in a stripe never go back over its start,
/// which makes the output about 0.1% larger, and between two stripes the
/// stream has 21 bytes of metadata that tell where they are. Decoders skip
/// that, but with the feature `std` [`decompress_parallel`] can decode the
/// stripes at the same time. Input that fits into one stripe has none of
/// this, unless there is a [`flush`](Self::flush) at the end of the stripe.
///
/// [`decompress_parallel`]: super#threads
pub struct Encoder {
    coder: Coder,
    /// Whether the header of the stream is written.
    started: bool,
    /// The input that is not written yet, and the window in front of it.
    buffer: Vec<u8>,
    /// Where the input that is not written starts in the buffer.
    start: usize,
    /// The length of the input that is written.
    position: u64,
}

// Check even in no_std builds where dictionary handles use Rc.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Encoder>();
};

impl core::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Encoder")
            .field("total_in", &self.total_in())
            .finish_non_exhaustive()
    }
}

impl Encoder {
    /// An encoder at `level`.
    #[must_use]
    pub fn new(level: Level) -> Self {
        Self::with_coder(Coder::new(level))
    }

    pub(crate) fn for_dcb(level: Level) -> Self {
        Self::with_coder(Coder::with_layout(level, Layout::for_dcb(level)))
    }

    #[cfg(feature = "tokio")]
    pub(crate) fn recycle(mut self) -> Vec<u8> {
        self.buffer.clear();
        self.buffer
    }

    #[cfg(feature = "tokio")]
    pub(crate) fn reuse(&mut self, buffer: Vec<u8>) {
        debug_assert!(self.buffer.is_empty() && buffer.is_empty());
        self.buffer = buffer;
    }

    const fn with_coder(coder: Coder) -> Self {
        Self {
            coder,
            started: false,
            buffer: Vec::new(),
            start: 0,
            position: 0,
        }
    }

    /// Compresses `input`, appending the compressed bytes completed so far
    /// to `output`. Some input stays buffered until a later call.
    pub fn write(&mut self, input: &[u8], output: &mut Vec<u8>) {
        self.write_checked(input, output, None, &|| false);
    }

    /// A canceled encoder can only be dropped or recycled.
    pub(crate) fn write_checked(
        &mut self,
        mut input: &[u8],
        output: &mut Vec<u8>,
        prefix: Option<&PreparedDictionary>,
        cancel: &dyn Fn() -> bool,
    ) -> bool {
        while !input.is_empty() {
            if cancel() {
                return false;
            }
            if self.room() == 0 {
                // More input follows this segment.
                self.begin(None, output, prefix);
                if !self.segment(false, output, Context { prefix, cancel }) {
                    return false;
                }
            }
            let (now, rest) = input.split_at(self.room().min(input.len()));
            self.drop_old();
            self.buffer.extend_from_slice(now);
            input = rest;
        }
        true
    }

    /// Emits all input so far, so that `output` ends on a byte boundary and
    /// a decoder can decode all of it. Compression continues with the same
    /// window.
    pub fn flush(&mut self, output: &mut Vec<u8>) {
        self.flush_with_prefix(output, None);
    }

    pub(crate) fn flush_with_prefix(
        &mut self,
        output: &mut Vec<u8>,
        prefix: Option<&PreparedDictionary>,
    ) {
        self.begin(None, output, prefix);
        if self.pending() > 0 {
            self.segment(
                false,
                output,
                Context {
                    prefix,
                    cancel: &|| false,
                },
            );
        }
        self.coder.flush(output);
    }

    /// Emits the rest of the input and ends the stream.
    pub fn finish(mut self, output: &mut Vec<u8>) {
        self.finish_checked(output, None, &|| false);
    }

    pub(crate) fn finish_checked(
        &mut self,
        output: &mut Vec<u8>,
        prefix: Option<&PreparedDictionary>,
        cancel: &dyn Fn() -> bool,
    ) -> bool {
        if cancel() {
            return false;
        }
        // If nothing is written yet, this is all input.
        self.begin(Some(self.pending()), output, prefix);
        if self.pending() > 0 {
            return self.segment(true, output, Context { prefix, cancel });
        }
        self.coder.finish(&self.buffer, self.position, output);
        true
    }

    /// The number of input bytes written so far.
    #[must_use]
    pub const fn total_in(&self) -> u64 {
        self.position + self.pending() as u64
    }

    /// The length of the input that is not written yet.
    const fn pending(&self) -> usize {
        self.buffer.len() - self.start
    }

    /// The bytes that the segment still takes. After a flush it is shorter,
    /// so that all others start at multiples of their length.
    const fn room(&self) -> usize {
        let len = self.coder.layout().segment;
        let before = (self.position % len as u64) as usize;
        len - before - self.pending()
    }

    /// Writes the header of a stream of `len` bytes, if that is known,
    /// unless it is written.
    fn begin(
        &mut self,
        len: Option<usize>,
        output: &mut Vec<u8>,
        prefix: Option<&PreparedDictionary>,
    ) {
        if !self.started {
            if let Some(dictionary) = prefix {
                dictionary.write_header(crate::Format::Dcb, output);
            }
            self.coder.start(len, output);
            self.started = true;
        }
    }

    /// Writes the input that is not written yet.
    fn segment(&mut self, last: bool, output: &mut Vec<u8>, context: Context<'_>) -> bool {
        let range = self.start..self.buffer.len();
        if !self
            .coder
            .segment(&self.buffer, range, self.position, last, output, context)
        {
            return false;
        }
        self.position += self.pending() as u64;
        self.start = self.buffer.len();
        true
    }

    /// Drops the input behind the window, once there is so much of it that
    /// moving the window is worth the time.
    fn drop_old(&mut self) {
        let layout = self.coder.layout();
        let window = layout.window();
        let old = self.start.saturating_sub(window);
        if old >= window.max(layout.segment) {
            self.buffer.drain(..old);
            self.start -= old;
            self.coder.rebase(old);
        }
    }
}

/// Compresses `input` into a Brotli stream in one call.
///
/// The result is the same as one [`Encoder::write`] of `input` followed by
/// [`Encoder::finish`].
///
/// ```
/// use titanium_press::brotli::{DecodeOptions, Level, compress, decompress};
///
/// let input = b"hello, hello ".repeat(100);
/// let stream = compress(&input, Level::DEFAULT);
/// assert!(stream.len() < 40);
/// assert_eq!(decompress(&stream, &DecodeOptions::default()).unwrap(), input);
/// ```
#[must_use]
pub fn compress(input: &[u8], level: Level) -> Vec<u8> {
    compress_with(Coder::new(level), input)
}

/// [`compress`] with a new coder.
pub(super) fn compress_with(mut coder: Coder, input: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    coder.start(Some(input.len()), &mut output);
    if input.is_empty() {
        coder.finish(input, 0, &mut output);
    } else {
        coder.segments(input, 0..input.len(), &mut output, None);
    }
    output
}
