//! The writer of meta-blocks: from commands and data to bits (RFC 7932
//! section 9).
//!
//! A meta-block has three categories of symbols: literals, commands and
//! distances. Each of them is divided into blocks of some types, and each
//! type has prefix codes of its own, for literals and distances also by
//! context.
//!
//! - `symbols` turns the commands into symbols.
//! - `category` codes the symbols of a category, with the blocks of `split`
//!   and the context map of `map`.
//! - `prefix` makes the prefix codes and describes them.
//! - `body` writes the symbols.

mod assign;
mod bits;
mod body;
mod category;
mod cluster;
mod contexts;
mod cost;
mod distance;
mod greedy;
mod map;
mod plan;
mod prefix;
mod split;
mod symbols;
#[cfg(test)]
mod tests;

use alloc::vec::Vec;
use core::ops::Range;

use self::bits::Bits;
use self::body::Body;
use self::category::{Category, Histograms, Tools};
use self::contexts::{ContextChooser, Literals};
use self::distance::{DistanceChooser, DistanceCode};
use self::greedy::Tuning;
use self::plan::Planner;
use self::prefix::Effort;
use self::symbols::{LENGTHS, Symbols};
use super::command::Command;
use super::level::Level;
use crate::brotli::codes::COMMAND_SYMBOLS;
use crate::brotli::context::{self, DISTANCE_CONTEXTS, LITERAL_CONTEXTS};
use crate::deflate::encode::writer::BitWriter;

/// The most bytes of one meta-block.
pub(super) const MAX_META_BLOCK: usize = 1 << 24;

/// About how many distances are looked at to choose their code at the levels
/// below 4.
const DISTANCE_SAMPLE: usize = 1 << 13;

/// The least symbols in the pieces that are put into blocks.
const PIECE: usize = 512;
/// About the most pieces of a category at the levels below 10.
const MAX_PIECES: usize = 512;
/// The types that a piece is compared with from level 10 on.
const MOST_COMPARED: usize = 128;

/// How a meta-block is to be written.
#[derive(Clone, Copy, Debug)]
pub(super) struct Options {
    /// How much work goes into the meta-block.
    pub(super) level: Level,
    /// Whether the code of a literal may depend on the two bytes before it.
    /// Without this, a decoder can read the symbols of the meta-block
    /// without knowing any bytes of the data in front of it.
    pub(super) contexts: bool,
}

/// Writes the parts of a stream.
///
/// What is written depends on the arguments only, and on how many bits of
/// the last byte are in use. The writer keeps the bits that do not fill a
/// byte yet, so all parts of a stream have to go through the same one, up to
/// a part that ends at a byte boundary.
#[derive(Clone, Debug, Default)]
pub(super) struct Writer {
    bits: BitWriter,
    symbols: Symbols,
    literal: Category,
    command: Category,
    distance: Category,
    /// The counts of the literals, commands and distances.
    counts: [Histograms; 3],
    header: Bits,
    /// The context modes of the types of literal blocks. Empty if the
    /// literals have no contexts.
    modes: Vec<u8>,
    tools: Tools,
    planner: Planner,
    chooser: DistanceChooser,
    contexts: ContextChooser,
    /// A category in another form, to compare with.
    other: Category,
}

impl Writer {
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Writes the header of a stream whose window has `window_bits` bits, 10
    /// to 24.
    pub(super) fn stream_header(&mut self, window_bits: u32, out: &mut Vec<u8>) {
        debug_assert!((10..=24).contains(&window_bits));
        let bits = u64::from(window_bits);
        let (value, count) = match window_bits {
            16 => (0, 1),
            17 => (1, 7),
            18.. => ((bits - 17) << 1 | 1, 4),
            _ => ((bits - 8) << 4 | 1, 7),
        };
        self.bits.put(out, value, count);
    }

