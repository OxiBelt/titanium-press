//! bzip2: blocks of text that are sorted by what follows each byte, then
//! coded with several Huffman tables.
//!
//! A stream is a header, `BZh` and a digit from 1 to 9, then blocks and
//! a trailer with a checksum of them. The digit is the size of the blocks
//! in units of 100 000 bytes; [`Level`] is that digit. Every block has its
//! own Huffman tables and its own CRC-32, and none needs another one.
//!
//! [`compress`] encodes a whole input and [`Encoder`] one that comes in
//! pieces; [`decompress`] and [`Decoder`] decode them. Few bytes can stand
//! for very many, so give the decoders a
//! [`max_output`](DecodeOptions::max_output) if the input is not trusted.
//!
//! ```
//! use titanium_press::bzip2::{self, DecodeOptions, Level};
//!
//! let stream = bzip2::compress(b"hello, world", Level::DEFAULT);
//! let options = DecodeOptions {
//!     max_output: Some(1000), // bytes
//!     ..DecodeOptions::default()
//! };
//! assert_eq!(bzip2::decompress(&stream, &options).unwrap(), b"hello, world");
//! ```

mod crc;
mod decode;
mod encode;
mod error;
#[cfg(feature = "std")]
mod parallel;
#[cfg(test)]
mod testing;

pub use decode::{DecodeOptions, Decoder, decompress};
pub use encode::{Encoder, Level, compress};
pub use error::FormatError;
#[cfg(feature = "std")]
pub use parallel::{compress_parallel, decompress_parallel};

/// What a stream starts with, before the digit of its level.
const MAGIC: [u8; 3] = *b"BZh";
/// The bits before a block: the first digits of pi.
const BLOCK_START: u64 = 0x3141_5926_5359;
/// The bits before the checksum of a stream: the first digits of the square
/// root of pi.
const STREAM_END: u64 = 0x1772_4538_5090;
/// The bytes of a block, after the first run-length step, for each unit of
/// the level.
const BLOCK_UNIT: usize = 100_000;
/// The symbols that are coded with one table before the next selector.
const GROUP: usize = 50;
/// The most Huffman tables of a block.
const MAX_TABLES: usize = 6;
/// The most symbols of an alphabet: two for the runs, one for each byte
/// value but the first in the list, one for the end of the block.
const MAX_SYMBOLS: usize = 258;
/// The longest Huffman code that a decoder has to read.
const MAX_CODE_LEN: usize = 20;
/// The selectors that a block needs at most, 18 001 for 900 000 bytes and
/// the end of the block, and one more: bzip2 has room for as many.
const MAX_SELECTORS: usize = 18_002;
