//! The one-shot decoder.

use alloc::vec::Vec;

use super::DecodeOptions;
use super::block::BlockDecoder;
use super::execute::{History, SLACK};
use crate::checksum::Xxh64;
use crate::deflate::DecodeError;
use crate::zstd::frame::{BLOCK_HEADER, Block, BlockKind, Frame, Header, Parsed, read_header};
use crate::zstd::{Dictionary, FormatError};

/// The room for output that is made at once, at most: 64 MiB, or 16 times
/// the input if that is more. A frame that decodes to more makes it grow.
const ROOM: usize = 64 << 20;

/// The least length of an input for which room is made at once if the size
/// of the content is not known. The blocks of a shorter one are decoded
/// first, which tells how much they need.
const GUESS_MIN: usize = 4 << 10;

/// Decodes all frames of `input`, and leaves out skippable ones.
///
/// ```
/// use titanium_press::zstd::{DecodeOptions, decompress};
///
/// // A frame with a single raw block.
/// let frame = b"\x28\xB5\x2F\xFD\x20\x05\x29\x00\x00hello";
/// let data = decompress(frame, &DecodeOptions::default());
/// assert_eq!(data, Ok(b"hello".to_vec()));
/// ```
///
/// # Errors
///
/// A [`DecodeError`] if a frame is malformed or needs a dictionary, the
/// input ends too early or goes on with something else than a frame, or an
/// option does not allow it.
pub fn decompress(input: &[u8], options: &DecodeOptions) -> Result<Vec<u8>, DecodeError> {
    decompress_all(input, options, None)
}

/// Decodes all frames of `input` like [`decompress`], with a dictionary.
///
/// # Errors
///
/// Those of [`decompress`], and [`DecodeError::DictionaryMismatch`] if a
/// frame names another dictionary.
pub fn decompress_with_dictionary(
    input: &[u8],
    options: &DecodeOptions,
    dictionary: &Dictionary,
) -> Result<Vec<u8>, DecodeError> {
    decompress_all(input, options, Some(dictionary))
}

fn decompress_all(
    input: &[u8],
    options: &DecodeOptions,
    dictionary: Option<&Dictionary>,
) -> Result<Vec<u8>, DecodeError> {
    let mut decoder = OneShot {
        input,
        at: 0,
        out: Vec::new(),
        len: 0,
        options,
        dictionary,
        blocks: BlockDecoder::new(),
    };
    loop {
        match next_header(&mut decoder.at, input, options)? {
            Header::Frame(frame) => decoder.frame(&frame)?,
            Header::Skippable(len) => {
                let rest = input.len() - decoder.at;
                let len = usize::try_from(len).unwrap_or(usize::MAX);
                if len > rest {
                    return Err(DecodeError::Truncated);
                }
                decoder.at += len;
            }
        }
        if decoder.at == input.len() {
            return Ok(decoder.finish());
        }
        if !options.multi_frame {
            return Err(DecodeError::TrailingData);
        }
    }
}

/// Reads the header of the frame at `at`, and moves `at` past it.
fn next_header(
    at: &mut usize,
    input: &[u8],
    options: &DecodeOptions,
) -> Result<Header, DecodeError> {
    let parsed = read_header(&input[*at..]).map_err(|error| after_first(error, *at > 0))?;
    let Parsed::Header(header, len) = parsed else {
        return Err(DecodeError::Truncated);
    };
    if let Header::Frame(frame) = header {
        check_window(&frame, options)?;
    }
    *at += len;
    Ok(header)
}

/// The error for a header that is not the first one if `more`: then what
/// is not a frame is trailing data.
pub(super) fn after_first(error: FormatError, more: bool) -> DecodeError {
    if more && error == FormatError::MagicNumber {
        DecodeError::TrailingData
    } else {
        error.into()
    }
}

