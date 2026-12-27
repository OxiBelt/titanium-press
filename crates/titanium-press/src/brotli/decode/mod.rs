//! The Brotli decoder.
//!
//! [`header`] turns the header of a meta-block into a [`block::MetaBlock`],
//! which holds the tables that the commands are decoded with. [`core`] goes
//! through the stream step by step, and [`fast`] decodes the commands where
//! there is enough input and output.

mod bits;
mod block;
mod core;
mod fast;
mod header;
mod huffman;
#[cfg(feature = "std")]
mod parallel;
mod prefix;
#[cfg(test)]
mod tests;

use alloc::vec::Vec;

#[cfg(feature = "std")]
pub use parallel::decompress_parallel;
#[cfg(feature = "std")]
pub(crate) use parallel::parallel_with_prefix;

use self::core::{Core, Missing, Output};
use crate::deflate::{DecodeError, HistoryPolicy, Progress, Status, Window, WindowTransfer};

/// Options of the Brotli decoder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DecodeOptions {
    /// The most bytes a stream may decode to; more is
    /// [`DecodeError::OutputLimit`]. `None` is unlimited.
    pub max_output: Option<u64>,
}

/// A streaming Brotli decoder.
///
/// Each [`decompress`](Decoder::decompress) call consumes input and writes
/// output until the stream ends ([`Status::Done`]), the input runs out
/// ([`Status::NeedsInput`], with all input consumed) or the output is full
/// ([`Status::NeedsOutput`], with the output filled). The bytes after the
/// end of the stream are not consumed. Output is written directly into the
/// caller's slice; copies that reach before it read the history window,
/// which is updated from the output after each call.
pub struct Decoder {
    core: Core,
    window: Window,
    options: DecodeOptions,
    total_out: u64,
    error: Option<DecodeError>,
}

// Check even in no_std builds where dictionary handles use Rc.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Decoder>();
};

impl ::core::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        f.debug_struct("Decoder")
            .field("core", &self.core)
            .field("options", &self.options)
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

/// A window that holds nothing yet. Its ceiling is set when the header of the
/// stream is read. It grows with the output, to less than twice as much.
const fn empty_window() -> Window {
    Window::new(0, HistoryPolicy::Powers, WindowTransfer::Compact)
}

impl Decoder {
    #[cfg(feature = "tokio")]
    pub(crate) fn recycle(self) -> Vec<u8> {
        self.window.recycle()
    }
    #[cfg(feature = "tokio")]
    pub(crate) fn reuse(&mut self, buffer: Vec<u8>) {
        self.window.reuse(buffer);
    }

    /// A decoder with the default options.
    #[must_use]
    pub fn new() -> Self {
        Self::with_options(DecodeOptions::default())
    }

    /// A decoder with `options`.
    #[must_use]
    pub fn with_options(options: DecodeOptions) -> Self {
        Self {
            core: Core::new(),
            window: empty_window(),
            options,
            total_out: 0,
            error: None,
        }
    }

    /// Decodes from `input` into `output`.
    ///
    /// Any split of the input and output gives the same decoded bytes and
    /// the same final result. After an error, every call returns it again.
    ///
    /// # Errors
    ///
    /// A [`DecodeError`] for malformed input, or
    /// [`DecodeError::OutputLimit`] when the stream decodes to more than
    /// [`DecodeOptions::max_output`] bytes.
    pub fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        self.decompress_with_prefix(input, output, None)
    }

    pub(crate) fn decompress_with_prefix(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        prefix: Option<&crate::dictionary::Dictionary>,
    ) -> Result<Progress, DecodeError> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let room = self.options.max_output.map_or(usize::MAX, |max| {
            usize::try_from(max.saturating_sub(self.total_out)).unwrap_or(usize::MAX)
        });
        let limited = room <= output.len();
        let len = room.min(output.len());
        let mut out = Output {
            bytes: &mut output[..len],
            at: 0,
            window: &self.window,
            prefix,
            missing: Missing::default(),
        };
        let mut consumed = 0;
        let status = match self.core.run(input, &mut consumed, &mut out) {
            Ok(Status::NeedsOutput) if limited => Err(DecodeError::OutputLimit),
            other => other,
        };
        let produced = out.at;
        match status {
            Ok(status) => {
                if self.total_out == 0 && produced > 0 {
                    self.window.clear(self.core.window);
                }
                if status != Status::Done {
                    self.window.update(&output[..produced]);
                }
                self.total_out += produced as u64;
                Ok(Progress {
                    consumed,
                    produced,
                    status,
                })
            }
            Err(error) => {
                self.error = Some(error.clone());
                Err(error)
            }
        }
    }

    /// Whether the stream has ended.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.core.is_done()
    }

    /// The bytes decoded so far.
    #[must_use]
    pub fn total_out(&self) -> u64 {
        self.total_out
    }

    /// Starts over for a new stream with the same options, keeping the
    /// allocations.
    pub fn reset(&mut self) {
        self.window.clear(self.core.window);
        self.core.reset();
        self.total_out = 0;
        self.error = None;
    }
}

/// The one-shot output grows in zeroed steps of at most this many bytes,
/// which stay in cache until the decoder overwrites them.
const MAX_STEP: usize = 1 << 18;
/// The first step of the one-shot output, unless less is expected.
const FIRST_STEP: usize = 1 << 16;

/// Decodes a whole Brotli stream.
///
/// The output buffer is the history, so no window is kept or copied.
///
/// # Errors
///
/// A [`DecodeError`] for malformed input; [`DecodeError::Truncated`] if
/// the input ends before the stream, [`DecodeError::TrailingData`] if
/// bytes follow it, and [`DecodeError::OutputLimit`] beyond
/// [`DecodeOptions::max_output`].
pub fn decompress(input: &[u8], options: &DecodeOptions) -> Result<Vec<u8>, DecodeError> {
    with_prefix(input, options, None)
}

pub(crate) fn with_prefix(
    input: &[u8],
    options: &DecodeOptions,
    prefix: Option<&crate::dictionary::Dictionary>,
) -> Result<Vec<u8>, DecodeError> {
    let limit = options
        .max_output
        .map_or(usize::MAX, |max| usize::try_from(max).unwrap_or(usize::MAX));
    let mut core = Core::new();
    let window = empty_window();
    // `out[..written]` is the output so far; zeroed room follows. The first
    // call has no room: it stops where the length of the first meta-block is
    // known.
    let mut out = Vec::new();
    let (mut consumed, mut written) = (0, 0);
    loop {
        let mut output = Output {
            bytes: &mut out,
            at: written,
            window: &window,
            prefix,
            missing: Missing::default(),
        };
        let status = core.run(input, &mut consumed, &mut output)?;
        written = output.at;
        match status {
            Status::Done => break,
            Status::NeedsInput => return Err(DecodeError::Truncated),
            Status::NeedsOutput if written == limit => return Err(DecodeError::OutputLimit),
            Status::NeedsOutput => {
                let step = core.expected().min(written.clamp(FIRST_STEP, MAX_STEP));
                let size = written.saturating_add(step.max(1)).min(limit);
                if prefix.is_some() {
                    crate::dictionary::resize_decoded(&mut out, size)?;
                } else {
                    out.resize(size, 0);
                }
            }
        }
    }
    out.truncate(written);
    if consumed != input.len() {
        return Err(DecodeError::TrailingData);
    }
    Ok(out)
}
