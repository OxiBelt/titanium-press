//! The streaming decoder.

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::DecodeOptions;
use super::block::BlockDecoder;
use super::execute::{History, SLACK};
use super::one_shot::{Budget, after_first, check_dictionary, check_hash, check_window};
use crate::checksum::Xxh64;
use crate::deflate::{DecodeError, Progress, Status};
use crate::zstd::Dictionary;
use crate::zstd::frame::{BLOCK_HEADER, Block, BlockKind, Frame, Header, Parsed, read_header};

/// What the decoder reads next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// The header of a frame, for which at least this many bytes are needed.
    Header(usize),
    /// The rest of a skippable frame.
    Skip(u32),
    BlockHeader,
    Block(Block),
    Checksum,
    /// Nothing, after the end of a frame.
    End,
}

/// A streaming Zstandard decoder.
///
/// Any split of the input and output gives the same result as
/// [`decompress`](super::decompress), and an error is returned again by
/// every later call. [`Status::Done`] means that the input so far ends with
/// a complete frame. With [`DecodeOptions::multi_frame`], more input after
/// that starts the next frame, and input that is not a frame is
/// [`DecodeError::TrailingData`]; without it, the decoder consumes nothing
/// after the first frame.
///
/// The decoder keeps the window of the frame, at most
/// [`DecodeOptions::max_window`] bytes, and up to two blocks of 128 KiB
/// more. Its memory grows with the output until then. The parts of the
/// block in progress take about 1 MiB more at most: its input, if that came
/// in pieces, its literals and its sequences. The decoder decodes whole
/// blocks: a block that is not complete, or that exceeds a limit, gives no
/// output.
///
/// ```
/// use titanium_press::deflate::Status;
/// use titanium_press::zstd::Decoder;
///
/// // A frame with a single raw block.
/// let frame = b"\x28\xB5\x2F\xFD\x20\x05\x29\x00\x00hello";
/// let mut decoder = Decoder::new();
/// let mut output = [0; 100];
/// let first = decoder.decompress(&frame[..12], &mut output)?;
/// assert_eq!((first.produced, first.status), (0, Status::NeedsInput));
/// let second = decoder.decompress(&frame[12..], &mut output)?;
/// assert_eq!(second.status, Status::Done);
/// assert_eq!(&output[..second.produced], b"hello");
/// # Ok::<(), titanium_press::deflate::DecodeError>(())
/// ```
pub struct Decoder {
    options: DecodeOptions,
    dictionary: Option<Dictionary>,
    stage: Stage,
    /// The start of a header or block that is not complete yet.
    pending: Vec<u8>,
    frame: Frame,
    budget: Budget,
    blocks: Box<BlockDecoder>,
    window: Window,
    hash: Xxh64,
    /// Whether the first header is done.
    started: bool,
    /// A dcz body cannot end with only skippable frames.
    data_frame: bool,
    /// The bytes decoded so far, over all frames.
    total: u64,
    error: Option<DecodeError>,
}

/// The output of the current frame, as far back as matches may reach, and
/// the part of it that the caller does not have yet.
///
/// The output is one piece at first. When the largest size is reached, it
/// goes on at the start of the memory, over the oldest part of what is
/// there. The rest of that stays in reach until a whole window is after it.
struct Window {
    memory: Vec<u8>,
    /// The end of the output in `memory`.
    end: usize,
    /// How much of the output up to `end` the caller has.
    taken: usize,
    /// Where the output ended before it went on at the start of `memory`,
    /// or 0 if it did not yet.
    before: usize,
    /// The size of the window that the frame needs.
    window: usize,
    /// The most memory that is needed: a window, and twice the largest
    /// block with the bytes after it that copies may overwrite.
    memory_max: usize,
}

impl Window {
    const fn new() -> Self {
        Self {
            memory: Vec::new(),
            end: 0,
            taken: 0,
            before: 0,
            window: 0,
            memory_max: 0,
        }
    }