/// Checks the window of a frame.
pub(super) fn check_window(frame: &Frame, options: &DecodeOptions) -> Result<(), FormatError> {
    if frame.window > options.max_window {
        return Err(FormatError::WindowTooLarge);
    }
    Ok(())
}

/// Checks that `dictionary` is the one that a frame names, if any.
pub(super) fn check_dictionary(
    frame: &Frame,
    dictionary: Option<&Dictionary>,
) -> Result<(), DecodeError> {
    let expected = frame.dictionary;
    if expected == 0 {
        return Ok(());
    }
    let actual = dictionary
        .ok_or(DecodeError::DictionaryRequired { id: expected })?
        .id();
    if actual != expected {
        return Err(DecodeError::DictionaryMismatch { expected, actual });
    }
    Ok(())
}

/// How much more may be decoded in a frame.
#[derive(Clone, Copy)]
pub(super) struct Budget {
    /// Until the output limit.
    output: u64,
    /// Until the end of the content, if its size is known.
    content: Option<u64>,
}

impl Budget {
    /// The budget at the start of a frame, `done` bytes after the start of
    /// the output.
    pub(super) fn new(frame: &Frame, options: &DecodeOptions, done: u64) -> Self {
        Self {
            output: options.max_output.unwrap_or(u64::MAX).saturating_sub(done),
            content: frame.content_size,
        }
    }

    /// The most bytes that the next block may have, of `block_max`.
    pub(super) fn room(&self, block_max: usize) -> usize {
        let left = self.content.unwrap_or(u64::MAX).min(self.output);
        left.min(block_max as u64) as usize
    }

    /// Takes the size of a block.
    pub(super) fn take(&mut self, size: usize) -> Result<(), DecodeError> {
        let size = size as u64;
        if let Some(content) = &mut self.content {
            *content = content
                .checked_sub(size)
                .ok_or(DecodeError::Zstd(FormatError::ContentSize))?;
        }
        self.output = self
            .output
            .checked_sub(size)
            .ok_or(DecodeError::OutputLimit)?;
        Ok(())
    }

    /// Checks that nothing is missing at the end of the frame.
    pub(super) fn finish(&self) -> Result<(), FormatError> {
        match self.content {
            None | Some(0) => Ok(()),
            Some(_) => Err(FormatError::ContentSize),
        }
    }
}

struct OneShot<'a> {
    input: &'a [u8],
    /// The bytes of the input that are done.
    at: usize,
    /// The output, and room for more.
    out: Vec<u8>,
    /// The length of the output.
    len: usize,
    options: &'a DecodeOptions,
    dictionary: Option<&'a Dictionary>,
    blocks: BlockDecoder,
}

impl OneShot<'_> {
    /// Decodes a frame after its header.
    fn frame(&mut self, frame: &Frame) -> Result<(), DecodeError> {
        check_dictionary(frame, self.dictionary)?;
        let block_max = frame.block_max();
        let mut budget = Budget::new(frame, self.options, self.len as u64);
        self.blocks
            .start(self.dictionary.and_then(Dictionary::start));
        let history = History {
            before: self.dictionary.map_or(&[], Dictionary::content),
            window: usize::try_from(frame.window).unwrap_or(usize::MAX),
            later: false,
        };
        let start = self.len;
        let rest = &self.input[self.at..];
        if frame.content_size.is_some() || rest.len() >= GUESS_MIN {
            self.reserve(size_max(rest, frame));
        }

        let mut hash = Xxh64::new();
        loop {
            let header = self.take(BLOCK_HEADER)?;
            let header = header.first_chunk().ok_or(DecodeError::Truncated)?;
            let block = Block::read(*header, block_max)?;
            let payload = self.take(block.payload())?;
            let from = self.len;
            match block.kind {
                BlockKind::Raw | BlockKind::Rle => {
                    budget.take(block.size)?;
                    self.grow(block.size);
                    let out = &mut self.out[from..from + block.size];
                    if block.kind == BlockKind::Raw {
                        out.copy_from_slice(payload);
                    } else {
                        out.fill(payload[0]);
                    }
                    self.len += block.size;
                }
                BlockKind::Compressed => {
                    let block = self.blocks.prepare(payload, block_max)?;
                    let end = from + budget.room(block_max) + SLACK;
                    let end = self
                        .out
                        .get_mut(start..end)
                        .and_then(|out| self.blocks.run(&block, out, from - start, history));
                    let size = if let Some(end) = end {
                        let size = start + end - from;
                        budget.take(size)?;
                        size
                    } else {
                        let size = self.blocks.sequences(&block, block_max)?;
                        budget.take(size)?;
                        self.grow(size);
                        let out = &mut self.out[start..];
                        self.blocks.finish(&block, out, from - start, history)?;
                        size
                    };
                    self.len += size;
                }
            }
            if frame.checksum {
                hash.update(&self.out[from..self.len]);
            }
            if block.last {
                break;
            }
        }
        budget.finish()?;
        if frame.checksum {
            let bytes = self.take(4)?;
            let bytes = bytes.first_chunk().ok_or(DecodeError::Truncated)?;
            check_hash(*bytes, &hash)?;
        }
        Ok(())
    }
}

