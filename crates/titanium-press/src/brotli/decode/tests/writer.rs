//! Writes Brotli streams by hand.

use crate::brotli::codes::{
    COMMAND_SYMBOLS, COPY, COUNT, COUNT_SYMBOLS, INSERT, command_symbol, copy_code, count_code,
    insert_code,
};

/// Bits in the order of the format: the first one is the lowest of a byte.
#[derive(Clone, Debug, Default)]
pub(super) struct Bits {
    pub(super) bytes: Vec<u8>,
    /// The bits written.
    len: usize,
}

impl Bits {
    /// Bits behind the header of a stream with a window of 16 bits.
    pub(super) fn stream() -> Self {
        let mut bits = Self::default();
        bits.put(0, 1);
        bits
    }

    /// Writes a number of `n` bits.
    pub(super) fn put(&mut self, value: u64, n: u32) -> &mut Self {
        for i in 0..n {
            if self.len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= ((value >> i) as u8 & 1) << (self.len % 8);
            self.len += 1;
        }
        self
    }

    /// Writes bits from a string of `0` and `1`, the first one first.
    pub(super) fn pattern(&mut self, pattern: &str) -> &mut Self {
        for bit in pattern.bytes() {
            self.put(u64::from(bit - b'0'), 1);
        }
        self
    }

    /// The bits that are left in the last byte.
    pub(super) fn unused(&self) -> u32 {
        (8 * self.bytes.len() - self.len) as u32
    }

    /// Goes on at the next byte.
    pub(super) fn align(&mut self) -> &mut Self {
        self.len = 8 * self.bytes.len();
        self
    }

    /// Writes whole bytes behind the bits, up to the next byte.
    pub(super) fn raw(&mut self, bytes: &[u8]) -> &mut Self {
        self.bytes.extend_from_slice(bytes);
        self.align()
    }

    /// Writes a number from 1 to 256, as that of block types.
    pub(super) fn number(&mut self, n: usize) -> &mut Self {
        if n == 1 {
            return self.put(0, 1);
        }
        let bits = (n - 1).ilog2();
        self.put(1, 1).put(u64::from(bits), 3);
        self.put(n as u64 - 1 - (1 << bits), bits)
    }

    /// Writes whether a meta-block is the last one, and its length.
    pub(super) fn length(&mut self, last: bool, len: usize) -> &mut Self {
        self.put(u64::from(last), if last { 2 } else { 1 });
        let digits = 4.max((len - 1).max(1).ilog2() / 4 + 1);
        self.put(u64::from(digits) - 4, 2);
        self.put(len as u64 - 1, 4 * digits)
    }

    /// Writes a meta-block of bytes that are not compressed.
    pub(super) fn stored(&mut self, bytes: &[u8]) -> &mut Self {
        self.length(false, bytes.len()).put(1, 1).raw(bytes)
    }

    /// Writes a metadata block.
    pub(super) fn metadata(&mut self, bytes: &[u8]) -> &mut Self {
        self.put(0b0110, 4);
        let digits = match bytes.len() {
            0 => 0,
            n => (n - 1).max(1).ilog2() / 8 + 1,
        };
        self.put(u64::from(digits), 2);
        self.put((bytes.len() as u64).saturating_sub(1), 8 * digits);
        self.raw(bytes)
    }

    /// Writes the empty meta-block at the end of a stream.
    pub(super) fn end(&mut self) -> &mut Self {
        self.put(0b11, 2)
    }
}

/// A prefix code: the lengths of the codes of all symbols of an alphabet, 0
/// for those without a code. A code with one symbol takes no bits.
#[derive(Clone, Debug)]
pub(super) struct Code(pub(super) Vec<u8>);

impl Code {
    pub(super) fn new(alphabet: usize, lengths: &[(usize, u8)]) -> Self {
        let mut code = vec![0; alphabet];
        for &(symbol, len) in lengths {
            code[symbol] = len;
        }
        Self(code)
    }

    /// A code for all symbols, whose lengths differ by at most 1.
    pub(super) fn flat(alphabet: usize) -> Self {
        let bits = alphabet.ilog2();
        let short = (2 << bits) - alphabet;
        let len = |symbol| bits as u8 + u8::from(symbol >= short);
        Self((0..alphabet).map(len).collect())
    }

    fn used(&self) -> usize {
        self.0.iter().filter(|&&len| len > 0).count()
    }

