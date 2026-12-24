//! The LZ4 frame decoders.

use alloc::vec;
use alloc::vec::Vec;

use super::block::{Block, MAX_DISTANCE};
use super::header::{HeaderParser, Start};
use super::{FormatError, Header};
use crate::checksum::Xxh32;
use crate::deflate::{DecodeError, HistoryPolicy, Progress, Status, Window, WindowTransfer};

/// A long block is decoded in steps of this much output, so that the
/// checksums find the data of each step in the cache.
const STEP: usize = 1 << 17;

/// The bit of a block size that says that the data is stored as it is.
pub(super) const STORED: u32 = 1 << 31;

/// Options of the LZ4 decoders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DecodeOptions {
    /// The most bytes that the input may decode to; more is
    /// [`DecodeError::OutputLimit`]. `None`, the default, is unlimited.
    pub max_output: Option<u64>,
    /// Read the frames that follow the first one (default `true`). When
    /// `false`, the streaming decoder stops after the first LZ4 frame and
    /// the one-shot decoder reports the bytes after it as trailing data.
    pub multi_frame: bool,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            max_output: None,
            multi_frame: true,
        }
    }
}

/// Where the decoder stands in the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// In the header of a frame.
    Header,
    /// In the data of a skippable frame, with so many bytes left.
    Skippable(u32),
    /// In the size of a block, or in the end mark.
    BlockSize,
    /// In a block that is stored as it is, with so many bytes left.
    Stored(usize),
    /// In a compressed block.
    Compressed,
    BlockChecksum,
    ContentChecksum,
    /// After a frame.
    End,
}

/// Reads a little-endian 32-bit field in pieces of any size.
#[derive(Clone, Copy, Debug, Default)]
struct Field {
    bytes: [u8; 4],
    have: usize,
}

impl Field {
    fn read(&mut self, input: &[u8], ip: &mut usize) -> Option<u32> {
        let take = (4 - self.have).min(input.len() - *ip);
        self.bytes[self.have..self.have + take].copy_from_slice(&input[*ip..*ip + take]);
        *ip += take;
        self.have += take;
        if self.have < 4 {
            return None;
        }
        self.have = 0;
        Some(u32::from_le_bytes(self.bytes))
    }
}

/// The decoder without the history window and the output limit.
#[derive(Clone, Debug)]
pub(super) struct Core {
    state: State,
    multi_frame: bool,
    parser: HeaderParser,
    field: Field,
    /// The header of the first LZ4 frame.
    first: Option<Header>,
    /// The header of the current one.
    frame: Header,
    /// Whether the current frame is a later one of the input.
    later: bool,
    block: Block,
    /// The history that a match may reach: the output of the block, or of
    /// the frame if its blocks are linked.
    reach: usize,
    /// The output of the frame.
    len: u64,
    block_hash: Xxh32,
    content_hash: Xxh32,
}

impl Core {
    pub(super) const fn new(multi_frame: bool) -> Self {
        Self {
            state: State::Header,
            multi_frame,
            parser: HeaderParser::new(),
            field: Field {
                bytes: [0; 4],
                have: 0,
            },
            first: None,
            frame: Header {
                block_size: super::BlockSize::MiB4,
                linked_blocks: false,
                block_checksums: false,
                content_checksum: false,
                content_size: None,
            },
            later: false,
            block: Block::new(0, 0),
            reach: 0,
            len: 0,
            block_hash: Xxh32::new(),
            content_hash: Xxh32::new(),
        }
    }

    /// A decoder before a block of a frame with this header, for some of its
    /// blocks. The size and checksum of the content are left to the decoder
    /// of the whole frame. Linked blocks can refer to the `reach` bytes
    /// before it.
    #[cfg(feature = "std")]
    pub(super) fn in_frame(header: Header, reach: usize) -> Self {
        let mut core = Self::new(false);
        core.begin(Header {
            content_checksum: false,
            content_size: None,
            ..header
        });
        core.reach = reach;
        core
    }

    /// A decoder between two frames, or before the `first` one.
    #[cfg(feature = "std")]
    pub(super) fn between_frames(first: bool) -> Self {
        let mut core = Self::new(true);
        core.later = !first;
        core
    }

    /// Goes on after whole blocks, which decoded to `data`.
    #[cfg(feature = "std")]
    pub(super) fn jump(&mut self, data: &[u8]) {
        self.reach = (self.reach + data.len()).min(MAX_DISTANCE);
        self.add(&[], data);
    }

