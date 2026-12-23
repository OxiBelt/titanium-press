//! The zlib decoders.

use alloc::vec::Vec;
#[cfg(feature = "std")]
use core::num::NonZeroUsize;

use crate::checksum::Adler32;
#[cfg(feature = "std")]
use crate::deflate::parallel;
use crate::deflate::{
    DecodeError, Expect, InflateOptions, Inflater, Progress, Status, WINDOW_SIZE, inflate_append,
};

/// The DEFLATE compression method.
const DEFLATE: u8 = 8;
/// The preset dictionary flag of FLG.
const FDICT: u8 = 0x20;

/// Checks a zlib header; returns the window size and whether a preset
/// dictionary identifier follows.
fn parse_header(cmf: u8, flg: u8) -> Result<(usize, bool), DecodeError> {
    if (u16::from(cmf) << 8 | u16::from(flg)) % 31 != 0 {
        return Err(DecodeError::InvalidHeaderCheck);
    }
    if cmf & 0x0f != DEFLATE {
        return Err(DecodeError::UnsupportedMethod);
    }
    let cinfo = cmf >> 4;
    if cinfo > 7 {
        return Err(DecodeError::InvalidWindowSize);
    }
    Ok((1 << (cinfo + 8), flg & FDICT != 0))
}

/// A preset dictionary: the Adler-32 of all of it, and its last window's
/// worth of bytes.
#[derive(Clone, Debug)]
struct Dictionary {
    id: u32,
    tail: Vec<u8>,
}

impl Dictionary {
    fn new(dict: &[u8]) -> Self {
        Self {
            id: Adler32::checksum(dict),
            tail: dict[dict.len().saturating_sub(WINDOW_SIZE)..].to_vec(),
        }
    }
}

/// Checks the Adler-32 of a preset dictionary, if any, against the
/// stream's identifier.
fn check_dictionary(id: u32, actual: Option<u32>) -> Result<(), DecodeError> {
    match actual {
        None => Err(DecodeError::DictionaryRequired { id }),
        Some(actual) if actual != id => Err(DecodeError::DictionaryMismatch {
            expected: id,
            actual,
        }),
        Some(_) => Ok(()),
    }
}

/// Where the decoder stands in the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Header,
    DictionaryId,
    Body,
    Trailer,
    Done,
}

/// A streaming zlib decoder.
///
/// It behaves like [`Inflater`](crate::deflate::Inflater): any split of
/// the input and output gives the same result, the bytes after the
/// trailer are not consumed, and an error is returned again by every
/// later call. A stream that needs a preset dictionary fails with
/// [`DecodeError::DictionaryRequired`] unless one was set; a dictionary
/// is ignored for a stream without one.
pub struct Decoder {
    inflater: Inflater,
    options: InflateOptions,
    dictionary: Option<Dictionary>,
    stage: Stage,
    /// Header, identifier or trailer bytes read so far.
    field: [u8; 4],
    have: usize,
    adler: Adler32,
    error: Option<DecodeError>,
}

impl core::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Decoder")
            .field("inflater", &self.inflater)
            .field("stage", &self.stage)
            .field("dictionary", &self.dictionary.as_ref().map(|d| d.id))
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

    /// A decoder with `options`.
    #[must_use]
    pub fn with_options(options: InflateOptions) -> Self {
        Self::with_inflater(Inflater::with_options(options), options)
    }

    /// The same with a new or reset `inflater` that has these `options`.
    pub(crate) fn with_inflater(inflater: Inflater, options: InflateOptions) -> Self {
        Self {
            inflater,
            options,
            dictionary: None,
            stage: Stage::Header,
            field: [0; 4],
            have: 0,
            adler: Adler32::new(),
            error: None,
        }
    }

    /// The DEFLATE decoder, for another stream.
    #[cfg(feature = "tokio")]
    pub(crate) fn into_inflater(self) -> Inflater {
        self.inflater
    }

    /// A decoder with the default options and a preset dictionary.
    #[must_use]
    pub fn with_dictionary(dict: &[u8]) -> Self {
        let mut decoder = Self::new();
        decoder.set_dictionary(dict);
        decoder
    }

    /// Sets the preset dictionary for a stream that needs one. It takes
    /// effect if set before the stream's dictionary identifier is read.
    pub fn set_dictionary(&mut self, dict: &[u8]) {
        self.dictionary = Some(Dictionary::new(dict));
    }

    /// Decodes from `input` into `output`; see [`Decoder`].
    ///
    /// # Errors
    ///
    /// A [`DecodeError`] for a malformed or truncated header, a malformed
    /// DEFLATE stream, a missing or wrong preset dictionary, a checksum
    /// mismatch or an exceeded output limit.
    pub fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let (mut ip, mut op) = (0, 0);
        let result = self.run(input, &mut ip, output, &mut op);
        match result {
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

    /// Reads into `field` until it holds `n` bytes; false if the input
    /// runs out first.
    fn fill(&mut self, n: usize, input: &[u8], ip: &mut usize) -> bool {
        let take = (n - self.have).min(input.len() - *ip);
        self.field[self.have..self.have + take].copy_from_slice(&input[*ip..*ip + take]);
        self.have += take;
        *ip += take;
        self.have == n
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
                    if !self.fill(2, input, ip) {
                        return Ok(Status::NeedsInput);
                    }
                    let (window, fdict) = parse_header(self.field[0], self.field[1])?;
                    self.inflater.reset_with(self.options, window);
                    self.have = 0;
                    self.stage = if fdict {
                        Stage::DictionaryId
                    } else {
                        Stage::Body
                    };
                }
                Stage::DictionaryId => {
                    if !self.fill(4, input, ip) {
                        return Ok(Status::NeedsInput);
                    }
                    let id = u32::from_be_bytes(self.field);
                    check_dictionary(id, self.dictionary.as_ref().map(|d| d.id))?;
                    if let Some(dict) = &self.dictionary {
                        self.inflater.preset_dictionary(&dict.tail);
                    }
                    self.have = 0;
                    self.stage = Stage::Body;
                }
                Stage::Body => {
                    let p = self
                        .inflater
                        .decompress(&input[*ip..], &mut output[*op..])?;
                    self.adler.update(&output[*op..*op + p.produced]);
                    *ip += p.consumed;
                    *op += p.produced;
                    if p.status != Status::Done {
                        return Ok(p.status);
                    }
                    self.stage = Stage::Trailer;
                }
                Stage::Trailer => {
                    if !self.fill(4, input, ip) {
                        return Ok(Status::NeedsInput);
                    }
                    let expected = u32::from_be_bytes(self.field);
                    let actual = self.adler.value();
                    if expected != actual {
                        return Err(DecodeError::ChecksumMismatch { expected, actual });
                    }
                    self.stage = Stage::Done;
                }
                Stage::Done => return Ok(Status::Done),
            }
        }
    }

    /// Whether the stream, with its trailer, has ended.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.stage == Stage::Done
    }

    /// The bytes decoded so far.
    #[must_use]
    pub fn total_out(&self) -> u64 {
        self.inflater.total_out()
    }

    /// Starts over for a new stream with the same options and dictionary.
    pub fn reset(&mut self) {
        self.inflater.reset_with(self.options, WINDOW_SIZE);
        self.stage = Stage::Header;
        self.have = 0;
        self.adler = Adler32::new();
        self.error = None;
    }
}