    /// Writes the code of a symbol.
    pub(super) fn put(&self, bits: &mut Bits, symbol: usize) {
        let len = self.0[symbol];
        assert_ne!(len, 0, "symbol {symbol} has no code");
        if self.used() == 1 {
            return;
        }
        // The codes in front of it, in units of the longest one.
        let before = |&(i, &l): &(usize, &u8)| l > 0 && (l, i) < (len, symbol);
        let codes = self.0.iter().enumerate().filter(before);
        let start: u32 = codes.map(|(_, &l)| 1 << (15 - l)).sum();
        let code = start >> (15 - len);
        bits.put(u64::from(code.reverse_bits() >> (32 - len)), len.into());
    }

    /// Writes the description of the code.
    pub(super) fn describe(&self, bits: &mut Bits) {
        let alphabet = self.0.len();
        if self.used() == 1 {
            let symbol = self.0.iter().position(|&len| len > 0).unwrap();
            bits.put(1, 4);
            bits.put(symbol as u64, (alphabet - 1).ilog2() + 1);
            return;
        }
        let lengths = Self::flat_lengths();
        lengths.describe_lengths(bits);
        let end = self.0.iter().rposition(|&len| len > 0).unwrap() + 1;
        let mut at = 0;
        while at < end {
            let zeros = self.0[at..].iter().take_while(|&&len| len == 0).count();
            if zeros >= 3 {
                let run = zeros.min(10);
                lengths.put(bits, 17);
                bits.put(run as u64 - 3, 3);
                at += run;
                if zeros == run {
                    continue;
                }
                // A single one, so that the next run does not extend this one.
            }
            lengths.put(bits, self.0[at].into());
            at += 1;
        }
    }

    /// The code for the code lengths that [`Code::describe`] uses. The codes
    /// have 4 bits for 0 to 13 and 5 bits for the others.
    pub(super) fn flat_lengths() -> Self {
        Self::flat(18)
    }

    /// Writes the start of a description: the code for the code lengths.
    pub(super) fn describe_lengths(&self, bits: &mut Bits) {
        bits.put(0, 2);
        for symbol in [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15] {
            match self.0[symbol] {
                4 => bits.put(0b01, 2),
                _ => bits.put(0b1111, 4),
            };
        }
    }
}

/// The code of a distance with the parameters `postfix` and `direct`, its
/// extra bits and their number.
pub(super) fn distance_code(distance: usize, postfix: u32, direct: usize) -> (usize, u64, u32) {
    if distance <= direct {
        return (15 + distance, 0, 0);
    }
    let rest = distance - direct - 1;
    let low = rest & ((1 << postfix) - 1);
    let number = (rest >> postfix) + 4;
    let bits = number.ilog2() - 1;
    let high = 2 * (bits as usize - 1) + ((number >> bits) & 1);
    let extra = number & ((1 << bits) - 1);
    let symbol = 16 + direct + (high << postfix) + low;
    (symbol, extra as u64, bits)
}

/// The blocks of a category with several types: the codes for types and
/// counts are flat.
#[derive(Clone, Debug)]
pub(super) struct Types {
    pub(super) types: usize,
    /// The number of symbols of the first block.
    pub(super) first: u32,
}

/// A context map with a flat code for its symbols.
#[derive(Clone, Debug)]
pub(super) struct Map {
    /// The number of prefix codes.
    pub(super) codes: usize,
    /// The number of symbols for runs of zeros.
    pub(super) runs: usize,
    /// The symbols, with the extra bits of the runs.
    pub(super) symbols: Vec<(usize, u64)>,
    /// The values are positions in a list.
    pub(super) positions: bool,
}

impl Map {
    pub(super) fn plain(codes: usize, values: &[usize]) -> Self {
        Self {
            codes,
            runs: 0,
            symbols: values.iter().map(|&value| (value, 0)).collect(),
            positions: false,
        }
    }

    fn write(&self, bits: &mut Bits) {
        bits.number(self.codes);
        match self.runs {
            0 => bits.put(0, 1),
            runs => bits.put(1, 1).put(runs as u64 - 1, 4),
        };
        let code = Code::flat(self.codes + self.runs);
        code.describe(bits);
        for &(symbol, extra) in &self.symbols {
            code.put(bits, symbol);
            if symbol <= self.runs {
                bits.put(extra, symbol as u32);
            }
        }
        bits.put(self.positions.into(), 1);
    }
}

