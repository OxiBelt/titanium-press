//! The state machine that reads xz streams.

use alloc::vec::Vec;

use super::DecodeOptions;
use super::chunk::{self, Chunk, Kind, Missing};
use super::lzma::Lzma;
use super::sink::Sink;
use crate::deflate::{DecodeError, Status};
use crate::xz::header::{self, BlockHeader, MAGIC, STREAM_HEADER_SIZE};
use crate::xz::index::{self, Index};
use crate::xz::{Check, FormatError};

/// More bytes than a byte of LZMA data can decode to. A match of the
/// greatest length, 273, takes 14 binary decisions, and none of them costs
/// less than 0.022 bits: a model never gets surer than 2017 to 31.
const MAX_RATIO: usize = 7100;

/// What the decoder reads next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    StreamHeader,
    /// The first byte of a block header or of the index.
    Block,
    /// A block header of this size.
    BlockHeader(usize),
    /// The control byte of a chunk.
    Control,
    /// The rest of the header of a chunk with this control byte.
    ChunkHeader(u8),
    /// The rest of a stored chunk.
    Stored,
    /// The LZMA data of a chunk, this many bytes. It is decoded only when
    /// all of it is there.
    Packed(usize),
    /// Nothing: a chunk whose data is held waits for room for its output.
    Lzma,
    /// Nothing: the last data of a block waits for room.
    BlockEnd,
    /// The padding and the check of a block.
    BlockCheck,
    Index,
    /// The padding and the CRC-32 of the index.
    IndexEnd,
    /// The footer of a stream whose index has this size.
    Footer(u64),
    /// Padding or another stream, after a stream and this many bytes of
    /// padding modulo 4.
    StreamEnd(usize),
}

/// The state of a decoder, except for its output.
pub(super) struct Machine {
    pub(super) options: DecodeOptions,
    pub(super) stage: Stage,
    held: Held,
    /// Whether a stream came before this one.
    later: bool,
    /// The integrity check of the stream.
    check: Check,
    index: Index,
    sizes: Sizes,
    missing: Missing,
    chunks: Chunks,
}

impl Machine {
    pub(super) fn new(options: DecodeOptions) -> Self {
        Self {
            options,
            stage: Stage::StreamHeader,
            held: Held::default(),
            later: false,
            check: Check::None,
            index: Index::default(),
            sizes: Sizes::default(),
            missing: Missing::default(),
            chunks: Chunks::new(options.max_output),
        }
    }

    /// Starts over for a new stream.
    pub(super) fn reset(&mut self) {
        self.stage = Stage::StreamHeader;
        self.held.clear();
        self.later = false;
        self.chunks.total = 0;
    }

    /// Whether the input so far ends with a complete stream.
    pub(super) fn is_done(&self) -> bool {
        self.stage == Stage::StreamEnd(0)
    }

