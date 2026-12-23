//! The Zstandard decoders.

mod bits;
pub(crate) mod block;
mod execute;
mod fse;
mod huffman;
pub(crate) mod literals;
mod one_shot;
pub(crate) mod sequences;

pub use one_shot::{decompress, decompress_with_dictionary};

/// Options of the Zstandard decoders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DecodeOptions {
    /// The most bytes the input may decode to, over all frames; more is
    /// [`DecodeError::OutputLimit`]. `None` is unlimited (the default).
    ///
    /// [`DecodeError::OutputLimit`]: crate::deflate::DecodeError::OutputLimit
    pub max_output: Option<u64>,
    /// The largest window of a frame in bytes (default 128 MiB, 2^27);
    /// more is [`FormatError::WindowTooLarge`]. The window of a frame that is
    /// a single segment is its content.
    ///
    /// [`FormatError::WindowTooLarge`]: super::FormatError::WindowTooLarge
    pub max_window: u64,
    /// Read the frames that follow the first one (default `true`). When
    /// `false`, the bytes after it are trailing data. Skippable frames count
    /// as frames.
    pub multi_frame: bool,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            max_output: None,
            max_window: 1 << 27,
            multi_frame: true,
        }
    }
}
