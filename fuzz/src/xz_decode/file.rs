//! Files made from a description in the fuzz input.

use std::slice;

use titanium_press::xz::{self, Check, DecodeOptions};

use super::writer::{Block, Literal, Match, Repeat, Reset, Short, Symbol, check_of, stream};
use crate::input::Input;

/// The most streams of a file.
const MAX_STREAMS: usize = 8;

/// No chunk is added after this much output. The last one can have up to
/// 1 MiB, or say so.
const MAX_DATA: usize = 1 << 16;

/// The most symbols of a chunk. Each takes up to 20 bytes, and a chunk has
/// 64 KiB at most.
const MAX_SYMBOLS: usize = 3000;

/// The longest match.
const MAX_MATCH: usize = 273;

/// What has to come out of the decoders.
#[derive(Default)]
pub(super) enum Expected {
    /// Anything, but the same from all of them.
    #[default]
    Unknown,
    /// An error.
    Error,
    /// This, unless it is over a limit.
    Data(Vec<u8>),
}

impl Expected {
    /// Adds what comes out of the next block.
    fn add(&mut self, next: &Self) {
        match (&mut *self, next) {
            (Self::Data(data), Self::Data(next)) => data.extend_from_slice(next),
            (Self::Error, _) | (_, Self::Error) => *self = Self::Error,
            _ => *self = Self::Unknown,
        }
    }
}

/// A file to decode.
#[derive(Default)]
pub(super) struct File {
    pub(super) bytes: Vec<u8>,
    pub(super) expected: Expected,
    /// The size of the largest dictionary.
    pub(super) dictionary: u32,
    /// Whether nothing follows the first stream.
    pub(super) one_stream: bool,
}

impl File {
    /// A file that may be anything.
    pub(super) fn unknown(bytes: &[u8]) -> Self {
        Self {
            bytes: bytes.to_vec(),
            ..Self::default()
        }
    }
}

/// The dictionary size that a byte from 0 to 40 stands for.
pub(super) fn dictionary_size(byte: u8) -> u32 {
    match byte {
        40 => u32::MAX,
        _ => (2 | u32::from(byte) & 1) << (byte / 2 + 11),
    }
}

/// Makes the file that the rest of `input` describes: the number of bytes
/// to cut off at the end (byte), then up to eight streams.
///
/// A stream starts with a byte. It has the check (bits 0 and 1), the number
/// of blocks (bits 2 to 4), how many zeros follow the stream (bits 5 and 6:
/// 0, 4, 12 or 1, which is an error), and whether other bytes replace some
/// (bit 7). After the blocks come, if so, the place of these (32 bits) and
/// the bytes (8-bit length-prefixed). The CRC-32 of a header, the index or
/// the footer is made right again after that. For the blocks see [`block`].
pub(super) fn file(input: &mut Input<'_>) -> File {
    let mut file = File::default();
    let cut = usize::from(input.byte());
    let mut is_known = cut == 0;
    let mut left = MAX_DATA;
    for number in 0..MAX_STREAMS {
        if input.is_empty() {
            break;
        }
        if number == 0 {
            file.expected = Expected::Data(Vec::new());
        }
        let shape = usize::from(input.byte());
        let check = [Check::None, Check::Crc32, Check::Crc64, Check::Sha256][shape & 3];
        let mut blocks = Vec::new();
        let mut results = Vec::new();
        for _ in 0..shape >> 2 & 7 {
            let made = block(input, &mut left);
            file.dictionary = file.dictionary.max(dictionary_size(made.block.dictionary));
            results.push(made.expected());
            blocks.push(made.block);
        }
        let mut stream = stream(check, &blocks);
        // The writer sums up what comes out of LZMA2, and knows that only
        // for symbols.
        let ends = stream.blocks.iter().skip(1).chain([&stream.index]);
        for (&end, expected) in ends.zip(&results) {
            if let Expected::Data(data) = expected {
                let sum = check_of(check, data);
                stream.bytes[end - sum.len()..end].copy_from_slice(&sum);
            }
            file.expected.add(expected);
        }
        let zeros = [0, 4, 12, 1][shape >> 5 & 3];
        if zeros == 1 {
            file.expected = Expected::Error;
        }
        if shape & 0x80 != 0 {
            let at = input.u32() as usize % stream.bytes.len();
            let other = input.short_field();
            let other = &other[..other.len().min(stream.bytes.len() - at)];
            stream.bytes = stream.with(at, other);
            is_known = false;
        }
        file.one_stream = number == 0 && zeros == 0;
        file.bytes.extend_from_slice(&stream.bytes);
        file.bytes.resize(file.bytes.len() + zeros, 0);
    }
    if !is_known {
        file.bytes.truncate(file.bytes.len().saturating_sub(cut));
        file.expected = Expected::Unknown;
    }
    file
}

