//! The gzip member writer: a header, the DEFLATE stream and a trailer
//! with the CRC-32 and the size of the data (RFC 1952).

use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
#[cfg(feature = "std")]
use core::num::NonZeroUsize;

use crate::checksum::Crc32;
#[cfg(feature = "std")]
use crate::deflate::parallel;
use crate::deflate::{Deflater, Level};

/// The `OS` value of the default header: unknown (RFC 1952 section
/// 2.3.1), so that the output does not depend on the host.
const OS_UNKNOWN: u8 = 255;

const FHCRC: u8 = 1 << 1;
const FNAME: u8 = 1 << 3;
const FCOMMENT: u8 = 1 << 4;

/// A streaming gzip encoder that writes one gzip member.
///
/// The header goes out with the first output; [`Encoder::finish`] ends
/// the DEFLATE stream and appends the CRC-32 and the input size modulo
/// 2^32. [`Encoder::builder`] sets the optional header fields.
///
/// ```
/// use titanium_press::deflate::Level;
/// use titanium_press::gzip::{Encoder, compress};
///
/// let mut out = Vec::new();
/// let mut encoder = Encoder::new(Level::DEFAULT);
/// encoder.write(b"hello, world", &mut out);
/// encoder.finish(&mut out);
/// assert_eq!(out[..3], [0x1f, 0x8b, 0x08]);
/// assert_eq!(out, compress(b"hello, world", Level::DEFAULT));
/// ```
#[derive(Clone, Debug)]
pub struct Encoder {
    deflater: Deflater,
    crc: Crc32,
    /// The header, until it is written.
    header: Option<Vec<u8>>,
}

/// The header fields of a gzip [`Encoder`].
///
/// ```
/// use titanium_press::deflate::Level;
/// use titanium_press::gzip::Encoder;
///
/// let encoder = Encoder::builder()
///     .mtime(1_700_000_000)
///     .os(3)
///     .name(b"notes.txt")?
///     .comment(b"draft")?
///     .header_crc(true)
///     .build(Level::BEST);
/// # let _ = encoder;
/// # Ok::<(), titanium_press::gzip::HeaderFieldError>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EncoderBuilder {
    mtime: u32,
    os: Option<u8>,
    name: Option<Vec<u8>>,
    comment: Option<Vec<u8>>,
    header_crc: bool,
}

/// A gzip file name or comment containing a zero byte, which would end
/// the field early (RFC 1952 section 2.3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeaderFieldError {
    field: &'static str,
    position: usize,
}

impl HeaderFieldError {
    /// The field: `"name"` or `"comment"`.
    #[must_use]
    pub const fn field(&self) -> &'static str {
        self.field
    }

    /// The index of the first zero byte in the field.
    #[must_use]
    pub const fn position(&self) -> usize {
        self.position
    }
}

impl fmt::Display for HeaderFieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "gzip header {} contains a zero byte at index {}",
            self.field, self.position
        )
    }
}

impl core::error::Error for HeaderFieldError {}

fn check_field(field: &'static str, value: &[u8]) -> Result<Vec<u8>, HeaderFieldError> {
    match value.iter().position(|&b| b == 0) {
        Some(position) => Err(HeaderFieldError { field, position }),
        None => Ok(value.to_vec()),
    }
}

impl EncoderBuilder {
    /// Header defaults: no modification time (0), unknown OS (255), no
    /// file name, comment or header CRC.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the modification time `MTIME`, in seconds since the Unix
    /// epoch; 0 means none.
    #[must_use]
    pub const fn mtime(mut self, mtime: u32) -> Self {
        self.mtime = mtime;
        self
    }

    /// Sets the `OS` byte (RFC 1952 section 2.3.1; 3 is Unix).
    #[must_use]
    pub const fn os(mut self, os: u8) -> Self {
        self.os = Some(os);
        self
    }

    /// Sets the original file name `FNAME`, conventionally ISO 8859-1.
    ///
    /// # Errors
    ///
    /// When `name` contains a zero byte.
    pub fn name(mut self, name: &[u8]) -> Result<Self, HeaderFieldError> {
        self.name = Some(check_field("name", name)?);
        Ok(self)
    }

