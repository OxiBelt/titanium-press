//! The bzip2 decoders.

mod bits;
mod block;
mod code;
mod column;
mod inverse;
mod random;
mod runs;
#[cfg(test)]
mod tests;

use alloc::vec::Vec;

use super::crc::{Crc, combine};
use super::{BLOCK_START, BLOCK_UNIT, FormatError, MAGIC, STREAM_END};
use crate::deflate::{DecodeError, Progress, Status};
pub(super) use bits::{Bits, Left};
pub(super) use block::Block;
#[cfg(feature = "std")]
pub(super) use runs::Measure;
pub(super) use runs::{Expander, append, measure};

/// Options of the bzip2 decoders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DecodeOptions {
    /// The most bytes that may be decoded; more is
    /// [`DecodeError::OutputLimit`]. `None`, the default, is unlimited.
    pub max_output: Option<u64>,
    /// Read the streams that follow the first one (default `true`). When
    /// `false`, the streaming decoder stops after the first stream and the
    /// one-shot decoder reports the bytes after it as trailing data.
    pub multi_stream: bool,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            max_output: None,
            multi_stream: true,
        }
    }
}

/// Why a step of a decoder did not come to its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    /// It needs more input.
    Input,
    /// The input is not a bzip2 stream.
    Invalid(FormatError),
}

impl From<FormatError> for Stop {
    fn from(error: FormatError) -> Self {
        Self::Invalid(error)
    }
}

impl From<FormatError> for DecodeError {
    fn from(error: FormatError) -> Self {
        Self::Bzip2(error)
    }
}

/// What a stream has next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// The byte of the header with this number.
    Header(usize),
    /// A block or the end.
    Next,
    Block,
    /// The checksum of the blocks.
    Checksum,
    /// Nothing: the stream has ended.
    End,
}

/// What [`Reader::read`] came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    /// The end of a block: its text is there.
    Block,
    /// The end of a stream.
    End,
}

/// The most bytes of a block in the stream that `input` starts with; `None`
/// if it does not have a whole and valid header.
#[cfg(feature = "std")]
pub(super) fn level(input: &[u8]) -> Option<usize> {
    let digit = *input.strip_prefix(&MAGIC)?.first()?;
    matches!(digit, b'1'..=b'9').then(|| usize::from(digit - b'0') * BLOCK_UNIT)
}

/// Reads streams block by block.
pub(super) struct Reader {
    stage: Stage,
    /// Whether this stream follows another one.
    is_later: bool,
    /// The most bytes that a block of this stream has before the runs in it
    /// are expanded.
    max_len: usize,
    /// The checksum of the blocks of this stream, and the one that it says
    /// they have.
    checksum: u32,
    expected: u32,
    left: Left,
    block: Block,
}

impl Reader {
    fn new() -> Self {
        Self {
            stage: Stage::Header(0),
            is_later: false,
            max_len: 0,
            checksum: 0,
            expected: 0,
            left: Left::default(),
            block: Block::new(),
        }
    }

    /// A reader that is at the bit `bit` of `input`, where a block or the end
    /// of a stream starts, with the state after the blocks before it.
    /// Returns it with the position of the next byte.
    #[cfg(feature = "std")]
    pub(super) fn at(input: &[u8], bit: u64, max_len: usize, checksum: u32) -> (Self, usize) {
        let (left, pos) = Left::at(input, bit);
        let reader = Self {
            stage: Stage::Next,
            max_len,
            checksum,
            left,
            ..Self::new()
        };
        (reader, pos)
    }

    /// Starts over with a new input and the same memory.
    fn reset(&mut self) {
        self.stage = Stage::Header(0);
        self.is_later = false;
        self.left = Left::default();
    }

