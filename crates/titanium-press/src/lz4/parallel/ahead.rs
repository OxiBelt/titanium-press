//! Decoding linked blocks before the data before them is known.
//!
//! A match in a linked block may reach up to 64 KiB back into the blocks
//! before it. Without them, a [`Scout`] can still tell where each byte of
//! the output comes from: it decodes to codes of 16 bits, which stand for a
//! byte or for a place in the 64 KiB before the first block. To copy a
//! match copies the codes. Only the last 64 KiB of codes are kept, in a
//! buffer that stays in the cache: this is not how the output is made.
//!
//! There are two results. At the end of the blocks, the codes are a [`Map`]
//! from the window before them to the window after them. With it, the next
//! blocks can be decoded as soon as the window before these ones is known,
//! not only when their output is there. And once there is no place left
//! among the last 64 KiB of codes, the window is known whatever came before.
//! From there on the blocks can be decoded right away.
//!
//! The scout gives up on anything that is not right. The decoder comes by
//! later, and reports the error.

use alloc::vec;
use alloc::vec::Vec;

use super::scan::{Job, read_length};
use crate::lz4::block::{MAX_CODE, MAX_DISTANCE, MIN_MATCH};
use crate::lz4::copy::{copy_chunk, copy_exact};
use crate::lz4::decode::STORED;

/// The bytes before a position that count: those that a match may reach,
/// and one more.
pub(super) const WINDOW: usize = MAX_DISTANCE + 1;
/// The output that fits in the buffer behind a window.
const ROOM: usize = 2 * WINDOW;
/// The code for the first 257 places of the window, which have none of
/// their own: the codes below are the bytes, and the ones above the other
/// places. A match reaches these places only from the first 256 bytes of
/// the output, so they hardly ever matter for the last 64 KiB.
const LOST: u16 = 256;
/// The input and the output that the fast loop needs for a sequence. It
/// copies 16 literals and 18 bytes of a match, whatever the lengths are.
const IN_MARGIN: usize = 1 + 16 + 2;
const OUT_MARGIN: usize = 14 + 18;

/// What a scout finds out.
#[derive(Debug)]
pub(super) enum Ahead {
    /// After the block that ends at `input`, with so much output, the last
    /// 64 KiB are these ones, whatever is before the blocks.
    Known {
        input: usize,
        output: usize,
        window: Vec<u8>,
    },
    /// The last 64 KiB after all blocks depend on what is before them.
    Map(Map),
}

/// The last 64 KiB after some blocks as codes, and the length of all output.
#[derive(Debug)]
pub(super) struct Map {
    codes: Vec<u16>,
    pub(super) output: usize,
}

impl Map {
    /// The last 64 KiB after the blocks, given those `before` them, which it
    /// needs the memory of.
    pub(super) fn apply(&self, mut before: Vec<u8>) -> Vec<u8> {
        // With the bytes in the places that have no code, a code is where
        // to look.
        for (byte, to) in (0..=255).zip(&mut before) {
            *to = byte;
        }
        let Some(table) = before.first_chunk::<WINDOW>() else {
            return Vec::new();
        };
        let look_up = |&code: &u16| table[usize::from(code)];
        self.codes.iter().map(look_up).collect()
    }
}

/// Whether any of the codes is not a byte.
fn has_places(codes: &[u16]) -> bool {
    codes.iter().fold(0, |all, code| all | code) > 255
}

/// The memory of a thread for this.
#[derive(Default)]
pub(super) struct Scout {
    /// The window before the blocks, then their output.
    codes: Vec<u16>,
    /// The end of the output in the buffer.
    at: usize,
    /// The length of all output.
    output: usize,
    /// From here on, all codes up to `seen` are bytes.
    known: usize,
    /// The codes from here to `at` have not been looked at yet.
    seen: usize,
}

