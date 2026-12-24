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

pub(crate) mod encode;
mod error;
mod fast;
mod huffman;
mod inflate;
#[cfg(feature = "std")]
pub(crate) mod parallel;
#[cfg(feature = "std")]
mod planes;
mod window;

use alloc::vec::Vec;
#[cfg(feature = "std")]
use core::num::NonZeroUsize;

pub(crate) use encode::build_lengths;
#[cfg(feature = "std")]
pub use encode::deflate_parallel;
pub use encode::{Deflater, Level, deflate};
pub use error::DecodeError;
pub use inflate::Status;

use inflate::Core;

pub(crate) use fast::backend as inflate_backend;
pub(crate) use fast::{copy_chunked, copy_from_window};
pub(crate) use inflate::copy_any;
pub(crate) use window::Window;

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

    /// Starts over for a new stream with other options.
    #[cfg(feature = "tokio")]
    pub(crate) fn reset_to(&mut self, options: InflateOptions) {
        self.reset_with(options, WINDOW_SIZE);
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
    let consumed = inflate_append(
        input,
        &mut out,
        options.max_output,
        WINDOW_SIZE,
        None,
        Expect::Input,
    )?;
    if consumed != input.len() {
        return Err(DecodeError::TrailingData);
    }
    Ok(out)
}

/// Decodes a whole raw DEFLATE stream on up to `threads` threads, one of
/// which is the calling one.
///
/// The result, or the error, is the same as that of [`inflate`]. A thread
/// can start only where the encoder has flushed: there the stream has an
/// empty stored block, which ends with the bytes `00 00 FF FF`. The
/// encoders of this crate flush after every [`Deflater::SEGMENT_LEN`]
/// bytes of input at levels 1 to 9, and tools that compress on several
/// threads after every block of theirs. A stream without such places
/// takes the time of one thread, and so does a short one. One that has few
/// of them and decodes to more than 32 times its length can take up to
/// twice as long as on one thread. More threads than processors save no
/// more time; with them, a stream that is made for it can even take several
/// times as long.
///
/// Besides the output, the threads need two bytes of memory for each byte
/// of output that is not complete yet: usually about 4 MiB for each thread
/// and at most 8 MiB, or more with more than 32 threads. Unlike [`inflate`],
/// they reserve the room for the output at once, from a guess: up to 32
/// times the length of the input, or 64 MiB, and at most the output limit.
/// That counts against systems that commit memory on reservation. If the
/// output is longer than the guess allows, it is copied once more at the
/// end and is in memory twice then.
///
/// ```
/// use std::thread::available_parallelism;
/// use titanium_press::deflate::{InflateOptions, Level, deflate, inflate_parallel};
///
/// let input = b"hello, hello ".repeat(200_000);
/// let stream = deflate(&input, Level::DEFAULT);
/// let threads = available_parallelism()?;
/// let output = inflate_parallel(&stream, &InflateOptions::default(), threads);
/// assert!(output == Ok(input));
/// # Ok::<(), std::io::Error>(())
/// ```
///
/// # Errors
///
/// As [`inflate`].
#[cfg(feature = "std")]
pub fn inflate_parallel(
    input: &[u8],
    options: &InflateOptions,
    threads: NonZeroUsize,
) -> Result<Vec<u8>, DecodeError> {
    let (out, consumed, ()) = parallel::inflate(
        input,
        options.max_output,
        WINDOW_SIZE,
        None,
        Expect::Input,
        threads,
    )?;
    if consumed != input.len() {
        return Err(DecodeError::TrailingData);
    }
    Ok(out)
}

/// What the one-shot decoder expects of the decoded size. It only sizes
/// allocations: any stream decodes the same whatever it expects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Expect {
    /// Nothing: the input also holds what follows the stream (the later
    /// gzip members), so its length says nothing about this stream.
    Nothing,
    /// The stream is most of the input: twice its length.
    Input,
    /// The size a container claims (the gzip ISIZE). It is untrusted: a
    /// claim beyond what the input can decode to counts as
    /// [`Expect::Input`].
    Claimed(u64),
}

/// The most capacity the one-shot decoder reserves before it has output
/// to show for it.
const RESERVE_CAP: usize = 1 << 26;
/// The most output of one DEFLATE input byte: four matches of 258 bytes,
/// each in two bits.
const MAX_RATIO: usize = 1032;
/// The one-shot output grows in zeroed steps of at most this many
/// bytes, which stay in cache until the decoder overwrites them.
const MAX_STEP: usize = 1 << 18;
/// The first step of the one-shot output.
const MIN_STEP: usize = 1 << 10;

impl Expect {
    /// The expected decoded size of a stream that starts `input`.
    fn size(self, input: usize) -> usize {
        let guess = input.saturating_mul(2);
        match self {
            Self::Nothing => 0,
            Self::Input => guess,
            Self::Claimed(claim) => match usize::try_from(claim) {
                Ok(claim) if claim <= input.saturating_mul(MAX_RATIO) => claim,
                _ => guess,
            },
        }
    }
}

/// The next length of the one-shot output after `len` bytes: steps that
/// double up to [`MAX_STEP`], stopping once at the expected size plus
/// the room the fast loop needs. The first step goes there if it is not
/// too far.
fn next_len(len: usize, expected: usize, limit: usize) -> usize {
    let target = match expected {
        0 => 0,
        _ => expected.saturating_add(fast::OUT_MARGIN),
    };
    let step = if len == 0 { target } else { len };
    let mut next = len.saturating_add(step.clamp(MIN_STEP, MAX_STEP));
    if len < target {
        next = next.min(target);
    }
    next.min(limit)
}

