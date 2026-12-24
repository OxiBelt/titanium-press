//! Cutting an input into jobs for several threads, without decoding it.
//!
//! The length of each block comes before it, so the scan goes from one to
//! the next and reads only that. It takes no notice of errors: what does not
//! look like whole blocks between whole headers and end marks is no job, and
//! the front decodes it like the serial decoder ([`super::decode`]).

use alloc::vec::Vec;
use core::ops::Range;

use crate::deflate::DecodeError;
use crate::lz4::Header;
use crate::lz4::block::{MAX_CODE, MIN_MATCH};
use crate::lz4::decode::{MAX_RATIO, STORED};
use crate::lz4::header::{HeaderParser, Start};

/// A part of the input. The parts follow each other and make up all of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Item {
    /// For the front.
    Front(Range<usize>),
    /// For any thread.
    Job(Job),
}

impl Item {
    pub(super) fn job(&self) -> Option<&Job> {
        match self {
            Self::Front(_) => None,
            Self::Job(job) => Some(job),
        }
    }
}

/// Input for one thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Job {
    pub(super) range: Range<usize>,
    /// Whole blocks of a frame with this header, or whole small frames.
    pub(super) frame: Option<Header>,
    /// The blocks may refer to the output of the job before it.
    pub(super) linked: bool,
    /// It does not decode to more than this many bytes.
    pub(super) most: usize,
    /// So many are expected.
    pub(super) room: usize,
    /// The jobs before it are expected to decode to their `room`, neither
    /// more nor less. So it is known where the output of this one belongs.
    pub(super) placed: bool,
}

/// The most bytes that a block of `stored` bytes decodes to.
fn block_room(word: u32, header: &Header) -> usize {
    let stored = (word & !STORED) as usize;
    if word & STORED != 0 {
        stored
    } else {
        header.block_size.bytes().min(stored * MAX_RATIO)
    }
}

/// The output that is expected of a byte of input at most, if there is no
/// better guess. The input of a job is at least as long as its expected
/// output divided by this.
pub(super) const RATIO: usize = 8;

/// Whether the blocks of a frame are expected to be full, but for the last
/// one, judging by the first one. An encoder that has to hand out what it
/// has ends its blocks early. Then nobody knows how long they are.
fn is_full(word: u32, data: &[u8], size: usize) -> bool {
    if word & STORED != 0 {
        return data.len() == size;
    }
    // It takes some time to look into a block. This is about the ones that
    // are far shorter than what they might decode to.
    size <= data.len() * RATIO || output_len(data) == Some(size)
}

/// The sum of the lengths in the sequences of a compressed block.
fn output_len(data: &[u8]) -> Option<usize> {
    let (mut at, mut len) = (0, 0);
    loop {
        let token = usize::from(*data.get(at)?);
        at += 1;
        let literals = read_length(data, &mut at, token >> 4)?;
        at += literals;
        len += literals;
        if at == data.len() {
            return Some(len);
        }
        at += 2;
        len += MIN_MATCH + read_length(data, &mut at, token & MAX_CODE)?;
    }
}

/// The length that starts with `code` in the token and may go on at `at`.
pub(super) fn read_length(data: &[u8], at: &mut usize, code: usize) -> Option<usize> {
    let mut len = code;
    if code == MAX_CODE {
        loop {
            let byte = *data.get(*at)?;
            *at += 1;
            len += usize::from(byte);
            if byte != 255 {
                break;
            }
        }
    }
    Some(len)
}

/// Whether so much input with so much room makes a job.
fn is_enough(input: usize, room: usize, job_room: usize) -> bool {
    room >= job_room && input >= job_room / RATIO
}

/// Cuts `input` into parts. A job ends once it is expected to decode to
/// `job_room` bytes and has at least 1/8 of that as input, or at the end of
/// its frame. Without that much input, blocks that are shorter than expected
/// would make jobs that are hardly worth their start.
pub(super) fn scan(input: &[u8], multi_frame: bool, job_room: usize) -> Vec<Item> {
    let mut scan = Scan {
        input,
        multi_frame,
        job_room,
        items: Vec::new(),
        done: 0,
        sure: true,
    };
    let mut at = 0;
    while at < input.len() {
        match scan.frame(at) {
            Some(end) => at = end,
            None => break,
        }
    }
    if scan.done < input.len() {
        scan.items.push(Item::Front(scan.done..input.len()));
    }
    scan.items
}

struct Scan<'a> {
    input: &'a [u8],
    multi_frame: bool,
    job_room: usize,
    items: Vec<Item>,
    /// The end of the input that is in `items`.
    done: usize,
    /// All jobs so far are expected to decode to their room.
    sure: bool,
}

