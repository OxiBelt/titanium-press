//! Dictionary-compressed Brotli (RFC 9842 section 4).
//!
//! The raw prefix remains available beyond the normal Brotli window.

mod encode;
pub use crate::brotli::Level;
use crate::dictionary::{DictionaryError, PreparedDictionary};
use alloc::vec::Vec;
pub use encode::Encoder;

/// Shared Brotli encoder settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EncodeOptions {
    /// Match search effort.
    pub level: Level,
}

impl EncodeOptions {
    pub(crate) fn output_bound(
        self,
        len: usize,
        _dict: &PreparedDictionary,
    ) -> Result<usize, DictionaryError> {
        let bound = crate::brotli::encode::prefixed_bound(self.level, len);
        if bound > isize::MAX as usize {
            return Err(DictionaryError::Capacity);
        }
        Ok(bound)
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

mod decode;
use crate::deflate::DecodeError;
use crate::dictionary::Dictionary;
pub use decode::Decoder;

/// Limits for a single resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeOptions {
    /// Maximum decoded bytes. Defaults to 64 MiB. Use `None` for unlimited.
    pub max_output: Option<u64>,
}
impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            max_output: Some(64 << 20),
        }
    }
}
impl DecodeOptions {
    fn native(self) -> crate::brotli::DecodeOptions {
        crate::brotli::DecodeOptions {
            max_output: self.max_output,
        }
    }
}

/// Decodes a single complete resource using the default limits.
pub fn decompress(input: &[u8], dictionary: &[u8]) -> Result<Vec<u8>, DecodeError> {
    decompress_with(
        input,
        &Dictionary::new(dictionary)?,
        &DecodeOptions::default(),
    )
}

/// Decodes one resource with a previously hashed dictionary.
pub fn decompress_with(
    input: &[u8],
    dictionary: &Dictionary,
    options: &DecodeOptions,
) -> Result<Vec<u8>, DecodeError> {
    let body = crate::dictionary::body(input, crate::Format::Dcb, dictionary)?;
    crate::brotli::decode::with_prefix(body, &options.native(), Some(dictionary))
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