/// Decodes one raw DEFLATE stream from the start of `input`, appending it
/// to `out`, whose earlier contents are not history. Returns the input
/// bytes consumed. `limit` bounds the appended bytes.
///
/// The decoder needs initialized output, so the vector grows in zeroed
/// steps: zeroing is limited to a step past the end of the output, and a
/// step is still in cache when the decoder overwrites it. The capacity
/// is reserved from the expected size, bounded by [`RESERVE_CAP`] and
/// `limit`; beyond it, the vector grows by doubling. Only the first
/// stream of an input can expect anything from its length: `input` also
/// holds the streams after this one (gzip members), and sizing every
/// stream from all of it would make many small members quadratic.
pub(crate) fn inflate_append(
    input: &[u8],
    out: &mut Vec<u8>,
    limit: Option<u64>,
    ceiling: usize,
    dict: Option<&[u8]>,
    expect: Expect,
) -> Result<usize, DecodeError> {
    let start = Midway::start(ceiling, out.len());
    inflate_rest(start, input, out, limit, dict, expect)
}

/// A decoder that has decoded some of a stream, or nothing yet.
pub(crate) struct Midway {
    pub(crate) core: Core,
    /// The input bytes consumed so far.
    pub(crate) ip: usize,
    /// Where the output of the stream starts in the vector that ends with
    /// it.
    base: usize,
}

impl Midway {
    /// A decoder at the start of a stream.
    pub(crate) fn start(ceiling: usize, base: usize) -> Self {
        let core = Core::new(ceiling);
        Self { core, ip: 0, base }
    }
}

/// [`inflate_append`] for the rest of a stream. Its matches may still reach
/// back into `dict`.
pub(crate) fn inflate_rest(
    from: Midway,
    input: &[u8],
    out: &mut Vec<u8>,
    limit: Option<u64>,
    dict: Option<&[u8]>,
    expect: Expect,
) -> Result<usize, DecodeError> {
    let Midway {
        mut core,
        mut ip,
        base,
    } = from;
    let limit = limit.map_or(usize::MAX, |l| usize::try_from(l).unwrap_or(usize::MAX));
    let mut window = Window::new(core.ceiling, HistoryPolicy::Eager, WindowTransfer::Compact);
    if let Some(dict) = dict {
        window.preset(dict);
    }
    // `out[base..base + size]` is the output so far, `op` bytes, then
    // zeroed room. The first call has no room: an empty stream needs
    // none, and a stored block goes straight to the output.
    let mut op = out.len() - base;
    let mut size = op;
    let expected = expect.size(input.len());
    // The step that ends at the expected size adds the fast loop's room;
    // reserving it too keeps that step from doubling the capacity.
    if expected > size {
        out.reserve(
            expected
                .saturating_add(fast::OUT_MARGIN)
                .min(RESERVE_CAP)
                .min(limit)
                .saturating_sub(size),
        );
    }
    loop {
        let error = match core.run(input, &mut ip, &mut out[base..], &mut op, &window) {
            Ok(Status::Done) => {
                out.truncate(base + op);
                return Ok(ip);
            }
            Ok(Status::NeedsInput) => DecodeError::Truncated,
            Ok(Status::NeedsOutput) => {
                let stored = core.take_stored(input, &mut ip, limit - size);
                if !stored.is_empty() {
                    out.extend_from_slice(stored);
                    op += stored.len();
                    size += stored.len();
                    continue;
                }
                if size >= limit {
                    DecodeError::OutputLimit
                } else {
                    size = next_len(size, expected, limit);
                    out.resize(base + size, 0);
                    continue;
                }
            }
            Err(error) => error,
        };
        out.truncate(base);
        return Err(error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_are_bounded_by_the_input() {
        assert_eq!(Expect::Nothing.size(1000), 0);
        assert_eq!(Expect::Input.size(1000), 2000);
        assert_eq!(Expect::Claimed(5000).size(1000), 5000);
        assert_eq!(Expect::Claimed(0).size(1000), 0);
        assert_eq!(Expect::Claimed(1_032_000).size(1000), 1_032_000);
        // More than the input can decode to: the guess from its length.
        assert_eq!(Expect::Claimed(1_032_001).size(1000), 2000);
        assert_eq!(Expect::Claimed(u64::from(u32::MAX)).size(20), 40);
        assert_eq!(Expect::Claimed(u64::MAX).size(usize::MAX), usize::MAX);
    }

    #[test]
    fn steps_grow_and_stop_at_the_expected_size_and_limit() {
        for expected in [0, 1, 500, 5000, 300_000, 10_000_000] {
            for limit in [0, 1, 4000, 1 << 20, usize::MAX] {
                let target = if expected == 0 {
                    0
                } else {
                    expected + fast::OUT_MARGIN
                };
                let mut len = 0;
                let mut steps = 0;
                while len < limit && len < 50_000_000 {
                    let next = next_len(len, expected, limit);
                    assert!(next > len, "{expected} {limit} {len}");
                    assert!(next <= limit);
                    assert!(next - len <= MAX_STEP);
                    if len < target && target <= limit {
                        assert!(next <= target, "{expected} {limit} {len}");
                    }
                    len = next;
                    steps += 1;
                }
                // Doubling up to the largest step, then linear.
                assert!(steps <= 20 + 50_000_000 / MAX_STEP);
            }
        }
        // A first step reaches a small expected size and its slack.
        assert_eq!(next_len(0, 500, usize::MAX), 500 + fast::OUT_MARGIN);
        assert_eq!(next_len(0, 1000, usize::MAX), 1000 + fast::OUT_MARGIN);
        assert_eq!(next_len(0, 0, usize::MAX), MIN_STEP);
        assert_eq!(next_len(0, 0, 10), 10);
    }
}
