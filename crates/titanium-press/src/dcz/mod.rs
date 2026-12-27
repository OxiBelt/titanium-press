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
