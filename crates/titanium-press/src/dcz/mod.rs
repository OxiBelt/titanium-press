//! Dictionary-compressed Zstandard (RFC 9842 section 5).
//!
//! Supply raw resource bytes even if they begin like a trained dictionary.
//! The header is also a Zstandard skippable frame. An ordinary Zstandard
//! decoder skips it without verifying the dictionary, so use this decoder
//! for the `dcz` content coding.

mod decode;
use crate::deflate::{DecodeError, Status};
use crate::dictionary::Dictionary;
use alloc::vec::Vec;
pub use decode::Decoder;

/// Limits applied to the entire resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeOptions {
    /// Maximum decoded bytes across all frames. Defaults to 64 MiB.
    /// Use `None` for unlimited output.
    pub max_output: Option<u64>,
    /// Additional window ceiling, in bytes. Cannot relax the RFC limit.
    pub max_window: u64,
}
impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            max_output: Some(64 << 20),
            max_window: 128 << 20,
        }
    }
}

// Measured in quarter bytes to preserve strict encoder rounding.
fn ceiling(size: usize) -> u64 {
    (size as u64 * 5).clamp(4 * (8 << 20), 4 * (128 << 20))
}

impl DecodeOptions {
    fn native(self, size: usize) -> crate::zstd::DecodeOptions {
        crate::zstd::DecodeOptions {
            max_output: self.max_output,
            max_window: self.max_window.min(ceiling(size) / 4),
            multi_frame: true,
        }
    }
}

/// Decodes a complete resource with the default limits.
pub fn decompress(input: &[u8], dictionary: &[u8]) -> Result<Vec<u8>, DecodeError> {
    decompress_with(
        input,
        &Dictionary::new(dictionary)?,
        &DecodeOptions::default(),
    )
}

/// Decodes a complete resource using a previously hashed dictionary.
pub fn decompress_with(
    mut input: &[u8],
    dictionary: &Dictionary,
    options: &DecodeOptions,
) -> Result<Vec<u8>, DecodeError> {
    let mut decoder = Decoder::new(dictionary.clone(), *options)?;
    let mut out = Vec::new();
    loop {
        let at = out.len();
        crate::dictionary::resize_decoded(&mut out, at.saturating_add(64 << 10))?;
        let p = decoder.decompress(input, &mut out[at..])?;
        out.truncate(at + p.produced);
        input = &input[p.consumed..];
        match p.status {
            Status::Done if input.is_empty() => return Ok(out),
            Status::Done => return Err(DecodeError::TrailingData),
            Status::NeedsInput => return Err(DecodeError::Truncated),
            Status::NeedsOutput => {}
        }
    }
}

mod encode;
use crate::dictionary::{DictionaryError, PreparedDictionary};
pub use crate::zstd::Level;
use core::num::NonZeroU64;
pub use encode::Encoder;

/// Zstandard frame settings. The default enables a checksum on each frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodeOptions {
    /// Match search effort.
    pub level: Level,
    /// Split at this many input bytes (up to 2 GiB), or use one frame.
    pub frame_size: Option<NonZeroU64>,
    /// Include the low 32 bits of XXH64 in each frame.
    pub checksum: bool,
    /// Further restrict the window in bytes. Must allow at least 1 KiB.
    pub max_window: Option<u64>,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self {
            level: Level::DEFAULT,
            frame_size: None,
            checksum: true,
            max_window: None,
        }
    }
}

impl EncodeOptions {
    // Raw blocks plus a transport header and, per frame, up to 14
    // header bytes and four checksum bytes. Include the empty frame.
    pub(crate) fn output_bound(
        self,
        len: usize,
        dict: &PreparedDictionary,
    ) -> Result<usize, DictionaryError> {
        dict.validate(crate::Format::Dcz)?;
        let block = (self.window(dict.bytes().len())? as usize).min(128 << 10);
        let limit = usize::try_from(crate::zstd::DictionaryBlocks::frame_limit(self.frame_size))
            .unwrap_or(usize::MAX);
        let blocks = len / limit * limit.div_ceil(block) + (len % limit).div_ceil(block);
        let frames = len.div_ceil(limit).max(1);
        let bound = len
            .saturating_add(40)
            .saturating_add(blocks.max(1).saturating_mul(3))
            .saturating_add(frames.saturating_mul(18));
        if bound > isize::MAX as usize {
            return Err(DictionaryError::Capacity);
        }
        Ok(bound)
    }

    fn window(self, len: usize) -> Result<u64, DictionaryError> {
        let cap = ((ceiling(len) - 1) / 4).min(self.max_window.unwrap_or(u64::MAX));
        if cap < 1024 {
            return Err(DictionaryError::Window);
        }
        Ok(1 << cap.ilog2())
    }
}

/// Compresses using raw dictionary bytes and the default settings.
pub fn compress(input: &[u8], dictionary: &[u8]) -> Result<Vec<u8>, DictionaryError> {
    compress_with(
        input,
        &PreparedDictionary::new(dictionary)?,
        &EncodeOptions::default(),
    )
}

/// Compresses with a reusable match index.
///
/// Returns [`DictionaryError::Capacity`] if the conservative output bound
/// exceeds the platform's vector limit. Use streaming with smaller buffers
/// for larger resources.
pub fn compress_with(
    input: &[u8],
    dictionary: &PreparedDictionary,
    options: &EncodeOptions,
) -> Result<Vec<u8>, DictionaryError> {
    let bound = options.output_bound(input.len(), dictionary)?;
    let mut encoder = Encoder::new(dictionary.clone(), *options)?;
    let mut output = crate::dictionary::encoded_buffer(bound, 0)?;
    encoder.write(input, &mut output);
    encoder.finish(&mut output);
    Ok(output)
}

#[cfg(feature = "std")]
use core::num::NonZeroUsize;
/// Compresses with the default settings on up to `threads` threads.
#[cfg(feature = "std")]
pub fn compress_parallel(
    input: &[u8],
    dictionary: &[u8],
    threads: NonZeroUsize,
) -> Result<Vec<u8>, DictionaryError> {
    compress_parallel_with(
        input,
        &PreparedDictionary::new(dictionary)?,
        &EncodeOptions::default(),
        threads,
    )
}

/// Produces the serial encoder's bytes using up to `threads` threads.
#[cfg(feature = "std")]
pub fn compress_parallel_with(
    input: &[u8],
    dictionary: &PreparedDictionary,
    options: &EncodeOptions,
    threads: NonZeroUsize,
) -> Result<Vec<u8>, DictionaryError> {
    encode::parallel(input, dictionary, *options, threads)
}
/// Decodes with the default limits using up to `threads` threads.
#[cfg(feature = "std")]
pub fn decompress_parallel(
    input: &[u8],
    dictionary: &[u8],
    threads: NonZeroUsize,
) -> Result<Vec<u8>, DecodeError> {
    decompress_parallel_with(
        input,
        &Dictionary::new(dictionary)?,
        &DecodeOptions::default(),
        threads,
    )
}

/// Decodes using a shared dictionary and the serial decoder's limits.
#[cfg(feature = "std")]
pub fn decompress_parallel_with(
    input: &[u8],
    dictionary: &Dictionary,
    options: &DecodeOptions,
    threads: NonZeroUsize,
) -> Result<Vec<u8>, DecodeError> {
    decode::parallel(input, dictionary, *options, threads)
}