    /// Sets the comment `FCOMMENT`, conventionally ISO 8859-1.
    ///
    /// # Errors
    ///
    /// When `comment` contains a zero byte.
    pub fn comment(mut self, comment: &[u8]) -> Result<Self, HeaderFieldError> {
        self.comment = Some(check_field("comment", comment)?);
        Ok(self)
    }

    /// Adds the header CRC `FHCRC` when `enabled`.
    #[must_use]
    pub const fn header_crc(mut self, enabled: bool) -> Self {
        self.header_crc = enabled;
        self
    }

    /// The encoder at `level` with these header fields.
    #[must_use]
    pub fn build(&self, level: Level) -> Encoder {
        self.build_with(Deflater::new(level), level)
    }

    /// The same with a new or reset `deflater` at `level`.
    fn build_with(&self, deflater: Deflater, level: Level) -> Encoder {
        Encoder {
            deflater,
            crc: Crc32::new(),
            header: Some(self.header(level)),
        }
    }

    /// The header bytes.
    fn header(&self, level: Level) -> Vec<u8> {
        let mut flags = 0;
        if self.header_crc {
            flags |= FHCRC;
        }
        if self.name.is_some() {
            flags |= FNAME;
        }
        if self.comment.is_some() {
            flags |= FCOMMENT;
        }
        // XFL as zlib sets it: 2 for the best compression, 4 for the
        // fastest.
        let xfl = match level.get() {
            9 => 2,
            0 | 1 => 4,
            _ => 0,
        };
        let mut header = vec![0x1f, 0x8b, 8, flags];
        header.extend_from_slice(&self.mtime.to_le_bytes());
        header.push(xfl);
        header.push(self.os.unwrap_or(OS_UNKNOWN));
        for field in [&self.name, &self.comment].into_iter().flatten() {
            header.extend_from_slice(field);
            header.push(0);
        }
        if self.header_crc {
            let crc = Crc32::checksum(&header) as u16;
            header.extend_from_slice(&crc.to_le_bytes());
        }
        header
    }
}

impl Encoder {
    /// An encoder at `level` with the default header (see
    /// [`EncoderBuilder::new`]).
    #[must_use]
    pub fn new(level: Level) -> Self {
        EncoderBuilder::new().build(level)
    }

    /// The same with a new or reset `deflater` at `level`.
    #[cfg(feature = "tokio")]
    pub(crate) fn with_deflater(deflater: Deflater, level: Level) -> Self {
        EncoderBuilder::new().build_with(deflater, level)
    }

    /// The DEFLATE encoder, for another stream.
    #[cfg(feature = "tokio")]
    pub(crate) fn into_deflater(self) -> Deflater {
        self.deflater
    }

    /// A builder for the header fields.
    #[must_use]
    pub fn builder() -> EncoderBuilder {
        EncoderBuilder::new()
    }

    fn write_header(&mut self, output: &mut Vec<u8>) {
        if let Some(header) = self.header.take() {
            output.extend_from_slice(&header);
        }
    }

    /// Compresses `input`, appending the bytes completed so far to
    /// `output`.
    pub fn write(&mut self, input: &[u8], output: &mut Vec<u8>) {
        self.write_header(output);
        self.crc.update(input);
        self.deflater.write(input, output);
    }

    /// Emits all input so far and ends `output` on a byte boundary with a
    /// DEFLATE sync flush.
    pub fn flush(&mut self, output: &mut Vec<u8>) {
        self.write_header(output);
        self.deflater.flush(output);
    }

    /// Ends the member: the final DEFLATE block, the CRC-32 and the input
    /// size modulo 2^32.
    pub fn finish(mut self, output: &mut Vec<u8>) {
        self.end(output);
    }

    /// [`Encoder::finish`] for an encoder whose DEFLATE encoder is used
    /// again.
    pub(crate) fn end(&mut self, output: &mut Vec<u8>) {
        self.write_header(output);
        let size = self.deflater.total_in() as u32;
        self.deflater.end(output);
        write_trailer(&self.crc, size, output);
    }

    /// The number of input bytes written so far.
    #[must_use]
    pub const fn total_in(&self) -> u64 {
        self.deflater.total_in()
    }
}

/// Appends the CRC-32 of the data and its size modulo 2^32.
fn write_trailer(crc: &Crc32, size: u32, output: &mut Vec<u8>) {
    output.extend_from_slice(&crc.value().to_le_bytes());
    output.extend_from_slice(&size.to_le_bytes());
}

