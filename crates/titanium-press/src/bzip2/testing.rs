//! A small encoder for the tests, which can write every field of a block at
//! will, and data for it.

use alloc::vec::Vec;

use super::crc::{Crc, combine};
use super::{BLOCK_START, GROUP, STREAM_END};

/// Bits, the most significant one of each byte first.
#[derive(Default)]
pub(super) struct Writer {
    pub(super) bytes: Vec<u8>,
    pub(super) count: u32,
}

impl Writer {
    fn put(&mut self, value: u64, count: u32) {
        for i in (0..count).rev() {
            if self.count.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if let Some(byte) = self.bytes.last_mut() {
                *byte |= ((value >> i & 1) as u8) << (7 - self.count % 8);
            }
            self.count += 1;
        }
    }
}

/// The first step of an encoder: runs of up to 255 bytes, those of four or
/// more as four bytes and a count.
pub(super) fn shorten(data: &[u8]) -> Vec<u8> {
    let mut text = Vec::new();
    for run in data.chunk_by(|a, b| a == b) {
        for run in run.chunks(255) {
            text.extend_from_slice(&run[..run.len().min(4)]);
            if run.len() >= 4 {
                text.push(run.len() as u8 - 4);
            }
        }
    }
    text
}

/// The starts of the rotations of `text` in the order of the rotations:
/// sorts them by twice as many bytes each time.
fn sort_rows(text: &[u8]) -> Vec<usize> {
    let mut rows: Vec<usize> = (0..text.len()).collect();
    let mut ranks: Vec<usize> = text.iter().map(|&byte| byte.into()).collect();
    let mut len = 1;
    while len < 2 * text.len() {
        let key = |row: usize| (ranks[row], ranks[(row + len / 2) % text.len()]);
        let key = |row: usize| if len == 1 { (ranks[row], 0) } else { key(row) };
        rows.sort_by_key(|&row| key(row));
        let mut next = vec![0; text.len()];
        for pair in rows.windows(2) {
            next[pair[1]] = next[pair[0]] + usize::from(key(pair[0]) != key(pair[1]));
        }
        ranks = next;
        len *= 2;
    }
    rows
}

/// The fields of a block.
#[derive(Clone)]
pub(super) struct Parts {
    pub(super) start: u64,
    pub(super) checksum: u32,
    pub(super) is_randomised: bool,
    pub(super) origin: usize,
    /// The byte values in use.
    pub(super) values: Vec<u8>,
    pub(super) table_count: usize,
    /// The code lengths of each table.
    pub(super) tables: Vec<Vec<u8>>,
    /// How often the first one goes up and down again before it counts.
    pub(super) detours: usize,
    /// The table of each group.
    pub(super) selectors: Vec<usize>,
    pub(super) symbols: Vec<usize>,
}

impl Parts {
    /// A valid block with this data.
    pub(super) fn new(data: &[u8]) -> Self {
        Self::of_text(&shorten(data), Crc::checksum(data))
    }

    /// The same from the text after the first step.
    pub(super) fn of_text(text: &[u8], checksum: u32) -> Self {
        let rows = sort_rows(text);
        let origin = rows.iter().position(|&row| row == 0).unwrap_or(0);
        let last = rows
            .iter()
            .map(|&row| text[(row + text.len() - 1) % text.len()]);

        let mut values = text.to_vec();
        values.sort_unstable();
        values.dedup();
        let mut list = values.clone();
        let mut symbols = Vec::new();
        let mut repeats = 0;
        for byte in last {
            let place = list.iter().position(|&b| b == byte).unwrap();
            if place == 0 {
                repeats += 1;
                continue;
            }
            put_digits(&mut symbols, &mut repeats);
            list[..=place].rotate_right(1);
            symbols.push(place + 1);
        }
        put_digits(&mut symbols, &mut repeats);
        symbols.push(values.len() + 1);

        // One table with codes of the same length, and one with a length for
        // each symbol: 2, 3 and so on, with 9 more bits for the rest.
        let count = values.len() + 2;
        let flat = vec![count.next_power_of_two().ilog2() as u8; count];
        let steep = (0..count).map(|i| if i < 8 { i as u8 + 2 } else { 17 });
        let groups = symbols.len().div_ceil(GROUP);
        Self {
            start: BLOCK_START,
            checksum,
            is_randomised: false,
            origin,
            values,
            table_count: 2,
            tables: vec![flat, steep.collect()],
            detours: 0,
            selectors: (0..groups).map(|i| i / 3 % 2).collect(),
            symbols,
        }
    }

