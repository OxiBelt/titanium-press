//! Raw DEFLATE (RFC 1951): decoding and encoding.
//!
//! [`Deflater`] and [`deflate`] compress at a [`Level`] from 0 (stored)
//! to 9.
//!
//! [`Inflater`] is a streaming decoder without I/O: it takes input and
//! output slices of any size and gives the same result however they are
//! split. [`inflate`] decodes a whole stream at once into a growing
//! buffer, which is faster because the buffer is its own history.
//!
//! ```
//! use titanium_press::deflate::{InflateOptions, Inflater, Status, inflate};
//!
//! // "hello hello hello" as a fixed-code DEFLATE block.
//! let stream = [
//!     0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0xc8, 0x40, 0x90, 0x00,
//! ];
//! let data = inflate(&stream, &InflateOptions::default()).unwrap();
//! assert_eq!(data, b"hello hello hello");
//!
//! let mut inflater = Inflater::new();
//! let mut out = [0u8; 64];
//! let progress = inflater.decompress(&stream, &mut out).unwrap();
//! assert_eq!(progress.status, Status::Done);
//! assert_eq!(&out[..progress.produced], b"hello hello hello");
//! ```
//!
//! # Memory and untrusted input
//!
//! The streaming decoder holds its state, about 12 KiB of decoding
//! tables, and a history window of at most 32 KiB, which it allocates
//! along the [`HistoryPolicy`] as the output grows. Matches are checked
//! against the history that exists; malformed input is an error, never
//! a panic. [`InflateOptions::max_output`] bounds the decoded size.

mod encode;
mod error;
mod fast;
mod huffman;
mod inflate;
mod window;

pub use encode::{Deflater, Level, deflate};
pub use error::DecodeError;
pub use inflate::Status;

use inflate::Core;
use window::Window;

/// The DEFLATE window: the farthest a match may reach.
pub(crate) const WINDOW_SIZE: usize = 32 * 1024;

/// How the history window grows up to its ceiling.
///
/// The window must hold `min(output so far, ceiling)` bytes. The policies
/// trade the number of reallocations against memory that is reserved but
/// not yet needed; they follow the reservation schedules studied in the
/// project's Lean research. All give the same output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum HistoryPolicy {
    /// Allocate the whole ceiling at the first output.
    #[default]
    Eager,
    /// Powers of two clipped to the ceiling: 1, 2, 4, ...
    Powers,
    /// Least worst excess over the demand at any stopping length:
    /// x -> min(ceiling, 2(x + 1)), that is 2, 6, 14, 30, ...
    Minimax,
    /// Least total of reallocated cells when the output reaches the
    /// ceiling: from the ceiling v, repeatedly floor((v - 1) / 2),
    /// reversed (1, 3, 7, ..., 16383, 32768 for 32 KiB).
    Terminal,
}

/// How a batch of output enters the history window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WindowTransfer {
    /// Skip the bytes that the rest of the batch overwrites: a batch of n
    /// bytes into a full window of w writes only its last `min(n, w)`
    /// bytes and advances the ring cursor by n mod w.
    #[default]
    Compact,
    /// Write every byte of the batch into the ring, in order. A baseline
    /// for comparisons.
    Every,
}

/// Options of the DEFLATE decoders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct InflateOptions {
    /// The most bytes a stream may decode to; more is
    /// [`DecodeError::OutputLimit`]. `None` is unlimited.
    pub max_output: Option<u64>,
    /// How the streaming history window grows.
    pub history: HistoryPolicy,
    /// How streaming output enters the history window.
    pub transfer: WindowTransfer,
}

/// The result of a streaming call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    /// Input bytes consumed.
    pub consumed: usize,
    /// Output bytes written, from the start of the output slice.
    pub produced: usize,
    /// Why the call returned.
    pub status: Status,
}

/// A streaming raw DEFLATE decoder.
///
/// Each [`decompress`](Inflater::decompress) call consumes input and
/// writes output until the stream ends ([`Status::Done`]), the input runs
/// out ([`Status::NeedsInput`], with all input consumed) or the output is
/// full ([`Status::NeedsOutput`], with the output filled). The bytes after
/// the end of the stream are not consumed. Output is written directly
/// into the caller's slice; matches that reach before it read the history
/// window, which is updated from the output after each call.
pub struct Inflater {
    core: Core,
    window: Window,
    options: InflateOptions,
    total_out: u64,
    error: Option<DecodeError>,
}

impl core::fmt::Debug for Inflater {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Inflater")
            .field("core", &self.core)
            .field("options", &self.options)
            .field("total_out", &self.total_out)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl Default for Inflater {
    fn default() -> Self {
        Self::new()
    }
}

impl Inflater {
    /// A decoder with the default options.
    #[must_use]
    pub fn new() -> Self {
        Self::with_options(InflateOptions::default())
    }

    /// A decoder with `options`.
    #[must_use]
    pub fn with_options(options: InflateOptions) -> Self {
        Self::with_ceiling(options, WINDOW_SIZE)
    }

