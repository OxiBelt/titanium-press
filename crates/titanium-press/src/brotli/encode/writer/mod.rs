//! The writer of meta-blocks: from commands and data to bits (RFC 7932
//! section 9).
//!
//! A meta-block has three categories of symbols: literals, commands and
//! distances. Each of them is divided into blocks of some types, and each
//! type has prefix codes of its own, for literals and distances also by
//! context.
//!
//! - `symbols` turns the commands into symbols, distances with the parameters
//!   that `distance` chooses.
//! - `blocks` finds the blocks and the contexts of a category: at levels 4 to
//!   9 in one pass (`greedy`, `contexts`), from level 10 on in rounds
//!   (`refine`, `assign`). `plan` holds what both have in common, `cluster`
//!   finds the histograms that can share a prefix code, and `cost` estimates
//!   the bits.
//! - `category` codes the symbols of a category, with the blocks of `split`
//!   and the context map of `map`.
//! - `prefix` makes the prefix codes and describes them.
//! - `body` writes the symbols.
//!
//! Every category is coded with one block as well, and the smaller form is
//! taken, so blocks and contexts never make a meta-block larger.

mod assign;
mod bits;
mod blocks;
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
mod refine;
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
use self::plan::Planner;
use self::prefix::Effort;
use self::symbols::{LENGTHS, Symbols};
use super::command::Command;
use super::level::Level;
use crate::brotli::codes::COMMAND_SYMBOLS;
use crate::brotli::context::{DISTANCE_CONTEXTS, LITERAL_CONTEXTS};
use crate::deflate::encode::writer::BitWriter;

/// The most bytes of one meta-block.
pub(super) const MAX_META_BLOCK: usize = 1 << 24;

/// About how many distances are looked at to choose their code at the levels
/// below 4.
const DISTANCE_SAMPLE: usize = 1 << 13;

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
    /// The current category in other forms, to compare with.
    others: [Category; 2],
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
    ///
    /// From level 5 on, the code of a literal may depend on the two bytes in
    /// front of it.
    #[cfg(test)]
    pub(super) fn meta_block(
        &mut self,
        data: &[u8],
        range: Range<usize>,
        commands: &[Command],
        level: Level,
        last: bool,
        out: &mut Vec<u8>,
    ) {
        self.write_checked(data, range, commands, (level, &|| false), last, out);
    }

    /// Writes one meta-block. Cancellation abandons the encoder, so no
    /// partial plan is ever used for later input.
    pub(super) fn write_checked(
        &mut self,
        data: &[u8],
        range: Range<usize>,
        commands: &[Command],
        (level, cancel): (Level, &dyn Fn() -> bool),
        last: bool,
        out: &mut Vec<u8>,
    ) -> Option<()> {
        debug_assert!((1..=MAX_META_BLOCK).contains(&range.len()));
        debug_assert_eq!(
            range.len(),
            commands
                .iter()
                .map(|c| (c.insert + c.output) as usize)
                .sum::<usize>()
        );
        self.symbols.set(commands);
        let effort = if level.get() < 2 {
            Effort::Plain
        } else {
            Effort::Smooth
        };
        self.modes.clear();
        self.code_plain(data, range.start, commands, effort);
        if cancel() {
            return None;
        }
        if level.get() >= 4 {
            let literals = Literals {
                data,
                start: range.start,
                commands,
                count: self.symbols.literals,
            };
            self.code_blocks(literals, level, effort, cancel)?;
        }
        let (distance_code, mut extra_bits) = self.code_distances(level, effort, cancel)?;
        if cancel() {
            return None;
        }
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
            return Some(());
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
        Some(())
    }

    /// Writes a meta-block of metadata, which decoders skip, at most
    /// [`MAX_META_BLOCK`] bytes. The payload and what follows it start at a
    /// byte boundary.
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

    /// Fills up the last byte with an empty meta-block if it is not full,
    /// so that everything so far can be decoded.
    pub(super) fn flush(&mut self, out: &mut Vec<u8>) {
        if self.bits.bit_offset() == 0 {
            self.bits.align(out);
        } else {
            self.metadata(&[], out);
        }
    }

    /// Ends the stream with an empty meta-block.
    pub(super) fn finish(&mut self, out: &mut Vec<u8>) {
        self.bits.put(out, 0b11, 2);
        self.bits.align(out);
    }

    /// Codes the literals and the commands with one block each.
    fn code_plain(&mut self, data: &[u8], start: usize, commands: &[Command], effort: Effort) {
        let [counts, command_counts, _] = &mut self.counts;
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
    }

    /// Chooses the parameters of the distances and codes them. Returns the
    /// parameters and the extra bits of all distances.
    fn code_distances(
        &mut self,
        level: Level,
        effort: Effort,
        cancel: &dyn Fn() -> bool,
    ) -> Option<(DistanceCode, u64)> {
        if cancel() {
            return None;
        }
        let stride = match level.get() {
            0..4 => self.symbols.distances.len() / DISTANCE_SAMPLE + 1,
            _ => 1,
        };
        let (chosen, simple) = self.chooser.choose(&self.symbols.distances, stride);
        let extra_bits = self.code_distances_with(chosen, level, effort, cancel)?;
        // The choice does not know the blocks. Those may do better with the
        // fewest symbols.
        if level.get() < 7 || chosen == simple {
            return Some((chosen, extra_bits));
        }
        let mut other = core::mem::take(&mut self.distance);
        let simple_extra_bits = self.code_distances_with(simple, level, effort, cancel)?;
        if self.distance.bits() + simple_extra_bits < other.bits() + extra_bits {
            return Some((simple, simple_extra_bits));
        }
        core::mem::swap(&mut self.distance, &mut other);
        self.symbols.set_distance_symbols(chosen);
        Some((chosen, extra_bits))
    }

    /// Codes the distances with some parameters, and returns their extra
    /// bits.
    fn code_distances_with(
        &mut self,
        code: DistanceCode,
        level: Level,
        effort: Effort,
        cancel: &dyn Fn() -> bool,
    ) -> Option<u64> {
        self.symbols.set_distance_symbols(code);
        let counts = &mut self.counts[2];
        counts.reset(code.symbols(), 1);
        let row = counts.row_mut(0);
        for &symbol in &self.symbols.distance_symbols {
            row[usize::from(symbol)] += 1;
        }
        let extra_bits = code.total_extra_bits(row);
        self.distance.split.set_single(self.symbols.distances.len());
        self.distance.map.clear();
        self.distance.map.resize(DISTANCE_CONTEXTS, 0);
        self.distance.code(counts, effort, &mut self.tools);
        if level.get() >= 4 && !self.symbols.distances.is_empty() {
            self.distance_blocks(level, effort, cancel)?;
        }
        Some(extra_bits)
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
