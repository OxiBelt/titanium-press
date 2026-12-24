//! The decoding reader.

use core::fmt;
use std::io::{self, BufRead, Read};

use crate::deflate::{DecodeError, Status};
use crate::stream::Decode;

/// A reader of the data that a compressed source decodes to.
///
/// The source is buffered (`BufRead`), so the adapter takes exactly the
/// bytes of the stream from it: what follows the stream stays in the
/// source ([`into_inner`](DecodeReader::into_inner)). Wrap a file or a
/// socket in a `BufReader`.
///
/// Reading returns 0 bytes at the end of the stream; a source that ends
/// earlier is an error. The decoder verifies the checksum of a stream that
/// has one when it reaches the end, and that of a block of an xz stream at
/// the end of the block, so data is only known to be intact once a read has
/// returned 0 bytes. After a gzip member, a Zstandard frame or an xz or
/// bzip2 stream the reader looks for another one and ends where the source
/// ends, unless
/// [`GzipOptions::multi_member`](crate::gzip::GzipOptions::multi_member),
/// [`DecodeOptions::multi_frame`](crate::zstd::DecodeOptions::multi_frame) or
/// `DecodeOptions::multi_stream` ([xz](crate::xz::DecodeOptions::multi_stream),
/// [bzip2](crate::bzip2::DecodeOptions::multi_stream)) is off; bytes that do
/// not start one are then an error. Such a reader asks the source again if it
/// is read after the end, and goes on if the source does.
///
/// The size of the data is not limited unless the decoder has a
/// [`max_output`](crate::deflate::InflateOptions::max_output): set one, or
/// use `take`, for an untrusted source.
pub struct DecodeReader<R, D> {
    pub(super) inner: R,
    pub(super) state: Decoding<D>,
}

impl<R: fmt::Debug, D: fmt::Debug> fmt::Debug for DecodeReader<R, D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodeReader")
            .field("inner", &self.inner)
            .field("decoder", &self.state.decoder)
            .finish_non_exhaustive()
    }
}

impl<R, D: Decode> DecodeReader<R, D> {
    /// A reader that decodes `inner` with `decoder`.
    pub fn new(inner: R, decoder: D) -> Self {
        Self {
            inner,
            state: Decoding {
                decoder,
                holds_output: false,
            },
        }
    }

    /// The decoder, for example for the header of a gzip stream.
    pub fn decoder(&self) -> &D {
        &self.state.decoder
    }

    /// The source.
    pub fn get_ref(&self) -> &R {
        &self.inner
    }

    /// The source. Reading from it takes bytes away from the stream.
    pub fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }

    /// The source, at the first byte that the decoder has not consumed.
    pub fn into_inner(self) -> R {
        self.inner
    }
}

/// The decoder of a [`DecodeReader`] and what a read has to do next.
pub(super) struct Decoding<D> {
    decoder: D,
    /// The last output buffer was filled after the decoder had consumed
    /// all the input it was given: it holds more output, which must not
    /// wait for more input.
    holds_output: bool,
}

/// What a read does next.
pub(super) enum Next {
    /// Call [`Decoding::decode`] with the source's buffer.
    Fill,
    /// Call [`Decoding::decode`] without input.
    Drain,
    /// Return the end of the data.
    End,
}

impl<D: Decode> Decoding<D> {
    pub(super) fn next(&self) -> Next {
        if self.holds_output {
            Next::Drain
        } else if self.decoder.accepts_input() {
            Next::Fill
        } else {
            Next::End
        }
    }

    /// Decodes into `output`, which is not empty, from `input`: the
    /// source's buffer, which is empty at the end of the source, or
    /// `None` to drain the decoder. Returns the input bytes consumed and
    /// the result of the read, or `None` if it has to go on.
    pub(super) fn decode(
        &mut self,
        input: Option<&[u8]>,
        output: &mut [u8],
    ) -> Result<(usize, Option<usize>), DecodeError> {
        let bytes = input.unwrap_or_default();
        let p = self.decoder.decompress(bytes, output)?;
        self.holds_output = p.status == Status::NeedsOutput && p.consumed == bytes.len();
        let at_end = input.is_some_and(<[u8]>::is_empty);
        let read = match p.status {
            _ if p.produced > 0 => Some(p.produced),
            Status::Done if at_end => Some(0),
            Status::NeedsInput if at_end => return Err(DecodeError::Truncated),
            _ => None,
        };
        Ok((p.consumed, read))
    }
}

impl<R: BufRead, D: Decode> Read for DecodeReader<R, D> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let (consumed, read) = match self.state.next() {
                Next::Fill => self.state.decode(Some(self.inner.fill_buf()?), buf)?,
                Next::Drain => self.state.decode(None, buf)?,
                Next::End => return Ok(0),
            };
            self.inner.consume(consumed);
            if let Some(read) = read {
                return Ok(read);
            }
        }
    }
}
