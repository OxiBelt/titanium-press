//! The xz decoders.
//!
//! One state machine ([`Machine`]) reads the container and the chunks and
//! finds every error, for the streaming decoder as for the one-shot one.
//! They differ only in where the data goes ([`sink`]).

mod chunk;
mod lzma;
mod machine;
mod range;
mod sink;

use alloc::vec::Vec;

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
