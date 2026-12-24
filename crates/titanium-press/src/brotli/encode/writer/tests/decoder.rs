//! A decoder of RFC 7932 that is as simple as possible, and slow. It also
//! tells what a stream is made of.

use std::ops::Range;

use super::super::super::command::{Command, SHORT_CODES};
use crate::brotli::codes::{COPY, COUNT, Code, INSERT, insert_and_copy, repeats_distance};
use crate::brotli::{context, dictionary, window_size};

/// What a meta-block holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Compressed,
    Raw,
    Metadata,
    /// The empty meta-block at the end.
    End,
}

/// A meta-block of a decoded stream.
#[derive(Clone, Debug)]
pub(crate) struct MetaBlock {
    pub(crate) kind: Kind,
    /// Its bytes in the data.
    pub(crate) range: Range<usize>,
    /// The number of bits that it takes.
    pub(crate) bits: usize,
    pub(crate) commands: Vec<Command>,
    /// The types of literal, command and distance blocks.
    pub(crate) types: [usize; 3],
    /// The prefix codes for literals and for distances.
    pub(crate) trees: [usize; 2],
    /// NPOSTFIX and NDIRECT.
    pub(crate) distance_code: (u32, u32),
    /// The context modes of the types of literal blocks.
    pub(crate) modes: Vec<usize>,
    /// Whether every type of literal blocks has a single prefix code.
    pub(crate) context_free: bool,
}

/// A decoded stream.
#[derive(Clone, Debug, Default)]
pub(crate) struct Decoded {
    pub(crate) window_bits: u32,
    pub(crate) data: Vec<u8>,
    pub(crate) blocks: Vec<MetaBlock>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn bits(&mut self, count: u32) -> usize {
        let mut value = 0;
        for i in 0..count {
            value |= usize::from(self.bytes[self.at / 8] >> (self.at % 8) & 1) << i;
            self.at += 1;
        }
        value
    }

    fn align(&mut self) {
        while !self.at.is_multiple_of(8) {
            assert_eq!(self.bits(1), 0, "padding");
        }
    }

    /// A number of block types or prefix codes.
    fn number(&mut self) -> usize {
        if self.bits(1) == 0 {
            return 1;
        }
        let bits = self.bits(3) as u32;
        1 + (1 << bits) + self.bits(bits)
    }

    fn coded(&mut self, code: Code) -> usize {
        code.base as usize + self.bits(u32::from(code.extra))
    }
}

/// A prefix code: the number of codes of each length, and the symbols in the
/// order of their codes.
struct Prefix {
    counts: [usize; 16],
    symbols: Vec<usize>,
}

impl Prefix {
    fn new(lens: &[u8]) -> Self {
        let mut counts = [0; 16];
        let mut symbols = Vec::new();
        for (len, count) in counts.iter_mut().enumerate().skip(1) {
            let of_len = (0..lens.len()).filter(|&s| usize::from(lens[s]) == len);
            symbols.extend(of_len);
            *count = symbols.len();
        }
        for len in (1..16).rev() {
            counts[len] -= counts[len - 1];
        }
        if symbols.len() > 1 {
            let sum: usize = (1..16).map(|len| counts[len] << (15 - len)).sum();
            assert_eq!(sum, 1 << 15, "incomplete code");
        }
        Self { counts, symbols }
    }

