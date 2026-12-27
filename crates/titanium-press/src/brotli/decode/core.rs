//! The state machine of the decoder.
//!
//! [`Core::run`] decodes into an [`Output`], a slice whose first part
//! already holds output of the same stream, so that copies reach it
//! directly; older output comes from a [`Window`]. The streaming decoder
//! passes a new slice with every call and keeps the window up to date. The
//! one-shot decoder passes one growing buffer and an empty window.
//!
//! Every step either completes or leaves the state as it was, so the input
//! and the output can be split anywhere. A step may take input that it does
//! not need, but the bytes that no step has used go back at the end of the
//! call. So the bits held between calls always belong to the next step.

use super::bits::{Held, Reader, Stop};
use super::block::{self, COMMAND_CODES, COMMANDS, DISTANCES, LITERALS, LastDistances, MetaBlock};
use super::header::{HeaderReader, Kind};
use super::huffman::{SHORT, value};
use crate::brotli::dictionary::{
    INDEX_BITS, MAX_TRANSFORMED, MAX_WORD, MIN_WORD, TRANSFORMS, word,
};
use crate::brotli::{FormatError, window_size};
use crate::deflate::{DecodeError, Status, Window, copy_any};
use alloc::vec::Vec;

/// Where the decoder is in the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    /// Before the header of the stream.
    Start,
    /// In the header of a meta-block.
    Header,
    /// Inside metadata, which is skipped.
    Metadata,
    /// Inside the bytes of a meta-block that is not compressed.
    Stored,
    /// Before a command.
    Command,
    /// Before the extra bits of the lengths of the command with this symbol.
    Lengths(u16),
    /// Before a literal of the command, or behind the last one.
    Literals,
    /// Before the distance of the command.
    Distance,
    /// Inside the copy of the command.
    Copy,
    /// A raw prefix copy, possibly continuing into the original window.
    Prefix { back: usize, at: usize },
    /// Inside a word of the static dictionary.
    Word,
    /// Behind the stream.
    Done,
}

/// What is left of the current command.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Command {
    /// The number of literals.
    pub(super) insert: usize,
    /// The number of bytes to copy.
    pub(super) copy: usize,
    /// How far back to copy from.
    pub(super) distance: usize,
    /// The context of the distance.
    pub(super) context: usize,
    /// The distance is the last one again.
    pub(super) repeat: bool,
}

/// A transformed word that did not fit into the output.
#[derive(Clone, Copy, Debug)]
pub(super) struct Word {
    pub(super) bytes: [u8; MAX_TRANSFORMED],
    /// The bytes written and the length of the word.
    pub(super) at: usize,
    pub(super) len: usize,
}

/// The output in front of the window that the decoder does not have because
/// it did not start at the start of the stream.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Missing {
    /// Its length.
    pub(super) len: usize,
    /// Its last two bytes, 0 in front of the start of the stream.
    pub(super) last_two: [u8; 2],
}

/// The output of one call, and the history in front of it.
#[derive(Debug)]
pub(super) struct Output<'a> {
    pub(super) bytes: &'a mut [u8],
    /// The number of `bytes` written.
    pub(super) at: usize,
    /// The output in front of `bytes`.
    pub(super) window: &'a Window,
    /// The output in front of `window`.
    pub(super) missing: Missing,
}

impl Output<'_> {
    /// The bytes that fit.
    pub(super) const fn room(&self) -> usize {
        self.bytes.len() - self.at
    }

    /// The farthest that a distance can reach: into the last `window` bytes
    /// of the output. A greater one names a word.
    pub(super) fn reach(&self, window: usize) -> usize {
        window.min(self.at + self.window.len() + self.missing.len)
    }

    /// Checks that the output `distance` bytes in front of position `at` is
    /// there. It always is for a decoder that started at the start of the
    /// stream. Whoever starts another one does not care for the error.
    #[inline(always)]
    pub(super) fn check(&self, at: usize, distance: usize) -> Result<(), FormatError> {
        if distance <= at + self.window.len() {
            Ok(())
        } else {
            Err(FormatError::InvalidDistance)
        }
    }

    /// The last byte (`back` is 1) or the one before it (2), 0 before the
    /// start.
    fn byte_back(&self, back: usize) -> u8 {
        if back <= self.at {
            return self.bytes[self.at - back];
        }
        let back = back - self.at;
        if back <= self.window.len() {
            return self.window.cells_back(back)[0];
        }
        self.missing.last_two[2 - (back - self.window.len())]
    }

    /// The second to last byte and the last one, 0 before the start.
    pub(super) fn last_two(&self) -> (u8, u8) {
        (self.byte_back(2), self.byte_back(1))
    }

    /// Writes as much of `bytes` as fits, and returns how much that is.
    fn write(&mut self, bytes: &[u8]) -> usize {
        let n = bytes.len().min(self.room());
        self.bytes[self.at..self.at + n].copy_from_slice(&bytes[..n]);
        self.at += n;
        n
    }
}