    /// A decoder whose matches reach at most `ceiling` bytes back.
    pub(crate) fn with_ceiling(options: InflateOptions, ceiling: usize) -> Self {
        Self {
            core: Core::new(ceiling),
            window: Window::new(ceiling, options.history, options.transfer),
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
    /// [`InflateOptions::max_output`] bytes.
    pub fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let room = self.options.max_output.map_or(usize::MAX, |max| {
            usize::try_from(max.saturating_sub(self.total_out)).unwrap_or(usize::MAX)
        });
        let limited = room <= output.len();
        let len = room.min(output.len());
        let out = &mut output[..len];
        let (mut ip, mut op) = (0, 0);
        let status = match self.core.run(input, &mut ip, out, &mut op, &self.window) {
            Ok(Status::NeedsOutput) if limited => Err(DecodeError::OutputLimit),
            other => other,
        };
        match status {
            Ok(status) => {
                if status != Status::Done {
                    self.window.update(&out[..op]);
                }
                self.total_out += op as u64;
                Ok(Progress {
                    consumed: ip,
                    produced: op,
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
        self.reset_with(self.options, WINDOW_SIZE);
    }

    /// Makes `dict` the history before the stream, as a preset
    /// dictionary.
    pub(crate) fn preset_dictionary(&mut self, dict: &[u8]) {
        self.window.preset(dict);
    }

    /// Starts over with other options and window ceiling.
    pub(crate) fn reset_with(&mut self, options: InflateOptions, ceiling: usize) {
        self.core.reset(ceiling);
        if options.history != self.options.history || options.transfer != self.options.transfer {
            self.window = Window::new(ceiling, options.history, options.transfer);
        } else {
            self.window.clear(ceiling);
        }
        self.options = options;
        self.total_out = 0;
        self.error = None;
    }
}

/// Decodes a whole raw DEFLATE stream.
///
/// The output buffer is the history, so no window is kept or copied;
/// [`InflateOptions::history`] and [`InflateOptions::transfer`] do not
/// apply.
///
/// # Errors
///
/// A [`DecodeError`] for malformed input; [`DecodeError::Truncated`] if
/// the input ends before the stream, [`DecodeError::TrailingData`] if
/// bytes follow it, and [`DecodeError::OutputLimit`] beyond
/// [`InflateOptions::max_output`].
pub fn inflate(input: &[u8], options: &InflateOptions) -> Result<Vec<u8>, DecodeError> {
    let mut out = Vec::new();
    let consumed = inflate_append(input, &mut out, options.max_output, WINDOW_SIZE, None, true)?;
    if consumed != input.len() {
        return Err(DecodeError::TrailingData);
    }
    Ok(out)
}

/// Decodes one raw DEFLATE stream from the start of `input`, appending it
/// to `out`, whose earlier contents are not history. Returns the input
/// bytes consumed. `limit` bounds the appended bytes. `first` is false for
/// the later streams of the input (gzip members).
pub(crate) fn inflate_append(
    input: &[u8],
    out: &mut Vec<u8>,
    limit: Option<u64>,
    ceiling: usize,
    dict: Option<&[u8]>,
    first: bool,
) -> Result<usize, DecodeError> {
    let base = out.len();
    let limit = limit.map_or(usize::MAX, |l| usize::try_from(l).unwrap_or(usize::MAX));
    let mut core = Core::new(ceiling);
    let mut window = Window::new(ceiling, HistoryPolicy::Eager, WindowTransfer::Compact);
    if let Some(dict) = dict {
        window.preset(dict);
    }
    // A first guess of the output size; it doubles as needed. The buffer
    // is replaced by a zeroed allocation, which the allocator can map
    // lazily, rather than grown and filled. Only the first stream guesses
    // from the input length: `input` also holds the streams after this one
    // (gzip members), and zero-filling a guess from all of it for every
    // stream would make many small members quadratic.
    let guess = if first {
        input.len().saturating_mul(4)
    } else {
        0
    };
    let mut size = guess.clamp(1024, 1 << 26).min(limit);
    let (mut ip, mut op) = (0, 0);
    loop {
        if out.capacity() >= base + size {
            out.resize(base + size, 0);
        } else {
            let mut bigger = vec![0u8; base + size];
            bigger[..base + op].copy_from_slice(&out[..base + op]);
            *out = bigger;
        }
        let error = match core.run(input, &mut ip, &mut out[base..], &mut op, &window) {
            Ok(Status::Done) => {
                out.truncate(base + op);
                return Ok(ip);
            }
            Ok(Status::NeedsInput) => DecodeError::Truncated,
            Ok(Status::NeedsOutput) if size >= limit => DecodeError::OutputLimit,
            Ok(Status::NeedsOutput) => {
                size = size.saturating_mul(2).min(limit);
                continue;
            }
            Err(error) => error,
        };
        out.truncate(base);
        return Err(error);
    }
}