/// A block from the input.
struct Made {
    block: Block,
    /// Whether there is an error in its symbols.
    broken: bool,
    /// Whether it has a filter or LZMA data from the input as they are,
    /// valid or not.
    raw: bool,
}

impl Made {
    /// What the block decodes to.
    fn expected(&self) -> Expected {
        if self.broken {
            return Expected::Error;
        }
        if self.block.filters.is_empty() && !self.raw {
            return Expected::Data(self.block.chunks.output.clone());
        }
        // Only the decoder can tell, from the block without a check.
        let alone = stream(Check::None, slice::from_ref(&self.block));
        match xz::decompress(&alone.bytes, &DecodeOptions::default()) {
            Ok(data) => Expected::Data(data),
            Err(error) => {
                assert!(self.raw, "{error:?} for a valid block");
                Expected::Error
            }
        }
    }
}

/// Reads a block: a byte that says whether its header has the sizes (bit
/// 0), the number of filters (bits 1 and 2) and that of chunks (bits 3 to
/// 6), then the filters ([`Made::filter`]), the dictionary size (byte modulo
/// 41) and the chunks ([`Made::chunk`]).
fn block(input: &mut Input<'_>, left: &mut usize) -> Made {
    let shape = input.byte();
    let mut made = Made {
        block: Block {
            sizes: shape & 1 != 0,
            ..Block::default()
        },
        broken: false,
        raw: false,
    };
    for _ in 0..shape >> 1 & 3 {
        made.filter(input);
    }
    made.block.dictionary = input.byte() % 41;
    let mut start = Start {
        dictionary: 0,
        needs: 3,
    };
    for _ in 0..shape >> 3 & 15 {
        if made.broken || *left == 0 {
            break;
        }
        let before = made.block.chunks.output.len();
        made.chunk(input, &mut start, *left);
        *left = left.saturating_sub(made.block.chunks.output.len() - before);
    }
    made
}

/// Where the next chunk can start from.
struct Start {
    /// Where the dictionary starts in the output of the block.
    dictionary: usize,
    /// The least that the chunk has to reset: nothing, the state, the
    /// properties or the dictionary.
    needs: u8,
}

impl Made {
    /// Reads the ID of a filter (byte modulo 10: Delta and the ones for
    /// machine code) and its property (byte): the distance, or where the
    /// program starts, as a signed multiple of 16. After the last ID comes
    /// a filter as it is: an ID (byte) and its properties (up to 7 bytes).
    fn filter(&mut self, input: &mut Input<'_>) {
        let mut id = 3 + input.choose(10) as u8;
        let property = input.byte();
        let properties = match (id, property) {
            (3, _) => vec![property],
            (12, _) => {
                self.raw = true;
                id = input.byte();
                input.bytes(usize::from(property & 7)).to_vec()
            }
            (_, 0) => Vec::new(),
            _ => (i32::from(property as i8) * 16).to_le_bytes().to_vec(),
        };
        self.block.filters.push((id, properties));
    }

