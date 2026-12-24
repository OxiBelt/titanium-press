//! A writer of xz streams for the decoder tests: LZMA chunks made of
//! symbols that the test chooses, valid or not, and containers around them.

use titanium_press::checksum::{Crc32, Crc64, Sha256};
use titanium_press::xz::Check;

/// An LZMA symbol.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Symbol {
    Literal(u8),
    /// A match with this distance (1 is the last byte) and length.
    Match(u32, usize),
    /// A match with one of the last four distances (0 is the latest).
    Repeat(usize, usize),
    /// One byte from the last distance.
    Short,
}

pub(crate) use Symbol::{Literal, Match, Repeat, Short};

/// What an LZMA chunk resets, with new properties lc, lp and pb.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Reset {
    Nothing,
    State,
    Properties(u8, u8, u8),
    Dictionary(u8, u8, u8),
}

/// The properties that `xz` uses by default, with a dictionary reset.
pub(crate) const START: Reset = Reset::Dictionary(3, 0, 2);

/// The LZMA2 data of a block and what it decodes to.
#[derive(Clone, Default)]
pub(crate) struct Chunks {
    pub(crate) data: Vec<u8>,
    pub(crate) output: Vec<u8>,
    lzma: Lzma,
}

impl Chunks {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// One stored chunk with a dictionary reset, or none without data.
    pub(crate) fn of(data: &[u8]) -> Self {
        let mut chunks = Self::new();
        if !data.is_empty() {
            chunks.stored(true, data);
        }
        chunks
    }

    /// Adds a stored chunk of up to 64 KiB.
    pub(crate) fn stored(&mut self, reset: bool, data: &[u8]) -> &mut Self {
        if reset {
            self.lzma.start = self.output.len();
        }
        self.data.push(if reset { 1 } else { 2 });
        self.data
            .extend_from_slice(&((data.len() - 1) as u16).to_be_bytes());
        self.data.extend_from_slice(data);
        self.output.extend_from_slice(data);
        self
    }

    /// Adds a chunk with these symbols.
    pub(crate) fn lzma(&mut self, reset: Reset, symbols: &[Symbol]) -> &mut Self {
        let before = self.output.len();
        let packed = self.pack(reset, symbols);
        let size = self.output.len() - before;
        self.lzma_data(reset, size, &packed)
    }

    /// Encodes symbols and appends their output, but adds no chunk.
    pub(crate) fn pack(&mut self, reset: Reset, symbols: &[Symbol]) -> Vec<u8> {
        if let Reset::Dictionary(..) = reset {
            self.lzma.start = self.output.len();
        }
        if let Reset::Dictionary(lc, lp, pb) | Reset::Properties(lc, lp, pb) = reset {
            self.lzma.properties = [lc, lp, pb].map(usize::from);
        }
        if !matches!(reset, Reset::Nothing) {
            self.lzma.reset();
        }
        self.lzma.range = Range::default();
        for &symbol in symbols {
            self.lzma.symbol(symbol, &mut self.output);
        }
        self.lzma.range.finish()
    }

    /// Adds a chunk whose header says that `packed` decodes to `size`
    /// bytes.
    pub(crate) fn lzma_data(&mut self, reset: Reset, size: usize, packed: &[u8]) -> &mut Self {
        let control = match reset {
            Reset::Nothing => 0x80,
            Reset::State => 0xa0,
            Reset::Properties(..) => 0xc0,
            Reset::Dictionary(..) => 0xe0,
        };
        let size = size - 1;
        self.data.push(control | (size >> 16) as u8);
        self.data.extend_from_slice(&(size as u16).to_be_bytes());
        self.data
            .extend_from_slice(&((packed.len() - 1) as u16).to_be_bytes());
        if let Reset::Dictionary(lc, lp, pb) | Reset::Properties(lc, lp, pb) = reset {
            self.data.push((pb * 5 + lp) * 9 + lc);
        }
        self.data.extend_from_slice(packed);
        self
    }
}

/// The LZMA range encoder.
#[derive(Clone)]
struct Range {
    low: u64,
    range: u32,
    /// The last byte that a carry may still change, and how many bytes wait
    /// for it.
    cache: u8,
    waiting: usize,
    bytes: Vec<u8>,
}

impl Default for Range {
    fn default() -> Self {
        Self {
            low: 0,
            range: u32::MAX,
            cache: 0,
            waiting: 1,
            bytes: Vec::new(),
        }
    }
}

