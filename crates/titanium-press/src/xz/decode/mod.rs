//! The xz decoders.
//!
//! One state machine ([`Machine`]) reads the container and the chunks and
//! finds every error, for the streaming decoder as for the one-shot one.
//! They differ only in where the data goes ([`sink`]).

mod chunk;
mod lzma;
mod machine;
#[cfg(feature = "std")]
mod parallel;
mod range;
mod sink;

use alloc::vec::Vec;
#[cfg(feature = "std")]
use core::num::NonZeroUsize;

use self::machine::Machine;
use self::sink::{Kept, Slice, Whole};
use crate::deflate::{DecodeError, Progress, Status};

/// Options of the xz decoders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DecodeOptions {
    /// The most output to decode (default: no limit). More is
    /// [`DecodeError::OutputLimit`].
    pub max_output: Option<u64>,
    /// The largest dictionary, in bytes, that a block may declare (default:
    /// any, which is up to 4 GiB). More is
    /// [`FormatError::DictionaryTooLarge`](super::FormatError::DictionaryTooLarge).
    ///
    /// The streaming decoder holds as much of its latest output as the
    /// dictionary size says, though never more than it has decoded. Without
    /// a limit a long hostile stream can make it hold up to 4 GiB. The
    /// one-shot decoder needs no memory for the dictionary.
    pub max_dictionary: Option<u32>,
    /// Read the streams that follow the first one, and the padding between
    /// them (default `true`). When `false`, the streaming decoder stops
    /// after the first stream and the one-shot decoder reports the bytes
    /// after it as trailing data.
    pub multi_stream: bool,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            max_output: None,
            max_dictionary: None,
            multi_stream: true,
        }
    }
}

/// A streaming xz decoder.
///
/// It behaves like [`Inflater`](crate::deflate::Inflater): any split of
/// the input and output gives the same result and an error is returned
/// again by every later call. [`Status::Done`] means the input so far ends
/// with a complete stream. With [`DecodeOptions::multi_stream`], more input
/// after that is padding or starts the next stream, and anything else is
/// [`DecodeError::TrailingData`]; without it, the decoder consumes nothing
/// after the first stream.
///
/// The decoder passes the data of a block on before it has seen the
/// integrity check, which comes last.
pub struct Decoder {
    machine: Machine,
    kept: Kept,
    total_out: u64,
    error: Option<DecodeError>,
}

impl core::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Decoder")
            .field("options", &self.machine.options)
            .field("stage", &self.machine.stage)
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

impl Decoder {
    /// A decoder with the default options.
    #[must_use]
    pub fn new() -> Self {
        Self::with_options(DecodeOptions::default())
    }

    /// A decoder with `options`.
    #[must_use]
    pub fn with_options(options: DecodeOptions) -> Self {
        Self {
            machine: Machine::new(options),
            kept: Kept::default(),
            total_out: 0,
            error: None,
        }
    }