    /// Forgets the output, for a new frame.
    fn start(&mut self, window: usize, block_max: usize) {
        self.end = 0;
        self.taken = 0;
        self.before = 0;
        self.window = window;
        self.memory_max = window.saturating_add(2 * (block_max + SLACK));
    }

    /// Whether there is room for `size` more bytes and the slack after them
    /// without more memory. This goes on at the start if it has to.
    fn has_room(&mut self, size: usize) -> bool {
        if self.memory.len() - self.end >= size + SLACK {
            return true;
        }
        if self.memory.len() < self.memory_max {
            return false;
        }
        // The output so far is longer than a window and a block, so a
        // window of it stays after the next block at the start.
        self.before = self.end;
        self.end = 0;
        self.taken = 0;
        true
    }

    /// Makes room for `size` more bytes and the slack after them.
    fn grow(&mut self, size: usize) {
        if !self.has_room(size) {
            let need = self.end + size + SLACK;
            let len = need.max(2 * self.memory.len()).min(self.memory_max);
            // Not up to twice as much, as a vector would.
            self.memory.reserve_exact(len - self.memory.len());
            self.memory.resize(len, 0);
            // At the largest size there may still be no room, but then
            // there is at the start.
            self.has_room(size);
        }
    }

    /// The memory up to `size` bytes and the slack after `end`, and what a
    /// match in it can reach.
    fn split<'a>(&'a mut self, size: usize, dictionary: &'a [u8]) -> (&'a mut [u8], History<'a>) {
        let (out, rest) = self.memory.split_at_mut(self.end + size + SLACK);
        let later = self.before != 0;
        let before = if later {
            &rest[..self.before.saturating_sub(out.len())]
        } else {
            dictionary
        };
        let history = History {
            before,
            window: self.window,
            later,
        };
        (out, history)
    }

    /// The part of the output that the caller does not have.
    fn rest(&self) -> &[u8] {
        &self.memory[self.taken..self.end]
    }
}

impl core::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Decoder")
            .field("options", &self.options)
            .field("dictionary", &self.dictionary)
            .field("stage", &self.stage)
            .field("total", &self.total)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

/// The least number of bytes that tell the length of a frame header.
const HEADER_START: Stage = Stage::Header(5);

impl Decoder {
    /// A decoder with the default options.
    #[must_use]
    pub fn new() -> Self {
        Self::with_options(DecodeOptions::default())
    }

    /// A decoder with `options`.
    #[must_use]
    pub fn with_options(options: DecodeOptions) -> Self {
        let frame = Frame {
            window: 0,
            content_size: None,
            checksum: false,
            dictionary: 0,
        };
        Self {
            options,
            dictionary: None,
            stage: HEADER_START,
            pending: Vec::new(),
            frame,
            budget: Budget::new(&frame, &options, 0),
            blocks: Box::new(BlockDecoder::new()),
            window: Window::new(),
            hash: Xxh64::new(),
            started: false,
            data_frame: false,
            total: 0,
            error: None,
        }
    }

    /// A decoder with `options` for frames that need `dictionary`.
    #[must_use]
    pub fn with_dictionary(options: DecodeOptions, dictionary: Dictionary) -> Self {
        let mut decoder = Self::with_options(options);
        decoder.dictionary = Some(dictionary);
        decoder
    }