impl Scout {
    /// Goes through the blocks of `job`, which are linked. Returns `None` if
    /// they are damaged, or in the rare case that there is no code for a
    /// place that matters.
    pub(super) fn run(&mut self, input: &[u8], job: &Job) -> Option<Ahead> {
        let header = job.frame.as_ref()?;
        self.start();
        let checksum = if header.block_checksums { 4 } else { 0 };
        let mut at = job.range.start;
        while at < job.range.end {
            let word = u32::from_le_bytes(*input.get(at..)?.first_chunk()?);
            at += 4;
            let data = input.get(at..at + (word & !STORED) as usize)?;
            at += data.len() + checksum;
            if word & STORED != 0 {
                self.literals(data);
            } else {
                self.block(data, header.block_size.bytes())?;
            }
            if self.knows_window() {
                return Some(Ahead::Known {
                    input: at,
                    output: self.output,
                    window: self.window().iter().map(|&code| code as u8).collect(),
                });
            }
        }
        let codes = self.window();
        (!codes.contains(&LOST)).then(|| {
            Ahead::Map(Map {
                codes: codes.to_vec(),
                output: self.output,
            })
        })
    }

    /// Starts with a window of unknown bytes.
    fn start(&mut self) {
        if self.codes.is_empty() {
            self.codes = vec![0; WINDOW + ROOM];
        }
        for (place, code) in (0..=u16::MAX).zip(&mut self.codes) {
            *code = place;
        }
        self.codes[..=usize::from(LOST)].fill(LOST);
        (self.at, self.known, self.seen) = (WINDOW, WINDOW, WINDOW);
        self.output = 0;
    }

    /// The last 64 KiB.
    fn window(&self) -> &[u16] {
        &self.codes[self.at - WINDOW..self.at]
    }

    /// Whether the last 64 KiB are all known. It notices that up to 63 bytes
    /// late.
    fn knows_window(&mut self) -> bool {
        const STEP: usize = 64;
        let mut new = self.codes[self.seen..self.at].rchunks(STEP);
        if let Some(steps) = new.position(has_places) {
            self.known = self.at - steps * STEP;
        }
        self.seen = self.at;
        self.at - self.known >= WINDOW
    }

    /// Makes room in a full buffer.
    fn make_room(&mut self) {
        if self.at < self.codes.len() {
            return;
        }
        let from = self.at - WINDOW;
        self.codes.copy_within(from.., 0);
        self.known = self.known.saturating_sub(from);
        self.seen = self.seen.saturating_sub(from);
        self.at = WINDOW;
    }

    /// Adds bytes.
    fn literals(&mut self, mut bytes: &[u8]) {
        self.output += bytes.len();
        // No match reaches those before the last 64 KiB.
        bytes = &bytes[bytes.len().saturating_sub(WINDOW)..];
        while !bytes.is_empty() {
            self.make_room();
            let room = &mut self.codes[self.at..];
            let (part, rest) = bytes.split_at(bytes.len().min(room.len()));
            for (code, &byte) in room.iter_mut().zip(part) {
                *code = byte.into();
            }
            self.at += part.len();
            bytes = rest;
        }
    }

    /// Adds a match.
    fn repeat(&mut self, distance: usize, mut len: usize) {
        self.output += len;
        if len > 2 * WINDOW {
            // It repeats itself, so whole rounds before the last 64 KiB make
            // no difference.
            len -= (len - WINDOW) / distance * distance;
        }
        while len > 0 {
            self.make_room();
            let part = len.min(self.codes.len() - self.at);
            copy_exact(&mut self.codes, self.at, distance, part);
            self.at += part;
            len -= part;
        }
    }

    /// Decodes the data of a compressed block with at most `room` bytes of
    /// output. Returns `None` if there is anything wrong with it.
    fn block(&mut self, data: &[u8], room: usize) -> Option<()> {
        let end = self.output + room;
        let mut i = 0;
        loop {
            i = self.short_sequences(data, i);
            let token = usize::from(*data.get(i)?);
            i += 1;
            let literals = read_length(data, &mut i, token >> 4)?;
            self.literals(data.get(i..i + literals)?);
            i += literals;
            if i == data.len() {
                return (self.output <= end).then_some(());
            }
            let distance = u16::from_le_bytes(*data[i..].first_chunk()?);
            i += 2;
            let len = MIN_MATCH + read_length(data, &mut i, token & MAX_CODE)?;
            if distance == 0 || self.output + len > end {
                return None;
            }
            self.repeat(distance.into(), len);
        }
    }