impl Range {
    fn shift(&mut self) {
        if self.low < 0xff00_0000 || self.low > u64::from(u32::MAX) {
            let carry = (self.low >> 32) as u8;
            self.bytes.push(self.cache.wrapping_add(carry));
            let waiting = self.waiting - 1;
            self.bytes
                .extend((0..waiting).map(|_| 0xffu8.wrapping_add(carry)));
            self.waiting = 0;
            self.cache = (self.low >> 24) as u8;
        }
        self.waiting += 1;
        self.low = (self.low & 0x00ff_ffff) << 8;
    }

    fn normalize(&mut self) {
        while self.range < 1 << 24 {
            self.range <<= 8;
            self.shift();
        }
    }

    fn bit(&mut self, model: &mut u16, bit: bool) {
        let bound = (self.range >> 11) * u32::from(*model);
        if bit {
            self.low += u64::from(bound);
            self.range -= bound;
            *model -= *model >> 5;
        } else {
            self.range = bound;
            *model += (2048 - *model) >> 5;
        }
        self.normalize();
    }

    fn direct(&mut self, value: u32, bits: u32) {
        for bit in (0..bits).rev() {
            self.range >>= 1;
            if value >> bit & 1 == 1 {
                self.low += u64::from(self.range);
            }
            self.normalize();
        }
    }

    /// The highest bit first, with a model for each number so far.
    fn tree(&mut self, models: &mut [u16], value: usize, bits: u32) {
        let mut node = 1;
        for bit in (0..bits).rev() {
            let bit = value >> bit & 1;
            self.bit(&mut models[node], bit == 1);
            node = 2 * node + bit;
        }
    }

    /// The same with the lowest bit first.
    fn reverse_tree(&mut self, models: &mut [u16], value: usize, bits: u32) {
        let mut node = 1;
        for bit in 0..bits {
            let bit = value >> bit & 1;
            self.bit(&mut models[node], bit == 1);
            node = 2 * node + bit;
        }
    }

    fn finish(&mut self) -> Vec<u8> {
        for _ in 0..5 {
            self.shift();
        }
        std::mem::take(&mut self.bytes)
    }
}

#[derive(Clone)]
struct Length {
    choice: [u16; 2],
    low: [[u16; 8]; 16],
    middle: [[u16; 8]; 16],
    high: [u16; 256],
}

/// The state of an LZMA encoder, laid out as in the LZMA specification.
#[derive(Clone)]
struct Lzma {
    range: Range,
    /// Where the dictionary starts in the output.
    start: usize,
    properties: [usize; 3],
    state: usize,
    distances: [u32; 4],
    is_match: [[u16; 16]; 12],
    is_repeat: [[u16; 4]; 12],
    is_long: [[u16; 16]; 12],
    slots: [[u16; 64]; 4],
    middle: [[u16; 32]; 14],
    align: [u16; 16],
    length: [Length; 2],
    literal: Vec<[u16; 0x300]>,
}

impl Default for Lzma {
    fn default() -> Self {
        let length = Length {
            choice: [1024; 2],
            low: [[1024; 8]; 16],
            middle: [[1024; 8]; 16],
            high: [1024; 256],
        };
        Self {
            range: Range::default(),
            start: 0,
            properties: [0; 3],
            state: 0,
            distances: [0; 4],
            is_match: [[1024; 16]; 12],
            is_repeat: [[1024; 4]; 12],
            is_long: [[1024; 16]; 12],
            slots: [[1024; 64]; 4],
            middle: [[1024; 32]; 14],
            align: [1024; 16],
            length: [length.clone(), length],
            literal: vec![[1024; 0x300]; 16],
        }
    }
}

impl Lzma {
    fn reset(&mut self) {
        *self = Self {
            start: self.start,
            properties: self.properties,
            ..Self::default()
        };
    }