impl Scan<'_> {
    /// The little-endian word of 4 bytes at `at`.
    fn word(&self, at: usize) -> Option<u32> {
        let word = self.input.get(at..)?.first_chunk()?;
        Some(u32::from_le_bytes(*word))
    }

    /// Goes through the frame at `start`. Returns its end, or `None` if the
    /// front has to decode the input from the last job on.
    fn frame(&mut self, start: usize) -> Option<usize> {
        let mut at = start;
        let feed = HeaderParser::new().feed(self.input, &mut at, DecodeError::TrailingData);
        let header = match feed {
            Ok(Some(Start::Frame(header))) => header,
            Ok(Some(Start::Skippable(len))) => {
                let end = at.checked_add(usize::try_from(len).ok()?)?;
                if end > self.input.len() {
                    return None;
                }
                // A job of small frames goes on over it.
                self.extend(start..end, 0, 0);
                return Some(end);
            }
            _ => return None,
        };
        let size = header.block_size.bytes();
        let checksum = if header.block_checksums { 4 } else { 0 };
        let claim = header.content_size;
        let claim = claim.and_then(|size| usize::try_from(size).ok());
        let blocks = at;
        let mut full = false;
        // The jobs of this frame before the next one, and their room.
        let mut jobs = 0;
        let mut before = 0usize;
        // The next one, which starts here.
        let mut from = at;
        let (mut most, mut room) = (0usize, 0usize);
        loop {
            let word = self.word(at)?;
            if word == 0 {
                break;
            }
            if is_enough(at - from, room, self.job_room) {
                // A content size that cannot be right does not count.
                if let Some(left) = claim.and_then(|size| size.checked_sub(before)) {
                    room = room.min(left);
                }
                self.job(from..at, Some(header), (most, room), jobs > 0);
                self.sure &= full;
                before = before.saturating_add(room);
                jobs += 1;
                (from, most, room) = (at, 0, 0);
            }
            let stored = (word & !STORED) as usize;
            let end = at + 4 + stored + checksum;
            if stored > size || end > self.input.len() {
                return None;
            }
            if at == blocks {
                // If there is only one, that is the last one.
                let data = &self.input[at + 4..][..stored];
                full = self.word(end) != Some(0) && is_full(word, data, size);
            }
            let block = block_room(word, &header);
            most = most.saturating_add(block);
            room = room.saturating_add(if full {
                block
            } else {
                block.min(stored * RATIO)
            });
            at = end;
        }
        let end = at + if header.content_checksum { 8 } else { 4 };
        if end > self.input.len() {
            return None;
        }
        let small = jobs == 0 && !is_enough(at - from, room, self.job_room);
        let room = match claim.and_then(|size| size.checked_sub(before)) {
            Some(left) if jobs == 0 => left.min(most),
            Some(left) => left.min(room),
            None => room,
        };
        if small && self.multi_frame {
            if !self.extend(start..end, most, room) {
                self.job(start..end, None, (most, room), false);
            }
        } else if most > 0 {
            self.job(from..at, Some(header), (most, room), jobs > 0);
        }
        // The last block may be shorter.
        self.sure &= claim.is_some();
        self.multi_frame.then_some(end)
    }

    /// Adds a job with its `most` and its `room`. It is `later` if it is not
    /// the first one of its frame.
    fn job(
        &mut self,
        range: Range<usize>,
        frame: Option<Header>,
        (most, room): (usize, usize),
        later: bool,
    ) {
        if self.done < range.start {
            self.items.push(Item::Front(self.done..range.start));
        }
        self.done = range.end;
        self.items.push(Item::Job(Job {
            range,
            frame,
            linked: later && frame.is_some_and(|header| header.linked_blocks),
            most,
            room,
            placed: self.sure,
        }));
    }

    /// Adds a frame to the last job, if that is one of small frames, ends
    /// where the frame starts and is not too long.
    fn extend(&mut self, range: Range<usize>, most: usize, room: usize) -> bool {
        if self.done == range.start
            && let Some(Item::Job(job)) = self.items.last_mut()
            && job.frame.is_none()
            && !is_enough(job.range.len(), job.room, self.job_room)
            && range.end - job.range.start <= self.job_room
        {
            job.range.end = range.end;
            job.most = job.most.saturating_add(most);
            job.room = job.room.saturating_add(room);
            self.done = range.end;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;
    use crate::lz4::tests::Frames;
    use crate::lz4::{BlockSize, EncodeOptions, compress};

    /// The jobs of `input` as their ranges and whether they are blocks.
    fn jobs(input: &[u8], job_room: usize) -> Vec<(Range<usize>, bool)> {
        let items = scan(input, true, job_room);
        // The items make up the input.
        let mut end = 0;
        for item in &items {
            let (Item::Front(range) | Item::Job(Job { range, .. })) = item;
            assert_eq!(range.start, end);
            assert!(range.start < range.end);
            end = range.end;
        }
        assert_eq!(end, input.len());
        let jobs = items.iter().filter_map(Item::job);
        jobs.map(|job| (job.range.clone(), job.frame.is_some()))
            .collect()
    }

    #[test]
    fn small_frames_make_one_job() {
        let options = EncodeOptions::default();
        let frame = compress(b"a small frame", &options);
        let skippable = [0x50, 0x2A, 0x4D, 0x18, 2, 0, 0, 0, 1, 2];
        let input = [&skippable[..], &frame, &skippable, &frame, &frame].concat();
        assert_eq!(jobs(&input, 1000), [(10..input.len(), false)]);
        // Each frame has room for 13 bytes, but is longer than 20 itself.
        let first = 10 + frame.len();
        let third = input.len() - frame.len();
        assert_eq!(
            jobs(&input, 20),
            [
                (10..first, false),
                (first + 10..third, false),
                (third..input.len(), false)
            ]
        );
        assert_eq!(jobs(&input[..input.len() - 1], 20).len(), 2);
    }

    /// The room of each job, and whether its place is known.
    fn rooms(input: &[u8], job_room: usize) -> Vec<(usize, bool)> {
        let items = scan(input, true, job_room);
        let jobs = items.iter().filter_map(Item::job);
        jobs.map(|job| (job.room, job.placed)).collect()
    }

    /// A frame of blocks that decode to `len` bytes each.
    fn blocks(count: usize, len: usize, content_size: Option<u64>) -> Vec<u8> {
        let mut frames = Frames::default();
        frames.begin(Header {
            block_size: BlockSize::KiB64,
            content_size,
            ..Header::default()
        });
        for _ in 0..count {
            frames.sequence(b"a", Some((1, len - 6)));
            frames.sequence(b"12345", None);
            frames.end_block();
        }
        frames.end();
        frames.stream
    }

    #[test]
    fn the_first_block_tells_what_to_expect() {
        // These take 270 bytes, but they are full. Each is enough input for
        // the room of a job, but not for ten times as much.
        let full = blocks(5, 1 << 16, None);
        assert_eq!(rooms(&full, 2000), [(1 << 16, true); 5]);
        assert_eq!(rooms(&full, 20_000), [(5 << 16, true)]);
        // These take 11 bytes and make 100, not 65,536. It is not known how
        // much, so the place of the second job is not known either.
        let short = blocks(20, 100, None);
        let room = [(12 * 11 * 8, true), (8 * 11 * 8, false)];
        assert_eq!(rooms(&short, 1000), room);
        // One block is the last one.
        assert_eq!(rooms(&blocks(1, 100, None), 1000), [(11 * 8, true)]);
    }

    #[test]
    fn a_content_size_tells_where_the_next_frame_starts() {
        let short = |content_size| blocks(15, 100, content_size);
        let known = short(Some(1500));
        let frames = [&known[..], &short(None), &known, &known].concat();
        let room = [(1500, true), (15 * 11 * 8 + 1500, true), (1500, false)];
        assert_eq!(rooms(&frames, 1500), room);
        // It does not tell where the blocks start.
        let jobs = [(1056, true), (264, false)];
        assert_eq!(rooms(&known, 1000), jobs);
        // The last block is not full.
        let last = blocks(2, 1 << 16, Some((2 << 16) - 1));
        let room = [(1 << 16, true), ((1 << 16) - 1, true)];
        assert_eq!(rooms(&last, 1), room);
        // There is more than this says.
        let more = blocks(3, 1 << 16, Some(70_000));
        let room = [(1 << 16, true), (4464, true), (0, true)];
        assert_eq!(rooms(&more, 1), room);
    }

    #[test]
    fn a_job_ends_when_it_has_enough_room() {
        let header = compress(b"", &EncodeOptions::default())[..15].to_vec();
        // Three blocks that are stored as they are, with a checksum each.
        let block = [&[100, 0, 0, 0x80][..], &[7; 104]].concat();
        let input = [header, block.repeat(3), vec![0; 4]].concat();
        let ends = [15, 123, 231, 339];
        assert_eq!(
            jobs(&input, 200),
            [(ends[0]..ends[2], true), (ends[2]..ends[3], true)]
        );
        assert_eq!(jobs(&input, 100).len(), 3);
        // Without the end mark there is still a job. Without a byte of the
        // last block, that is no part of one.
        assert_eq!(jobs(&input[..ends[3]], 200).len(), 1);
        assert_eq!(jobs(&input[..ends[3] - 1], 200), [(15..231, true)]);
    }
}
