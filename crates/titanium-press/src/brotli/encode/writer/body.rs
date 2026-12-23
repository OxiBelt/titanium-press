//! The body of a meta-block: its commands (RFC 7932 section 9.3).

use super::super::command::Command;
use super::category::Category;
use super::distance::DistanceCode;
use super::prefix::{COUNT_SHIFT, MAX_CODE_BITS, unpack};
use super::split::{Split, Switch};
use super::symbols::{LENGTHS, Symbols};
use crate::brotli::context::{self, DISTANCE_CONTEXTS, LITERAL_CONTEXTS};
use crate::deflate::encode::writer::Sink;

/// Where the number of extra bits starts in the packed code of a distance.
const EXTRA_SHIFT: u32 = COUNT_SHIFT + 8;

/// All that the body of a meta-block is made of.
#[derive(Clone, Copy, Debug)]
pub(super) struct Body<'a> {
    pub(super) data: &'a [u8],
    /// Where the meta-block starts in `data`.
    pub(super) start: usize,
    pub(super) commands: &'a [Command],
    pub(super) symbols: &'a Symbols,
    pub(super) literal: &'a Category,
    pub(super) command: &'a Category,
    pub(super) distance: &'a Category,
    /// The context mode of each type of literal blocks.
    pub(super) modes: &'a [u8],
    pub(super) distance_code: DistanceCode,
}

/// A place in the blocks of a category.
struct Cursor<'a> {
    /// The blocks behind the current one.
    types: core::slice::Iter<'a, u8>,
    lengths: core::slice::Iter<'a, u32>,
    switches: core::slice::Iter<'a, Switch>,
    /// The type of the current block, and what is left of it.
    kind: usize,
    left: u32,
}

impl<'a> Cursor<'a> {
    fn new(category: &'a Category) -> Self {
        let Split { types, lengths, .. } = &category.split;
        let (mut types, mut lengths) = (types.iter(), lengths.iter());
        Self {
            kind: types.next().map_or(0, |&kind| usize::from(kind)),
            left: lengths.next().copied().unwrap_or(0),
            types,
            lengths,
            switches: category.switches.switches.iter(),
        }
    }

    /// Goes to the next block if nothing is left of the current one.
    #[inline(always)]
    fn prepare(&mut self, sink: &mut Sink<'_>) {
        if self.left == 0 {
            self.switch(sink);
        }
    }

    #[cold]
    fn switch(&mut self, sink: &mut Sink<'_>) {
        let next = (self.types.next(), self.lengths.next(), self.switches.next());
        if let (Some(&kind), Some(&length), Some(&(value, bits))) = next {
            self.kind = usize::from(kind);
            self.left = length;
            sink.flush();
            sink.add(value, bits);
            sink.flush();
        }
    }
}