    /// Writes the bytes of `data` in `range`, 1 to [`MAX_META_BLOCK`] of
    /// them, as one meta-block of `commands`. The bytes in front of the
    /// range are read only to find the contexts of literals.
    ///
    /// Data that would not get smaller is written as it is. So a meta-block
    /// takes at most 5 bytes more than its data, and one more if it is the
    /// `last` one. That one ends at a byte boundary.
    pub(super) fn meta_block(
        &mut self,
        data: &[u8],
        range: Range<usize>,
        commands: &[Command],
        options: &Options,
        last: bool,
        out: &mut Vec<u8>,
    ) {
        debug_assert!((1..=MAX_META_BLOCK).contains(&range.len()));
        debug_assert_eq!(
            range.len(),
            commands
                .iter()
                .map(|c| (c.insert + c.output) as usize)
                .sum::<usize>()
        );
        self.symbols.set(commands);
        let stride = match options.level.get() {
            0..4 => self.symbols.distances.len() / DISTANCE_SAMPLE + 1,
            _ => 1,
        };
        let distance_code = self.chooser.choose(&self.symbols.distances, stride);
        let effort = if options.level.get() < 2 {
            Effort::Plain
        } else {
            Effort::Smooth
        };
        self.modes.clear();
        self.code_plain(data, range.start, commands, distance_code, effort);
        if options.level.get() >= 4 {
            let contexts = options.contexts && options.level.get() >= 5;
            let literals = Literals {
                data,
                start: range.start,
                commands,
            };
            self.code_blocks(literals, options.level, effort, contexts);
        }

        let mut extra_bits = distance_code.total_extra_bits(self.counts[2].row(0));
        for (lengths, &count) in LENGTHS.iter().zip(self.counts[1].row(0)) {
            extra_bits += u64::from(count) * u64::from(lengths.insert_bits + lengths.copy_bits);
        }
        self.write_header(range.len(), distance_code, last);
        let body_bits = extra_bits
            + self.literal.body_bits()
            + self.command.body_bits()
            + self.distance.body_bits();
        if self.raw_is_smaller(range.len(), self.header.len() + body_bits, last) {
            self.raw(&data[range], out);
            if last {
                self.finish(out);
            }
            return;
        }
        self.header.write(&mut self.bits, out);
        Body::set_extra_bits(&mut self.distance.codes, distance_code);
        let body = Body {
            data,
            start: range.start,
            commands,
            symbols: &self.symbols,
            literal: &self.literal,
            command: &self.command,
            distance: &self.distance,
            modes: &self.modes,
            distance_code,
        };
        let mut sink = self.bits.begin(out, body_bits);
        body.write(&mut sink);
        let end = sink.finish();
        self.bits.end(out, end);
        if last {
            self.bits.align(out);
        }
    }

    /// Writes a meta-block of metadata, which decoders skip, at most
    /// [`MAX_META_BLOCK`] bytes. The payload and what follows it start at a
    /// byte boundary, so an empty one flushes the stream.
    pub(super) fn metadata(&mut self, payload: &[u8], out: &mut Vec<u8>) {
        debug_assert!(payload.len() <= MAX_META_BLOCK);
        // Not the last one, the length of metadata, and a reserved bit.
        self.bits.put(out, 0b0110, 4);
        match payload.len().checked_sub(1) {
            None => self.bits.put(out, 0, 2),
            Some(rest) => {
                let bytes = (usize::BITS - rest.leading_zeros()).div_ceil(8).max(1);
                self.bits.put(out, u64::from(bytes), 2);
                self.bits.put(out, rest as u64, 8 * bytes);
            }
        }
        self.bits.align(out);
        out.extend_from_slice(payload);
    }

    /// Ends the stream with an empty meta-block.
    pub(super) fn finish(&mut self, out: &mut Vec<u8>) {
        self.bits.put(out, 0b11, 2);
        self.bits.align(out);
    }

    /// Codes every category with one block.
    fn code_plain(
        &mut self,
        data: &[u8],
        start: usize,
        commands: &[Command],
        distance_code: DistanceCode,
        effort: Effort,
    ) {
        let [counts, command_counts, distance_counts] = &mut self.counts;
        counts.reset(256, 1);
        count_literals(data, start, commands, counts.row_mut(0));
        self.literal.split.set_single(self.symbols.literals);
        self.literal.map.clear();
        self.literal.map.resize(LITERAL_CONTEXTS, 0);
        self.literal.code(counts, effort, &mut self.tools);

        let counts = command_counts;
        counts.reset(COMMAND_SYMBOLS, 1);
        let row = counts.row_mut(0);
        for &symbol in &self.symbols.commands {
            row[usize::from(symbol)] += 1;
        }
        self.command.split.set_single(self.symbols.commands.len());
        self.command.map.clear();
        self.command.code(counts, effort, &mut self.tools);

        let counts = distance_counts;
        counts.reset(distance_code.symbols(), 1);
        let row = counts.row_mut(0);
        self.symbols.set_distance_symbols(distance_code);
        for &symbol in &self.symbols.distance_symbols {
            row[usize::from(symbol)] += 1;
        }
        self.distance.split.set_single(self.symbols.distances.len());
        self.distance.map.clear();
        self.distance.map.resize(DISTANCE_CONTEXTS, 0);
        self.distance.code(counts, effort, &mut self.tools);
    }