/// The decoder without its history.
pub(super) struct Core {
    pub(super) state: State,
    held: Held,
    /// The farthest that a distance can reach, 0 before the header of the
    /// stream.
    pub(super) window: usize,
    header: HeaderReader,
    pub(super) block: MetaBlock,
    pub(super) command: Command,
    pub(super) distances: LastDistances,
    pub(super) word: Word,
    pub(super) prefix: Option<crate::dictionary::Dictionary>,
    continuation: Vec<u8>,
}

impl core::fmt::Debug for Core {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Core")
            .field("state", &self.state)
            .field("window", &self.window)
            .field("left", &self.block.left)
            .finish_non_exhaustive()
    }
}

impl Core {
    pub(super) fn new() -> Self {
        Self {
            state: State::Start,
            held: Held::default(),
            window: 0,
            header: HeaderReader::new(),
            block: MetaBlock::default(),
            command: Command::default(),
            distances: LastDistances::START,
            prefix: None,
            continuation: Vec::new(),
            word: Word {
                bytes: [0; MAX_TRANSFORMED],
                at: 0,
                len: 0,
            },
        }
    }

    /// Goes back to the start of a stream; keeps the allocations.
    pub(super) fn reset(&mut self) {
        self.state = State::Start;
        self.held = Held::default();
        self.window = 0;
        self.header.reset();
        self.block.left = 0;
        self.distances = LastDistances::START;
    }

    /// The size of the window of a stream that starts with `input`.
    #[cfg(feature = "std")]
    pub(super) fn window_of(input: &[u8]) -> Option<usize> {
        let mut reader = Reader::new(input, Held::default());
        reader.attempt(read_window_bits).ok().map(window_size)
    }

    /// Gets ready to go on inside a stream with a window of `window` bytes,
    /// between two meta-blocks and at a byte of the input. What the last
    /// distances are is not known there: a command that needs them has an
    /// error.
    #[cfg(feature = "std")]
    pub(super) fn start_inside(&mut self, window: usize) {
        self.reset();
        self.state = State::Header;
        self.window = window;
        self.distances = LastDistances::UNKNOWN;
    }

    pub(super) fn is_done(&self) -> bool {
        self.state == State::Done
    }

    /// Whether the input so far ends between two meta-blocks and at the end
    /// of a byte.
    #[cfg(feature = "std")]
    pub(super) fn is_between_blocks(&self) -> bool {
        self.state == State::Header && self.held == Held::default() && self.header.is_at_start()
    }

    /// The bytes that the current meta-block still makes, as far as this is
    /// known.
    pub(super) fn expected(&self) -> usize {
        match self.state {
            State::Start | State::Header | State::Metadata | State::Done => 0,
            State::Literals => self.block.left + self.command.insert,
            State::Copy | State::Prefix { .. } => self.block.left + self.command.copy,
            _ => self.block.left,
        }
    }

    /// Decodes until the stream ends, the input runs out or the output is
    /// full. `*at` is the number of bytes of `input` consumed.
    pub(super) fn run(
        &mut self,
        input: &[u8],
        at: &mut usize,
        output: &mut Output<'_>,
    ) -> Result<Status, DecodeError> {
        let mut reader = Reader::new(&input[*at..], self.held);
        let status = loop {
            if self.state == State::Done {
                break Status::Done;
            }
            match self.step(&mut reader, output) {
                Ok(()) => {}
                Err(Stop::Input) => break Status::NeedsInput,
                Err(Stop::Output) => break Status::NeedsOutput,
                Err(Stop::Invalid(error)) => return Err(DecodeError::Brotli(error)),
            }
        };
        if status != Status::NeedsInput {
            reader.give_back();
        }
        self.held = reader.held();
        *at += reader.taken();
        Ok(status)
    }