    fn symbol(&mut self, symbol: Symbol, out: &mut Vec<u8>) {
        let position = out.len() - self.start;
        let place = position & ((1 << self.properties[2]) - 1);
        let state = self.state;
        let is_match = !matches!(symbol, Literal(_));
        self.range.bit(&mut self.is_match[state][place], is_match);
        let after_literal = state < 7;
        let copied = match symbol {
            Literal(byte) => return self.literal(byte, out),
            Match(distance, length) => {
                self.range.bit(&mut self.is_repeat[state][0], false);
                self.distances.rotate_right(1);
                self.distances[0] = distance.wrapping_sub(1);
                self.state = if after_literal { 7 } else { 10 };
                self.length(0, length, place);
                self.distance(length);
                length
            }
            Short | Repeat(..) => {
                self.range.bit(&mut self.is_repeat[state][0], true);
                let which = match symbol {
                    Repeat(which, _) => which,
                    _ => 0,
                };
                for step in 1..4 {
                    let further = which >= step;
                    self.range.bit(&mut self.is_repeat[state][step], further);
                    if !further {
                        break;
                    }
                }
                self.distances[..=which].rotate_right(1);
                if let Repeat(_, length) = symbol {
                    if which == 0 {
                        self.range.bit(&mut self.is_long[state][place], true);
                    }
                    self.state = if after_literal { 8 } else { 11 };
                    self.length(1, length, place);
                    length
                } else {
                    self.range.bit(&mut self.is_long[state][place], false);
                    self.state = if after_literal { 9 } else { 11 };
                    1
                }
            }
        };
        for _ in 0..copied {
            // An impossible distance is for the decoder to find.
            let from = (out.len() as u64).checked_sub(u64::from(self.distances[0]) + 1);
            out.push(from.map_or(0, |from| out[from as usize]));
        }
    }

    fn literal(&mut self, byte: u8, out: &mut Vec<u8>) {
        let [lc, lp, _] = self.properties;
        let position = out.len() - self.start;
        let before = match position {
            0 => 0,
            _ => out[out.len() - 1],
        };
        let context = (position & ((1 << lp) - 1)) << lc | usize::from(before) >> (8 - lc);
        let models = &mut self.literal[context];
        let state = self.state;
        self.state = match state {
            0..4 => 0,
            4..10 => state - 3,
            _ => state - 6,
        };
        if state < 7 {
            self.range.tree(models, byte.into(), 8);
        } else {
            let from = out.len() - self.distances[0] as usize - 1;
            let expected = usize::from(out[from]);
            let mut same = true;
            let mut node = 1;
            for bit in (0..8).rev() {
                let (bit, next) = (usize::from(byte) >> bit & 1, expected >> bit & 1);
                let half = if same { (1 + next) << 8 } else { 0 };
                self.range.bit(&mut models[half + node], bit == 1);
                same &= bit == next;
                node = 2 * node + bit;
            }
        }
        out.push(byte);
    }

    fn length(&mut self, kind: usize, length: usize, place: usize) {
        let models = &mut self.length[kind];
        let number = length - 2;
        self.range.bit(&mut models.choice[0], number >= 8);
        if number < 8 {
            self.range.tree(&mut models.low[place], number, 3);
            return;
        }
        self.range.bit(&mut models.choice[1], number >= 16);
        if number < 16 {
            self.range.tree(&mut models.middle[place], number - 8, 3);
        } else {
            self.range.tree(&mut models.high, number - 16, 8);
        }
    }

    fn distance(&mut self, length: usize) {
        let distance = self.distances[0];
        let slot = match distance {
            0..4 => distance as usize,
            _ => {
                let high = distance.ilog2();
                (2 * high + (distance >> (high - 1) & 1)) as usize
            }
        };
        let models = &mut self.slots[(length - 2).min(3)];
        self.range.tree(models, slot, 6);
        if slot < 4 {
            return;
        }
        let bits = slot as u32 / 2 - 1;
        if slot < 14 {
            let models = &mut self.middle[slot];
            self.range.reverse_tree(models, distance as usize, bits);
        } else {
            self.range
                .direct(distance >> 4 & ((1 << (bits - 4)) - 1), bits - 4);
            self.range
                .reverse_tree(&mut self.align, distance as usize, 4);
        }
    }
}

/// A block to put into a [`Stream`].
#[derive(Clone, Default)]
pub(crate) struct Block {
    /// The compressed data without the end marker, and its output.
    pub(crate) chunks: Chunks,
    /// The filters before LZMA2: IDs and properties.
    pub(crate) filters: Vec<(u8, Vec<u8>)>,
    /// The dictionary size byte.
    pub(crate) dictionary: u8,
    /// Whether the header has the sizes.
    pub(crate) sizes: bool,
    /// How much more output the index claims than there is.
    pub(crate) claimed: u64,
}

impl Block {
    pub(crate) fn new(chunks: &Chunks) -> Self {
        Self {
            chunks: chunks.clone(),
            ..Self::default()
        }
    }

    pub(crate) fn stored(data: &[u8]) -> Self {
        Self::new(&Chunks::of(data))
    }
}

/// An xz stream, and where its parts are.
#[derive(Clone, Default)]
pub(crate) struct Stream {
    pub(crate) bytes: Vec<u8>,
    pub(crate) blocks: Vec<usize>,
    pub(crate) index: usize,
    pub(crate) footer: usize,
}