    /// Whether the input so far ends with a complete stream, or with
    /// padding after one that may end there: a multiple of four bytes.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.error.is_none() && self.machine.is_done()
    }

    /// Whether the decoder reads on if more input follows: always, unless
    /// [`DecodeOptions::multi_stream`] is off and the first stream has
    /// ended.
    #[must_use]
    pub fn accepts_input(&self) -> bool {
        self.machine.options.multi_stream || !self.is_done()
    }

    /// The bytes decoded so far, over all streams.
    #[must_use]
    pub fn total_out(&self) -> u64 {
        self.total_out
    }

    /// Starts over for a new stream with the same options. The decoder
    /// keeps its memory.
    pub fn reset(&mut self) {
        self.machine.reset();
        self.kept.reset();
        self.total_out = 0;
        self.error = None;
    }

    /// Decodes from `input` into `output`; see [`Decoder`].
    ///
    /// # Errors
    ///
    /// [`DecodeError::Xz`] for a malformed or unsupported stream,
    /// [`DecodeError::TrailingData`] for bytes after a stream that are
    /// neither padding nor another one, and [`DecodeError::OutputLimit`].
    pub fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let mut rest = input;
        let mut sink = Slice {
            kept: &mut self.kept,
            output,
            produced: 0,
        };
        match self.machine.run(&mut rest, &mut sink) {
            Ok(mut status) => {
                // Filtered output that had no room needs no more input.
                if status == Status::NeedsInput && !sink.flush() {
                    status = Status::NeedsOutput;
                }
                let produced = sink.produced;
                self.total_out += produced as u64;
                Ok(Progress {
                    consumed: input.len() - rest.len(),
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
}

/// Decodes a whole xz file: every stream in it.
///
/// # Errors
///
/// [`DecodeError::Xz`] for a malformed or unsupported stream,
/// [`DecodeError::Truncated`] if the input ends inside a stream or its
/// padding, [`DecodeError::TrailingData`] if bytes after a stream are
/// neither padding nor another one, or are there with
/// [`DecodeOptions::multi_stream`] off, and [`DecodeError::OutputLimit`].
pub fn decompress(input: &[u8], options: &DecodeOptions) -> Result<Vec<u8>, DecodeError> {
    let mut sink = Whole::default();
    let mut rest = input;
    match Machine::new(*options).run(&mut rest, &mut sink)? {
        Status::Done if rest.is_empty() => Ok(sink.into_output()),
        Status::Done => Err(DecodeError::TrailingData),
        _ => Err(DecodeError::Truncated),
    }
}

/// Decodes a whole xz file like [`decompress`], on up to `threads` threads,
/// one of which is the calling one.
///
/// The result, or the error, is the same as that of [`decompress`]. Several
/// threads only help with a file that has places where they can start:
///
/// - Several blocks. The `xz` program writes them with `--block-size`, and
///   with `-T0`, which is the default since version 5.6. There a block has
///   24 MiB of data at the default level, so smaller files have only one.
/// - Several streams, one after the other.
/// - Dictionary resets inside a block. 7-Zip and fast-lzma2 can write them
///   when they compress on several threads.
///
/// Any other file takes the time of one thread. What a bit in it means
/// depends on all the data before it, back to the last of these places, so
/// no thread can start in between. If the check is SHA-256, or a block has
/// other filters than LZMA2, one thread has to go over the whole block again
/// after several have decoded it.
///
/// This allocates the whole output before it decodes any data, with the size
/// that the file claims to have. If that is more than
/// [`max_output`](DecodeOptions::max_output), or if a part of the file claims
/// more than 7100 times its length, which no valid data reaches, no output is
/// allocated here. Where the system hands out memory on demand, only what is
/// decoded counts.
///
/// If there is an error in the file, each thread stops at the end of the
/// chunk that it decodes, which has at most 2 MiB of data, and [`decompress`]
/// starts over. With a processor for each thread this takes up to about twice
/// the time of [`decompress`], the time of a chunk, and the time to read all
/// headers of the file, which is short unless it has little else. All threads
/// together work longer than that. A valid file of nothing but tiny blocks or
/// streams, of less than 1 KiB on average, can also take about twice the time.
///
/// ```
/// use std::thread::available_parallelism;
/// use titanium_press::xz::{DecodeOptions, decompress, decompress_parallel};
///
/// // An empty stream, twice.
/// let stream = [
///     0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x04, 0xe6, 0xd6, 0xb4,
///     0x46, 0x00, 0x00, 0x00, 0x00, 0x1c, 0xdf, 0x44, 0x21, 0x1f, 0xb6,
///     0xf3, 0x7d, 0x01, 0x00, 0x00, 0x00, 0x00, 0x04, 0x59, 0x5a,
/// ];
/// let file = [stream, stream].concat();
/// let options = DecodeOptions::default();
/// let data = decompress_parallel(&file, &options, available_parallelism()?);
/// assert_eq!(data, decompress(&file, &options));
/// # Ok::<(), std::io::Error>(())
/// ```
///
/// # Errors
///
/// As [`decompress`].
#[cfg(feature = "std")]
pub fn decompress_parallel(
    input: &[u8],
    options: &DecodeOptions,
    threads: NonZeroUsize,
) -> Result<Vec<u8>, DecodeError> {
    if threads.get() > 1
        && let Some(output) = parallel::decode(input, options, threads.get(), parallel::LEAST)
    {
        return Ok(output);
    }
    decompress(input, options)
}
