//! The gzip decoders.

use alloc::vec::Vec;
#[cfg(feature = "std")]
use core::num::NonZeroUsize;

use super::Header;
use super::header::HeaderParser;
use crate::checksum::Crc32;
#[cfg(feature = "std")]
use crate::deflate::parallel;
use crate::deflate::{
    DecodeError, Expect, InflateOptions, Inflater, Progress, Status, WINDOW_SIZE, inflate_append,
};

/// Options of the gzip decoders beyond those of DEFLATE.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GzipOptions {
    /// Read the members that follow the first one (default `true`). When
    /// `false`, the streaming decoder stops after the first member and the
    /// one-shot decoder reports the bytes after it as trailing data.
    pub multi_member: bool,
    /// The longest extra field (FEXTRA) accepted, in bytes (default
    /// 65535, which the format cannot exceed).
    pub max_extra: usize,
    /// The longest file name (FNAME) accepted, in bytes without its
    /// terminating zero (default 65536).
    pub max_name: usize,
    /// The longest comment (FCOMMENT) accepted, in bytes without its
    /// terminating zero (default 65536).
    pub max_comment: usize,
}

impl Default for GzipOptions {
    fn default() -> Self {
        Self {
            multi_member: true,
            max_extra: 65_535,
            max_name: 1 << 16,
            max_comment: 1 << 16,
        }
    }
}

/// Where the decoder stands in the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Header,
    Body,
    Trailer,
    /// After a member's trailer.
    End,
}

/// A streaming gzip decoder.
///
/// It behaves like [`Inflater`](crate::deflate::Inflater): any split of
/// the input and output gives the same result and an error is returned
/// again by every later call. [`Status::Done`] means the input so far ends
/// with a complete member. With [`GzipOptions::multi_member`], more input
/// after that starts the next member, and input that is not a gzip header
/// is [`DecodeError::TrailingData`]; without it, the decoder consumes
/// nothing after the first member.
pub struct Decoder {
    inflater: Inflater,
    options: InflateOptions,
    gzip: GzipOptions,
    stage: Stage,
    parser: HeaderParser,
    first: Option<Header>,
    /// Trailer bytes read so far.
    trailer: [u8; 8],
    have: usize,
    crc: Crc32,
    /// Output of the current member, modulo 2^32.
    size: u32,
    total_out: u64,
    error: Option<DecodeError>,
}

