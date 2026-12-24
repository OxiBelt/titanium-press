//! The first step of a block: a run of four equal bytes or more becomes four
//! of them and a byte with the number of the others.
//!
//! # Tokens and blocks
//!
//! A run of a byte, as long as it is in the input, is divided after every 255
//! bytes. Each part is a token: one to three bytes stay as they are, and more
//! take five bytes. So the tokens depend on the input alone, and so does the
//! place of each one in the coded text of the whole input. That text is
//! divided into shares of the same size, one for each block. A block gets the
//! tokens that start in its share, so the last one may reach into the next
//! share, by at most four bytes.

use alloc::vec::Vec;

use crate::bzip2::BLOCK_UNIT;
use crate::bzip2::crc::Crc;

use super::Level;

/// The most bytes of a run in one token.
pub(in crate::bzip2) const MAX_RUN: usize = 255;
/// The shortest run that gets a count.
const MIN_RUN: usize = 4;
/// The bytes of a token with a count.
pub(in crate::bzip2) const RUN_TOKEN: usize = MIN_RUN + 1;

/// `cargo fuzz` builds with `--cfg fuzzing`: then the blocks are so many
/// times shorter, so that a short input has several.
const SHORTER: usize = if cfg!(fuzzing) { 100 } else { 1 };

/// The size of a share at a level. The last token fits into the block as well.
/// Of the size that decoders allow, 20 bytes stay free: bzip2 itself uses all
/// but 14.
pub(in crate::bzip2) const fn share(level: Level) -> usize {
    BLOCK_UNIT / SHORTER * level.get() as usize - 19 - RUN_TOKEN
}

/// The bytes of the token for `len` equal ones, at most 255.
#[cfg(feature = "std")]
pub(in crate::bzip2) const fn token_len(len: usize) -> usize {
    if len < MIN_RUN { len } else { RUN_TOKEN }
}

/// Where the tokens go.
pub(in crate::bzip2) trait Text {
    /// The bytes of the tokens so far.
    fn len(&self) -> usize;
    /// Adds tokens that stay as they are.
    fn plain(&mut self, bytes: &[u8]);
    /// Adds the token of a run, of 1 to 255 bytes.
    fn run(&mut self, byte: u8, len: usize);
}

/// The text of a block and the checksum of the input that it stands for.
#[derive(Clone)]
pub(in crate::bzip2) struct Block {
    pub(in crate::bzip2) bytes: Vec<u8>,
    pub(in crate::bzip2) crc: Crc,
}

impl Block {
    pub(in crate::bzip2) const fn new() -> Self {
        Self {
            bytes: Vec::new(),
            crc: Crc::new(),
        }
    }

    /// Starts over with the same memory.
    pub(in crate::bzip2) fn clear(&mut self) {
        self.bytes.clear();
        self.crc = Crc::new();
    }
}

impl Text for Block {
    fn len(&self) -> usize {
        self.bytes.len()
    }

    fn plain(&mut self, bytes: &[u8]) {
        self.crc.update(bytes);
        self.bytes.extend_from_slice(bytes);
    }

    fn run(&mut self, byte: u8, len: usize) {
        self.crc.fill(byte, len);
        let plain = len.min(MIN_RUN);
        self.bytes.resize(self.bytes.len() + plain, byte);
        if len >= MIN_RUN {
            self.bytes.push((len - MIN_RUN) as u8);
        }
    }
}

/// Divides input into the tokens of a block.
#[derive(Clone)]
pub(in crate::bzip2) struct Runs<T> {
    pub(in crate::bzip2) text: T,
    /// The tokens of the block start in so many bytes.
    room: usize,
    /// A token that may go on in later input: `len` times `byte`.
    byte: u8,
    len: usize,
}

impl<T: Text> Runs<T> {
    /// A block whose tokens may start in `room` bytes, which are not 0.
    pub(in crate::bzip2) const fn new(text: T, room: usize) -> Self {
        Self {
            text,
            room,
            byte: 0,
            len: 0,
        }
    }