    /// The history that a linked block may refer to.
    #[cfg(feature = "std")]
    pub(super) const fn reach(&self) -> usize {
        self.reach
    }

    /// Goes on after whole frames, with the decoder that has read them.
    #[cfg(feature = "std")]
    pub(super) fn follow(&mut self, other: Self) {
        let first = self.first.or(other.first);
        *self = other;
        self.first = first;
    }

    /// The content size of the current frame, if it says one.
    #[cfg(feature = "std")]
    pub(super) const fn content_size(&self) -> Option<u64> {
        self.frame.content_size
    }

    fn is_done(&self) -> bool {
        self.state == State::End
    }

    fn accepts_input(&self) -> bool {
        self.multi_frame || self.first.is_none() || !self.is_done()
    }

    /// Whether later output may refer to the output so far.
    pub(super) fn needs_history(&self) -> bool {
        match self.state {
            State::Compressed => true,
            State::Header | State::Skippable(_) | State::ContentChecksum | State::End => false,
            State::BlockSize | State::Stored(_) | State::BlockChecksum => self.frame.linked_blocks,
        }
    }

    /// Decodes until the input ends after a frame, the input runs out or the
    /// output is full. `out[..*op]` is earlier output of the stream.
    pub(super) fn run(
        &mut self,
        input: &[u8],
        ip: &mut usize,
        out: &mut [u8],
        op: &mut usize,
        window: &Window,
    ) -> Result<Status, DecodeError> {
        loop {
            match self.state {
                State::Header => {
                    let other = if self.later {
                        DecodeError::TrailingData
                    } else {
                        FormatError::NotLz4.into()
                    };
                    match self.parser.feed(input, ip, other)? {
                        None => return Ok(Status::NeedsInput),
                        Some(Start::Skippable(len)) => self.state = State::Skippable(len),
                        Some(Start::Frame(header)) => self.begin(header),
                    }
                }
                State::Skippable(left) => {
                    let there = input.len() - *ip;
                    let take = usize::try_from(left).map_or(there, |left| left.min(there));
                    *ip += take;
                    let left = left - take as u32;
                    if left > 0 {
                        self.state = State::Skippable(left);
                        return Ok(Status::NeedsInput);
                    }
                    self.state = State::End;
                }
                State::BlockSize => {
                    let Some(size) = self.field.read(input, ip) else {
                        return Ok(Status::NeedsInput);
                    };
                    self.begin_block(size)?;
                }
                State::Stored(left) => {
                    let free = out.len() - *op;
                    let n = left.min(STEP).min(free).min(input.len() - *ip);
                    let data = &input[*ip..*ip + n];
                    out[*op..*op + n].copy_from_slice(data);
                    *ip += n;
                    *op += n;
                    self.reach = (self.reach + n).min(MAX_DISTANCE);
                    self.add(data, data);
                    if n < left {
                        self.state = State::Stored(left - n);
                        if n == STEP {
                            continue;
                        }
                        return Ok(if n == free {
                            Status::NeedsOutput
                        } else {
                            Status::NeedsInput
                        });
                    }
                    self.end_block();
                }
                State::Compressed => {
                    let from = (*ip, *op);
                    let block = &mut self.block;
                    let end = out.len().min(*op + STEP);
                    let part = &mut out[..end];
                    let status = block.run(input, ip, part, op, &mut self.reach, window)?;
                    self.add(&input[from.0..*ip], &out[from.1..*op]);
                    match status {
                        None => self.end_block(),
                        Some(Status::NeedsOutput) if end < out.len() => {}
                        Some(status) => return Ok(status),
                    }
                }
                State::BlockChecksum => {
                    let Some(expected) = self.field.read(input, ip) else {
                        return Ok(Status::NeedsInput);
                    };
                    compare(expected, &self.block_hash)?;
                    self.state = State::BlockSize;
                }
                State::ContentChecksum => {
                    let Some(expected) = self.field.read(input, ip) else {
                        return Ok(Status::NeedsInput);
                    };
                    compare(expected, &self.content_hash)?;
                    self.state = State::End;
                }
                State::End => {
                    if *ip == input.len() || !self.accepts_input() {
                        return Ok(Status::Done);
                    }
                    self.later = true;
                    self.parser = HeaderParser::new();
                    self.state = State::Header;
                }
            }
        }
    }