impl core::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Decoder")
            .field("inflater", &self.inflater)
            .field("gzip", &self.gzip)
            .field("stage", &self.stage)
            .field("total_out", &self.total_out)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    /// A decoder with the default options.
    #[must_use]
    pub fn new() -> Self {
        Self::with_options(InflateOptions::default())
    }

    /// A decoder with `options` and the default [`GzipOptions`].
    #[must_use]
    pub fn with_options(options: InflateOptions) -> Self {
        Self::with_gzip_options(options, GzipOptions::default())
    }

    /// A decoder with `options` and `gzip` options.
    #[must_use]
    pub fn with_gzip_options(options: InflateOptions, gzip: GzipOptions) -> Self {
        Self::with_inflater(Inflater::with_options(options), options, gzip)
    }

    /// The same with a new or reset `inflater` that has these `options`.
    pub(crate) fn with_inflater(
        inflater: Inflater,
        options: InflateOptions,
        gzip: GzipOptions,
    ) -> Self {
        Self {
            inflater,
            options,
            gzip,
            stage: Stage::Header,
            parser: HeaderParser::new(false),
            first: None,
            trailer: [0; 8],
            have: 0,
            crc: Crc32::new(),
            size: 0,
            total_out: 0,
            error: None,
        }
    }

    /// The DEFLATE decoder, for another stream.
    #[cfg(feature = "tokio")]
    pub(crate) fn into_inflater(self) -> Inflater {
        self.inflater
    }

    /// The header of the first member, once it has been read.
    #[must_use]
    pub fn header(&self) -> Option<&Header> {
        self.first.as_ref()
    }

    /// Whether the input so far ends with a complete member.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.stage == Stage::End
    }

    /// Whether the decoder reads on if more input follows: always, unless
    /// [`GzipOptions::multi_member`] is off and the first member has
    /// ended.
    #[must_use]
    pub fn accepts_input(&self) -> bool {
        self.gzip.multi_member || !self.is_done()
    }

    /// The bytes decoded so far, over all members.
    #[must_use]
    pub fn total_out(&self) -> u64 {
        self.total_out
    }

    /// Starts over for a new stream with the same options.
    pub fn reset(&mut self) {
        *self = Self::with_gzip_options(self.options, self.gzip);
    }

    /// Decodes from `input` into `output`; see [`Decoder`].
    ///
    /// # Errors
    ///
    /// A [`DecodeError`] for a malformed header or DEFLATE stream, a
    /// header field over its limit, a CRC or size mismatch, trailing data
    /// or an exceeded output limit.
    pub fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let (mut ip, mut op) = (0, 0);
        match self.run(input, &mut ip, output, &mut op) {
            Ok(status) => Ok(Progress {
                consumed: ip,
                produced: op,
                status,
            }),
            Err(error) => {
                self.error = Some(error.clone());
                Err(error)
            }
        }
    }

    fn run(
        &mut self,
        input: &[u8],
        ip: &mut usize,
        output: &mut [u8],
        op: &mut usize,
    ) -> Result<Status, DecodeError> {
        loop {
            match self.stage {
                Stage::Header => {
                    if !self.parser.feed(input, ip, &self.gzip)? {
                        return Ok(Status::NeedsInput);
                    }
                    let header = self.parser.take_header();
                    self.first.get_or_insert(header);
                    let mut options = self.options;
                    options.max_output = options
                        .max_output
                        .map(|max| max.saturating_sub(self.total_out));
                    self.inflater.reset_with(options, WINDOW_SIZE);
                    self.crc = Crc32::new();
                    self.size = 0;
                    self.stage = Stage::Body;
                }
                Stage::Body => {
                    let p = self
                        .inflater
                        .decompress(&input[*ip..], &mut output[*op..])?;
                    let produced = &output[*op..*op + p.produced];
                    self.crc.update(produced);
                    self.size = self.size.wrapping_add(p.produced as u32);
                    self.total_out += p.produced as u64;
                    *ip += p.consumed;
                    *op += p.produced;
                    if p.status != Status::Done {
                        return Ok(p.status);
                    }
                    self.have = 0;
                    self.stage = Stage::Trailer;
                }
                Stage::Trailer => {
                    let take = (8 - self.have).min(input.len() - *ip);
                    self.trailer[self.have..self.have + take]
                        .copy_from_slice(&input[*ip..*ip + take]);
                    self.have += take;
                    *ip += take;
                    if self.have < 8 {
                        return Ok(Status::NeedsInput);
                    }
                    check_trailer(&self.trailer, self.crc.value(), self.size)?;
                    self.stage = Stage::End;
                }
                Stage::End => {
                    if !self.gzip.multi_member || *ip == input.len() {
                        return Ok(Status::Done);
                    }
                    self.parser = HeaderParser::new(true);
                    self.stage = Stage::Header;
                }
            }
        }
    }
}

/// Checks a member trailer against the member's CRC-32 and size.
fn check_trailer(trailer: &[u8; 8], crc: u32, size: u32) -> Result<(), DecodeError> {
    let [c0, c1, c2, c3, s0, s1, s2, s3] = *trailer;
    let expected = u32::from_le_bytes([c0, c1, c2, c3]);
    if expected != crc {
        return Err(DecodeError::ChecksumMismatch {
            expected,
            actual: crc,
        });
    }
    let expected = u32::from_le_bytes([s0, s1, s2, s3]);
    if expected != size {
        return Err(DecodeError::LengthMismatch {
            expected,
            actual: size,
        });
    }
    Ok(())
}

/// Decodes a whole gzip stream: every member, with the default
/// [`GzipOptions`].
///
/// # Errors
///
/// A [`DecodeError`]; [`DecodeError::Truncated`] if the input ends inside
/// a member and [`DecodeError::TrailingData`] if bytes after a member do
/// not start another one.
pub fn decompress(input: &[u8], options: &InflateOptions) -> Result<Vec<u8>, DecodeError> {
    decompress_with(input, options, &GzipOptions::default())
}

