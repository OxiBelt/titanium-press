//! The one-shot decoder.

use alloc::vec::Vec;
use core::ops::DerefMut;

use super::DecodeOptions;
use super::block::BlockDecoder;
#[cfg(feature = "std")]
use super::crew::Member;
use super::execute::{History, SLACK};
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
    OneShot::new(input, Vec::new(), options, None).run()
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
    OneShot::new(input, Vec::new(), options, Some(dictionary)).run()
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
pub(super) fn check_dictionary(frame: &Frame, dictionary: Option<u32>) -> Result<(), DecodeError> {
    let expected = frame.dictionary;
    if expected == 0 {
        return Ok(());
    }
    let actual = dictionary.ok_or(DecodeError::DictionaryRequired { id: expected })?;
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

/// Where the output goes, with some room after it.
pub(super) trait Output: DerefMut<Target = [u8]> {
    /// Makes room for `len` bytes, or for twice the output so far of `done`
    /// bytes if there is as much memory.
    fn grow_to(&mut self, len: usize, done: usize);
}

impl Output for Vec<u8> {
    fn grow_to(&mut self, len: usize, done: usize) {
        if len > self.len() {
            let twice = len.max(done.saturating_mul(2));
            let more = twice - self.len();
            let enough = self.try_reserve_exact(more).is_ok();
            self.resize(if enough { twice } else { len }, 0);
        }
    }
}

/// Decodes frames one after the other.
pub(super) struct OneShot<'a, O> {
    pub(super) input: &'a [u8],
    /// The bytes of the input that are done.
    pub(super) at: usize,
    /// The output, and room for more.
    pub(super) out: O,
    /// The length of the output.
    pub(super) len: usize,
    pub(super) options: &'a DecodeOptions,
    pub(super) dictionary: Option<&'a Dictionary>,
    /// Raw content for dcz, shared by all frame and block workers.
    pub(super) dcz: Option<&'a [u8]>,
    pub(super) data_frame: bool,
    pub(super) blocks: BlockDecoder,
    /// The threads that may help, if there are any.
    #[cfg(feature = "std")]
    pub(super) member: Option<&'a Member<'a>>,
    /// It is settled which of the frames up to here are decoded at the same
    /// time.
    #[cfg(feature = "std")]
    pub(super) planned: usize,
}

/// The frame that is being decoded.
pub(super) struct Current<'a> {
    pub(super) frame: Frame,
    /// Where it starts in the output.
    pub(super) start: usize,
    pub(super) budget: Budget,
    pub(super) history: History<'a>,
    /// The checksum of its output, up to `hashed` in all of the output.
    pub(super) hash: Xxh64,
    pub(super) hashed: usize,
    /// The last block is done.
    pub(super) ended: bool,
}

impl<'a, O: Output> OneShot<'a, O> {
    pub(super) const fn new(
        input: &'a [u8],
        out: O,
        options: &'a DecodeOptions,
        dictionary: Option<&'a Dictionary>,
    ) -> Self {
        Self {
            input,
            at: 0,
            out,
            len: 0,
            options,
            dictionary,
            dcz: None,
            data_frame: false,
            blocks: BlockDecoder::new(),
            #[cfg(feature = "std")]
            member: None,
            #[cfg(feature = "std")]
            planned: 0,
        }
    }

    /// Decodes the next frame, or skips it if it is a skippable one.
    pub(super) fn frame(&mut self) -> Result<(), DecodeError> {
        let start = self.at;
        match next_header(&mut self.at, self.input, self.options)? {
            Header::Frame(frame) => {
                self.data_frame = true;
                let mut current = self.start(frame)?;
                #[cfg(feature = "std")]
                self.with_others(&mut current)?;
                while !current.ended {
                    self.block(&mut current)?;
                }
                self.end(&mut current)
            }
            Header::Skippable(len) => {
                super::check_skippable(&self.input[start..], self.dcz)?;
                let len = usize::try_from(len).unwrap_or(usize::MAX);
                self.take(len).map(|_| ())
            }
        }
    }