    /// Divides the categories into blocks where that makes them smaller.
    fn code_blocks(
        &mut self,
        literals: Literals<'_>,
        level: Level,
        effort: Effort,
        contexts: bool,
    ) {
        let tuning = |symbols: usize| match level.get() {
            0..10 => Tuning {
                piece: PIECE.max(symbols / MAX_PIECES),
                switch: 20 * cost::BIT,
                compared: 4,
                rounds: 0,
            },
            level => Tuning {
                piece: PIECE / 2,
                switch: 20 * cost::BIT,
                compared: MOST_COMPARED,
                rounds: if level == 10 { 2 } else { 5 },
            },
        };
        let planner = &mut self.planner;
        if self.symbols.literals != 0 {
            let mut groups = [0; LITERAL_CONTEXTS];
            let mut mode = 0;
            if contexts {
                let grouping = self.contexts.choose(literals, self.symbols.literals, 32);
                (mode, groups) = (grouping.mode, grouping.group_of);
            }
            let width = planner.start(self.counts[0].row(0));
            planner.symbols.reserve(self.symbols.literals);
            let numbers = &planner.numbers;
            let single = groups == [0; LITERAL_CONTEXTS];
            if single {
                literals.runs(|run, _| {
                    let numbered = run.iter().map(|&byte| numbers[usize::from(byte)]);
                    planner.symbols.extend(numbered);
                });
            } else {
                let first = groups.map(|group| u16::from(group) * width);
                let [last_table, second_table] = &context::LITERAL[usize::from(mode)];
                literals.runs(|run, [mut last, mut second]| {
                    planner.symbols.extend(run.iter().map(|&byte| {
                        let id = last_table[usize::from(last)] | second_table[usize::from(second)];
                        (last, second) = (byte, last);
                        first[usize::from(id)] + numbers[usize::from(byte)]
                    }));
                });
            }
            planner.run(
                &groups,
                tuning(self.symbols.literals),
                effort,
                &mut self.tools,
                &mut self.other,
            );
            if self.other.bits() < self.literal.bits() {
                core::mem::swap(&mut self.literal, &mut self.other);
                if !single {
                    self.modes.resize(self.literal.split.type_count, mode);
                }
            }
        }

        planner.start(self.counts[1].row(0));
        let commands = self.symbols.commands.iter();
        let numbers = &planner.numbers;
        planner
            .symbols
            .extend(commands.map(|&symbol| numbers[usize::from(symbol)]));
        planner.run(
            &[],
            tuning(self.symbols.commands.len()),
            effort,
            &mut self.tools,
            &mut self.other,
        );
        if self.other.bits() < self.command.bits() {
            core::mem::swap(&mut self.command, &mut self.other);
        }

        if !self.symbols.distances.is_empty() {
            let width = planner.start(self.counts[2].row(0));
            let contexts = &self.symbols.distance_contexts;
            let distances = self.symbols.distance_symbols.iter().zip(contexts);
            let numbers = &planner.numbers;
            planner.symbols.extend(distances.map(|(&symbol, &context)| {
                u16::from(context) * width + numbers[usize::from(symbol)]
            }));
            planner.run(
                &[0, 1, 2, 3],
                tuning(self.symbols.distances.len()),
                effort,
                &mut self.tools,
                &mut self.other,
            );
            if self.other.bits() < self.distance.bits() {
                core::mem::swap(&mut self.distance, &mut self.other);
            }
        }
    }

    /// Puts everything in front of the first command into the header.
    fn write_header(&mut self, len: usize, distance_code: DistanceCode, last: bool) {
        let header = &mut self.header;
        header.clear();
        // The last meta-block could also be empty.
        header.put(u64::from(last), if last { 2 } else { 1 });
        put_length(len, header);
        if !last {
            header.put(0, 1);
        }
        let categories = [&self.literal, &self.command, &self.distance];
        for category in categories {
            category.switches.header.append_to(header);
        }
        header.put(u64::from(distance_code.postfix), 2);
        header.put(u64::from(distance_code.direct >> distance_code.postfix), 4);
        for kind in 0..self.literal.split.type_count {
            header.put(self.modes.get(kind).map_or(0, |&mode| u64::from(mode)), 2);
        }
        self.literal.map_bits.append_to(header);
        self.distance.map_bits.append_to(header);
        for category in categories {
            category.trees.append_to(header);
        }
    }

    /// Whether `len` bytes take less space as they are than `bits` bits.
    fn raw_is_smaller(&self, len: usize, bits: u64, last: bool) -> bool {
        let offset = u64::from(self.bits.bit_offset());
        let mut header = Bits::default();
        put_length(len, &mut header);
        let raw = (offset + 2 + header.len()).next_multiple_of(8) + 8 * len as u64;
        if last {
            // The empty meta-block at the end takes a byte.
            return raw + 8 < (offset + bits).next_multiple_of(8);
        }
        raw < offset + bits
    }

    /// Writes a meta-block that holds the bytes as they are.
    fn raw(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        let header = &mut self.header;
        header.clear();
        header.put(0, 1);
        put_length(bytes.len(), header);
        header.put(1, 1);
        header.write(&mut self.bits, out);
        self.bits.align(out);
        out.extend_from_slice(bytes);
    }
}

/// Counts the literals of some commands.
fn count_literals(data: &[u8], start: usize, commands: &[Command], counts: &mut [u32]) {
    let Some(counts) = counts.first_chunk_mut::<256>() else {
        return;
    };
    let mut at = start;
    for command in commands {
        let end = at + command.insert as usize;
        for &byte in &data[at..end] {
            counts[usize::from(byte)] += 1;
        }
        at = end + command.output as usize;
    }
}

/// Puts the length of a meta-block, 1 to [`MAX_META_BLOCK`].
fn put_length(len: usize, out: &mut Bits) {
    let rest = len as u64 - 1;
    let nibbles = (u64::BITS - rest.leading_zeros()).div_ceil(4).max(4);
    out.put(u64::from(nibbles) - 4, 2);
    out.put(rest, 4 * nibbles);
}
