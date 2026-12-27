//! Dictionary-compressed Brotli (RFC 9842 section 4).
//!
//! The raw prefix remains available beyond the normal Brotli window.

use alloc::vec::Vec;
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