/// A compressed meta-block: its header, and the codes to write commands
/// with.
#[derive(Clone, Debug)]
pub(super) struct Block {
    pub(super) last: bool,
    pub(super) len: usize,
    /// For literals, commands and distances. `None` is a single type.
    pub(super) types: [Option<Types>; 3],
    pub(super) postfix: u32,
    pub(super) direct: usize,
    pub(super) modes: Vec<u8>,
    /// For literals and distances. `None` is a single code.
    pub(super) maps: [Option<Map>; 2],
    pub(super) literals: Vec<Code>,
    pub(super) commands: Vec<Code>,
    pub(super) distances: Vec<Code>,
}

impl Block {
    /// A meta-block that makes `len` bytes, with one flat code for the
    /// symbols of each category.
    pub(super) fn new(len: usize) -> Self {
        Self {
            last: true,
            len,
            types: [None, None, None],
            postfix: 0,
            direct: 0,
            modes: vec![0],
            maps: [None, None],
            literals: vec![Code::flat(256)],
            commands: vec![Code::flat(COMMAND_SYMBOLS)],
            distances: vec![Code::flat(64)],
        }
    }

    /// Sets the parameters of the distance codes.
    pub(super) fn with_distances(mut self, postfix: u32, direct: usize) -> Self {
        self.postfix = postfix;
        self.direct = direct;
        self.distances = vec![Code::flat(16 + direct + (48 << postfix))];
        self
    }

    pub(super) fn header(&self, bits: &mut Bits) {
        bits.length(self.last, self.len);
        if !self.last {
            bits.put(0, 1);
        }
        for types in &self.types {
            let Some(types) = types else {
                bits.number(1);
                continue;
            };
            bits.number(types.types);
            Code::flat(types.types + 2).describe(bits);
            Code::flat(COUNT_SYMBOLS).describe(bits);
            Self::count(bits, types.first);
        }
        bits.put(self.postfix.into(), 2);
        bits.put(self.direct as u64 >> self.postfix, 4);
        for &mode in &self.modes {
            bits.put(mode.into(), 2);
        }
        for map in &self.maps {
            match map {
                Some(map) => map.write(bits),
                None => {
                    bits.number(1);
                }
            }
        }
        for codes in [&self.literals, &self.commands, &self.distances] {
            for code in codes {
                code.describe(bits);
            }
        }
    }

    /// Writes the number of symbols of a block.
    fn count(bits: &mut Bits, count: u32) {
        let code = count_code(count);
        Code::flat(COUNT_SYMBOLS).put(bits, code);
        let entry = COUNT[code];
        bits.put(u64::from(count - entry.base), entry.extra.into());
    }

    /// Writes a switch to another block of `category`, with the symbol for
    /// its type.
    pub(super) fn switch(&self, bits: &mut Bits, category: usize, symbol: usize, count: u32) {
        let types = self.types[category].as_ref().unwrap().types;
        Code::flat(types + 2).put(bits, symbol);
        Self::count(bits, count);
    }

    /// Writes the lengths of a command with the first of the codes.
    pub(super) fn lengths(&self, bits: &mut Bits, insert: usize, copy: usize, repeat: bool) {
        let (insert, copy) = (insert as u32, copy as u32);
        let codes = (insert_code(insert), copy_code(copy));
        self.commands[0].put(bits, command_symbol(codes.0, codes.1, repeat));
        for (len, code) in [(insert, INSERT[codes.0]), (copy, COPY[codes.1])] {
            bits.put(u64::from(len - code.base), code.extra.into());
        }
    }

    /// Writes literals with the first of the codes.
    pub(super) fn literals(&self, bits: &mut Bits, bytes: &[u8]) {
        for &byte in bytes {
            self.literals[0].put(bits, byte.into());
        }
    }

    /// Writes a distance with the first of the codes.
    pub(super) fn distance(&self, bits: &mut Bits, distance: usize) {
        let (symbol, extra, n) = distance_code(distance, self.postfix, self.direct);
        self.distances[0].put(bits, symbol);
        bits.put(extra, n);
    }

    /// Writes a command with literals and a distance.
    pub(super) fn command(&self, bits: &mut Bits, literals: &[u8], copy: usize, distance: usize) {
        self.lengths(bits, literals.len(), copy, false);
        self.literals(bits, literals);
        self.distance(bits, distance);
    }

    /// Writes a command with literals and one of the short distance codes.
    pub(super) fn short(&self, bits: &mut Bits, literals: &[u8], copy: usize, code: usize) {
        self.lengths(bits, literals.len(), copy, false);
        self.literals(bits, literals);
        self.distances[0].put(bits, code);
    }
}