    /// Decodes sequences of the block from `i` on while there is much room
    /// and their lengths are in the token. Returns where it stops.
    #[inline(never)]
    fn short_sequences(&mut self, data: &[u8], mut i: usize) -> usize {
        let codes = &mut self.codes[..];
        let mut at = self.at;
        while let Some(head) = data.get(i..i + IN_MARGIN)
            && codes.len() - at >= OUT_MARGIN
        {
            let token = usize::from(head[0]);
            let (literals, code) = (token >> 4, token & MAX_CODE);
            if literals == MAX_CODE || code == MAX_CODE {
                break;
            }
            let distance = u16::from_le_bytes([head[literals + 1], head[literals + 2]]);
            let distance = usize::from(distance);
            if distance == 0 {
                break;
            }
            for (code, &byte) in codes[at..at + 16].iter_mut().zip(&head[1..17]) {
                *code = byte.into();
            }
            at += literals;
            if distance >= 16 {
                copy_chunk::<_, 16>(codes, at - distance, at);
                copy_chunk::<_, 2>(codes, at - distance + 16, at + 16);
            } else {
                for to in at..at + MIN_MATCH + code {
                    codes[to] = codes[to - distance];
                }
            }
            at += MIN_MATCH + code;
            i += literals + 3;
        }
        self.output += at - self.at;
        self.at = at;
        i
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lz4::encode::tests::mixed;
    use crate::lz4::tests::{Frames, Random};
    use crate::lz4::{BlockSize, EncodeOptions, Header, Level, compress};

    const HEADER: Header = Header {
        block_size: BlockSize::KiB64,
        linked_blocks: true,
        block_checksums: false,
        content_checksum: false,
        content_size: None,
    };

    /// A job of all blocks in `input`, which has no header.
    fn job(input: &[u8], header: Header) -> Job {
        Job {
            range: 0..input.len(),
            frame: Some(header),
            linked: true,
            most: usize::MAX,
            room: 0,
            placed: false,
        }
    }

    /// The last 64 KiB of `data`, after zeros if it is shorter.
    fn window(data: &[u8]) -> Vec<u8> {
        let mut window = vec![0; WINDOW.saturating_sub(data.len())];
        window.extend_from_slice(&data[data.len().saturating_sub(WINDOW)..]);
        window
    }

    /// Goes over the blocks that a function writes behind `before`. Checks
    /// what the scout finds against the data. Returns the output that it
    /// did not know, or `None` if it gave up.
    fn check(before: &[u8], write: impl FnOnce(&mut Frames)) -> Option<usize> {
        let mut frames = Frames::default();
        frames.begin(HEADER);
        for part in before.chunks(1 << 16) {
            frames.stored(part);
        }
        let start = (frames.stream.len(), frames.data.len());
        write(&mut frames);
        let input = &frames.stream[start.0..];
        let (_, data) = frames.data.split_at(start.1);
        match Scout::default().run(input, &job(input, HEADER))? {
            Ahead::Map(map) => {
                assert_eq!(map.output, data.len());
                assert!(map.apply(window(before)) == window(&frames.data));
                Some(data.len())
            }
            Ahead::Known {
                input: end,
                output,
                window: known,
            } => {
                assert!(known == window(&data[..output]));
                assert!(end <= input.len() && output <= data.len());
                Some(output)
            }
        }
    }

    #[test]
    fn blocks_of_the_encoder() {
        let data = mixed(1_500_000, 31);
        let (mut maps, mut known) = (0, 0);
        for level in [1, 3, 9].map(|level| Level::new(level).unwrap()) {
            let options = EncodeOptions {
                level,
                block_size: BlockSize::KiB64,
                linked_blocks: true,
                content_size: false,
                ..EncodeOptions::default()
            };
            let stream = compress(&data, &options);
            // Where the blocks start in the stream; all but the last give
            // 64 KiB.
            let mut starts = vec![7];
            while let Some(word) = stream[*starts.last().unwrap()..].first_chunk() {
                let word = u32::from_le_bytes(*word);
                if word == 0 {
                    break;
                }
                starts.push(starts.last().unwrap() + 8 + (word & !STORED) as usize);
            }
            let header = Header {
                block_checksums: true,
                ..HEADER
            };
            for (first, count) in [(1, 1), (2, 3), (5, 8), (11, 11)] {
                let input = &stream[starts[first]..starts[first + count]];
                let (from, to) = (first * WINDOW, (first + count) * WINDOW);
                match Scout::default().run(input, &job(input, header)).unwrap() {
                    Ahead::Map(map) => {
                        assert_eq!(map.output, count * WINDOW);
                        assert!(map.apply(window(&data[..from])) == window(&data[..to]));
                        maps += 1;
                    }
                    Ahead::Known {
                        input: end,
                        output,
                        window: known_window,
                    } => {
                        assert!(starts.contains(&(starts[first] + end)));
                        assert_eq!(output % WINDOW, 0);
                        assert!(known_window == window(&data[..from + output]));
                        known += 1;
                    }
                }
            }
        }
        assert!(maps > 0 && known > 0, "{maps} maps, {known} known");
    }

    #[test]
    fn matches_of_all_kinds() {
        let before = mixed(100_000, 32);
        let mut random = Random(33);
        for _ in 0..300 {
            check(&before, |frames| {
                for _ in 0..random.below(4) {
                    let mut left = 1 << 16;
                    while left > 40_000 {
                        let literals = random.below(40) * random.below(3);
                        let distance = match random.below(4) {
                            0 => 1 + random.below(20),
                            1 => MAX_DISTANCE - random.below(400),
                            _ => 1 + random.below(MAX_DISTANCE),
                        };
                        let len = match random.below(8) {
                            0 => 4 + random.below(20_000),
                            _ => 4 + random.below(30),
                        };
                        frames.sequence(&before[left..left + literals], Some((distance, len)));
                        left -= literals + len;
                    }
                    frames.sequence(b"12345", None);
                    frames.end_block();
                }
            });
        }
    }

    #[test]
    fn a_window_is_known_when_nothing_refers_to_the_last_one() {
        let before = mixed(70_000, 34);
        // Stored blocks, and a byte that repeats.
        assert_eq!(
            check(&before, |frames| frames.stored(&before[..WINDOW])),
            Some(WINDOW)
        );
        for (literals, len) in [(1, WINDOW), (1, 300_000), (3, 1_000_000)] {
            let known = check(&before, |frames| {
                frames.sequence(&before[..literals], Some((literals, len)));
                frames.sequence(b"12345", None);
                frames.end_block();
            });
            // The blocks of the header give less.
            assert_eq!(known, (len <= WINDOW - 6).then_some(len + 6));
        }
        // One byte of the last window is still there, then it is not.
        let blocks = |rest: usize| {
            let before = &before;
            move |frames: &mut Frames| {
                frames.sequence(b"", Some((1000, 4)));
                frames.sequence(&before[..WINDOW - 9], None);
                frames.end_block();
                frames.stored(&before[..rest]);
                frames.stored(b"the last one");
            }
        };
        assert_eq!(check(&before, blocks(8)), Some(WINDOW + 15));
        // It goes in steps of 64.
        assert_eq!(check(&before, blocks(9 + 63)), Some(WINDOW + 4 + 63));
    }

    #[test]
    fn a_place_without_a_code_matters_only_at_the_end() {
        let before = mixed(70_000, 35);
        for (distance, lost) in [(65_279, false), (65_280, true), (MAX_DISTANCE, true)] {
            let far = |rest: usize| {
                let before = &before;
                move |frames: &mut Frames| {
                    frames.sequence(b"", Some((distance, 4)));
                    frames.sequence(&before[..100], Some((5000, 4)));
                    frames.sequence(b"12345", None);
                    frames.end_block();
                    frames.stored(&before[..rest]);
                }
            };
            assert_eq!(check(&before, far(300)).is_none(), lost, "{distance}");
            // The first match is out of reach, the second is not.
            assert_eq!(check(&before, far(WINDOW - 100)), Some(WINDOW + 13));
        }
    }

    #[test]
    fn damage_is_left_to_the_decoder() {
        let data = mixed(200_000, 36);
        let options = EncodeOptions {
            block_size: BlockSize::KiB64,
            linked_blocks: true,
            content_size: false,
            block_checksums: false,
            ..EncodeOptions::default()
        };
        let stream = compress(&data, &options);
        let input = &stream[7..stream.len() - 4];
        let mut random = Random(37);
        for _ in 0..2000 {
            let mut input = input.to_vec();
            for _ in 0..1 + random.below(3) {
                let at = random.below(input.len());
                input[at] = random.below(256) as u8;
            }
            // Whatever it finds, it does not panic.
            let _ = Scout::default().run(&input, &job(&input, HEADER));
        }
    }
}