    /// Goes on with another block, for which there is an empty text.
    pub(in crate::bzip2) const fn restart(&mut self, room: usize) {
        self.room = room;
    }

    /// Whether the block has all its tokens.
    pub(in crate::bzip2) fn is_full(&self) -> bool {
        self.text.len() >= self.room
    }

    /// How far a full block reaches into the share of the next one.
    pub(in crate::bzip2) fn excess(&self) -> usize {
        self.text.len() - self.room
    }

    /// Takes input up to its end or to the end of the block, and returns how
    /// many bytes that is.
    pub(in crate::bzip2) fn feed(&mut self, input: &[u8]) -> usize {
        let mut pos: usize = 0;
        while !self.is_full() {
            // No more than this can go into the block. To look for a run in
            // all of the input for every block could take very long.
            let room = self.room - self.text.len();
            let end = pos.saturating_add(room).saturating_add(MAX_RUN);
            let rest = &input[pos..input.len().min(end)];
            if self.len > 0 {
                let most = rest.len().min(MAX_RUN - self.len);
                let more = same(&rest[..most], self.byte);
                self.len += more;
                pos += more;
                if more == rest.len() && self.len < MAX_RUN {
                    break;
                }
                self.end_run();
                continue;
            }
            let Some(&end) = rest.last() else { break };
            // Everything before a run with a count stays as it is, or before
            // the last run, if there is no such run: the last one may go on.
            let run = find_run(rest);
            let mut plain = run;
            if run == rest.len() {
                while plain > 0 && rest[plain - 1] == end {
                    plain -= 1;
                }
            }
            let len = if run == rest.len() {
                run - plain
            } else {
                MIN_RUN
            };
            if plain >= room {
                // The last token goes in as a whole.
                let start = room;
                plain = room + same(&rest[start..plain], rest[start - 1]);
                self.text.plain(&rest[..plain]);
                pos += plain;
                break;
            }
            self.text.plain(&rest[..plain]);
            self.byte = rest[plain];
            self.len = len;
            pos += plain + len;
        }
        pos
    }

    /// Ends the token that may go on, since there is no more input.
    pub(in crate::bzip2) fn end_run(&mut self) {
        if self.len > 0 {
            self.text.run(self.byte, self.len);
            self.len = 0;
        }
    }
}

/// How many bytes at the start of `data` are `byte`.
pub(in crate::bzip2) fn same(data: &[u8], byte: u8) -> usize {
    let mut len = 0;
    while let Some(word) = data[len..].first_chunk() {
        let other = u64::from_le_bytes(*word) ^ (u64::MAX / 255 * u64::from(byte));
        if other != 0 {
            return len + other.trailing_zeros() as usize / 8;
        }
        len += 8;
    }
    len + data[len..].iter().take_while(|&&b| b == byte).count()
}