/// Decodes a whole gzip stream with `gzip` options.
///
/// # Errors
///
/// As [`decompress`]; with [`GzipOptions::multi_member`] off, any byte
/// after the first member is [`DecodeError::TrailingData`].
pub fn decompress_with(
    input: &[u8],
    options: &InflateOptions,
    gzip: &GzipOptions,
) -> Result<Vec<u8>, DecodeError> {
    decode(input, options, gzip, |body, limit, expect| {
        let mut out = Vec::new();
        let used = inflate_append(body, &mut out, limit, WINDOW_SIZE, None, expect)?;
        let crc = Crc32::checksum(&out);
        Ok((out, used, crc))
    })
}

/// Decodes a whole gzip stream, whose members are concatenated, on up to
/// `threads` threads, one of which is the calling one.
///
/// The result, or the error, is the same as that of [`decompress`]. Only
/// the first member uses more than one thread. See
/// [`inflate_parallel`](crate::deflate::inflate_parallel) for which streams
/// can.
///
/// ```
/// use std::num::NonZeroUsize;
/// use titanium_press::deflate::{InflateOptions, Level};
/// use titanium_press::gzip::{compress, decompress_parallel};
///
/// let input = b"hello, hello ".repeat(200_000);
/// let stream = compress(&input, Level::DEFAULT);
/// let threads = NonZeroUsize::new(3).unwrap();
/// let output = decompress_parallel(&stream, &InflateOptions::default(), threads);
/// assert!(output == Ok(input));
/// ```
///
/// # Errors
///
/// As [`decompress`].
#[cfg(feature = "std")]
pub fn decompress_parallel(
    input: &[u8],
    options: &InflateOptions,
    threads: NonZeroUsize,
) -> Result<Vec<u8>, DecodeError> {
    let gzip = GzipOptions::default();
    decode(input, options, &gzip, |body, limit, expect| {
        let (out, used, crc) =
            parallel::inflate::<Crc32>(body, limit, WINDOW_SIZE, None, expect, threads)?;
        Ok((out, used, crc.value()))
    })
}

/// Decodes the members in `input`, the DEFLATE stream of the first one with
/// `first`: it takes the input from there on, the output limit and what is
/// known of the size of the output, and returns the output, the input
/// consumed and the CRC-32 of the output.
fn decode(
    input: &[u8],
    options: &InflateOptions,
    gzip: &GzipOptions,
    first: impl FnOnce(&[u8], Option<u64>, Expect) -> Result<(Vec<u8>, usize, u32), DecodeError>,
) -> Result<Vec<u8>, DecodeError> {
    let mut pos = 0;
    if !HeaderParser::new(false).feed(input, &mut pos, gzip)? {
        return Err(DecodeError::Truncated);
    }
    // The size field at the end of the input belongs to the last member:
    // for the first member it is only a hint, and the later members
    // expect nothing.
    let expect = match input.last_chunk::<4>() {
        Some(&size) => Expect::Claimed(u32::from_le_bytes(size).into()),
        None => Expect::Nothing,
    };
    let (mut out, used, crc) = first(&input[pos..], options.max_output, expect)?;
    pos += used;
    read_trailer(input, &mut pos, crc, out.len())?;
    while pos != input.len() {
        if !gzip.multi_member {
            return Err(DecodeError::TrailingData);
        }
        if !HeaderParser::new(true).feed(input, &mut pos, gzip)? {
            return Err(DecodeError::Truncated);
        }
        let base = out.len();
        let limit = options
            .max_output
            .map(|max| max.saturating_sub(base as u64));
        let expect = Expect::Nothing;
        pos += inflate_append(&input[pos..], &mut out, limit, WINDOW_SIZE, None, expect)?;
        let crc = Crc32::checksum(&out[base..]);
        read_trailer(input, &mut pos, crc, out.len() - base)?;
    }
    Ok(out)
}

/// Checks the trailer at `pos` of a member with this CRC-32 and size, and
/// moves past it.
fn read_trailer(input: &[u8], pos: &mut usize, crc: u32, size: usize) -> Result<(), DecodeError> {
    let trailer = input
        .get(*pos..*pos + 8)
        .and_then(|t| <&[u8; 8]>::try_from(t).ok())
        .ok_or(DecodeError::Truncated)?;
    *pos += 8;
    check_trailer(trailer, crc, size as u32)
}
