//! The serial decoder between two blocks.

use super::state::Ahead;
use crate::bzip2::crc::combine;
use crate::bzip2::decode::level;
use crate::bzip2::parallel::finder::word_at;
use crate::bzip2::{BLOCK_START, STREAM_END};

/// The bits that a block starts with, and those from the end of the last
/// block to the end of its stream.
pub(super) const START_BITS: u64 = 48;
const END_BITS: u64 = START_BITS + 32;
/// The bytes of the header of a stream.
pub(super) const HEADER: usize = 4;
/// The most ends of streams between two blocks that [`follows`] goes over.
pub(super) const MOST_ENDS: usize = 1 << 8;

/// The serial decoder at the start of a block.
#[derive(Clone, Copy, Debug)]
pub(super) struct Front {
    /// The bit of the input that the block starts at.
    pub(super) bit: u64,
    /// The most bytes of a block of this stream.
    pub(super) max_len: usize,
    /// The checksum of the blocks of this stream so far.
    pub(super) checksum: u32,
    /// The bytes of output so far.
    pub(super) len: u64,
}

/// What the front comes to after a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Next {
    Block,
    /// The end of the last stream.
    End,
    /// Something else, or a block that is left to the serial decoder.
    Unknown,
}

impl Front {
    /// The front at the first block, if the input starts with one, and not
    /// with an empty stream.
    pub(super) fn new(input: &[u8]) -> Option<Self> {
        let front = Self {
            bit: 8 * HEADER as u64,
            max_len: level(input)?,
            checksum: 0,
            len: 0,
        };
        (word_at(input, HEADER) >> 16 == BLOCK_START).then_some(front)
    }

    /// Whether the serial decoder takes this block and gets the same data,
    /// within the output limit.
    pub(super) fn accepts(&self, ahead: &Ahead, max_output: Option<u64>) -> bool {
        ahead.text.len() <= self.max_len
            && !ahead.data.is_cut
            && ahead.data.checksum == ahead.checksum
            && max_output.is_none_or(|max| ahead.data.len <= max - self.len)
    }

    /// Moves over a block and what follows it, up to the next block.
    pub(super) fn pass(&mut self, ahead: &Ahead, input: &[u8], multi_stream: bool) -> Next {
        self.bit = ahead.end;
        self.checksum = combine(self.checksum, ahead.checksum);
        self.len += ahead.data.len;
        loop {
            match word(input, self.bit) >> 16 {
                BLOCK_START => return Next::Block,
                STREAM_END => {}
                _ => return Next::Unknown,
            }
            let end = end_of_stream(self.bit);
            let checksum = (word(input, self.bit + START_BITS) >> 32) as u32;
            if end > input.len() || checksum != self.checksum {
                return Next::Unknown;
            }
            if end == input.len() {
                return Next::End;
            }
            match level(&input[end..]) {
                Some(max_len) if multi_stream => {
                    self.max_len = max_len;
                    self.checksum = 0;
                    self.bit = 8 * (end + HEADER) as u64;
                }
                _ => return Next::Unknown,
            }
        }
    }
}

/// The bits of the input from this one on, at least 57 of them.
fn word(input: &[u8], bit: u64) -> u64 {
    word_at(input, (bit / 8) as usize) << (bit % 8)
}

/// The byte after a stream, if what follows its last block starts at `bit`.
fn end_of_stream(bit: u64) -> usize {
    (bit + END_BITS).div_ceil(8) as usize
}

/// Whether the block that starts at `start` is the next one after a block
/// that ends at `bit`, if no checksum is wrong. There may be the ends of some
/// streams between them, of empty ones as well.
pub(super) fn follows(input: &[u8], mut bit: u64, start: u64) -> bool {
    for _ in 0..MOST_ENDS {
        if bit >= start || word(input, bit) >> 16 != STREAM_END {
            break;
        }
        let end = end_of_stream(bit);
        if input.get(end..).and_then(level).is_none() {
            break;
        }
        bit = 8 * (end + HEADER) as u64;
    }
    bit == start
}
