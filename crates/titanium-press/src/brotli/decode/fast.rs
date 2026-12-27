//! The fast loop for the commands in the middle of a stream.
//!
//! It keeps what changes with every command in local variables, takes input
//! eight bytes at a time, and copies in steps of 16 bytes that may write past
//! the end of a copy. It decodes exactly like the steps of the state machine
//! and stops in front of any of them, which then goes on.

use super::bits::{Reader, Stop, mask};
use super::block::{self, COMMAND_CODES, literal_contexts};
use super::core::{Command, Core, Output, State, read_word, shorten};
use super::huffman::{POINTER, SHORT, code_bits, total_bits, value};
use crate::brotli::context::{LITERAL, LITERAL_CONTEXTS};
use crate::brotli::dictionary::MAX_TRANSFORMED;
use crate::deflate::{copy_any, copy_chunked, copy_from_window};

/// The input bytes that must be there for the part of a command in front of
/// its literals, and for the part behind them: up to four refills of at most
/// seven bytes, each of which reads eight.
const IN_MARGIN: usize = 4 * 7 + 8;
/// A copy in steps of 16 bytes may write so many bytes past its end.
const OVERRUN: usize = 16;
/// The most bits of a distance: a code and the extra bits.
const DISTANCE_BITS: u32 = 15 + 24;

/// Finds the entry of the next code in the table that starts at `start`,
/// with `root` bits, and uses up the code and its extra bits. Returns the
/// entry and the value of the extra bits. There must be enough bits.
#[inline(always)]
fn read_code(reader: &mut Reader<'_>, tables: &[u32], start: u32, root: u32) -> (u32, u32) {
    let mut entry = tables[start as usize + (reader.bits & mask(root)) as usize];
    if entry & POINTER != 0 {
        reader.consume(root);
        let index = (reader.bits & mask(code_bits(entry))) as usize;
        entry = tables[start as usize + value(entry) as usize + index];
    }
    let total = total_bits(entry);
    let extra = (reader.bits & mask(total)) >> code_bits(entry);
    reader.consume(total);
    (entry, extra as u32)
}

/// Decodes literals with a single table into `out` while there is input.
/// Returns how many.
#[inline(always)]
fn read_uniform(
    reader: &mut Reader<'_>,
    tables: &[u32],
    start: u32,
    root: u32,
    out: &mut [u8],
) -> usize {
    let len = out.len();
    let mut left = len;
    // Three codes have at most 45 bits.
    for slots in out.chunks_mut(3) {
        if !reader.refill() {
            break;
        }
        left -= slots.len();
        for slot in slots {
            *slot = value(read_code(reader, tables, start, root).0) as u8;
        }
    }
    len - left
}

/// Decodes literals whose table depends on the two bytes in front of them,
/// `second` and `last`, while there is input. Returns how many.
#[inline(always)]
fn read_by_context(
    reader: &mut Reader<'_>,
    tables: &[u32],
    starts: &[u32; LITERAL_CONTEXTS],
    root: u32,
    mode: u8,
    (second, last): (u8, u8),
    out: &mut [u8],
) -> usize {
    let len = out.len();
    let mut left = len;
    let [lasts, seconds] = &LITERAL[usize::from(mode & 3)];
    // The context of the next literal, and what the last byte adds to that of
    // the literal behind it. The entries of literals hold the same numbers.
    let mut context = u32::from(lasts[usize::from(last)] | seconds[usize::from(second)]);
    let mut pending = u32::from(seconds[usize::from(last)]);
    for slots in out.chunks_mut(3) {
        if !reader.refill() {
            break;
        }
        left -= slots.len();
        for slot in slots {
            let start = starts[(context & 0x3f) as usize];
            let (entry, _) = read_code(reader, tables, start, root);
            *slot = value(entry) as u8;
            let (last, second) = literal_contexts(entry);
            context = last | pending;
            pending = second;
        }
    }
    len - left
}