    fn write(&self, out: &mut Writer) {
        out.put(self.start, 48);
        out.put(self.checksum.into(), 32);
        out.put(self.is_randomised.into(), 1);
        out.put(self.origin as u64, 24);
        let ranges: Vec<u64> = (0..16)
            .map(|range| {
                let values = self.values.iter().filter(|&&v| v >> 4 == range);
                values.map(|v| 0x8000 >> (v & 15)).sum()
            })
            .collect();
        for range in &ranges {
            out.put((*range != 0).into(), 1);
        }
        for &range in ranges.iter().filter(|&&range| range != 0) {
            out.put(range, 16);
        }
        out.put(self.table_count as u64, 3);
        out.put(self.selectors.len() as u64, 15);
        let mut list: Vec<usize> = (0..8).collect();
        for selector in &self.selectors {
            let place = list.iter().position(|t| t == selector).unwrap();
            list[..=place].rotate_right(1);
            out.put((1 << (place + 1)) - 2, place as u32 + 1);
        }
        for (i, lengths) in self.tables.iter().enumerate() {
            let mut len = lengths[0];
            out.put(len.into(), 5);
            let detours = if i == 0 { self.detours } else { 0 };
            (0..detours).for_each(|_| out.put(0b10_11, 4));
            for &next in lengths {
                while len != next {
                    out.put(if len < next { 0b10 } else { 0b11 }, 2);
                    len = if len < next { len + 1 } else { len - 1 };
                }
                out.put(0, 1);
            }
        }
        let codes: Vec<Vec<u64>> = self.tables.iter().map(|t| codes(t)).collect();
        for (group, &table) in self.symbols.chunks(GROUP).zip(&self.selectors) {
            for &symbol in group {
                let len = self.tables[table][symbol];
                out.put(codes[table][symbol], len.into());
            }
        }
    }
}

/// The number of times that the byte in front of the list is repeated, as
/// symbols 0 and 1 for the digits 1 and 2.
fn put_digits(symbols: &mut Vec<usize>, repeats: &mut usize) {
    while *repeats > 0 {
        symbols.push((*repeats + 1) % 2);
        *repeats = (*repeats - 1) / 2;
    }
}

/// The codes with these lengths.
fn codes(lengths: &[u8]) -> Vec<u64> {
    let mut codes = vec![0; lengths.len()];
    let mut code = 0;
    for len in 1..=20 {
        code <<= 1;
        for (symbol, _) in lengths.iter().enumerate().filter(|&(_, &l)| l == len) {
            codes[symbol] = code;
            code += 1;
        }
    }
    codes
}

/// A stream with these blocks.
pub(super) fn stream(level: u8, blocks: &[Parts]) -> Vec<u8> {
    write_stream(level, blocks).bytes
}

pub(super) fn write_stream(level: u8, blocks: &[Parts]) -> Writer {
    let mut out = Writer::default();
    for byte in *b"BZh" {
        out.put(byte.into(), 8);
    }
    out.put(u64::from(b'0' + level), 8);
    let mut checksum = 0;
    for block in blocks {
        block.write(&mut out);
        checksum = combine(checksum, block.checksum);
    }
    out.put(STREAM_END, 48);
    out.put(checksum.into(), 32);
    out
}

/// Numbers that look random.
pub(super) fn noise(mut state: u32) -> impl Iterator<Item = u32> {
    core::iter::repeat_with(move || {
        state = state.wrapping_mul(0x9e37_79b1).wrapping_add(0x7f4a_7c15);
        state >> 16 ^ state >> 24
    })
}

/// Data of several kinds, each of up to `len` bytes.
pub(super) fn samples(len: usize) -> Vec<Vec<u8>> {
    let words = [&b"the "[..], b"block", b" of ", b"text, ", b"sorted", b"\n"];
    let text = noise(7).flat_map(|n| words[n as usize % words.len()].iter().copied());
    let runs = noise(9).flat_map(|n| vec![(n % 7) as u8; 1 + n as usize / 7 % 300]);
    vec![
        b"a".to_vec(),
        text.take(len).collect(),
        runs.take(len).collect(),
        noise(1).map(|n| n as u8).take(len).collect(),
        noise(2).map(|n| b'a' + (n % 3) as u8).take(len).collect(),
        // Rotations of it are equal.
        b"abcab".iter().copied().cycle().take(len / 5 * 5).collect(),
        vec![b'x'; len],
        (0..len).map(|i| (i / 3) as u8).collect(),
    ]
}