    /// Reads `input` from `pos` on to the end of the next block or stream.
    /// Returns `None` if the input ends before that; it is consumed then,
    /// and the next call goes on with what follows it.
    fn read(&mut self, input: &[u8], pos: &mut usize) -> Result<Option<Event>, DecodeError> {
        let mut bits = Bits::new(&input[*pos..], self.left);
        let result = self.read_bits(&mut bits);
        self.left = bits.left();
        *pos += bits.consumed();
        match result {
            Ok(Event::End) if self.expected != self.checksum => {
                Err(DecodeError::ChecksumMismatch {
                    expected: self.expected,
                    actual: self.checksum,
                })
            }
            Ok(event) => Ok(Some(event)),
            Err(Stop::Input) => Ok(None),
            Err(Stop::Invalid(FormatError::InvalidHeader)) if self.is_later => {
                Err(DecodeError::TrailingData)
            }
            Err(Stop::Invalid(error)) => Err(error.into()),
        }
    }

    fn read_bits(&mut self, bits: &mut Bits<'_>) -> Result<Event, Stop> {
        loop {
            self.stage = match self.stage {
                Stage::Header(at) => {
                    let byte = bits.take(8)? as u8;
                    match (MAGIC.get(at), byte) {
                        (Some(magic), _) if byte == *magic => Stage::Header(at + 1),
                        (None, b'1'..=b'9') => {
                            self.max_len = usize::from(byte - b'0') * BLOCK_UNIT;
                            self.checksum = 0;
                            Stage::Next
                        }
                        _ => return Err(FormatError::InvalidHeader.into()),
                    }
                }
                Stage::Next => match bits.take(48)? {
                    BLOCK_START => {
                        self.block.start();
                        Stage::Block
                    }
                    STREAM_END => Stage::Checksum,
                    _ => return Err(FormatError::InvalidBlockHeader.into()),
                },
                Stage::Block => {
                    self.block.read(bits, self.max_len)?;
                    self.checksum = combine(self.checksum, self.block.checksum());
                    self.stage = Stage::Next;
                    return Ok(Event::Block);
                }
                Stage::Checksum => {
                    self.expected = bits.take(32)? as u32;
                    bits.align();
                    self.stage = Stage::End;
                    return Ok(Event::End);
                }
                Stage::End => {
                    self.is_later = true;
                    Stage::Header(0)
                }
            };
        }
    }
}

/// A streaming bzip2 decoder.
///
/// Any split of the input and output gives the same result, and an error is
/// returned again by every later call. The decoder takes in a whole block,
/// up to 900 000 bytes that may stand for more, before it gives out any of
/// its data, and only if the checksum of the block is right.
///
/// [`Status::Done`] means that the input so far ends with a complete stream.
/// With [`DecodeOptions::multi_stream`], more input after that starts the
/// next stream, and input that is not a bzip2 header is
/// [`DecodeError::TrailingData`]; without it, the decoder consumes nothing
/// after the first stream.
pub struct Decoder {
    reader: Reader,
    options: DecodeOptions,
    /// Whether the data of a block is being given out.
    is_writing: bool,
    expander: Expander,
    total_out: u64,
    error: Option<DecodeError>,
}