/// Checks the checksum at the end of a frame.
pub(super) fn check_hash(bytes: [u8; 4], hash: &Xxh64) -> Result<(), DecodeError> {
    let expected = u32::from_le_bytes(bytes);
    let actual = hash.value() as u32;
    if expected != actual {
        return Err(DecodeError::ChecksumMismatch { expected, actual });
    }
    Ok(())
}

impl<'a> OneShot<'a> {
    /// The output, without much memory after it.
    fn finish(self) -> Vec<u8> {
        let mut out = self.out;
        out.truncate(self.len);
        if out.capacity() - out.len() > out.len() / 4 + GUESS_MIN {
            out.shrink_to_fit();
        }
        out
    }

    /// Takes the next `len` bytes of the input.
    fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        let rest = &self.input[self.at..];
        let bytes = rest.get(..len).ok_or(DecodeError::Truncated)?;
        self.at += len;
        Ok(bytes)
    }

    /// Makes room for `size` bytes that are expected, within limits.
    fn reserve(&mut self, size: u64) {
        let limit = self.options.max_output.unwrap_or(u64::MAX);
        let size = size.min(limit.saturating_sub(self.len as u64));
        let most = ROOM.max(self.input.len().saturating_mul(16));
        let size = usize::try_from(size).map_or(most, |size| size.min(most));
        let len = self.len.saturating_add(size).saturating_add(SLACK);
        if len <= self.out.len() {
            return;
        }
        if self.out.is_empty() {
            // Memory that is zero already is not written.
            self.out = alloc::vec![0; len];
        } else {
            self.out.resize(len.max(2 * self.len), 0);
        }
    }

    /// Makes room for `size` more bytes and what may be written after them.
    fn grow(&mut self, size: usize) {
        let len = self.len + size + SLACK;
        if len > self.out.len() {
            self.out.resize(len.max(2 * self.len), 0);
        }
    }
}

/// An upper bound of what the blocks at the start of `input` decode to,
/// from their headers. It is only for reserving memory: where they are
/// malformed, it ends.
fn size_max(input: &[u8], frame: &Frame) -> u64 {
    let block_max = frame.block_max();
    let mut size = 0;
    let mut rest = input;
    while let Some((header, after)) = rest.split_first_chunk() {
        let Ok(block) = Block::read(*header, block_max) else {
            break;
        };
        size += match block.kind {
            BlockKind::Raw | BlockKind::Rle => block.size as u64,
            BlockKind::Compressed => block_max as u64,
        };
        let Some(next) = after.get(block.payload()..) else {
            break;
        };
        rest = next;
        if block.last {
            break;
        }
    }
    frame.content_size.map_or(size, |content| content.min(size))
}