    /// Whether the input so far ends with a complete frame, and all of its
    /// output was taken.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.stage == Stage::End && self.window.rest().is_empty()
    }

    /// Whether the decoder reads on if more input follows: always, unless
    /// [`DecodeOptions::multi_frame`] is off, the first frame has ended and
    /// all of its output was taken.
    #[must_use]
    pub fn accepts_input(&self) -> bool {
        self.options.multi_frame || !self.is_done()
    }

    /// The bytes written to the caller so far, over all frames.
    #[must_use]
    pub fn total_out(&self) -> u64 {
        self.total - self.window.rest().len() as u64
    }

    /// Starts over for a new stream with the same options and dictionary.
    /// It keeps the memory.
    pub fn reset(&mut self) {
        self.stage = HEADER_START;
        self.pending.clear();
        self.window.start(0, 0);
        self.started = false;
        self.data_frame = false;
        self.total = 0;
        self.error = None;
    }

    /// Decodes from `input` into `output`; see [`Decoder`].
    ///
    /// # Errors
    ///
    /// Those of [`decompress`](super::decompress), except that an input that
    /// ends too early is only [`Status::NeedsInput`].
    pub fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        self.decode(input, output, None)
    }

    /// Borrows raw history from the dcz decoder. A dictionary magic
    /// number in that history has no special meaning.
    pub(crate) fn decompress_dcz(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        dictionary: &[u8],
    ) -> Result<Progress, DecodeError> {
        self.decode(input, output, Some(dictionary))
    }

    /// Gives a fresh decoder the window allocation of an earlier one.
    #[cfg(feature = "tokio")]
    pub(crate) fn reuse(&mut self, mut memory: Vec<u8>) {
        memory.clear();
        self.window.memory = memory;
    }

    #[cfg(feature = "tokio")]
    pub(crate) fn recycle(self) -> Vec<u8> {
        self.window.memory
    }

    fn decode(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        dcz: Option<&[u8]>,
    ) -> Result<Progress, DecodeError> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let (mut consumed, mut produced) = (0, 0);
        match self.run(input, &mut consumed, output, &mut produced, dcz) {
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
        dcz: Option<&[u8]>,
    ) -> Result<Status, DecodeError> {
        loop {
            // The output of the last block goes first.
            let rest = self.window.rest();
            let count = rest.len().min(output.len() - *op);
            output[*op..*op + count].copy_from_slice(&rest[..count]);
            *op += count;
            self.window.taken += count;
            if !self.window.rest().is_empty() {
                return Ok(Status::NeedsOutput);
            }

            let need = match self.stage {
                Stage::Header(need) => need,
                Stage::Skip(left) => {
                    let have = (input.len() - *ip) as u64;
                    let count = have.min(u64::from(left)) as u32;
                    *ip += count as usize;
                    if count < left {
                        self.stage = Stage::Skip(left - count);
                        return Ok(Status::NeedsInput);
                    }
                    self.stage = if dcz.is_some() && !self.data_frame {
                        HEADER_START
                    } else {
                        Stage::End
                    };
                    continue;
                }
                Stage::BlockHeader => BLOCK_HEADER,
                Stage::Block(block) => block.payload(),
                Stage::Checksum => 4,
                Stage::End => {
                    if !self.options.multi_frame || *ip == input.len() {
                        return Ok(Status::Done);
                    }
                    self.stage = HEADER_START;
                    continue;
                }
            };
            // Without a start in `pending`, whole parts are read in place.
            let available = &input[*ip..];
            if self.pending.is_empty() && available.len() >= need {
                *ip += need;
                self.part(&available[..need], dcz)?;
                continue;
            }
            let count = available.len().min(need - self.pending.len());
            self.pending.extend_from_slice(&available[..count]);
            *ip += count;
            if self.pending.len() < need {
                if matches!(self.stage, Stage::Header(_)) && !self.pending.is_empty() {
                    // The first wrong byte is an error already.
                    let _ = self.header(&self.pending)?;
                }
                return Ok(Status::NeedsInput);
            }
            let pending = core::mem::take(&mut self.pending);
            let result = self.part(&pending, dcz);
            let unfinished = matches!(self.stage, Stage::Header(_));
            self.pending = pending;
            if !unfinished {
                self.pending.clear();
            }
            result?;
        }
    }

    /// Reads a frame header like [`read_header`].
    fn header(&self, part: &[u8]) -> Result<Parsed, DecodeError> {
        read_header(part).map_err(|error| after_first(error, self.started))
    }

    /// Reads `part`, which is as long as the stage needs, and goes to the
    /// next stage.
    fn part(&mut self, part: &[u8], dcz: Option<&[u8]>) -> Result<(), DecodeError> {
        match self.stage {
            Stage::Header(_) => match self.header(part)? {
                Parsed::Needs(need) => {
                    // `part` is the start of the longer header.
                    if self.pending.is_empty() {
                        self.pending.extend_from_slice(part);
                    }
                    self.stage = Stage::Header(need);
                }
                Parsed::Header(Header::Skippable(len), _) => {
                    super::check_skippable(part, dcz)?;
                    self.started = true;
                    self.stage = Stage::Skip(len);
                }
                Parsed::Header(Header::Frame(frame), _) => {
                    self.started = true;
                    self.data_frame = true;
                    self.start(frame, dcz)?;
                }
            },
            Stage::BlockHeader => {
                if let Some(header) = part.first_chunk() {
                    self.stage = Stage::Block(Block::read(*header, self.frame.block_max())?);
                }
            }
            Stage::Block(block) => {
                self.block(block, part, dcz)?;
                self.stage = if !block.last {
                    Stage::BlockHeader
                } else {
                    self.budget.finish()?;
                    if self.frame.checksum {
                        Stage::Checksum
                    } else {
                        Stage::End
                    }
                };
            }
            Stage::Checksum => {
                if let Some(bytes) = part.first_chunk() {
                    check_hash(*bytes, &self.hash)?;
                }
                self.stage = Stage::End;
            }
            Stage::Skip(_) | Stage::End => {}
        }
        Ok(())
    }

    /// Starts a frame.
    fn start(&mut self, frame: Frame, dcz: Option<&[u8]>) -> Result<(), DecodeError> {
        check_window(&frame, &self.options)?;
        let dictionary = self.dictionary.as_ref();
        check_dictionary(
            &frame,
            dcz.map(|_| 0).or_else(|| dictionary.map(Dictionary::id)),
        )?;
        self.budget = Budget::new(&frame, &self.options, self.total);
        self.blocks.start(dictionary.and_then(Dictionary::start));
        let window = usize::try_from(frame.window).unwrap_or(usize::MAX);
        self.window.start(window, frame.block_max());
        self.hash = Xxh64::new();
        self.frame = frame;
        self.stage = Stage::BlockHeader;
        Ok(())
    }

    /// Decodes a block to the window.
    fn block(
        &mut self,
        block: Block,
        payload: &[u8],
        dcz: Option<&[u8]>,
    ) -> Result<(), DecodeError> {
        let window = &mut self.window;
        let size = match block.kind {
            BlockKind::Raw | BlockKind::Rle => {
                self.budget.take(block.size)?;
                window.grow(block.size);
                let out = &mut window.memory[window.end..window.end + block.size];
                if block.kind == BlockKind::Raw {
                    out.copy_from_slice(payload);
                } else {
                    out.fill(payload[0]);
                }
                block.size
            }
            BlockKind::Compressed => {
                let block_max = self.frame.block_max();
                let block = self.blocks.prepare(payload, block_max)?;
                let dictionary = dcz
                    .unwrap_or_else(|| self.dictionary.as_ref().map_or(&[], Dictionary::content));
                let room = self.budget.room(block_max);
                let mut end = None;
                if window.has_room(room) {
                    let start = window.end;
                    let (out, history) = window.split(room, dictionary);
                    end = self.blocks.run(&block, out, start, history);
                }
                if let Some(end) = end {
                    let size = end - window.end;
                    self.budget.take(size)?;
                    size
                } else {
                    let size = self.blocks.sequences(&block, block_max)?;
                    self.budget.take(size)?;
                    window.grow(size);
                    let start = window.end;
                    let (out, history) = window.split(size, dictionary);
                    self.blocks.finish(&block, out, start, history)?;
                    size
                }
            }
        };
        window.end += size;
        self.total += size as u64;
        if self.frame.checksum {
            self.hash.update(window.rest());
        }
        Ok(())
    }
}