impl core::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Decoder")
            .field("options", &self.options)
            .field("stage", &self.reader.stage)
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
            reader: Reader::new(),
            options,
            is_writing: false,
            expander: Expander::default(),
            total_out: 0,
            error: None,
        }
    }

    /// Whether the input so far ends with a complete stream.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.reader.stage == Stage::End && self.error.is_none()
    }

    /// Whether the decoder reads on if more input follows: always, unless
    /// [`DecodeOptions::multi_stream`] is off and the first stream has
    /// ended.
    #[must_use]
    pub fn accepts_input(&self) -> bool {
        self.options.multi_stream || !self.is_done()
    }

    /// The bytes decoded so far, over all streams.
    #[must_use]
    pub fn total_out(&self) -> u64 {
        self.total_out
    }

    /// Starts over for a new stream with the same options and memory.
    pub fn reset(&mut self) {
        self.reader.reset();
        self.is_writing = false;
        self.total_out = 0;
        self.error = None;
    }

    /// Decodes from `input` into `output`; see [`Decoder`].
    ///
    /// # Errors
    ///
    /// A [`DecodeError`] for a malformed stream, a checksum mismatch,
    /// trailing data or an exceeded output limit.
    pub fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let (mut consumed, mut produced) = (0, 0);
        match self.run(input, &mut consumed, output, &mut produced) {
            Ok(status) => Ok(Progress {
                consumed,
                produced,
                status,
            }),
            Err(error) => {
                self.error = Some(error.clone());
                Err(error)
            }
        }
    }

    fn run(
        &mut self,
        input: &[u8],
        ip: &mut usize,
        output: &mut [u8],
        op: &mut usize,
    ) -> Result<Status, DecodeError> {
        loop {
            if self.is_writing {
                let start = *op;
                let is_all = self.expander.write(self.reader.block.text(), output, op);
                self.total_out += (*op - start) as u64;
                if !is_all {
                    return Ok(Status::NeedsOutput);
                }
                self.is_writing = false;
            }
            if self.reader.stage == Stage::End && (!self.options.multi_stream || *ip == input.len())
            {
                return Ok(Status::Done);
            }
            match self.reader.read(input, ip)? {
                None => return Ok(Status::NeedsInput),
                Some(Event::End) => {}
                Some(Event::Block) => {
                    self.check_block()?;
                    self.expander = Expander::default();
                    self.is_writing = true;
                }
            }
        }
    }

    /// Checks the data of a block before any of it is given out.
    fn check_block(&self) -> Result<(), DecodeError> {
        let block = &self.reader.block;
        let data = measure(block.text());
        let room = self.options.max_output.map(|max| max - self.total_out);
        if room.is_some_and(|room| data.len > room) {
            return Err(DecodeError::OutputLimit);
        }
        check(data.is_cut, block.checksum(), data.checksum)
    }
}

/// The errors of a block that is within the output limit: whether its text
/// is cut, and the checksum that it says its data has and the one that the
/// data has.
fn check(is_cut: bool, expected: u32, actual: u32) -> Result<(), DecodeError> {
    if is_cut {
        Err(FormatError::MissingRunLength.into())
    } else if expected != actual {
        Err(DecodeError::ChecksumMismatch { expected, actual })
    } else {
        Ok(())
    }
}

/// Decodes a whole bzip2 input: every stream, one after the other, unless
/// [`DecodeOptions::multi_stream`] is off.
///
/// # Errors
///
/// A [`DecodeError`]; [`DecodeError::Truncated`] if the input ends inside a
/// stream and [`DecodeError::TrailingData`] if the bytes after a stream do
/// not start another one, or if there are any with
/// [`DecodeOptions::multi_stream`] off.
pub fn decompress(input: &[u8], options: &DecodeOptions) -> Result<Vec<u8>, DecodeError> {
    let mut out = Vec::new();
    decode_rest(Reader::new(), input, 0, &mut out, options)?;
    Ok(out)
}

/// Decodes `input` from `pos` on, where `reader` is, and appends the data to
/// `out`, which has that of all blocks before.
pub(super) fn decode_rest(
    mut reader: Reader,
    input: &[u8],
    mut pos: usize,
    out: &mut Vec<u8>,
    options: &DecodeOptions,
) -> Result<(), DecodeError> {
    loop {
        match reader.read(input, &mut pos)? {
            None => return Err(DecodeError::Truncated),
            Some(Event::Block) => {
                let start = out.len();
                let room = options
                    .max_output
                    .map_or(u64::MAX, |max| max - start as u64);
                let text = reader.block.text();
                out.reserve(text.len());
                let is_cut = append(text, out, room).ok_or(DecodeError::OutputLimit)?;
                let checksum = Crc::checksum(&out[start..]);
                check(is_cut, reader.block.checksum(), checksum)?;
            }
            Some(Event::End) if pos == input.len() => return Ok(()),
            Some(Event::End) if !options.multi_stream => return Err(DecodeError::TrailingData),
            Some(Event::End) => {}
        }
    }
}