/// Where the first run with a count starts in `data`, or its length if there
/// is none.
fn find_run(data: &[u8]) -> usize {
    /// The places that are looked at together.
    const PLACES: usize = 32;
    let mut at = 0;
    while let Some(window) = data[at..].first_chunk::<{ PLACES + MIN_RUN - 1 }>() {
        let mut found = false;
        for i in 0..PLACES {
            let byte = window[i];
            found |= (byte == window[i + 1]) & (byte == window[i + 2]) & (byte == window[i + 3]);
        }
        if found {
            break;
        }
        at += PLACES;
    }
    data[at..]
        .windows(MIN_RUN)
        .position(|run| run.iter().all(|&byte| byte == run[0]))
        .map_or(data.len(), |place| at + place)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tokens of `input`, from the definition.
    fn tokens(input: &[u8]) -> Vec<Vec<u8>> {
        let mut tokens = Vec::new();
        for run in input.chunk_by(|a, b| a == b) {
            for part in run.chunks(255) {
                let mut token = part.to_vec();
                if let Some(more) = part.len().checked_sub(4) {
                    token.truncate(4);
                    token.push(more as u8);
                }
                tokens.push(token);
            }
        }
        tokens
    }

    /// The texts of the blocks of `input`, which comes in pieces of `size`.
    fn blocks(input: &[u8], room: usize, size: usize) -> Vec<Vec<u8>> {
        let mut blocks = Vec::new();
        let mut runs = Runs::new(Block::new(), room);
        let mut start = 0;
        let mut pos = 0;
        let mut end_block = |runs: &mut Runs<Block>, pos| {
            let data = &input[core::mem::replace(&mut start, pos)..pos];
            assert_eq!(runs.text.crc.value(), Crc::checksum(data));
            blocks.push(runs.text.bytes.clone());
            runs.text.clear();
        };
        while pos < input.len() {
            let piece = &input[pos..input.len().min(pos + size)];
            pos += runs.feed(piece);
            if runs.is_full() {
                let excess = runs.excess();
                end_block(&mut runs, pos);
                runs.restart(room - excess);
            }
        }
        runs.end_run();
        if runs.text.len() > 0 {
            end_block(&mut runs, pos);
        }
        blocks
    }

    /// The same from the definition.
    fn shares(input: &[u8], room: usize) -> Vec<Vec<u8>> {
        let mut blocks: Vec<Vec<u8>> = Vec::new();
        let mut start = 0;
        for token in tokens(input) {
            blocks.resize(start / room + 1, Vec::new());
            blocks[start / room].extend_from_slice(&token);
            start += token.len();
        }
        blocks
    }

    #[test]
    fn blocks_are_the_shares_of_the_tokens() {
        // Runs of all lengths that matter, next to each other.
        let lengths = [
            1, 4, 2, 5, 3, 3, 1, 255, 1, 256, 254, 4, 257, 258, 259, 1, 1, 600,
        ];
        let mut input = Vec::new();
        for (i, len) in lengths.into_iter().enumerate() {
            input.resize(input.len() + len, i as u8 % 3);
        }
        for room in [5, 6, 7, 8, 9, 11, 13, 20, 41, 1000] {
            let expected = shares(&input, room);
            assert!(expected.iter().all(|block| block.len() < room + RUN_TOKEN));
            for size in [1, 2, 3, 5, 254, 255, 256, 300, input.len()] {
                assert_eq!(blocks(&input, room, size), expected, "{room} {size}");
            }
        }
    }

    /// If every block looked at all of the input, this would take minutes.
    #[test]
    fn a_block_looks_only_at_its_part_of_the_input() {
        let input: Vec<u8> = (0..1 << 22).map(|i: u32| (i % 251) as u8).collect();
        let mut runs = Runs::new(Block::new(), 100);
        let (mut pos, mut blocks) = (0, 0);
        while pos < input.len() {
            pos += runs.feed(&input[pos..]);
            runs.text.clear();
            blocks += 1;
        }
        assert_eq!(blocks, input.len().div_ceil(100));
    }

    #[test]
    fn a_run_is_found_at_every_place() {
        for len in 0..80 {
            // No byte is like the one before it.
            let plain: Vec<u8> = (0..len).map(|i| i as u8 % 7).collect();
            assert_eq!(find_run(&plain), len);
            for start in 0..len {
                for run in 1..6.min(len - start) {
                    let mut data = plain.clone();
                    data[start..start + run].fill(9);
                    let expected = if run >= MIN_RUN { start } else { len };
                    assert_eq!(find_run(&data), expected, "{len} {start} {run}");
                }
            }
        }
    }

    #[test]
    fn equal_bytes_at_the_start() {
        for len in 0..30 {
            for run in 0..=len {
                let mut data = vec![7; run];
                data.resize(len, 6);
                assert_eq!(same(&data, 7), run);
            }
        }
    }
}