/// Appends a number: 7 bits in each byte, the lowest first, and the high
/// bit set in all but the last.
pub(crate) fn number(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn pad(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}

fn push_crc(out: &mut Vec<u8>, from: usize) {
    let crc = Crc32::checksum(&out[from..]);
    out.extend_from_slice(&crc.to_le_bytes());
}

/// The check of `data`, as it is stored after a block.
pub(crate) fn check_of(check: Check, data: &[u8]) -> Vec<u8> {
    match check {
        Check::Crc32 => Crc32::checksum(data).to_le_bytes().to_vec(),
        Check::Crc64 => Crc64::checksum(data).to_le_bytes().to_vec(),
        Check::Sha256 => Sha256::checksum(data).to_vec(),
        _ => Vec::new(),
    }
}

/// A stream of one block with these chunks.
pub(crate) fn one(chunks: &Chunks) -> Stream {
    stream(Check::Crc32, &[Block::new(chunks)])
}

/// A valid stream of `blocks`. The filters are only named: the output is
/// that of LZMA2, so a test with filters makes its check right itself.
pub(crate) fn stream(check: Check, blocks: &[Block]) -> Stream {
    let id = match check {
        Check::Crc32 => 1,
        Check::Crc64 => 4,
        Check::Sha256 => 10,
        _ => 0,
    };
    let mut out = b"\xfd7zXZ\0".to_vec();
    out.extend_from_slice(&[0, id]);
    push_crc(&mut out, 6);
    let mut stream = Stream::default();
    let mut index = vec![0];
    number(&mut index, blocks.len() as u64);
    for block in blocks {
        let start = out.len();
        stream.blocks.push(start);
        let chunks = &block.chunks;
        let packed = chunks.data.len() + 1;
        out.push(0);
        let sizes = if block.sizes { 0xc0 } else { 0 };
        out.push(sizes | block.filters.len() as u8);
        if block.sizes {
            number(&mut out, packed as u64);
            number(&mut out, chunks.output.len() as u64);
        }
        for (id, properties) in &block.filters {
            out.extend_from_slice(&[*id, properties.len() as u8]);
            out.extend_from_slice(properties);
        }
        out.extend_from_slice(&[0x21, 1, block.dictionary]);
        pad(&mut out);
        let header = out.len() + 4 - start;
        out[start] = (header / 4 - 1) as u8;
        push_crc(&mut out, start);
        out.extend_from_slice(&chunks.data);
        out.push(0);
        pad(&mut out);
        let sum = check_of(check, &chunks.output);
        out.extend_from_slice(&sum);
        number(&mut index, (header + packed + sum.len()) as u64);
        number(&mut index, chunks.output.len() as u64 + block.claimed);
    }
    stream.index = out.len();
    pad(&mut index);
    out.extend_from_slice(&index);
    push_crc(&mut out, stream.index);
    stream.footer = out.len();
    let size = (stream.footer - stream.index) as u32;
    let mut fields = (size / 4 - 1).to_le_bytes().to_vec();
    fields.extend_from_slice(&[0, id]);
    out.extend_from_slice(&Crc32::checksum(&fields).to_le_bytes());
    out.extend_from_slice(&fields);
    out.extend_from_slice(b"YZ");
    stream.bytes = out;
    stream
}

impl Stream {
    /// The stream with other bytes at `at`, and with the CRC-32 of the
    /// header, index or footer around them made right.
    pub(crate) fn with(&self, at: usize, bytes: &[u8]) -> Vec<u8> {
        let mut out = self.bytes.clone();
        out[at..at + bytes.len()].copy_from_slice(bytes);
        if at < 12 {
            let crc = Crc32::checksum(&out[6..8]);
            out[8..12].copy_from_slice(&crc.to_le_bytes());
        } else if at >= self.footer {
            let crc = Crc32::checksum(&out[self.footer + 4..self.footer + 10]);
            out[self.footer..self.footer + 4].copy_from_slice(&crc.to_le_bytes());
        } else if at >= self.index {
            let crc = Crc32::checksum(&out[self.index..self.footer - 4]);
            out[self.footer - 4..self.footer].copy_from_slice(&crc.to_le_bytes());
        } else if let Some(&start) = self.blocks.iter().rev().find(|&&start| start <= at) {
            let end = start + 4 * usize::from(self.bytes[start]);
            if at < end {
                let crc = Crc32::checksum(&out[start..end]);
                out[end..end + 4].copy_from_slice(&crc.to_le_bytes());
            }
        }
        out
    }
}