    /// One step: a part of a header or of a command, or as much data as
    /// possible.
    fn step(&mut self, reader: &mut Reader<'_>, output: &mut Output<'_>) -> Result<(), Stop> {
        if matches!(self.state, State::Command | State::Literals) && !self.block.mixed {
            self.run_fast(reader, output)?;
            if self.state == State::Command && self.block.left == 0 {
                return Ok(self.end_block(reader)?);
            }
        }
        match self.state {
            State::Start => {
                self.window = window_size(reader.attempt(read_window_bits)?);
                self.state = State::Header;
            }
            State::Header => {
                self.state = match self.header.read(reader, &mut self.block)? {
                    Kind::Empty => return Ok(self.end_block(reader)?),
                    Kind::Metadata => State::Metadata,
                    Kind::Stored => State::Stored,
                    Kind::Compressed => State::Command,
                };
            }
            State::Metadata => self.skip_metadata(reader)?,
            State::Stored => self.copy_stored(reader, output)?,
            State::Command => {
                let blocks = &mut self.block.blocks[COMMANDS];
                if blocks.left == 0 {
                    blocks.switch(reader, &self.block.tables)?;
                }
                let (entry, _) = reader.code(self.block.command_table())?;
                self.block.blocks[COMMANDS].left -= 1;
                self.state = State::Lengths(value(entry) as u16);
            }
            State::Lengths(symbol) => {
                let code = COMMAND_CODES[usize::from(symbol)];
                let (insert, copy) = reader.attempt(|reader| {
                    let insert = reader.take(u32::from(code.insert_extra))?;
                    Ok((insert, reader.take(u32::from(code.copy_extra))?))
                })?;
                self.command = Command {
                    insert: usize::from(code.insert) + insert as usize,
                    copy: usize::from(code.copy) + copy as usize,
                    distance: 0,
                    context: usize::from(code.context),
                    repeat: code.repeat,
                };
                if self.command.insert > self.block.left {
                    return Err(FormatError::InvalidLength.into());
                }
                self.block.left -= self.command.insert;
                self.state = State::Literals;
            }
            State::Literals => self.read_literals(reader, output)?,
            State::Distance => self.read_distance(reader, output)?,
            State::Copy => {
                let n = self.command.copy.min(output.room());
                let distance = self.command.distance;
                copy_any(output.bytes, output.at, distance, n, output.window);
                output.at += n;
                self.command.copy -= n;
                if self.command.copy > 0 {
                    return Err(Stop::Output);
                }
                self.end_command(reader)?;
            }
            State::Prefix { back, at } => {
                self.copy_prefix(output, back, at)?;
                self.end_command(reader)?;
            }
            State::Word => {
                self.word.at += output.write(&self.word.bytes[self.word.at..self.word.len]);
                if self.word.at < self.word.len {
                    return Err(Stop::Output);
                }
                self.end_command(reader)?;
            }
            State::Done => {}
        }
        Ok(())
    }

    fn skip_metadata(&mut self, reader: &mut Reader<'_>) -> Result<(), Stop> {
        self.block.left -= reader.bytes(self.block.left).len();
        if self.block.left > 0 {
            return Err(Stop::Input);
        }
        Ok(self.end_block(reader)?)
    }

    fn copy_stored(
        &mut self,
        reader: &mut Reader<'_>,
        output: &mut Output<'_>,
    ) -> Result<(), Stop> {
        let bytes = reader.bytes(self.block.left.min(output.room()));
        self.block.left -= output.write(bytes);
        if self.block.left > 0 {
            let more = reader.remaining() > 0;
            return Err(if more { Stop::Output } else { Stop::Input });
        }
        Ok(self.end_block(reader)?)
    }

    /// Reads the literals of a command.
    fn read_literals(
        &mut self,
        reader: &mut Reader<'_>,
        output: &mut Output<'_>,
    ) -> Result<(), Stop> {
        let (mut second, mut last) = output.last_two();
        while self.command.insert > 0 {
            let blocks = &mut self.block.blocks[LITERALS];
            if blocks.left == 0 {
                blocks.switch(reader, &self.block.tables)?;
            }
            let byte = reader.attempt(|reader| {
                let (entry, _) = reader.code(self.block.literal_table(second, last))?;
                if output.write(&[value(entry) as u8]) == 0 {
                    return Err(Stop::Output);
                }
                Ok(value(entry) as u8)
            })?;
            self.block.blocks[LITERALS].left -= 1;
            self.command.insert -= 1;
            (second, last) = (last, byte);
        }
        if self.block.left == 0 {
            // The last command of a meta-block may have no copy.
            return Ok(self.end_block(reader)?);
        }
        self.state = State::Distance;
        Ok(())
    }

