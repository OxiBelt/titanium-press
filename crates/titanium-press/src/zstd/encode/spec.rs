//! A decoder of blocks for the tests, which follows the text of RFC 8878
//! bit by bit and shares only the code tables with the encoder.

use crate::zstd::codes::{
    LL_BASE, LL_BITS, LL_DEFAULT, LL_DEFAULT_LOG, ML_BASE, ML_BITS, ML_DEFAULT, ML_DEFAULT_LOG,
    OF_DEFAULT, OF_DEFAULT_LOG,
};

use super::Sequence;

/// Pseudo-random numbers (xorshift).
pub(super) struct Random(pub(super) u32);

impl Random {
    /// A number below `n`.
    pub(super) fn below(&mut self, n: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        ((u64::from(self.0) * u64::from(n)) >> 32) as u32
    }
}

/// Reads a bitstream forwards.
struct Forward<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Forward<'_> {
    fn peek(&self, count: u32) -> u32 {
        (0..count as usize)
            .map(|i| {
                let bit = self.at + i;
                let byte = self.bytes.get(bit / 8).copied().unwrap_or(0);
                u32::from(byte >> (bit % 8) & 1) << i
            })
            .sum()
    }

    fn read(&mut self, count: u32) -> u32 {
        let value = self.peek(count);
        self.at += count as usize;
        value
    }
}

/// Reads a bitstream backwards from its last 1 bit. Bits before its start
/// are zeros, and `left` is then negative.
struct Backward<'a> {
    bytes: &'a [u8],
    left: isize,
}

impl<'a> Backward<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        let last = *bytes.last().expect("a stream has a byte");
        assert_ne!(last, 0, "the last byte of a stream has its end mark");
        let left = bytes.len() * 8 - 1 - last.leading_zeros() as usize;
        Self {
            bytes,
            left: left as isize,
        }
    }

    fn read(&mut self, count: u32) -> u32 {
        let mut value = 0;
        for _ in 0..count {
            self.left -= 1;
            let bit = usize::try_from(self.left)
                .map_or(0, |bit| u32::from(self.bytes[bit / 8] >> (bit % 8) & 1));
            value = value << 1 | bit;
        }
        value
    }
}

/// One cell of a decoding table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Cell {
    pub(super) symbol: u8,
    pub(super) bits: u32,
    pub(super) base: u32,
}

/// Reads the description of a distribution (section 4.1.1). Returns the
/// cells of each symbol, the accuracy log and the bytes read.
pub(super) fn distribution(bytes: &[u8]) -> (Vec<i16>, u32, usize) {
    let mut stream = Forward { bytes, at: 0 };
    let log = stream.read(4) + 5;
    let mut left = 1i32 << log;
    let mut cells = Vec::new();
    while left > 0 {
        // Values up to `left + 1` are possible.
        let bits = 32 - ((left + 1) as u32).leading_zeros();
        let unused = (1 << bits) - 1 - (left as u32 + 1);
        let low = stream.peek(bits - 1);
        let value = if low < unused {
            stream.read(bits - 1)
        } else {
            let value = stream.read(bits);
            if value >> (bits - 1) == 0 {
                value
            } else {
                value - unused
            }
        };
        let n = value as i32 - 1;
        cells.push(n as i16);
        left -= n.abs();
        if n == 0 {
            loop {
                let zeros = stream.read(2);
                cells.extend((0..zeros).map(|_| 0));
                if zeros != 3 {
                    break;
                }
            }
        }
    }
    assert_eq!(left, 0, "the cells fill the table");
    assert!(cells.iter().filter(|&&n| n != 0).count() >= 2);
    let used = stream.at.div_ceil(8);
    assert!(used <= bytes.len());
    (cells, log, used)
}