    /// Starts a frame after its header.
    fn start(&mut self, frame: Frame) -> Result<Current<'a>, DecodeError> {
        check_dictionary(
            &frame,
            self.dcz
                .map(|_| 0)
                .or_else(|| self.dictionary.map(Dictionary::id)),
        )?;
        self.blocks
            .start(self.dictionary.and_then(Dictionary::start));
        Ok(Current {
            frame,
            start: self.len,
            budget: Budget::new(&frame, self.options, self.len as u64),
            history: History {
                before: self
                    .dcz
                    .unwrap_or_else(|| self.dictionary.map_or(&[], Dictionary::content)),
                window: usize::try_from(frame.window).unwrap_or(usize::MAX),
                later: false,
            },
            hash: Xxh64::new(),
            hashed: self.len,
            ended: false,
        })
    }

    /// Decodes the next block of a frame.
    pub(super) fn block(&mut self, current: &mut Current<'_>) -> Result<(), DecodeError> {
        let block_max = current.frame.block_max();
        let (start, from) = (current.start, self.len);
        let budget = &mut current.budget;
        let header = self.take(BLOCK_HEADER)?;
        let header = header.first_chunk().ok_or(DecodeError::Truncated)?;
        let block = Block::read(*header, block_max)?;
        let payload = self.take(block.payload())?;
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
                    .and_then(|out| (self.blocks).run(&block, out, from - start, current.history));
                let size = if let Some(end) = end {
                    let size = start + end - from;
                    budget.take(size)?;
                    size
                } else {
                    let size = self.blocks.sequences(&block, block_max)?;
                    budget.take(size)?;
                    self.grow(size);
                    let out = &mut self.out[start..];
                    (self.blocks).finish(&block, out, from - start, current.history)?;
                    size
                };
                self.len += size;
            }
        }
        self.hash(current);
        current.ended = block.last;
        Ok(())
    }

    /// Adds the output to the checksum of its frame, if there is one.
    fn hash(&self, current: &mut Current<'_>) {
        if current.frame.checksum && current.hashed < self.len {
            current.hash.update(&self.out[current.hashed..self.len]);
            current.hashed = self.len;
        }
    }

    /// Ends a frame after its last block.
    fn end(&mut self, current: &mut Current<'_>) -> Result<(), DecodeError> {
        current.budget.finish()?;
        if current.frame.checksum {
            self.hash(current);
            let bytes = self.take(4)?;
            let bytes = bytes.first_chunk().ok_or(DecodeError::Truncated)?;
            check_hash(*bytes, &current.hash)?;
        }
        Ok(())
    }

    /// Takes the next `len` bytes of the input.
    fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        let rest = &self.input[self.at..];
        let bytes = rest.get(..len).ok_or(DecodeError::Truncated)?;
        self.at += len;
        Ok(bytes)
    }

    /// Makes room for `size` more bytes and what may be written after them.
    fn grow(&mut self, size: usize) {
        self.out.grow_to(self.len + size + SLACK, self.len);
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

/// The part of the output that belongs to some frames. It cannot grow, but
/// need not either: these say how long they are.
#[cfg(feature = "std")]
impl Output for &mut [u8] {
    fn grow_to(&mut self, _: usize, _: usize) {}
}

impl OneShot<'_, Vec<u8>> {
    /// Decodes all frames.
    pub(super) fn run(mut self) -> Result<Vec<u8>, DecodeError> {
        self.reserve();
        loop {
            #[cfg(feature = "std")]
            let some = self.frames();
            #[cfg(not(feature = "std"))]
            let some = false;
            if !some {
                self.frame()?;
            }
            if self.at == self.input.len() {
                if self.dcz.is_some() && !self.data_frame {
                    return Err(DecodeError::Truncated);
                }
                return Ok(self.finish());
            }
            if !self.options.multi_frame {
                return Err(DecodeError::TrailingData);
            }
        }
    }

    /// Makes room for all bytes that are expected, within limits.
    fn reserve(&mut self) {
        let limit = self.options.max_output.unwrap_or(u64::MAX);
        let size = size_max(self.input).min(limit);
        let most = ROOM.max(self.input.len().saturating_mul(16));
        let size = usize::try_from(size).map_or(most, |size| size.min(most));
        self.out = zeroed(size.saturating_add(SLACK));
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
                let extent = frame_max(rest, &frame);
                if frame.content_size.is_some() || rest.len() >= GUESS_MIN {
                    size = size.saturating_add(extent.size);
                }
                extent.whole.then_some(extent.len)
            }
        };
        let Some(next) = skipped.and_then(|len| rest.get(len..)) else {
            break;
        };
        rest = next;
    }
    size
}

/// What the headers of the blocks of a frame tell.
pub(super) struct Extent {
    /// The most that they decode to.
    pub(super) size: u64,
    /// Their length, with the checksum of the frame.
    pub(super) len: usize,
    /// They are all there, up to the last one and the checksum. If not, the
    /// rest does not count.
    pub(super) whole: bool,
}

/// Goes through the blocks of `frame`, which start at the start of `input`.
pub(super) fn frame_max(input: &[u8], frame: &Frame) -> Extent {
    let block_max = frame.block_max();
    let (mut size, mut whole) = (0, false);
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
            let next = rest.get(4 * usize::from(frame.checksum)..);
            whole = next.is_some();
            rest = next.unwrap_or(&[]);
            break;
        }
    }
    Extent {
        size: frame.content_size.map_or(size, |content| content.min(size)),
        len: input.len() - rest.len(),
        whole,
    }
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