    fn symbol(&self, r: &mut Reader<'_>) -> usize {
        if let [symbol] = self.symbols[..] {
            return symbol;
        }
        let (mut code, mut first, mut index) = (0, 0, 0);
        for &count in &self.counts[1..] {
            code |= r.bits(1);
            if code < first + count {
                return self.symbols[index + code - first];
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        unreachable!("a complete code")
    }

    fn read(r: &mut Reader<'_>, alphabet: usize) -> Self {
        let skip = r.bits(2);
        if skip == 1 {
            return Self::read_simple(r, alphabet);
        }
        let mut lens = [0; 18];
        let (mut space, mut used) = (32, 0);
        let order = [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        for &symbol in &order[skip..] {
            if space <= 0 {
                break;
            }
            let len = match r.bits(2) {
                0 => 0,
                1 => 4,
                2 => 3,
                _ if r.bits(1) == 0 => 2,
                _ if r.bits(1) == 0 => 1,
                _ => 5,
            };
            lens[symbol] = len;
            if len != 0 {
                space -= 32 >> len;
                used += 1;
            }
        }
        assert!(space == 0 || used == 1, "code for code lengths");
        let code = Self::new(&lens);
        let mut lens: Vec<u8> = Vec::new();
        let (mut space, mut last, mut repeat, mut before) = (32768, 8, 0, 0);
        while lens.len() < alphabet && space > 0 {
            let symbol = code.symbol(r);
            if symbol < 16 {
                (repeat, before) = (0, 0);
                lens.push(symbol as u8);
                if symbol != 0 {
                    last = symbol as u8;
                    space -= 32768 >> symbol;
                }
                continue;
            }
            let (bits, len) = if symbol == 16 { (2, last) } else { (3, 0) };
            if symbol != before {
                (repeat, before) = (0, symbol);
            }
            let old = repeat;
            if repeat > 0 {
                repeat = (repeat - 2) << bits;
            }
            repeat += r.bits(bits) + 3;
            lens.extend(std::iter::repeat_n(len, repeat - old));
            if len != 0 {
                space -= ((repeat - old) << (15 - len)) as i32;
            }
        }
        assert!(space == 0 && lens.len() <= alphabet, "code lengths");
        Self::new(&lens)
    }

    fn read_simple(r: &mut Reader<'_>, alphabet: usize) -> Self {
        let width = usize::BITS - (alphabet - 1).leading_zeros();
        let count = r.bits(2) + 1;
        let symbols: Vec<usize> = (0..count).map(|_| r.bits(width)).collect();
        let uneven = count == 4 && r.bits(1) == 1;
        let of: &[u8] = match count {
            1 => &[1],
            2 => &[1, 1],
            3 => &[1, 2, 2],
            _ if uneven => &[1, 2, 3, 3],
            _ => &[2, 2, 2, 2],
        };
        let mut lens = vec![0; alphabet];
        for (&symbol, &len) in symbols.iter().zip(of) {
            assert_eq!(lens[symbol], 0, "symbol twice");
            lens[symbol] = len;
        }
        Self::new(&lens)
    }
}

/// The blocks of a category while its symbols are read.
struct Blocks {
    types: usize,
    type_code: Option<Prefix>,
    count_code: Option<Prefix>,
    before: usize,
    current: usize,
    left: usize,
    seen: Vec<bool>,
}

impl Blocks {
    fn read(r: &mut Reader<'_>) -> Self {
        let types = r.number();
        let mut blocks = Self {
            types,
            type_code: None,
            count_code: None,
            before: 1,
            current: 0,
            left: usize::MAX,
            seen: vec![false; types],
        };
        blocks.seen[0] = true;
        if types > 1 {
            blocks.type_code = Some(Prefix::read(r, types + 2));
            let counts = Prefix::read(r, COUNT.len());
            let code = counts.symbol(r);
            blocks.left = r.coded(COUNT[code]);
            blocks.count_code = Some(counts);
        }
        blocks
    }

    /// The type of the block of the next symbol.
    fn next(&mut self, r: &mut Reader<'_>) -> usize {
        if let (0, Some(types), Some(counts)) = (self.left, &self.type_code, &self.count_code) {
            let next = match types.symbol(r) {
                0 => self.before,
                1 => (self.current + 1) % self.types,
                code => code - 2,
            };
            (self.before, self.current) = (self.current, next);
            self.seen[next] = true;
            let code = counts.symbol(r);
            self.left = r.coded(COUNT[code]);
        }
        self.left -= 1;
        self.current
    }
}

fn read_map(r: &mut Reader<'_>, size: usize) -> (usize, Vec<usize>) {
    let trees = r.number();
    if trees == 1 {
        return (1, vec![0; size]);
    }
    let run_symbols = if r.bits(1) == 1 { r.bits(4) + 1 } else { 0 };
    let code = Prefix::read(r, trees + run_symbols);
    let mut map = Vec::new();
    while map.len() < size {
        match code.symbol(r) {
            0 => map.push(0),
            symbol if symbol <= run_symbols => {
                let run = (1 << symbol) + r.bits(symbol as u32);
                map.extend(std::iter::repeat_n(0, run));
            }
            symbol => map.push(symbol - run_symbols),
        }
    }
    assert_eq!(map.len(), size, "context map");
    if r.bits(1) == 1 {
        let mut list: Vec<usize> = (0..256).collect();
        for entry in &mut map {
            let value = list.remove(*entry);
            list.insert(0, value);
            *entry = value;
        }
    }
    for tree in 0..trees {
        assert!(map.contains(&tree), "tree {tree} is not in the context map");
    }
    (trees, map)
}

/// Decodes a stream, and panics if it is not valid.
pub(crate) fn decode(bytes: &[u8]) -> Decoded {
    let mut r = Reader { bytes, at: 0 };
    let mut decoded = Decoded {
        window_bits: read_window_bits(&mut r),
        ..Decoded::default()
    };
    let mut ring = [16, 15, 11, 4];
    loop {
        let start = r.at;
        let last = r.bits(1) == 1;
        let mut block = MetaBlock {
            kind: Kind::End,
            range: decoded.data.len()..decoded.data.len(),
            bits: 0,
            commands: Vec::new(),
            types: [0; 3],
            trees: [0; 2],
            distance_code: (0, 0),
            modes: Vec::new(),
            context_free: true,
        };
        if !(last && r.bits(1) == 1) {
            read_meta_block(&mut r, last, &mut block, &mut decoded, &mut ring);
        }
        block.bits = r.at - start;
        block.range.end = decoded.data.len();
        decoded.blocks.push(block);
        if last {
            r.align();
            assert_eq!(r.at, 8 * bytes.len(), "bytes behind the stream");
            return decoded;
        }
    }
}

fn read_window_bits(r: &mut Reader<'_>) -> u32 {
    if r.bits(1) == 0 {
        return 16;
    }
    let bits = r.bits(3) as u32;
    if bits != 0 {
        return 17 + bits;
    }
    match r.bits(3) as u32 {
        0 => 17,
        bits => 8 + bits,
    }
}

fn read_meta_block(
    r: &mut Reader<'_>,
    last: bool,
    block: &mut MetaBlock,
    decoded: &mut Decoded,
    ring: &mut [usize; 4],
) {
    let nibbles = r.bits(2) + 4;
    if nibbles == 7 {
        assert_eq!(r.bits(1), 0);
        let size = 8 * r.bits(2) as u32;
        let skip = if size == 0 { 0 } else { 1 + r.bits(size) };
        r.align();
        r.at += 8 * skip;
        block.kind = Kind::Metadata;
        return;
    }
    let len = r.bits(4 * nibbles as u32) + 1;
    assert!(
        nibbles == 4 || (len - 1) >> (4 * (nibbles - 1)) != 0,
        "nibbles"
    );
    if !last && r.bits(1) == 1 {
        r.align();
        decoded.data.extend_from_slice(&r.bytes[r.at / 8..][..len]);
        r.at += 8 * len;
        block.kind = Kind::Raw;
        return;
    }
    block.kind = Kind::Compressed;
    let [mut literal, mut command, mut distance] = [(); 3].map(|()| Blocks::read(r));
    let postfix = r.bits(2) as u32;
    let direct = r.bits(4) << postfix;
    let modes: Vec<usize> = (0..literal.types).map(|_| r.bits(2)).collect();
    let (literal_trees, literal_map) = read_map(r, 64 * literal.types);
    let (distance_trees, distance_map) = read_map(r, 4 * distance.types);
    let codes = |r: &mut Reader<'_>, count: usize, alphabet: usize| -> Vec<Prefix> {
        (0..count).map(|_| Prefix::read(r, alphabet)).collect()
    };
    let literal_codes = codes(r, literal_trees, 256);
    let command_codes = codes(r, command.types, 704);
    let distance_codes = codes(r, distance_trees, 16 + direct + (48 << postfix));
    block.types = [literal.types, command.types, distance.types];
    block.trees = [literal_trees, distance_trees];
    block.distance_code = (postfix, direct as u32);
    block.context_free = literal_map
        .chunks(64)
        .all(|map| map.iter().all(|&t| t == map[0]));

    let data = &mut decoded.data;
    let end = data.len() + len;
    while data.len() < end {
        let symbol = command_codes[command.next(r)].symbol(r);
        let (insert, copy) = insert_and_copy(symbol);
        let insert = r.coded(INSERT[insert]);
        let copy = r.coded(COPY[copy]);
        for _ in 0..insert {
            let kind = literal.next(r);
            let before = |distance| data.len().checked_sub(distance).map_or(0, |at| data[at]);
            let [first, second] = &context::LITERAL[modes[kind]];
            let id = first[usize::from(before(1))] | second[usize::from(before(2))];
            let tree = literal_map[64 * kind + usize::from(id)];
            data.push(literal_codes[tree].symbol(r) as u8);
        }
        let mut entry = Command {
            insert: insert as u32,
            ..Command::default()
        };
        if data.len() == end {
            block.commands.push(entry);
            break;
        }
        let mut code = 0;
        if !repeats_distance(symbol) {
            let kind = distance.next(r);
            let tree = distance_map[4 * kind + context::distance(copy as u32)];
            code = distance_codes[tree].symbol(r);
        }
        let distance = if code < 16 {
            entry.distance = code as u32;
            short_distance(code, ring)
        } else {
            let distance = long_distance(r, code - 16, postfix, direct);
            entry.distance = distance as u32 + SHORT_CODES - 1;
            distance
        };
        let reach = data.len().min(window_size(decoded.window_bits));
        entry.copy = copy as u32;
        let before = data.len();
        if distance <= reach {
            let from = before - distance;
            while data.len() < before + copy {
                let len = (before + copy - data.len()).min(data.len() - from);
                data.extend_from_within(from..from + len);
            }
            if code != 0 {
                ring.rotate_left(1);
                ring[3] = distance;
            }
        } else {
            let id = distance - reach - 1;
            let bits = dictionary::INDEX_BITS[copy];
            assert!(bits != 0, "length of a word");
            let word = dictionary::word(copy, id % (1 << bits));
            let mut transformed = [0; dictionary::MAX_TRANSFORMED];
            let len = dictionary::TRANSFORMS[id >> bits].apply(word, &mut transformed);
            data.extend_from_slice(&transformed[..len]);
        }
        entry.output = (data.len() - before) as u32;
        assert!(data.len() <= end, "end of the meta-block");
        block.commands.push(entry);
    }
    for blocks in [&literal, &command, &distance] {
        assert!(
            blocks.seen.iter().all(|&seen| seen),
            "a type without a block"
        );
    }
    block.modes = modes;
}

/// The distance of a short code, from the last distances, the latest at the
/// end.
fn short_distance(code: usize, ring: &[usize; 4]) -> usize {
    let (distance, change) = match code {
        0..=3 => (ring[3 - code], 0),
        4..=9 => (ring[3], [-1, 1, -2, 2, -3, 3][code - 4]),
        _ => (ring[2], [-1, 1, -2, 2, -3, 3][code - 10]),
    };
    let distance = distance as isize + change;
    assert!(distance > 0, "short distance");
    distance as usize
}

fn long_distance(r: &mut Reader<'_>, code: usize, postfix: u32, direct: usize) -> usize {
    let Some(code) = code.checked_sub(direct) else {
        return code + 1;
    };
    let bits = 1 + (code >> (postfix + 1)) as u32;
    let high = code >> postfix;
    let low = code & ((1 << postfix) - 1);
    let offset = ((2 + (high & 1)) << bits) - 4;
    ((offset + r.bits(bits)) << postfix) + low + direct + 1
}