impl Body<'_> {
    /// Adds the number of extra bits to the packed codes of distances.
    pub(super) fn set_extra_bits(codes: &mut [u32], distance_code: DistanceCode) {
        for codes in codes.chunks_exact_mut(distance_code.symbols()) {
            for (symbol, code) in codes.iter_mut().enumerate() {
                *code |= distance_code.extra_bits(symbol) << EXTRA_SHIFT;
            }
        }
    }

    /// Writes the commands with their literals and distances.
    pub(super) fn write(&self, sink: &mut Sink<'_>) {
        // What fits between two flushes: three literals, or the code of a
        // distance with its extra bits.
        const _: () = assert!(3 * MAX_CODE_BITS <= Sink::ROOM);
        const _: () = assert!(MAX_CODE_BITS + 24 <= Sink::ROOM);
        let mut commands = Cursor::new(self.command);
        let mut literals = Cursor::new(self.literal);
        let mut distances = Cursor::new(self.distance);
        let (codes, contexts) = (&self.symbols.distances, &self.symbols.distance_contexts);
        let coded = codes.iter().zip(contexts);
        let mut next_distance = coded.zip(&self.symbols.distance_symbols);
        let command_codes = self.command.codes.as_slice();
        let distance_symbols = self.distance_code.symbols();
        let mut at = self.start;
        for (command, &symbol) in self.commands.iter().zip(&self.symbols.commands) {
            commands.prepare(sink);
            commands.left -= 1;
            let symbol = usize::from(symbol);
            let (code, bits) = unpack(command_codes[(commands.kind * LENGTHS.len()) + symbol]);
            let lengths = &LENGTHS[symbol];
            sink.add(code, bits);
            let (insert_bits, copy_bits) =
                (u32::from(lengths.insert_bits), u32::from(lengths.copy_bits));
            sink.add(u64::from(command.insert - lengths.insert), insert_bits);
            if MAX_CODE_BITS + insert_bits + copy_bits > Sink::ROOM {
                sink.flush();
            }
            // Without a copy, the symbol has any copy length.
            sink.add(
                u64::from(command.copy.saturating_sub(lengths.copy)),
                copy_bits,
            );
            sink.flush();
            let insert = command.insert as usize;
            if insert != 0 {
                self.write_literals(sink, &mut literals, at, insert);
            }
            at += insert + command.output as usize;
            if symbol < 128 || command.copy == 0 {
                continue;
            }
            let Some(((&code, &context), &symbol)) = next_distance.next() else {
                continue;
            };
            distances.prepare(sink);
            distances.left -= 1;
            let context = distances.kind * DISTANCE_CONTEXTS + usize::from(context);
            let tree = usize::from(self.distance.map[context]);
            let packed = self.distance.codes[tree * distance_symbols + usize::from(symbol)];
            let extra_bits = packed >> EXTRA_SHIFT;
            let extra = self.distance_code.extra(code, extra_bits);
            let (value, bits) = unpack(packed);
            sink.add(value | extra << bits, bits + extra_bits);
            sink.flush();
        }
    }

    /// Writes the `count` literals from `at` on.
    #[inline(always)]
    fn write_literals(
        &self,
        sink: &mut Sink<'_>,
        blocks: &mut Cursor<'_>,
        mut at: usize,
        count: usize,
    ) {
        let end = at + count;
        while at < end {
            blocks.prepare(sink);
            let part = (end - at).min(blocks.left as usize);
            blocks.left -= part as u32;
            let map = &self.literal.map[blocks.kind * LITERAL_CONTEXTS..];
            if self.modes.is_empty() {
                let codes = &self.literal.codes[usize::from(map[0]) << 8..];
                write_plain(sink, &self.data[at..at + part], codes);
            } else if let Some(map) = map.first_chunk() {
                let mode = usize::from(self.modes[blocks.kind]);
                self.write_with_contexts(sink, at, part, mode, map);
            }
            at += part;
        }
    }

    /// Writes literals of one block by the two bytes before each.
    fn write_with_contexts(
        &self,
        sink: &mut Sink<'_>,
        at: usize,
        count: usize,
        mode: usize,
        map: &[u8; LITERAL_CONTEXTS],
    ) {
        let [last_table, second_table] = &context::LITERAL[mode & 3];
        let before = |distance| at.checked_sub(distance).map_or(0, |at| self.data[at]);
        let (mut last, mut second) = (before(1), before(2));
        let codes = self.literal.codes.as_slice();
        let mut code = |byte: u8| {
            let context = last_table[usize::from(last)] | second_table[usize::from(second)];
            let tree = usize::from(map[usize::from(context) % LITERAL_CONTEXTS]);
            (second, last) = (last, byte);
            unpack(codes[tree << 8 | usize::from(byte)])
        };
        let (chunks, rest) = self.data[at..at + count].as_chunks::<3>();
        for &bytes in chunks {
            for byte in bytes {
                let (value, bits) = code(byte);
                sink.add(value, bits);
            }
            sink.flush();
        }
        for &byte in rest {
            let (value, bits) = code(byte);
            sink.add(value, bits);
        }
        sink.flush();
    }
}

/// Writes literals that all have the prefix code at the start of `codes`.
#[inline(always)]
fn write_plain(sink: &mut Sink<'_>, literals: &[u8], codes: &[u32]) {
    let Some(codes) = codes.first_chunk::<256>() else {
        return;
    };
    let (chunks, rest) = literals.as_chunks::<3>();
    for bytes in chunks {
        for &byte in bytes {
            let (value, bits) = unpack(codes[usize::from(byte)]);
            sink.add(value, bits);
        }
        sink.flush();
    }
    for &byte in rest {
        let (value, bits) = unpack(codes[usize::from(byte)]);
        sink.add(value, bits);
    }
    sink.flush();
}