    /// Starts a frame.
    fn begin(&mut self, header: Header) {
        self.first.get_or_insert(header);
        self.frame = header;
        self.reach = 0;
        self.len = 0;
        self.content_hash = Xxh32::new();
        self.state = State::BlockSize;
    }

    /// Starts the block with this size field, or ends the blocks.
    fn begin_block(&mut self, size: u32) -> Result<(), DecodeError> {
        if size == 0 {
            if let Some(expected) = self.frame.content_size
                && expected != self.len
            {
                let actual = self.len;
                return Err(FormatError::ContentSizeMismatch { expected, actual }.into());
            }
            self.state = if self.frame.content_checksum {
                State::ContentChecksum
            } else {
                State::End
            };
            return Ok(());
        }
        let stored = (size & !STORED) as usize;
        let most = self.frame.block_size.bytes();
        if stored > most {
            return Err(FormatError::BlockTooLong.into());
        }
        if !self.frame.linked_blocks {
            self.reach = 0;
        }
        self.block_hash = Xxh32::new();
        self.state = if size & STORED != 0 {
            State::Stored(stored)
        } else {
            self.block = Block::new(stored, most);
            State::Compressed
        };
        Ok(())
    }

    fn end_block(&mut self) {
        self.state = if self.frame.block_checksums {
            State::BlockChecksum
        } else {
            State::BlockSize
        };
    }

    /// Counts and checksums a part of a block and the output from it.
    fn add(&mut self, stored: &[u8], decoded: &[u8]) {
        if self.frame.block_checksums {
            self.block_hash.update(stored);
        }
        if self.frame.content_checksum {
            self.content_hash.update(decoded);
        }
        self.len += decoded.len() as u64;
    }
}

/// Compares a checksum in the stream with that of the data.
fn compare(expected: u32, hash: &Xxh32) -> Result<(), DecodeError> {
    let actual = hash.value();
    if expected == actual {
        Ok(())
    } else {
        Err(DecodeError::ChecksumMismatch { expected, actual })
    }
}

/// A streaming decoder of LZ4 frames.
///
/// It behaves like [`Inflater`](crate::deflate::Inflater): any split of the
/// input and output gives the same result, and an error is returned again by
/// every later call. [`Status::Done`] means that the input so far ends with
/// a complete frame. With [`DecodeOptions::multi_frame`], more input after
/// that starts the next frame, and input that is no frame is
/// [`DecodeError::TrailingData`]; without it, the decoder consumes nothing
/// after the first LZ4 frame. Skippable frames count as complete frames
/// without output.
pub struct Decoder {
    core: Core,
    window: Window,
    options: DecodeOptions,
    total_out: u64,
    error: Option<DecodeError>,
}

impl core::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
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

impl Decoder {
    /// A decoder with the default options.
    #[must_use]
    pub fn new() -> Self {
        Self::with_options(DecodeOptions::default())
    }

    /// A decoder with `options`.
    #[must_use]
    pub fn with_options(options: DecodeOptions) -> Self {
        let (policy, transfer) = (HistoryPolicy::Powers, WindowTransfer::Compact);
        Self {
            core: Core::new(options.multi_frame),
            window: Window::new(MAX_DISTANCE + 1, policy, transfer),
            options,
            total_out: 0,
            error: None,
        }
    }

    /// The header of the first LZ4 frame, once it has been read.
    #[must_use]
    pub fn header(&self) -> Option<&Header> {
        self.core.first.as_ref()
    }

    /// Whether the input so far ends with a complete frame.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.core.is_done()
    }

    /// Whether the decoder reads on if more input follows: always, unless
    /// [`DecodeOptions::multi_frame`] is off and the first LZ4 frame has
    /// ended.
    #[must_use]
    pub fn accepts_input(&self) -> bool {
        self.core.accepts_input()
    }

    /// The bytes decoded so far, over all frames.
    #[must_use]
    pub fn total_out(&self) -> u64 {
        self.total_out
    }

    /// Starts over for a new stream with the same options, keeping the
    /// allocations.
    pub fn reset(&mut self) {
        self.core = Core::new(self.options.multi_frame);
        self.window.clear(MAX_DISTANCE + 1);
        self.total_out = 0;
        self.error = None;
    }

    /// Decodes from `input` into `output`; see [`Decoder`].
    ///
    /// # Errors
    ///
    /// A [`DecodeError`] for a malformed frame, a wrong checksum or content
    /// size, trailing data or an exceeded output limit.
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
                if self.core.needs_history() {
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
}