impl Core {
    /// Decodes commands, from the start of one or from its literals on,
    /// while there is enough input and output. Then the state is that of the
    /// next step.
    pub(super) fn run_fast(
        &mut self,
        reader: &mut Reader<'_>,
        output: &mut Output<'_>,
    ) -> Result<(), Stop> {
        let prefix = output.prefix_len();
        let block = &mut self.block;
        let tables = block.tables.as_slice();
        let [literal_root, command_root, distance_root] = block.roots;
        let postfix = block.postfix;
        let [literals, commands, distances] = &mut block.blocks;
        let window = self.window;
        let older = output.window.len() + output.missing.len;
        let mut r = *reader;
        let mut at = output.at;
        let mut left = block.left;
        let mut command = self.command;
        let mut last_distances = self.distances;
        let mut in_literals = self.state == State::Literals;
        // The tables of the current blocks.
        let mut command_table = block.commands[commands.current];
        let mut distance_tables = block.distances[distances.current];

        let (state, result) = 'commands: loop {
            if in_literals {
                in_literals = false;
            } else {
                if left == 0 || r.remaining() < IN_MARGIN {
                    break (State::Command, Ok(()));
                }
                r.refill();
                if commands.left == 0 {
                    if let Err(stop) = commands.switch(&mut r, tables) {
                        break (State::Command, Err(stop));
                    }
                    command_table = block.commands[commands.current];
                    r.refill();
                }
                commands.left -= 1;
                let (entry, _) = read_code(&mut r, tables, command_table, command_root);
                let code = &COMMAND_CODES[value(entry) as usize];
                let insert_extra = u32::from(code.insert_extra);
                let copy_extra = u32::from(code.copy_extra);
                if insert_extra + copy_extra > 56 - 15 {
                    r.refill();
                }
                let extra = r.bits;
                r.consume(insert_extra + copy_extra);
                let copy = (extra >> insert_extra) & mask(copy_extra);
                command = Command {
                    insert: usize::from(code.insert) + (extra & mask(insert_extra)) as usize,
                    copy: usize::from(code.copy) + copy as usize,
                    distance: 0,
                    context: usize::from(code.context),
                    repeat: code.repeat,
                };
                left = match shorten(left, command.insert) {
                    Ok(left) => left,
                    Err(error) => break (State::Literals, Err(error.into())),
                };
            }

            while command.insert > 0 {
                if literals.left == 0
                    && let Err(stop) = literals.switch(&mut r, tables)
                {
                    break 'commands (State::Literals, Err(stop));
                }
                let n = command
                    .insert
                    .min(literals.left as usize)
                    .min(output.bytes.len() - at);
                let starts = &block.literals[literals.current];
                let done = if block.uniform[literals.current] {
                    let out = &mut output.bytes[at..at + n];
                    read_uniform(&mut r, tables, starts[0], literal_root, out)
                } else {
                    let before = if at >= 2 {
                        (output.bytes[at - 2], output.bytes[at - 1])
                    } else {
                        output.at = at;
                        output.last_two()
                    };
                    let mode = block.modes[literals.current];
                    let out = &mut output.bytes[at..at + n];
                    read_by_context(&mut r, tables, starts, literal_root, mode, before, out)
                };
                at += done;
                command.insert -= done;
                literals.left -= done as u32;
                if done < n || n == 0 {
                    break 'commands (State::Literals, Ok(()));
                }
            }
            if left == 0 {
                // The last command has no copy.
                break (State::Literals, Ok(()));
            }

            let mut distance = last_distances.last();
            let mut is_new = false;
            if !command.repeat {
                if r.count < DISTANCE_BITS || distances.left == 0 {
                    if r.remaining() < IN_MARGIN {
                        break (State::Distance, Ok(()));
                    }
                    if distances.left == 0 {
                        if let Err(stop) = distances.switch(&mut r, tables) {
                            break (State::Distance, Err(stop));
                        }
                        distance_tables = block.distances[distances.current];
                    }
                    r.refill();
                }
                distances.left -= 1;
                let table = distance_tables[command.context & 3];
                let (entry, extra) = read_code(&mut r, tables, table, distance_root);
                if entry & SHORT != 0 {
                    is_new = value(entry) != 0;
                    distance = match last_distances.short(value(entry)) {
                        Ok(distance) => distance,
                        Err(error) => break (State::Distance, Err(error.into())),
                    };
                } else {
                    is_new = true;
                    distance = block::distance(entry, extra, postfix);
                }
            }
            command.distance = distance as usize;
            let reach = window.min(at + older);
            let room = output.bytes.len() - at;
            if command.distance <= reach {
                if is_new {
                    last_distances.push(distance);
                }
                left = match shorten(left, command.copy) {
                    Ok(left) => left,
                    Err(error) => break (State::Copy, Err(error.into())),
                };
                if command.copy + OVERRUN <= room && command.distance <= at {
                    copy_chunked(output.bytes, at, command.distance, command.copy);
                    at += command.copy;
                    continue;
                }
                if let Err(error) = output.check(at, command.distance) {
                    break (State::Copy, Err(error.into()));
                }
                if command.copy + OVERRUN <= room {
                    let (distance, copy) = (command.distance, command.copy);
                    copy_from_window(output.bytes, at, distance, copy, output.window);
                    at += command.copy;
                    continue;
                }
                let n = command.copy.min(room);
                copy_any(output.bytes, at, command.distance, n, output.window);
                at += n;
                command.copy -= n;
                if command.copy > 0 {
                    break (State::Copy, Ok(()));
                }
            } else {
                if command.distance - reach <= prefix {
                    if is_new {
                        last_distances.push(distance);
                    }
                    left = match shorten(left, command.copy) {
                        Ok(left) => left,
                        Err(error) => break (State::Distance, Err(error.into())),
                    };
                    break (
                        State::Prefix {
                            back: command.distance - reach,
                            at: 0,
                        },
                        Ok(()),
                    );
                }
                // Without room for any word, the state machine writes it.
                let slot = output.bytes[at..].first_chunk_mut::<MAX_TRANSFORMED>();
                let is_short = slot.is_none();
                let slot = slot.unwrap_or(&mut self.word.bytes);
                let id = command.distance - reach - prefix - 1;
                let made = read_word(command.copy, id, slot);
                match made.and_then(|len| Ok((len, shorten(left, len)?))) {
                    Ok((len, rest)) => {
                        left = rest;
                        if is_short {
                            (self.word.at, self.word.len) = (0, len);
                            break (State::Word, Ok(()));
                        }
                        at += len;
                    }
                    Err(error) => break (State::Distance, Err(error.into())),
                }
            }
        };
        *reader = r;
        output.at = at;
        block.left = left;
        self.command = command;
        self.distances = last_distances;
        self.state = state;
        result
    }
}