    /// Reads on until the stream ends, or until it needs more input or the
    /// sink more room. Moves `input` past what it has read.
    pub(super) fn run(
        &mut self,
        input: &mut &[u8],
        sink: &mut impl Sink,
    ) -> Result<Status, DecodeError> {
        loop {
            match self.stage {
                Stage::StreamHeader => {
                    let Some(header) = self.held.take(input, STREAM_HEADER_SIZE) else {
                        // The first bytes tell other data, however few there
                        // are.
                        let start = &self.held.bytes;
                        if !MAGIC.starts_with(&start[..start.len().min(MAGIC.len())]) {
                            return Err(self.not_xz());
                        }
                        return Ok(Status::NeedsInput);
                    };
                    if !header.starts_with(&MAGIC) {
                        return Err(self.not_xz());
                    }
                    self.check = header::stream_header(header)?;
                    self.index = Index::default();
                    self.stage = Stage::Block;
                }
                Stage::Block => {
                    let Some(first) = next(input) else {
                        return Ok(Status::NeedsInput);
                    };
                    self.stage = if first == 0 {
                        self.index.start();
                        Stage::Index
                    } else {
                        self.held.start(first);
                        Stage::BlockHeader(BlockHeader::len(first))
                    };
                }
                Stage::BlockHeader(size) => {
                    let Some(header) = self.held.take(input, size) else {
                        return Ok(Status::NeedsInput);
                    };
                    let header = BlockHeader::parse(header, self.check)?;
                    let max = self.options.max_dictionary;
                    if max.is_some_and(|max| header.dictionary > max) {
                        return Err(FormatError::DictionaryTooLarge(header.dictionary).into());
                    }
                    self.sizes = Sizes::new(size, &header);
                    self.missing = Missing::Dictionary;
                    sink.start(header, self.check);
                    self.stage = Stage::Control;
                }
                Stage::Control => {
                    let Some(control) = next(input) else {
                        return Ok(Status::NeedsInput);
                    };
                    self.missing = self.missing.after(control)?;
                    self.stage = if control == chunk::END {
                        self.sizes.end()?;
                        Stage::BlockEnd
                    } else {
                        Stage::ChunkHeader(control)
                    };
                }
                Stage::ChunkHeader(control) => {
                    let size = chunk::header_len(control);
                    let Some(header) = self.held.take(input, size) else {
                        return Ok(Status::NeedsInput);
                    };
                    let chunk = Chunk::parse(control, header).ok_or(FormatError::InvalidChunk)?;
                    self.sizes.add(1 + size, &chunk)?;
                    if chunk::resets_dictionary(control) {
                        sink.reset();
                    }
                    self.chunks.start(&chunk)?;
                    self.stage = match chunk.kind {
                        Kind::Stored => Stage::Stored,
                        Kind::Lzma { packed, .. } => Stage::Packed(packed),
                    };
                }
                Stage::Stored => {
                    if let Some(status) = self.chunks.copy(input, sink)? {
                        return Ok(status);
                    }
                    self.stage = Stage::Control;
                }
                Stage::Packed(size) => {
                    // Before it waits for data that it must not decode.
                    self.chunks.allowed()?;
                    let before = *input;
                    let Some(data) = self.held.take(input, size) else {
                        return Ok(Status::NeedsInput);
                    };
                    self.chunks.start_data(data)?;
                    if self.chunks.decode(data, sink)? {
                        self.stage = Stage::Control;
                        continue;
                    }
                    if !self.held.taken {
                        self.held.hold(&before[..size]);
                    }
                    self.stage = Stage::Lzma;
                    return Ok(Status::NeedsOutput);
                }
                Stage::Lzma => {
                    if !self.chunks.decode(&self.held.bytes, sink)? {
                        return Ok(Status::NeedsOutput);
                    }
                    self.stage = Stage::Control;
                }
                Stage::BlockEnd => {
                    if !sink.finish() {
                        return Ok(Status::NeedsOutput);
                    }
                    self.stage = Stage::BlockCheck;
                }
                Stage::BlockCheck => {
                    let padding = index::padding(self.sizes.packed);
                    let size = padding + self.check.size();
                    let Some(end) = self.held.take(input, size) else {
                        return Ok(Status::NeedsInput);
                    };
                    let (padding, check) = end.split_at(padding);
                    if padding.iter().any(|&byte| byte != 0) {
                        return Err(FormatError::InvalidPadding.into());
                    }
                    if !sink.matches(check) {
                        return Err(FormatError::CheckMismatch.into());
                    }
                    let unpadded = self.sizes.header + self.sizes.packed + check.len() as u64;
                    self.index.add_block(unpadded, self.sizes.size);
                    self.stage = Stage::Block;
                }
                Stage::Index => {
                    if !self.index.read(input)? {
                        return Ok(Status::NeedsInput);
                    }
                    self.stage = Stage::IndexEnd;
                }
                Stage::IndexEnd => {
                    let Some(end) = self.held.take(input, self.index.end_len()) else {
                        return Ok(Status::NeedsInput);
                    };
                    self.stage = Stage::Footer(self.index.end(end)?);
                }
                Stage::Footer(index) => {
                    let Some(footer) = self.held.take(input, STREAM_HEADER_SIZE) else {
                        return Ok(Status::NeedsInput);
                    };
                    header::stream_footer(footer, self.check, index)?;
                    self.later = true;
                    self.stage = Stage::StreamEnd(0);
                }
                Stage::StreamEnd(padding) => {
                    if !self.options.multi_stream {
                        return Ok(Status::Done);
                    }
                    let zeros = input.iter().take_while(|&&byte| byte == 0).count();
                    *input = &input[zeros..];
                    let padding = (padding + zeros) % 4;
                    self.stage = match (input.is_empty(), padding) {
                        (true, _) => Stage::StreamEnd(padding),
                        (false, 0) => Stage::StreamHeader,
                        (false, _) => return Err(FormatError::InvalidPadding.into()),
                    };
                    if input.is_empty() {
                        return Ok(match padding {
                            0 => Status::Done,
                            _ => Status::NeedsInput,
                        });
                    }
                }
            }
        }
    }

