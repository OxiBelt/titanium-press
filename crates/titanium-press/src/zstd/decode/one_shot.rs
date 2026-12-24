//! The one-shot decoder.

use alloc::vec::Vec;
#[cfg(feature = "std")]
use std::num::NonZeroUsize;

use super::DecodeOptions;
use super::block::BlockDecoder;
use super::execute::{History, SLACK};
#[cfg(feature = "std")]
use super::parallel::{Checksum, Front, INPUT_PER_THREAD, Limits, PER_THREAD, decode};
use crate::checksum::Xxh64;
use crate::deflate::DecodeError;
use crate::zstd::frame::{BLOCK_HEADER, Block, BlockKind, Frame, Header, Parsed, read_header};
use crate::zstd::{Dictionary, FormatError};

/// The room for output that is made at once, at most: 64 MiB, or 16 times
/// the input if that is more. An input that decodes to more makes it grow.
const ROOM: usize = 64 << 20;

/// The least length of an input for which room is made at once if the size
/// of the content is not known. The blocks of a shorter one are decoded
/// first, which tells how much they need.
const GUESS_MIN: usize = 4 << 10;

/// The room up to which a failed allocation ends the program, like that of
/// any vector. More than this is only a guess, and less will do.
const SURE: usize = 1 << 20;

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
    OneShot::new(input, options, None).run()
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
    OneShot::new(input, options, Some(dictionary)).run()
}

/// Decodes all frames of `input` like [`decompress`], on up to `threads`
/// threads, one of which is the calling one.
///
/// The result, or the error, is the same as that of [`decompress`]. The
/// frames may come from any encoder. They are decoded one after the other,
/// and small ones on one thread: those of less than 8 KiB, and those whose
/// blocks cannot decode to 512 KiB.
///
/// ```
/// use std::num::NonZeroUsize;
/// use titanium_press::zstd::{DecodeOptions, Level, compress, decompress_parallel};
///
/// let input = b"hello, hello ".repeat(200_000);
/// let frame = compress(&input, Level::DEFAULT);
/// let threads = NonZeroUsize::new(3).unwrap();
/// let output = decompress_parallel(&frame, &DecodeOptions::default(), threads);
/// assert!(output == Ok(input));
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
    let mut decoder = OneShot::new(input, options, None);
    decoder.threads = threads.get();
    decoder.run()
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
    /// The most threads for a frame.
    #[cfg(feature = "std")]
    threads: usize,
    blocks: BlockDecoder,
}

impl OneShot<'_> {
    /// Decodes all frames.
    fn run(mut self) -> Result<Vec<u8>, DecodeError> {
        self.reserve();
        loop {
            match next_header(&mut self.at, self.input, self.options)? {
                Header::Frame(frame) => self.frame(&frame)?,
                Header::Skippable(len) => {
                    let rest = self.input.len() - self.at;
                    let len = usize::try_from(len).unwrap_or(usize::MAX);
                    if len > rest {
                        return Err(DecodeError::Truncated);
                    }
                    self.at += len;
                }
            }
            if self.at == self.input.len() {
                return Ok(self.finish());
            }
            if !self.options.multi_frame {
                return Err(DecodeError::TrailingData);
            }
        }
    }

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
        // The checksum of the output up to `hashed`.
        let (mut hash, mut hashed) = (Xxh64::new(), start);
        let mut ended = false;
        #[cfg(feature = "std")]
        if self.threads > 1 && self.dictionary.is_none() {
            ended = self.on_threads(frame, &mut budget, &mut hash, &mut hashed)?;
        }
        while !ended {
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
            if frame.checksum && hashed < self.len {
                hash.update(&self.out[hashed..self.len]);
                hashed = self.len;
            }
            ended = block.last;
        }
        budget.finish()?;
        if frame.checksum {
            hash.update(&self.out[hashed..self.len]);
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
    fn new(
        input: &'a [u8],
        options: &'a DecodeOptions,
        dictionary: Option<&'a Dictionary>,
    ) -> Self {
        Self {
            input,
            at: 0,
            out: Vec::new(),
            len: 0,
            options,
            dictionary,
            #[cfg(feature = "std")]
            threads: 1,
            blocks: BlockDecoder::new(),
        }
    }

    /// Decodes blocks of a frame on several threads, as far as that is
    /// possible, if the frame is long enough and may decode to enough.
    /// Returns whether that was the whole frame.
    #[cfg(feature = "std")]
    fn on_threads(
        &mut self,
        frame: &Frame,
        budget: &mut Budget,
        hash: &mut Xxh64,
        hashed: &mut usize,
    ) -> Result<bool, DecodeError> {
        let (most, len) = frame_max(&self.input[self.at..], frame);
        let most = usize::try_from(most / PER_THREAD as u64).unwrap_or(usize::MAX);
        let threads = self.threads.min(most).min(len / INPUT_PER_THREAD);
        if threads < 2 {
            return Ok(false);
        }
        let start = self.len;
        let limits = Limits {
            size: budget.room(usize::MAX),
            window: usize::try_from(frame.window).unwrap_or(usize::MAX),
        };
        let mut front = Front::new(self.input, self.at, frame.block_max());
        let mut checksum = frame.checksum.then_some(Checksum {
            hash: *hash,
            len: 0,
        });
        while let Some(needed) = decode(
            &mut front,
            &mut checksum,
            &mut self.out[start..],
            limits,
            threads,
        ) {
            self.grow_to(start + needed, start + front.place.start);
        }
        self.at = front.walk.at;
        self.len = start + front.place.start;
        budget.take(front.place.start)?;
        if let Some(checksum) = checksum {
            *hash = checksum.hash;
            *hashed = start + checksum.len;
        }
        if !front.walk.ended {
            self.blocks.start(Some(&front.start()?));
        }
        Ok(front.walk.ended)
    }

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

    /// Makes room for all bytes that are expected, within limits.
    fn reserve(&mut self) {
        let limit = self.options.max_output.unwrap_or(u64::MAX);
        let size = size_max(self.input).min(limit);
        let most = ROOM.max(self.input.len().saturating_mul(16));
        let size = usize::try_from(size).map_or(most, |size| size.min(most));
        self.out = zeroed(size.saturating_add(SLACK));
    }

    /// Makes room for `size` more bytes and what may be written after them.
    fn grow(&mut self, size: usize) {
        self.grow_to(self.len + size + SLACK, self.len);
    }

    /// Makes room for `len` bytes, or for twice the output so far of `done`
    /// bytes if there is as much memory.
    fn grow_to(&mut self, len: usize, done: usize) {
        if len > self.out.len() {
            let twice = len.max(done.saturating_mul(2));
            let more = twice - self.out.len();
            let enough = self.out.try_reserve_exact(more).is_ok();
            self.out.resize(if enough { twice } else { len }, 0);
        }
    }
}