    /// Reads a chunk: a byte with its kind (bits 0 and 1: stored, LZMA for 1
    /// and 2, or LZMA data that the input has), what it resets if more than
    /// necessary (bits 2 and 3) and the high bits of its size (bits 4 to 7,
    /// only for the last kind), then the properties (byte), the size (16
    /// bits, only for the last kind) and a 16-bit length-prefixed field with
    /// the data or the [`symbols`](Self::symbols).
    fn chunk(&mut self, input: &mut Input<'_>, start: &mut Start, left: usize) {
        let shape = input.byte();
        let resets = (shape >> 2 & 3).max(start.needs);
        let properties = input.byte();
        let (lc, lp, pb) = (properties % 5, properties / 5 % 5, properties / 25 % 5);
        let lp = lp.min(4 - lc);
        let reset = match resets {
            0 => Reset::Nothing,
            1 => Reset::State,
            2 => Reset::Properties(lc, lp, pb),
            _ => Reset::Dictionary(lc, lp, pb),
        };
        let is_raw = shape & 3 == 3;
        let size = match is_raw {
            true => usize::from(shape >> 4) << 16 | usize::from(input.u16()),
            false => 0,
        };
        let data = input.field();
        if data.is_empty() {
            return;
        }
        let chunks = &mut self.block.chunks;
        if resets == 3 {
            start.dictionary = chunks.output.len();
        }
        if shape & 3 == 0 {
            chunks.stored(resets == 3, data);
            // The state stays as it was.
            start.needs = if resets == 3 { 2 } else { start.needs };
            return;
        }
        if is_raw {
            chunks.lzma_data(reset, size + 1, data);
            // This is only for the sizes. The writer does not know the
            // data, which the chunks that go on with this one depend on.
            chunks.output.resize(chunks.output.len() + size + 1, 0);
            self.raw = true;
            start.needs = 3;
            return;
        }
        let filled = chunks.output.len() - start.dictionary;
        let symbols = self.symbols(data, filled, left);
        self.block.chunks.lzma(reset, &symbols);
        start.needs = 0;
    }

    /// Reads symbols, at least one, with `filled` bytes in the dictionary
    /// before them. The lowest 3 bits of a byte say which:
    ///
    /// - 0 to 2: a literal, which is the next byte.
    /// - 3 and 4: a match with a length of 2 and what the other bits say. The
    ///   next byte is the distance, less one, or how far it is from the
    ///   longest.
    /// - 5: a match with a distance from the next 16 bits, less one, and a
    ///   length from the byte after them, plus what the other bits say.
    /// - 6: a match with an earlier distance, which the next 2 bits choose,
    ///   and a length from the next byte.
    /// - 7: one byte from the last distance. If all bits are set, a match with
    ///   a distance that is not possible, and the end.
    ///
    /// Distances count modulo the longest one. Without any data before it, a
    /// match is a literal.
    fn symbols(&mut self, program: &[u8], mut filled: usize, left: usize) -> Vec<Symbol> {
        let end = filled + left;
        let dictionary = dictionary_size(self.block.dictionary) as usize;
        let mut program = Input::new(program);
        let mut symbols = Vec::new();
        while !program.is_empty() && symbols.len() < MAX_SYMBOLS && filled < end {
            let longest = filled.min(dictionary);
            let shape = program.byte();
            let more = usize::from(shape >> 3);
            if shape == 0xff {
                // Too long, or the end marker of other LZMA formats.
                let distance = match program.u16() {
                    0 => 0,
                    further => longest as u32 + u32::from(further),
                };
                symbols.push(Match(distance, 2));
                self.broken = true;
                break;
            }
            let length = |byte: u8| (2 + usize::from(byte) + more).min(MAX_MATCH);
            let (symbol, size) = match shape & 7 {
                3 | 4 if longest > 0 => {
                    let near = usize::from(program.byte()) % longest;
                    let distance = if shape & 7 == 3 {
                        near + 1
                    } else {
                        longest - near
                    };
                    (Match(distance as u32, 2 + more), 2 + more)
                }
                5 if longest > 0 => {
                    let distance = usize::from(program.u16()) % longest + 1;
                    let size = length(program.byte());
                    (Match(distance as u32, size), size)
                }
                6 if longest > 0 => {
                    let size = length(program.byte());
                    (Repeat(more & 3, size), size)
                }
                7 if longest > 0 => (Short, 1),
                _ => (Literal(program.byte()), 1),
            };
            symbols.push(symbol);
            filled += size;
        }
        symbols
    }
}