    /// Reads the distance of a command and finds out what it stands for.
    fn read_distance(&mut self, reader: &mut Reader<'_>, output: &Output<'_>) -> Result<(), Stop> {
        let mut distance = self.distances.last();
        let mut is_new = false;
        if !self.command.repeat {
            let blocks = &mut self.block.blocks[DISTANCES];
            if blocks.left == 0 {
                blocks.switch(reader, &self.block.tables)?;
            }
            let table = self.block.distance_table(self.command.context);
            let (entry, extra) = reader.code(table)?;
            self.block.blocks[DISTANCES].left -= 1;
            is_new = entry & SHORT == 0 || value(entry) != 0;
            distance = if entry & SHORT != 0 {
                self.distances.short(value(entry))?
            } else {
                block::distance(entry, extra, self.block.postfix)
            };
        }
        let reach = output.reach(self.window);
        let distance = distance as usize;
        let prefix = self.prefix_len();
        if distance <= reach {
            output.check(output.at, distance)?;
            if is_new {
                self.distances.push(distance as u32);
            }
            self.command.distance = distance;
            self.state = State::Copy;
            self.block.left = shorten(self.block.left, self.command.copy)?;
        } else {
            if distance - reach <= prefix {
                self.block.left = shorten(self.block.left, self.command.copy)?;
                if is_new {
                    self.distances.push(distance as u32);
                }
                self.command.distance = distance;
                self.state = State::Prefix {
                    back: distance - reach,
                    at: 0,
                };
                return Ok(());
            }
            let word = &mut self.word;
            word.len = read_word(
                self.command.copy,
                distance - reach - prefix - 1,
                &mut word.bytes,
            )?;
            word.at = 0;
            self.state = State::Word;
            self.block.left = shorten(self.block.left, word.len)?;
        }
        Ok(())
    }

    pub(super) fn prefix_len(&self) -> usize {
        self.prefix.as_ref().map_or(0, |d| d.bytes().len())
    }

    // RFC 9841 section 3.2. The first bytes of the old window may be
    // overwritten between calls. Save only the portion that this command
    // will actually use, bounded by both the window and the copy length.
    fn copy_prefix(
        &mut self,
        output: &mut Output<'_>,
        back: usize,
        mut at: usize,
    ) -> Result<(), Stop> {
        let prefix = self
            .prefix
            .as_ref()
            .ok_or(FormatError::InvalidDistance)?
            .bytes();
        let distance = self.command.distance;
        if output.room() == 0 {
            return Err(Stop::Output);
        }
        if at == 0 && self.command.copy > back {
            let reach = distance - back;
            let n = reach.min(self.command.copy - back);
            output.check(output.at, reach)?;
            self.continuation.resize(n, 0);
            let older = reach.saturating_sub(output.at);
            let take = older.min(n);
            if take > 0 {
                output
                    .window
                    .copy_back(older, &mut self.continuation[..take]);
            }
            let start = output.at.saturating_sub(reach);
            self.continuation[take..].copy_from_slice(&output.bytes[start..start + n - take]);
        }
        while self.command.copy > 0 && output.room() > 0 {
            let pos = at % distance;
            let bytes = if pos < back {
                &prefix[prefix.len() - back + pos..]
            } else {
                &self.continuation[pos - back..]
            };
            let n = output.write(&bytes[..bytes.len().min(self.command.copy)]);
            at += n;
            self.command.copy -= n;
        }
        if self.command.copy > 0 {
            self.state = State::Prefix { back, at };
            return Err(Stop::Output);
        }
        Ok(())
    }

    /// Goes on behind a command.
    fn end_command(&mut self, reader: &mut Reader<'_>) -> Result<(), FormatError> {
        if self.block.left == 0 {
            return self.end_block(reader);
        }
        self.state = State::Command;
        Ok(())
    }

    /// Goes on behind a meta-block.
    fn end_block(&mut self, reader: &mut Reader<'_>) -> Result<(), FormatError> {
        if self.header.last {
            reader.align()?;
            self.state = State::Done;
        } else {
            self.state = State::Header;
        }
        Ok(())
    }
}

/// Takes `n` bytes from the `left` ones of a meta-block.
pub(super) fn shorten(left: usize, n: usize) -> Result<usize, FormatError> {
    left.checked_sub(n).ok_or(FormatError::InvalidLength)
}

/// Writes the word of the static dictionary with `len` bytes and the number
/// `id`, transformed, to `out`. Returns how long it is then.
pub(super) fn read_word(
    len: usize,
    id: usize,
    out: &mut [u8; MAX_TRANSFORMED],
) -> Result<usize, FormatError> {
    if !(MIN_WORD..=MAX_WORD).contains(&len) {
        return Err(FormatError::InvalidDictionaryWord);
    }
    let bits = INDEX_BITS[len];
    let transform = TRANSFORMS
        .get(id >> bits)
        .ok_or(FormatError::InvalidDictionaryWord)?;
    Ok(transform.apply(word(len, id & ((1 << bits) - 1)), out))
}

/// Reads the size of the window from the header of the stream, which has at
/// most 7 bits (RFC 7932 section 9.1).
fn read_window_bits(reader: &mut Reader<'_>) -> Result<u32, Stop> {
    if reader.take(1)? == 0 {
        return Ok(16);
    }
    match reader.take(3)? {
        0 => {}
        more => return Ok(17 + more),
    }
    match reader.take(3)? {
        0 => Ok(17),
        1 => Err(FormatError::InvalidWindowBits.into()),
        more => Ok(8 + more),
    }
}
