//! The Zstandard decoders.

mod bits;
pub(crate) mod block;
#[cfg(feature = "std")]
mod crew;
mod execute;
#[cfg(feature = "std")]
mod frames;
mod fse;
mod huffman;
pub(crate) mod literals;
mod one_shot;
#[cfg(feature = "std")]
mod parallel;
pub(crate) mod sequences;
mod stream;

pub(crate) use execute::backend;
#[cfg(feature = "std")]
pub(crate) use frames::decompress_dcz_parallel;
#[cfg(feature = "std")]
pub use frames::decompress_parallel;
pub use one_shot::{decompress, decompress_with_dictionary};
pub use stream::Decoder;

/// In a dcz body the header is reserved, even between data frames.
/// Ordinary Zstandard leaves every skippable frame uninterpreted.
fn check_skippable(input: &[u8], dcz: Option<&[u8]>) -> Result<(), crate::deflate::DecodeError> {
    if dcz.is_some() && input.starts_with(crate::dictionary::DCZ) {
        return Err(crate::dictionary::DictionaryError::RepeatedHeader.into());
    }
    Ok(())
}

/// Options of the Zstandard decoders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DecodeOptions {
    /// The most bytes the input may decode to, over all frames; more is
    /// [`DecodeError::OutputLimit`]. `None` is unlimited (the default).
    ///
    /// [`DecodeError::OutputLimit`]: crate::deflate::DecodeError::OutputLimit
    pub max_output: Option<u64>,
    /// The largest window of a frame in bytes (default 128 MiB, 2^27);
    /// more is [`FormatError::WindowTooLarge`]. The streaming decoder needs
    /// this much memory, and up to 1.5 MiB more, for a frame that has it.
    /// The window of a frame that is a single segment is its content.
    ///
    /// [`FormatError::WindowTooLarge`]: super::FormatError::WindowTooLarge
    pub max_window: u64,
    /// Read the frames that follow the first one (default `true`). When
    /// `false`, the streaming decoder stops after the first frame and the
    /// one-shot decoder reports the bytes after it as trailing data.
    /// Skippable frames count as frames.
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