/// A zeroed vector of `size` bytes, or of fewer if the system does not have
/// that many. Memory that is zero already is not written here.
fn zeroed(mut size: usize) -> Vec<u8> {
    while size > SURE {
        let mut probe = Vec::<u8>::new();
        let result = probe.try_reserve_exact(size);
        // Keeps the compiler from leaving the allocation out.
        core::hint::black_box(&probe);
        if result.is_ok() {
            break;
        }
        size /= 2;
    }
    alloc::vec![0; size]
}

/// An upper bound of what `input` decodes to, from the headers of its
/// frames and blocks. It is only for reserving memory: where they are
/// malformed, it ends, and it leaves out a short end of the input if the
/// size of its content is not known.
fn size_max(input: &[u8]) -> u64 {
    let mut size = 0_u64;
    let mut rest = input;
    while let Ok(Parsed::Header(header, len)) = read_header(rest) {
        rest = &rest[len..];
        let skipped = match header {
            Header::Skippable(len) => usize::try_from(len).ok(),
            Header::Frame(frame) => {
                let (most, len) = frame_max(rest, &frame);
                if frame.content_size.is_some() || rest.len() >= GUESS_MIN {
                    size = size.saturating_add(most);
                }
                Some(len)
            }
        };
        let Some(next) = skipped.and_then(|len| rest.get(len..)) else {
            break;
        };
        rest = next;
    }
    size
}

/// An upper bound of what the blocks at the start of `input` decode to, and
/// the length of the frame from there on.
fn frame_max(input: &[u8], frame: &Frame) -> (u64, usize) {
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
            rest = rest.get(4 * usize::from(frame.checksum)..).unwrap_or(&[]);
            break;
        }
    }
    let size = frame.content_size.map_or(size, |content| content.min(size));
    (size, input.len() - rest.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_expected_size_covers_all_frames() {
        // A raw block of 5 bytes, once with the size of the content.
        let known = b"\x28\xB5\x2F\xFD\x20\x05\x29\x00\x00hello";
        let unknown = b"\x28\xB5\x2F\xFD\x00\x00\x29\x00\x00hello";
        let skippable = b"\x50\x2A\x4D\x18\x02\x00\x00\x00\xFF\xFF";
        assert_eq!(size_max(known), 5);
        // Too short for a guess.
        assert_eq!(size_max(unknown), 0);
        let input = [&unknown[..], skippable, known, unknown, known].concat();
        // The first frame is far enough from the end of a long input.
        let mut long = input.clone();
        long.resize(GUESS_MIN + input.len(), 0);
        assert_eq!(size_max(&input), 10);
        assert_eq!(size_max(&long), 20);
        // A block that claims too much ends the walk.
        assert_eq!(size_max(b"\x28\xB5\x2F\xFD\x20\x05\xFF\xFF\xFF"), 0);
    }
}
