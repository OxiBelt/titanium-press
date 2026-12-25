//! The encoding writer.

use alloc::vec::Vec;
use core::fmt;
use std::io::{self, ErrorKind, Write};

use crate::stream::Encode;

/// The most input one write passes to the encoder. It bounds the time of
/// a call and, with what the encoder may hold back and complete (a block, or
/// a frame of Zstandard with a frame size), the output that a call adds to
/// the buffer.
const MAX_WRITE: usize = 32 * 1024;

/// A write first sends the buffered output on if there is at least this
/// much, so that small pieces, such as a header, are not written alone.
const SEND: usize = 8 * 1024;

/// A writer that compresses what is written to it into another writer.
///
/// The end of the stream must be written explicitly, with
/// [`finish`](EncodeWriter::finish) or
/// [`try_finish`](EncodeWriter::try_finish), or in asynchronous code with
/// tokio's `shutdown`. Dropping the writer does not
/// do it: a program that gives up half-way because of an error then leaves
/// a truncated stream, which decoders detect, instead of a valid stream
/// with part of the data.
///
/// Flushing makes all data so far decodable by the receiver and flushes
/// the underlying writer. It costs a few bytes each time, and compression
/// where it is frequent; without new data since the last one, only the
/// underlying writer is flushed.
///
/// Output is buffered, and written on in pieces of about 8 KiB or more, so
/// the underlying writer needs no buffer of its own.
pub struct EncodeWriter<W, E> {
    pub(super) inner: W,
    pub(super) state: Encoding<E>,
}

impl<W: fmt::Debug, E: fmt::Debug> fmt::Debug for EncodeWriter<W, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncodeWriter")
            .field("inner", &self.inner)
            .field("encoder", &self.state.encoder)
            .field("buffered", &self.state.pending().len())
            .finish_non_exhaustive()
    }
}

impl<W, E: Encode> EncodeWriter<W, E> {
    /// A writer that compresses with `encoder` into `inner`.
    pub fn new(inner: W, encoder: E) -> Self {
        Self {
            inner,
            state: Encoding {
                encoder: Some(encoder),
                output: Vec::new(),
                sent: 0,
                unflushed: false,
            },
        }
    }

    /// The underlying writer.
    pub fn get_ref(&self) -> &W {
        &self.inner
    }

    /// The underlying writer. Writing to it corrupts the stream.
    pub fn get_mut(&mut self) -> &mut W {
        &mut self.inner
    }

    /// The underlying writer, without ending the stream: compressed data
    /// that is still buffered is lost. See
    /// [`finish`](EncodeWriter::finish).
    pub fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write, E: Encode> EncodeWriter<W, E> {
    /// Ends the stream and returns the underlying writer, which is not
    /// flushed.
    ///
    /// # Errors
    ///
    /// An error of the underlying writer, which is dropped then; use
    /// [`try_finish`](EncodeWriter::try_finish) to keep it.
    pub fn finish(mut self) -> io::Result<W> {
        self.try_finish()?;
        Ok(self.inner)
    }

    /// Ends the stream and writes all of it to the underlying writer,
    /// which is not flushed. Later writes are errors; calling it again
    /// writes what an earlier call could not, or nothing.
    ///
    /// # Errors
    ///
    /// An error of the underlying writer. The rest of the stream stays
    /// buffered for the next call.
    pub fn try_finish(&mut self) -> io::Result<()> {
        self.state.finish();
        self.send()
    }

    /// Writes the buffered output to the underlying writer.
    fn send(&mut self) -> io::Result<()> {
        while !self.state.pending().is_empty() {
            match self.inner.write(self.state.pending()) {
                Ok(n) => self.state.sent(n)?,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

impl<W: Write, E: Encode> Write for EncodeWriter<W, E> {
    /// Compresses at most 32 KiB of `buf`. After an error nothing of `buf`
    /// has been taken.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.state.must_send() {
            self.send()?;
        }
        self.state.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.state.flush();
        self.send()?;
        self.inner.flush()
    }
}

/// The encoder of an [`EncodeWriter`] and its output that has not been
/// written on.
pub(super) struct Encoding<E> {
    /// `None` once the stream has ended.
    encoder: Option<E>,
    /// Compressed output, of which the first `sent` bytes have been
    /// written on.
    output: Vec<u8>,
    sent: usize,
    /// There is input that no flush followed.
    unflushed: bool,
}

impl<E> Encoding<E> {
    /// The output to write on.
    pub(super) fn pending(&self) -> &[u8] {
        &self.output[self.sent..]
    }

    /// Whether the output must be written on before more input is taken.
    pub(super) fn must_send(&self) -> bool {
        self.pending().len() >= SEND
    }

    /// Drops the first `n` bytes of the output, which were written on.
    pub(super) fn sent(&mut self, n: usize) -> io::Result<()> {
        if n == 0 {
            return Err(ErrorKind::WriteZero.into());
        }
        self.sent += n;
        if self.sent >= self.output.len() {
            self.output.clear();
            self.sent = 0;
        }
        Ok(())
    }
}

impl<E: Encode> Encoding<E> {
    /// Compresses the start of `input`; returns the length taken.
    pub(super) fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        let Some(encoder) = &mut self.encoder else {
            return Err(io::Error::new(
                ErrorKind::BrokenPipe,
                "write after the end of the compressed stream",
            ));
        };
        let input = &input[..input.len().min(MAX_WRITE)];
        if !input.is_empty() {
            // Keep only the unsent rest, less than `SEND`: a sink that
            // never takes all of the output must not make it grow.
            self.output.drain(..self.sent);
            self.sent = 0;
            encoder.write(input, &mut self.output);
            self.unflushed = true;
        }
        Ok(input.len())
    }

    /// Makes all input so far decodable. Doing it again without new input
    /// changes nothing, so an interrupted flush can start over.
    pub(super) fn flush(&mut self) {
        if let Some(encoder) = &mut self.encoder
            && self.unflushed
        {
            encoder.flush(&mut self.output);
            self.unflushed = false;
        }
    }

    /// Ends the stream, once.
    pub(super) fn finish(&mut self) {
        if let Some(encoder) = self.encoder.take() {
            encoder.finish(&mut self.output);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deflate::{Deflater, Level};

    #[test]
    fn the_buffer_is_bounded_if_the_sink_never_takes_all_of_it() {
        let mut state = 1_u32;
        let mut noise = [0; 16 * 1024];
        for level in [Level::NONE, Level::FASTEST, Level::DEFAULT] {
            let mut encoding = Encoding {
                encoder: Some(Deflater::new(level)),
                output: Vec::new(),
                sent: 0,
                unflushed: false,
            };
            let mut total = 0;
            for _ in 0..300 {
                noise.fill_with(|| {
                    state = state.wrapping_mul(0x915f_77f5).wrapping_add(1);
                    (state >> 24) as u8
                });
                assert_eq!(encoding.write(&noise).unwrap(), noise.len());
                // A sink that would block with one byte left.
                let n = encoding.pending().len().saturating_sub(1);
                if n > 0 {
                    encoding.sent(n).unwrap();
                    total += n;
                }
                assert!(encoding.output.len() < 200_000, "{level:?}");
            }
            assert!(total > 4_000_000, "{level:?}");
        }
    }
}