/// The most output that is reserved before there is output to show for it.
pub(super) const RESERVE_CAP: usize = 1 << 26;
/// No byte of a block decodes to more than this many bytes: that is what a
/// byte adds to the length of a match.
pub(super) const MAX_RATIO: usize = 255;
/// The one-shot output grows in zeroed steps of at most this many bytes,
/// which stay in cache until the decoder overwrites them.
const MAX_STEP: usize = 1 << 18;
/// The first step of the one-shot output.
const MIN_STEP: usize = 1 << 10;
/// The room after the output that lets the fast loop go on to the end.
const SPARE: usize = 64;

/// Decodes a whole input: every frame in it.
///
/// The output buffer is the history, so no window is kept or copied.
///
/// # Errors
///
/// A [`DecodeError`]; [`DecodeError::Truncated`] if the input ends inside a
/// frame, and [`DecodeError::TrailingData`] if bytes after a frame do not
/// start another one, or with [`DecodeOptions::multi_frame`] off for any
/// byte after the first LZ4 frame.
pub fn decompress(input: &[u8], options: &DecodeOptions) -> Result<Vec<u8>, DecodeError> {
    let limit = options.max_output.map_or(usize::MAX, |limit| {
        usize::try_from(limit).unwrap_or(usize::MAX)
    });
    let window = Window::new(0, HistoryPolicy::Eager, WindowTransfer::Compact);
    let mut core = Core::new(options.multi_frame);
    // `out[..op]` is the output so far, then comes zeroed room. The first
    // call has no room, but it reads the header.
    let mut out = Vec::new();
    let (mut ip, mut op) = (0, 0);
    loop {
        match core.run(input, &mut ip, &mut out, &mut op, &window)? {
            Status::Done if ip == input.len() => break,
            Status::Done => return Err(DecodeError::TrailingData),
            Status::NeedsInput => return Err(DecodeError::Truncated),
            Status::NeedsOutput if op == limit => return Err(DecodeError::OutputLimit),
            Status::NeedsOutput => grow(&mut out, core.frame.content_size, input.len(), limit),
        }
    }
    out.truncate(op);
    Ok(out)
}

/// Adds room to the full one-shot output, up to `limit` bytes in all.
/// `claim` is the content size of the current frame, which is not to be
/// trusted, and `input` the length of the input.
pub(super) fn grow(out: &mut Vec<u8>, claim: Option<u64>, input: usize, limit: usize) {
    let expected = claim
        .and_then(|size| usize::try_from(size).ok())
        .filter(|&size| size <= input.saturating_mul(MAX_RATIO))
        .map(|size| size.saturating_add(SPARE).min(limit));
    if out.is_empty() {
        match expected {
            Some(size) if size <= RESERVE_CAP.max(input.saturating_mul(32)) => {
                *out = zeroed_or_less(size.max(1));
                return;
            }
            _ => out.reserve(input.saturating_mul(2).min(RESERVE_CAP).min(limit)),
        }
    }
    let step = out.len().clamp(MIN_STEP, MAX_STEP);
    out.resize(out.len().saturating_add(step).min(limit), 0);
}

/// A zeroed vector of `size` bytes, or less if the system does not have that
/// many. The size is a guess: that must not end the program, as a failed
/// allocation of `vec!` would.
fn zeroed_or_less(mut size: usize) -> Vec<u8> {
    while size > RESERVE_CAP {
        if let Some(out) = zeroed(size, 0) {
            return out;
        }
        size /= 2;
    }
    vec![0; size]
}

/// A zeroed vector of `size` bytes, if the system has that many and `besides`
/// more. Pages that stay untouched take no memory where the system hands them
/// out zeroed.
pub(super) fn zeroed(size: usize, besides: usize) -> Option<Vec<u8>> {
    let mut probe = Vec::<u8>::new();
    let result = probe.try_reserve_exact(size.saturating_add(besides));
    // Keeps the compiler from leaving the allocation out.
    core::hint::black_box(&probe);
    drop(probe);
    result.ok()?;
    Some(vec![0; size])
}