    /// The error for data that is not an xz stream.
    fn not_xz(&self) -> DecodeError {
        if self.later {
            DecodeError::TrailingData
        } else {
            FormatError::NotXz.into()
        }
    }
}

/// Takes the next byte of `input`.
fn next(input: &mut &[u8]) -> Option<u8> {
    let (&byte, rest) = input.split_first()?;
    *input = rest;
    Some(byte)
}

/// Bytes that the decoder needs in one piece but got in several.
#[derive(Debug, Default)]
struct Held {
    bytes: Vec<u8>,
    /// Whether they were all there, and taken. The next ones replace them.
    taken: bool,
}

impl Held {
    fn clear(&mut self) {
        self.bytes.clear();
        self.taken = false;
    }

    /// Starts with a byte that is already read.
    fn start(&mut self, first: u8) {
        self.clear();
        self.bytes.push(first);
    }

    /// Holds bytes that [`take`](Self::take) took straight from the input.
    fn hold(&mut self, bytes: &[u8]) {
        self.bytes.clear();
        self.bytes.extend_from_slice(bytes);
        self.taken = true;
    }

    /// Takes the next `size` bytes once `input` has the last of them, and
    /// until then holds what there is. They come straight from `input` if
    /// it has them all.
    fn take<'a, 'b: 'a>(&'a mut self, input: &mut &'b [u8], size: usize) -> Option<&'a [u8]> {
        if self.taken {
            self.clear();
        }
        if self.bytes.is_empty()
            && let Some((bytes, rest)) = input.split_at_checked(size)
        {
            *input = rest;
            return Some(bytes);
        }
        let count = input.len().min(size - self.bytes.len());
        let (bytes, rest) = input.split_at(count);
        self.bytes.extend_from_slice(bytes);
        *input = rest;
        self.taken = self.bytes.len() == size;
        self.taken.then_some(&self.bytes)
    }
}

/// The sizes of a block: how much of it has been read, and what its header
/// says.
#[derive(Clone, Copy, Debug, Default)]
struct Sizes {
    header: u64,
    /// The compressed data and the output.
    packed: u64,
    size: u64,
    claimed_packed: Option<u64>,
    claimed_size: Option<u64>,
}

impl Sizes {
    fn new(len: usize, header: &BlockHeader) -> Self {
        Self {
            header: len as u64,
            packed: 0,
            size: 0,
            claimed_packed: header.packed,
            claimed_size: header.size,
        }
    }