/// Compresses `input` into a gzip member with the default header in one
/// call.
#[must_use]
pub fn compress(input: &[u8], level: Level) -> Vec<u8> {
    let mut output = Vec::with_capacity(input.len() / 2 + 64);
    let mut encoder = Encoder::new(level);
    encoder.write(input, &mut output);
    encoder.finish(&mut output);
    output
}

/// Compresses `input` into a gzip member with the default header in one
/// call on up to `threads` threads, one of which is the calling one.
///
/// The result is the same as that of [`compress`]. See
/// [`deflate_parallel`](crate::deflate::deflate_parallel) for how many
/// threads an input can use.
///
/// ```
/// use std::num::NonZeroUsize;
/// use titanium_press::deflate::Level;
/// use titanium_press::gzip::{compress, compress_parallel};
///
/// let input = b"hello, hello ".repeat(200_000);
/// let threads = NonZeroUsize::new(3).unwrap();
/// let output = compress_parallel(&input, Level::DEFAULT, threads);
/// assert!(output == compress(&input, Level::DEFAULT));
/// ```
#[cfg(feature = "std")]
#[must_use]
pub fn compress_parallel(input: &[u8], level: Level, threads: NonZeroUsize) -> Vec<u8> {
    if !parallel::splits(input.len(), level, threads) {
        return compress(input, level);
    }
    let header = EncoderBuilder::new().header(level);
    let (mut output, crc) = parallel::compress(&header, input, level, threads, 8);
    write_trailer(&crc, input.len() as u32, &mut output);
    output.shrink_to_fit();
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_header_and_trailer() {
        let out = compress(b"", Level::DEFAULT);
        assert_eq!(
            out,
            [
                0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255, // header
                0x03, 0x00, // empty final block
                0, 0, 0, 0, 0, 0, 0, 0, // CRC-32 and size
            ]
        );
        let input = b"123456789";
        let out = compress(input, Level::BEST);
        assert_eq!(out[8], 2);
        let n = out.len();
        assert_eq!(out[n - 8..n - 4], 0xCBF4_3926u32.to_le_bytes());
        assert_eq!(out[n - 4..], 9u32.to_le_bytes());
        assert_eq!(compress(input, Level::FASTEST)[8], 4);
        assert_eq!(compress(input, Level::NONE)[8], 4);
    }

    #[test]
    fn header_fields() {
        let encoder = Encoder::builder()
            .mtime(0x0102_0304)
            .os(3)
            .name(b"a.txt")
            .and_then(|b| b.comment(b"hi"))
            .map(|b| b.header_crc(true).build(Level::DEFAULT));
        let mut out = Vec::new();
        encoder.unwrap().finish(&mut out);
        let header_len = 10 + 6 + 3;
        let mut expected = vec![0x1f, 0x8b, 8, FHCRC | FNAME | FCOMMENT];
        expected.extend_from_slice(&[4, 3, 2, 1, 0, 3]);
        expected.extend_from_slice(b"a.txt\0hi\0");
        assert_eq!(out[..header_len], expected[..]);
        let crc = Crc32::checksum(&expected) as u16;
        assert_eq!(out[header_len..header_len + 2], crc.to_le_bytes());
        assert_eq!(out.len(), header_len + 2 + 2 + 8);
    }

    #[test]
    fn rejects_zero_bytes_in_fields() {
        let error = Encoder::builder().name(b"a\0b").unwrap_err();
        assert_eq!((error.field(), error.position()), ("name", 1));
        assert!(error.to_string().contains("name"));
        let error = Encoder::builder().comment(b"\0").unwrap_err();
        assert_eq!((error.field(), error.position()), ("comment", 0));
    }

    #[test]
    fn trailer_after_a_flush() {
        let mut encoder = Encoder::new(Level::NONE);
        let mut out = Vec::new();
        encoder.write(b"abc", &mut out);
        encoder.flush(&mut out);
        encoder.write(b"de", &mut out);
        assert_eq!(encoder.total_in(), 5);
        encoder.finish(&mut out);
        assert_eq!(out[out.len() - 4..], 5u32.to_le_bytes());
        assert_eq!(
            out[out.len() - 8..out.len() - 4],
            Crc32::checksum(b"abcde").to_le_bytes()
        );
    }
}
