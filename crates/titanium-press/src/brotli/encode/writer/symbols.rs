//! The symbols that commands become (RFC 7932 sections 4 and 5).

use alloc::vec::Vec;

use super::super::command::Command;
use super::distance::DistanceCode;
use crate::brotli::codes::{
    COMMAND_SYMBOLS, COPY, INSERT, command_symbol, copy_code, insert_and_copy, insert_code,
};
use crate::brotli::context;

/// The lengths that a command symbol stands for, with their extra bits.
#[derive(Clone, Copy, Debug)]
pub(super) struct Lengths {
    pub(super) insert: u32,
    pub(super) copy: u32,
    pub(super) insert_bits: u8,
    pub(super) copy_bits: u8,
}

/// The lengths of all command symbols.
pub(super) static LENGTHS: [Lengths; COMMAND_SYMBOLS] = {
    let mut table = [Lengths {
        insert: 0,
        copy: 0,
        insert_bits: 0,
        copy_bits: 0,
    }; COMMAND_SYMBOLS];
    let mut symbol = 0;
    while symbol < COMMAND_SYMBOLS {
        let (insert, copy) = insert_and_copy(symbol);
        table[symbol] = Lengths {
            insert: INSERT[insert].base,
            copy: COPY[copy].base,
            insert_bits: INSERT[insert].extra,
            copy_bits: COPY[copy].extra,
        };
        symbol += 1;
    }
    table
};

/// The insert code of small numbers of literals.
static INSERT_CODES: [u8; 256] = {
    let mut table = [0; 256];
    let mut len = 0;
    while len < 256 {
        table[len] = insert_code(len as u32) as u8;
        len += 1;
    }
    table
};

/// The copy code of small lengths from 2 on.
static COPY_CODES: [u8; 256] = {
    let mut table = [0; 256];
    let mut len = 2;
    while len < 256 {
        table[len] = copy_code(len as u32) as u8;
        len += 1;
    }
    table
};

/// The symbol of a command that has a copy.
#[inline]
fn symbol_of(command: &Command) -> usize {
    let insert = match INSERT_CODES.get(command.insert as usize) {
        Some(&code) => usize::from(code),
        None => insert_code(command.insert),
    };
    let copy = match COPY_CODES.get(command.copy as usize) {
        Some(&code) => usize::from(code),
        None => copy_code(command.copy),
    };
    command_symbol(insert, copy, command.distance == 0)
}

/// The commands of a meta-block, as symbols.
#[derive(Clone, Debug, Default)]
pub(super) struct Symbols {
    /// The symbol of each command.
    pub(super) commands: Vec<u16>,
    /// The distance codes that the stream holds, as in [`Command`].
    pub(super) distances: Vec<u32>,
    /// The context of each of these distances.
    pub(super) distance_contexts: Vec<u8>,
    /// The symbol of each of these distances.
    pub(super) distance_symbols: Vec<u16>,
    /// The number of literals.
    pub(super) literals: usize,
}

impl Symbols {
    /// Takes the commands of a meta-block.
    pub(super) fn set(&mut self, commands: &[Command]) {
        self.commands.clear();
        self.distances.clear();
        self.distance_contexts.clear();
        self.commands.reserve(commands.len());
        self.distances.reserve(commands.len());
        self.distance_contexts.reserve(commands.len());
        let mut literals = 0;
        for command in commands {
            literals += command.insert as usize;
            if command.copy == 0 {
                continue;
            }
            let symbol = symbol_of(command);
            self.commands.push(symbol as u16);
            if symbol >= 128 {
                self.distances.push(command.distance);
                self.distance_contexts
                    .push(context::distance(command.copy) as u8);
            }
        }
        self.literals = literals;
        if let Some(last) = commands.last().filter(|last| last.copy == 0) {
            let symbol = self.symbol_without_copy(last.insert);
            self.commands.push(symbol);
        }
    }

    /// Finds the symbols of the distances with some parameters.
    pub(super) fn set_distance_symbols(&mut self, distance_code: DistanceCode) {
        self.distance_symbols.clear();
        let symbols = self
            .distances
            .iter()
            .map(|&code| distance_code.symbol(code) as u16);
        self.distance_symbols.extend(symbols);
    }

    /// The symbol of the last command if it has no copy. The meta-block ends
    /// with its literals, so the copy length can be any. That of the most
    /// frequent symbol is the cheapest.
    fn symbol_without_copy(&self, insert: u32) -> u16 {
        let mut counts = [0u32; COMMAND_SYMBOLS];
        for &symbol in &self.commands {
            counts[usize::from(symbol)] += 1;
        }
        let insert = insert_code(insert);
        let mut best = (0, command_symbol(insert, 0, true));
        for (copy, code) in COPY.iter().enumerate() {
            for repeat in [true, false] {
                let symbol = command_symbol(insert, copy, repeat);
                let count = counts[symbol] >> code.extra;
                if count > best.0 {
                    best = (count, symbol);
                }
            }
        }
        best.1 as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_without_copy_takes_a_frequent_symbol() {
        let copy = |insert, copy, distance| Command {
            insert,
            copy,
            output: copy,
            distance,
        };
        let last = Command {
            insert: 3,
            ..Command::default()
        };
        let mut symbols = Symbols::default();
        symbols.set(&[last]);
        assert_eq!(symbols.commands, [3 << 3]);
        assert_eq!(symbols.literals, 3);
        symbols.set(&[
            copy(3, 5, 77),
            copy(3, 5, 77),
            copy(3, 4, 0),
            copy(1, 4, 0),
            last,
        ]);
        assert_eq!(symbols.commands[4], symbols.commands[0]);
        assert_eq!(symbols.distances, [77, 77]);
        // The extra bits of the copy length count as well.
        symbols.set(&[copy(3, 2000, 77), copy(3, 2000, 77), copy(3, 4, 0), last]);
        assert_eq!(symbols.commands[3], symbols.commands[2]);
        assert_eq!(symbols.literals, 12);
    }
}