    /// Adds a chunk with a header of `header` bytes, before it is decoded.
    fn add(&mut self, header: usize, chunk: &Chunk) -> Result<(), FormatError> {
        let data = match chunk.kind {
            Kind::Stored => chunk.size,
            Kind::Lzma { packed, .. } => packed,
        };
        self.packed += (header + data) as u64;
        self.size += chunk.size as u64;
        // At least the end marker follows.
        if self.claimed_packed.is_some_and(|size| self.packed >= size)
            || self.claimed_size.is_some_and(|size| self.size > size)
        {
            return Err(FormatError::BlockSizeMismatch);
        }
        Ok(())
    }

    /// Adds the end marker, after which the sizes must be as claimed.
    fn end(&mut self) -> Result<(), FormatError> {
        self.packed += 1;
        if self.claimed_packed.is_some_and(|size| self.packed != size)
            || self.claimed_size.is_some_and(|size| self.size != size)
        {
            return Err(FormatError::BlockSizeMismatch);
        }
        Ok(())
    }
}

/// Decodes the data of the chunks.
struct Chunks {
    lzma: Lzma,
    /// How much of the output of the chunk is still to come.
    left: usize,
    /// The output of all chunks so far, and the most there may be.
    total: u64,
    max: u64,
}

impl Chunks {
    fn new(max_output: Option<u64>) -> Self {
        Self {
            lzma: Lzma::new(),
            left: 0,
            total: 0,
            max: max_output.unwrap_or(u64::MAX),
        }
    }

    fn start(&mut self, chunk: &Chunk) -> Result<(), FormatError> {
        self.left = chunk.size;
        if let Kind::Lzma {
            reset, properties, ..
        } = chunk.kind
        {
            if let Some(properties) = properties {
                self.lzma.set_properties(properties)?;
            }
            if reset {
                self.lzma.reset();
            }
        }
        Ok(())
    }

    /// Starts to decode the LZMA data of the chunk.
    fn start_data(&mut self, data: &[u8]) -> Result<(), FormatError> {
        self.lzma.start(data, self.left)
    }

    /// How many bytes of the chunk may be decoded now. An error if there are
    /// more to come but none is allowed: every decoder looks here before it
    /// decodes or waits, so that they all find the limit in the same place.
    fn allowed(&self) -> Result<usize, DecodeError> {
        let room = usize::try_from(self.max - self.total).unwrap_or(usize::MAX);
        if room == 0 && self.left > 0 {
            return Err(DecodeError::OutputLimit);
        }
        Ok(room.min(self.left))
    }

    fn took(&mut self, size: usize) {
        self.left -= size;
        self.total += size as u64;
    }

    /// Copies the rest of a stored chunk. Returns what it lacks if that was
    /// not all.
    fn copy(
        &mut self,
        input: &mut &[u8],
        sink: &mut impl Sink,
    ) -> Result<Option<Status>, DecodeError> {
        while self.left > 0 {
            let size = self.allowed()?.min(input.len());
            if size == 0 {
                return Ok(Some(Status::NeedsInput));
            }
            let Some((window, size)) = sink.room(size)? else {
                return Ok(Some(Status::NeedsOutput));
            };
            let (data, rest) = input.split_at(size);
            window.buffer[window.position..][..size].copy_from_slice(data);
            *input = rest;
            sink.take(size);
            self.took(size);
        }
        Ok(None)
    }

    /// Decodes the rest of an LZMA chunk from its `data`. Returns whether
    /// there was room for all of it.
    ///
    /// The size of a chunk is a claim. That the data ends before it turns
    /// out after each step, so no step is longer than what the data can
    /// decode to.
    fn decode(&mut self, data: &[u8], sink: &mut impl Sink) -> Result<bool, DecodeError> {
        let most = data.len().saturating_mul(MAX_RATIO);
        while self.left > 0 {
            let size = self.allowed()?.min(most);
            let Some((mut window, size)) = sink.room(size)? else {
                return Ok(false);
            };
            self.lzma.decode(data, &mut window, size)?;
            sink.take(size);
            self.took(size);
        }
        Ok(true)
    }
}