/// The decoding table of a distribution (section 4.1.1).
pub(super) fn decoding_table(cells: &[i16], log: u32) -> Vec<Cell> {
    let size = 1usize << log;
    let mut symbols = vec![None; size];
    let mut end = size;
    for (symbol, _) in cells.iter().enumerate().filter(|&(_, &n)| n == -1) {
        end -= 1;
        symbols[end] = Some(symbol as u8);
    }
    let mut at = 0;
    for (symbol, &n) in cells.iter().enumerate() {
        for _ in 0..n.max(0) {
            assert_eq!(symbols[at], None);
            symbols[at] = Some(symbol as u8);
            loop {
                at = (at + (size >> 1) + (size >> 3) + 3) % size;
                if at < end {
                    break;
                }
            }
        }
    }
    assert_eq!(at, 0);
    // The states of a symbol share the range of the next state: as many as
    // are missing to a power of two get twice the width of the others.
    let mut table = vec![Cell::default(); size];
    for symbol in 0..cells.len() as u8 {
        let states: Vec<usize> = (0..size).filter(|&i| symbols[i] == Some(symbol)).collect();
        if states.is_empty() {
            continue;
        }
        let shares = states.len().next_power_of_two();
        let width = size / shares;
        let double = shares - states.len();
        let mut base = 0;
        for i in (double..states.len()).chain(0..double) {
            let width = if i < double { 2 * width } else { width };
            table[states[i]] = Cell {
                symbol,
                bits: width.ilog2(),
                base,
            };
            base += width as u32;
        }
        assert_eq!(base as usize, size);
    }
    table
}

/// A Huffman code: the symbol of each code, which with a 1 bit before it
/// is the index.
pub(super) type Huffman = Vec<Option<u8>>;

/// Reads the description of a Huffman tree (section 4.2.1). Returns the
/// code and the bytes read.
pub(super) fn huffman_tree(bytes: &[u8]) -> (Huffman, usize) {
    let header = usize::from(bytes[0]);
    let (mut weights, used) = if header >= 128 {
        let n = header - 127;
        let weight = |i: usize| bytes[1 + i / 2] >> (4 * (1 - i % 2)) & 15;
        ((0..n).map(weight).collect(), 1 + n.div_ceil(2))
    } else {
        (huffman_weights(&bytes[1..=header]), 1 + header)
    };
    let sum: u32 = weights.iter().map(|&w| (1 << w) >> 1).sum();
    let bits = 32 - sum.leading_zeros();
    assert!(bits <= 11, "at most 11 bits");
    let rest = (1 << bits) - sum;
    assert!(rest.is_power_of_two(), "the last weight completes the tree");
    weights.push(rest.ilog2() as u8 + 1);
    assert!(weights.len() <= 256);
    // Codes in the order of their weights, from the lowest.
    let mut code = 0;
    let mut tree = vec![None; 2 << bits];
    for weight in 1..=bits as u8 {
        for symbol in (0..weights.len()).filter(|&s| weights[s] == weight) {
            let len = bits + 1 - u32::from(weight);
            tree[(1 << len | code >> (bits - len)) as usize] = Some(symbol as u8);
            code += 1 << (bits - len);
        }
    }
    assert_eq!(code, 1 << bits);
    (tree, used)
}

/// Reads FSE compressed weights (section 4.2.1.2).
fn huffman_weights(bytes: &[u8]) -> Vec<u8> {
    let (cells, log, used) = distribution(bytes);
    assert!(log <= 6);
    let table = decoding_table(&cells, log);
    let mut stream = Backward::new(&bytes[used..]);
    let mut states = [stream.read(log), stream.read(log)];
    let mut weights = Vec::new();
    loop {
        let turn = weights.len() % 2;
        let cell = table[states[turn] as usize];
        weights.push(cell.symbol);
        states[turn] = cell.base + stream.read(cell.bits);
        if stream.left < 0 {
            weights.push(table[states[1 - turn] as usize].symbol);
            break;
        }
        assert!(weights.len() <= 255);
    }
    weights
}

/// Decodes `n` literals of one stream (section 4.2.2).
pub(super) fn huffman_stream(tree: &Huffman, bytes: &[u8], n: usize) -> Vec<u8> {
    let mut stream = Backward::new(bytes);
    let mut literals = Vec::new();
    for _ in 0..n {
        let mut code = 1;
        let symbol = loop {
            code = code << 1 | stream.read(1);
            if let Some(symbol) = tree[code as usize] {
                break symbol;
            }
        };
        literals.push(symbol);
    }
    assert_eq!(stream.left, 0, "a stream is consumed exactly");
    literals
}

