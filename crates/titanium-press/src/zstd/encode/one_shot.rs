//! Compression of a whole input.

use alloc::vec::Vec;

use super::level::Level;
use super::segment::Segments;

/// Compresses `input` into one frame.
///
/// The frame says how long its content is, and has no checksum. An
/// [`Encoder`](super::Encoder) can add one.
///
/// ```
/// use titanium_press::zstd::{DecodeOptions, Level, compress, decompress};
///
/// let input = b"hello, hello, hello, hello, hello";
/// let frame = compress(input, Level::DEFAULT);
/// assert!(frame.len() < input.len());
/// assert_eq!(decompress(&frame, &DecodeOptions::default())?, input);
/// # Ok::<(), titanium_press::deflate::DecodeError>(())
/// ```
#[must_use]
pub fn compress(input: &[u8], level: Level) -> Vec<u8> {
    let config = level.config().for_len(input.len());
    let mut out = Vec::with_capacity(input.len() / 2 + 64);
    let frame = config.frame(Some(input.len() as u64), false);
    frame.write_header(&mut out);
    Segments::new(config).encode(input, 0..input.len(), &mut out);
    out
}