/// Decodes a whole zlib stream.
///
/// # Errors
///
/// A [`DecodeError`]; [`DecodeError::DictionaryRequired`] for a stream
/// that needs a preset dictionary, [`DecodeError::Truncated`] if the input
/// ends early and [`DecodeError::TrailingData`] if bytes follow the
/// trailer.
pub fn decompress(input: &[u8], options: &InflateOptions) -> Result<Vec<u8>, DecodeError> {
    decode(input, None, |body, window, dict| {
        inflate(body, window, dict, options)
    })
}

/// Decodes a whole zlib stream on up to `threads` threads, one of which is
/// the calling one.
///
/// The result, or the error, is the same as that of [`decompress`]. See
/// [`inflate_parallel`](crate::deflate::inflate_parallel) for which streams
/// can use more than one thread.
///
/// ```
/// use std::num::NonZeroUsize;
/// use titanium_press::deflate::{InflateOptions, Level};
/// use titanium_press::zlib::{compress, decompress_parallel};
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
    decode(input, None, |body, window, dict| {
        let limit = options.max_output;
        let (out, used, adler) =
            parallel::inflate::<Adler32>(body, limit, window, dict, Expect::Input, threads)?;
        Ok((out, used, adler.value()))
    })
}

/// Decodes a whole zlib stream with a preset dictionary, which is ignored
/// if the stream does not need one.
///
/// # Errors
///
/// As [`decompress`], and [`DecodeError::DictionaryMismatch`] if the
/// stream needs another dictionary.
pub fn decompress_with_dictionary(
    input: &[u8],
    dict: &[u8],
    options: &InflateOptions,
) -> Result<Vec<u8>, DecodeError> {
    decode(input, Some(dict), |body, window, dict| {
        inflate(body, window, dict, options)
    })
}

/// A decoded DEFLATE stream: the output, the input consumed and the
/// Adler-32 of the output.
type Inflated = (Vec<u8>, usize, u32);

/// Decodes the DEFLATE stream at the start of `body`, whose matches reach
/// at most `window` bytes back, on one thread.
fn inflate(
    body: &[u8],
    window: usize,
    dict: Option<&[u8]>,
    options: &InflateOptions,
) -> Result<Inflated, DecodeError> {
    let mut out = Vec::new();
    let limit = options.max_output;
    let used = inflate_append(body, &mut out, limit, window, dict, Expect::Input)?;
    let adler = Adler32::checksum(&out);
    Ok((out, used, adler))
}

/// Decodes a stream, the DEFLATE stream in it with `inflate`: it takes the
/// input from there on, the window size and the preset dictionary.
fn decode(
    input: &[u8],
    dict: Option<&[u8]>,
    inflate: impl FnOnce(&[u8], usize, Option<&[u8]>) -> Result<Inflated, DecodeError>,
) -> Result<Vec<u8>, DecodeError> {
    let [cmf, flg, ..] = *input else {
        return Err(DecodeError::Truncated);
    };
    let (window, fdict) = parse_header(cmf, flg)?;
    let mut pos = 2;
    let preset = if fdict {
        let id = read_be(input, pos)?;
        pos += 4;
        check_dictionary(id, dict.map(Adler32::checksum))?;
        dict
    } else {
        None
    };
    let (out, used, actual) = inflate(&input[pos..], window, preset)?;
    pos += used;
    let expected = read_be(input, pos)?;
    if expected != actual {
        return Err(DecodeError::ChecksumMismatch { expected, actual });
    }
    if pos + 4 != input.len() {
        return Err(DecodeError::TrailingData);
    }
    Ok(out)
}

/// Reads a big-endian `u32` at `pos`.
fn read_be(input: &[u8], pos: usize) -> Result<u32, DecodeError> {
    match input.get(pos..pos + 4) {
        Some(&[a, b, c, d]) => Ok(u32::from_be_bytes([a, b, c, d])),
        _ => Err(DecodeError::Truncated),
    }
}