/// Decodes the blocks of a frame (section 3.1.1.4).
pub(super) fn blocks(mut bytes: &[u8]) -> Vec<u8> {
    let mut decoder = Decoder::default();
    let mut offsets = [1, 4, 8];
    let mut data = Vec::new();
    loop {
        let (content, last, used) = decoder.block(bytes);
        bytes = &bytes[used..];
        match content {
            Content::Raw(raw) => data.extend(raw),
            Content::Rle(byte, n) => data.extend((0..n).map(|_| byte)),
            Content::Compressed(literals, sequences) => {
                let mut literals = &literals[..];
                for sequence in sequences {
                    let (now, later) = literals.split_at(sequence.literals as usize);
                    literals = later;
                    data.extend(now);
                    let start = data.len() - next_offset(&mut offsets, sequence) as usize;
                    for i in start..start + sequence.match_len as usize {
                        data.push(data[i]);
                    }
                }
                data.extend(literals);
            }
        }
        if last {
            assert!(bytes.is_empty());
            return data;
        }
    }
}

/// The offset of a sequence, given the last three ones, which it updates
/// (section 3.1.1.5).
pub(super) fn next_offset(offsets: &mut [u32; 3], sequence: Sequence) -> u32 {
    let [first, second, third] = *offsets;
    let index = sequence.offset_value - 1 + u32::from(sequence.literals == 0);
    let offset = match (sequence.offset_value, index) {
        (4.., _) => sequence.offset_value - 3,
        (_, 0) => first,
        (_, 1) => second,
        (_, 2) => third,
        _ => first - 1,
    };
    *offsets = match (sequence.offset_value, index) {
        (..=3, 0) => [first, second, third],
        (..=3, 1) => [second, first, third],
        _ => [offset, first, second],
    };
    offset
}

/// What the decoder of a frame keeps from block to block.
#[derive(Default)]
pub(super) struct Decoder {
    tree: Option<Huffman>,
    /// The tables of the literal lengths, offsets and match lengths.
    tables: [Option<Vec<Cell>>; 3],
}

/// The content of a block.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Content {
    Raw(Vec<u8>),
    Rle(u8, usize),
    Compressed(Vec<u8>, Vec<Sequence>),
}

impl Decoder {
    /// Decodes the block that starts `bytes`. Returns its content, whether
    /// it is the last one, and its length.
    pub(super) fn block(&mut self, bytes: &[u8]) -> (Content, bool, usize) {
        let header = Forward { bytes, at: 0 }.read(24);
        let size = (header >> 3) as usize;
        assert!(size <= 128 << 10);
        let last = header & 1 == 1;
        let rest = &bytes[3..];
        let (content, used) = match header >> 1 & 3 {
            0 => (Content::Raw(rest[..size].to_vec()), size),
            1 => (Content::Rle(rest[0], size), 1),
            2 => {
                let (literals, used) = self.literals(&rest[..size]);
                let sequences = self.sequences(&rest[used..size]);
                (Content::Compressed(literals, sequences), size)
            }
            _ => panic!("a reserved block type"),
        };
        (content, last, 3 + used)
    }

    /// Decodes a literals section (section 3.1.1.3.1). Returns the
    /// literals and the bytes read.
    pub(super) fn literals(&mut self, bytes: &[u8]) -> (Vec<u8>, usize) {
        let mut header = Forward { bytes, at: 0 };
        let kind = header.read(2);
        let format = header.read(2);
        if kind < 2 {
            let (size, start) = match format {
                0 | 2 => (usize::from(bytes[0] >> 3), 1),
                1 => (header.read(12) as usize, 2),
                _ => (header.read(20) as usize, 3),
            };
            return match kind {
                0 => (bytes[start..start + size].to_vec(), start + size),
                _ => (vec![bytes[start]; size], start + 1),
            };
        }
        let (bits, start) = [(10, 3), (10, 3), (14, 4), (18, 5)][format as usize];
        let size = header.read(bits) as usize;
        let compressed = header.read(bits) as usize;
        let mut at = start;
        let end = start + compressed;
        if kind == 2 {
            let (tree, used) = huffman_tree(&bytes[at..end]);
            self.tree = Some(tree);
            at += used;
        }
        let tree = self.tree.as_ref().expect("a tree to repeat");
        if format == 0 {
            return (huffman_stream(tree, &bytes[at..end], size), end);
        }
        let mut jump = Forward { bytes, at: 8 * at };
        at += 6;
        let mut literals = Vec::new();
        for stream in 0..4 {
            let (next, n) = match stream {
                3 => (end, size - literals.len()),
                _ => (at + jump.read(16) as usize, size.div_ceil(4)),
            };
            literals.extend(huffman_stream(tree, &bytes[at..next], n));
            at = next;
        }
        (literals, end)
    }

    /// Decodes a sequences section (section 3.1.1.3.2), all of `bytes`.
    pub(super) fn sequences(&mut self, bytes: &[u8]) -> Vec<Sequence> {
        let byte = |i: usize| usize::from(bytes[i]);
        let (n, mut at) = match byte(0) {
            0 => {
                assert_eq!(bytes.len(), 1);
                return Vec::new();
            }
            n @ 1..=127 => (n, 1),
            high @ 128..=254 => ((high - 128) << 8 | byte(1), 2),
            _ => (byte(1) + (byte(2) << 8) + 0x7f00, 3),
        };
        // The format has no such limit, but zstd up to 1.3.4 has.
        let is_long_enough = |at: usize| bytes.len() - at >= 4;
        assert!(is_long_enough(at));
        let modes = byte(at);
        assert_eq!(modes & 3, 0);
        at += 1;
        let kinds: [(&[i16], u32, u32, usize); 3] = [
            (&LL_DEFAULT, LL_DEFAULT_LOG, 9, 35),
            (&OF_DEFAULT, OF_DEFAULT_LOG, 8, 31),
            (&ML_DEFAULT, ML_DEFAULT_LOG, 9, 52),
        ];
        for (i, (cells, log, max_log, max_symbol)) in kinds.into_iter().enumerate() {
            match modes >> (6 - 2 * i) & 3 {
                0 => self.tables[i] = Some(decoding_table(cells, log)),
                1 => {
                    assert!(byte(at) <= max_symbol);
                    self.tables[i] = Some(vec![Cell {
                        symbol: bytes[at],
                        bits: 0,
                        base: 0,
                    }]);
                    at += 1;
                }
                2 => {
                    assert!(is_long_enough(at));
                    let (cells, log, used) = distribution(&bytes[at..]);
                    assert!(log <= max_log && cells.len() <= max_symbol + 1);
                    self.tables[i] = Some(decoding_table(&cells, log));
                    at += used;
                }
                _ => assert!(self.tables[i].is_some(), "a table to repeat"),
            }
        }
        let table = |i: usize, state: u32| self.tables[i].as_ref().unwrap()[state as usize];
        let log = |i: usize| self.tables[i].as_ref().unwrap().len().ilog2();
        let mut stream = Backward::new(&bytes[at..]);
        let mut states = [0, 1, 2].map(|i| stream.read(log(i)));
        let mut sequences = Vec::new();
        for i in 0..n {
            let [ll, of, ml] = [0, 1, 2].map(|i| table(i, states[i]));
            let offset_value = (1 << of.symbol) + stream.read(u32::from(of.symbol));
            let ml_code = usize::from(ml.symbol);
            let match_len = ML_BASE[ml_code] + stream.read(u32::from(ML_BITS[ml_code]));
            let ll_code = usize::from(ll.symbol);
            let literals = LL_BASE[ll_code] + stream.read(u32::from(LL_BITS[ll_code]));
            sequences.push(Sequence {
                literals,
                offset_value,
                match_len,
            });
            if i + 1 < n {
                states[0] = ll.base + stream.read(ll.bits);
                states[2] = ml.base + stream.read(ml.bits);
                states[1] = of.base + stream.read(of.bits);
            }
        }
        assert_eq!(stream.left, 0, "a stream is consumed exactly");
        sequences
    }
}
