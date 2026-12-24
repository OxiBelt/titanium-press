//! Compression on several threads.
//!
//! No block needs another one, and the tokens for the runs of a byte alone
//! decide where each one starts ([`runs`](crate::bzip2::encode::runs)). So
//! the blocks of the serial encoder can be compressed at the same time:
//!
//! 1. The threads look at parts of the input and note how much text their
//!    tokens take ([`Part`]). A run may reach over the ends of many parts,
//!    so the runs at both ends are kept apart. From these notes the starts
//!    of the parts in the text follow, in one step for each ([`Start`]).
//! 2. The threads take the jobs in order: a block, or some of them in a row
//!    for very many threads ([`job_len`]). A job finds the start of its
//!    first block with the start of the part that it is in, and compresses
//!    its blocks into a buffer of its own.
//! 3. The place of its output is known, up to the bit, once all jobs before
//!    it are done. The thread that finds this out gives the places away and
//!    copies the output of these jobs, outside the lock and while the others
//!    compress on. Every place consists of whole bytes: the bits left over
//!    from the job before go in with it, and its own last ones are left for
//!    the next one.
//!
//! So there is no step at the end that joins the output: only that of the
//! last jobs is still to be copied then. What the threads do one after the
//! other is a little bookkeeping for each part and for each job.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::num::NonZeroUsize;
use core::ops::Range;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::bzip2::Level;
use crate::bzip2::crc::combine;
use crate::bzip2::encode::block::Compressor;
use crate::bzip2::encode::runs::{Block, MAX_RUN, RUN_TOKEN, Runs, Text, same, share, token_len};
use crate::bzip2::encode::writer::Bits;
use crate::bzip2::encode::{compress, header, write_trailer};
use crate::deflate::parallel::{lock, on_threads, zeroed};

/// The bytes of a part of the input. To look at them takes a small part of
/// the time for a block. With `cargo fuzz` the blocks are shorter as well.
const PART_LEN: usize = if cfg!(fuzzing) { 1 << 10 } else { 1 << 18 };
/// The parts or jobs for each thread that longer ones must leave, so that
/// the threads come to the end at about the same time.
const JOBS_PER_THREAD: usize = 8;
/// The memory of a thread besides the output, about.
const MEMORY: usize = 1 << 24;
/// So many threads for each block more in a job, and for each time that a
/// part is longer. The bookkeeping for one takes far less than this
/// fraction of the time that a thread spends on it.
const THREADS_PER_BLOCK: usize = 64;

/// Compresses `input` into a bzip2 stream in one call on up to `threads`
/// threads, one of which is the calling one.
///
/// The result is that of [`compress`], for any number of threads. Each
/// thread compresses blocks of its own, so there is work for as many of them
/// as the input has blocks: one for each 100 000 bytes times the level, or
/// fewer where a byte is repeated many times.
///
/// Every thread takes as much memory as an
/// [`Encoder`](crate::bzip2::Encoder), about 17 MB at level 9, and blocks
/// that are done wait in memory for those before them. Unlike [`compress`],
/// this reserves the room for the output at once, a little more than the
/// length of the input. That counts against systems that commit memory on
/// reservation.
///
/// ```
/// use std::num::NonZeroUsize;
/// use titanium_press::bzip2::{Level, compress, compress_parallel};
///
/// let input = b"one block after the other, ".repeat(10_000);
/// let threads = NonZeroUsize::new(3).unwrap();
/// let output = compress_parallel(&input, Level::FASTEST, threads);
/// assert_eq!(output, compress(&input, Level::FASTEST));
/// ```
#[must_use]
pub fn compress_parallel(input: &[u8], level: Level, threads: NonZeroUsize) -> Vec<u8> {
    let threads = threads.get();
    // The text is longer than the input by a quarter at most.
    if threads == 1 || input.len() + input.len() / 4 <= share(level) {
        return compress(input, level);
    }
    let part_len = PART_LEN * job_len(input.len() / PART_LEN, threads);
    let plan = Plan::new(input, share(level), part_len, threads);
    // More of them have nothing to do, and take no memory.
    let threads = threads.min(plan.blocks);
    let job_len = job_len(plan.blocks, threads);
    // The part of it that stays empty is never touched, so it takes no
    // memory where the system hands out zeroed pages on demand.
    let output = zeroed(bound(input.len()), threads.saturating_mul(MEMORY));
    let mut output = compress_into(output, &plan, level, threads, job_len);
    output.shrink_to_fit();
    output
}

/// The blocks of a job when `threads` threads compress `blocks` of them. The
/// bookkeeping takes as long for a long job as for a short one. So it keeps
/// the same share of the time for any number of threads, and the throughput
/// has no upper limit of its own.
fn job_len(blocks: usize, threads: usize) -> usize {
    let enough = blocks / threads.saturating_mul(JOBS_PER_THREAD);
    enough.clamp(1, 1 + threads / THREADS_PER_BLOCK)
}

/// More bytes than the stream for `len` bytes takes, unless the input is
/// made to exceed it. Noise takes half a percent more than its length.
const fn bound(len: usize) -> usize {
    len.saturating_add(len / 64 + 1024)
}

/// The runs in a part of the input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Part {
    /// The length of the run at its start.
    first: usize,
    /// The length of the text for the runs between that and the last one.
    inner: usize,
    /// The length of the run at its end, which is the first one if there is
    /// no other.
    last: usize,
}

impl Part {
    /// Looks at a part, which is not empty.
    fn new(data: &[u8]) -> Self {
        let first = same(data, data[0]);
        if first == data.len() {
            return Self {
                first,
                inner: 0,
                last: first,
            };
        }
        let mut runs = Runs::new(Length(0), usize::MAX);
        runs.feed(&data[first..]);
        let end = data[data.len() - 1];
        let last = data.iter().rev().take_while(|&&byte| byte == end).count();
        runs.end_run();
        Self {
            first,
            inner: runs.text.0 - text_len(last),
            last,
        }
    }
}

/// The length of the text for a run.
fn text_len(run: usize) -> usize {
    run / MAX_RUN * RUN_TOKEN + token_len(run % MAX_RUN)
}

/// Counts the text of tokens.
struct Length(usize);

impl Text for Length {
    fn len(&self) -> usize {
        self.0
    }

    fn plain(&mut self, bytes: &[u8]) {
        self.0 += bytes.len();
    }

    fn run(&mut self, _: u8, len: usize) {
        self.0 += token_len(len);
    }
}

/// Where a part of the input starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Start {
    /// Its place in the input.
    pos: usize,
    /// How many bytes before it belong to the run at its start.
    run: usize,
    /// Where the text for this run starts.
    text: usize,
}

/// Where the blocks of an input are.
struct Plan<'a> {
    input: &'a [u8],
    /// The length of the text in which the tokens of a block start.
    share: usize,
    /// The starts of the parts.
    starts: Vec<Start>,
    /// The number of blocks.
    blocks: usize,
}

impl<'a> Plan<'a> {
    /// Looks at `input`, which is not empty, on up to `threads` threads in
    /// parts of `part_len` bytes.
    fn new(input: &'a [u8], share: usize, part_len: usize, threads: usize) -> Self {
        let count = input.len().div_ceil(part_len);
        let parts = Mutex::new(vec![Part::default(); count]);
        let next = AtomicUsize::new(0);
        on_threads(threads.min(count), || {
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                if index >= count {
                    break;
                }
                let start = index * part_len;
                let part = Part::new(&input[start..input.len().min(start + part_len)]);
                lock(&parts)[index] = part;
            }
        });
        let parts = parts.into_inner().unwrap_or_else(|e| e.into_inner());

        let mut starts = Vec::with_capacity(count);
        let mut start = Start::default();
        let mut last_token = 0;
        for part in parts {
            starts.push(start);
            // The last run of the part, with what is before the part.
            let mut run = start.run + part.first;
            let len = part_len.min(input.len() - start.pos);
            if part.first < len {
                start.text += text_len(run) + part.inner;
                run = part.last;
            }
            start.pos += len;
            if input.get(start.pos) == input.get(start.pos - 1) {
                start.run = run;
            } else {
                start.run = 0;
                start.text += text_len(run);
                last_token = token_len((run - 1) % MAX_RUN + 1);
            }
        }
        Self {
            input,
            share,
            starts,
            // The last token of all is in the last block.
            blocks: (start.text - last_token) / share + 1,
        }
    }

    /// Where the first token of a block is in the input, and how far its
    /// text is behind the start of the share of the block.
    fn find(&self, block: usize) -> (usize, usize) {
        let share = block * self.share;
        // The last part whose first run does not start behind this. The
        // token is in this part, or it is the first one of the next.
        let part = self.starts.partition_point(|start| start.text <= share) - 1;
        let Start { pos, run, text } = self.starts[part];
        let rest = &self.input[pos..];
        // All tokens of a run but the last one are of full length.
        let token = (share - text).div_ceil(RUN_TOKEN);
        let len = run + same(rest, rest[0]);
        if token * MAX_RUN < len {
            let excess = text + token * RUN_TOKEN - share;
            return (pos - run + token * MAX_RUN, excess);
        }
        let pos = pos - run + len;
        let text = text + text_len(len);
        if text >= share {
            return (pos, text - share);
        }
        let mut runs = Runs::new(Length(0), share - text);
        let more = runs.feed(&self.input[pos..]);
        (pos + more, runs.excess())
    }
}

/// The output of a job, which starts with a byte of its own.
struct Piece {
    /// Its last byte is filled with zeros.
    bytes: Vec<u8>,
    /// The number of its bits.
    bits: usize,
    /// The number of its blocks, and their checksum.
    blocks: usize,
    crc: u32,
}

/// A piece that gets its place in the output.
struct Settled<'a> {
    place: &'a mut [u8],
    /// What is left over from the piece before.
    before: Bits,
    bytes: Vec<u8>,
}

/// The output, in which every piece gets the place after the one before.
struct Places<'a> {
    /// The job whose piece gets the next place.
    next: usize,
    /// The output from that place on.
    rest: &'a mut [u8],
    /// The bits that are left over before it.
    before: Bits,
    /// The checksum of all blocks before it.
    crc: u32,
    /// The pieces of later jobs that are already done.
    waiting: BTreeMap<usize, Piece>,
    /// What comes after `rest`, from the first piece on that does not fit
    /// into it.
    overflow: Vec<u8>,
}

impl<'a> Places<'a> {
    /// Takes note of the piece of a job and returns the pieces whose place
    /// this settles, to be copied there.
    fn settle(&mut self, job: usize, piece: Piece) -> Vec<Settled<'a>> {
        self.waiting.insert(job, piece);
        let mut settled = Vec::new();
        while let Some(piece) = self.waiting.remove(&self.next) {
            self.next += 1;
            // As if they were combined one after the other.
            self.crc = self.crc.rotate_left((piece.blocks % 32) as u32) ^ piece.crc;
            let before = self.before;
            let len = self.before.skip(&piece.bytes, piece.bits);
            if self.overflow.is_empty() && len <= self.rest.len() {
                let rest = core::mem::take(&mut self.rest);
                let (place, rest) = rest.split_at_mut(len);
                self.rest = rest;
                settled.push(Settled {
                    place,
                    before,
                    bytes: piece.bytes,
                });
            } else {
                let start = self.overflow.len();
                self.overflow.resize(start + len, 0);
                before.copy(&piece.bytes, &mut self.overflow[start..]);
            }
        }
        settled
    }
}

/// Compresses the blocks of `plan` into a zeroed vector, which grows if it
/// is too short, in jobs of `job_len` blocks.
fn compress_into(
    mut output: Vec<u8>,
    plan: &Plan<'_>,
    level: Level,
    threads: usize,
    job_len: usize,
) -> Vec<u8> {
    let room = output.len();
    let header = header(level);
    let (start, rest) = output.split_at_mut(header.len());
    start.copy_from_slice(&header);
    let places = Mutex::new(Places {
        next: 0,
        rest,
        before: Bits::new(),
        crc: 0,
        waiting: BTreeMap::new(),
        overflow: Vec::new(),
    });
    let jobs = plan.blocks.div_ceil(job_len);
    let next = AtomicUsize::new(0);
    on_threads(threads.min(jobs), || {
        let mut runs = Runs::new(Block::new(), plan.share);
        let mut compressor = Compressor::new();
        let mut buffer = Vec::new();
        loop {
            let job = next.fetch_add(1, Ordering::Relaxed);
            if job >= jobs {
                break;
            }
            let start = job * job_len;
            let blocks = start..plan.blocks.min(start + job_len);
            let bytes = core::mem::take(&mut buffer);
            let piece = compress_job(plan, blocks, &mut runs, &mut compressor, bytes);
            let settled = lock(&places).settle(job, piece);
            for mut piece in settled {
                piece.before.copy(&piece.bytes, piece.place);
                piece.bytes.clear();
                // More of them would only take memory.
                buffer = piece.bytes;
            }
        }
    });
    let places = places.into_inner().unwrap_or_else(|e| e.into_inner());
    let (left, overflow) = (places.rest.len(), places.overflow);
    let (mut bits, crc) = (places.before, places.crc);
    output.truncate(room - left);
    output.extend_from_slice(&overflow);
    write_trailer(crc, &mut bits, &mut output);
    output
}

/// Compresses some blocks in a row into the empty vector `bytes`, with the
/// memory of `runs`, whose text is empty as well, and of `compressor`.
fn compress_job(
    plan: &Plan<'_>,
    blocks: Range<usize>,
    runs: &mut Runs<Block>,
    compressor: &mut Compressor,
    mut bytes: Vec<u8>,
) -> Piece {
    let count = blocks.len();
    let (mut pos, mut excess) = plan.find(blocks.start);
    let mut bits = Bits::new();
    let mut crc = 0;
    for block in blocks {
        runs.restart(plan.share - excess);
        pos += runs.feed(&plan.input[pos..]);
        if block + 1 == plan.blocks {
            // This one need not be full.
            runs.end_run();
        } else {
            excess = runs.excess();
        }
        let text = &mut runs.text;
        let own = text.crc.value();
        compressor.write(&text.bytes, own, &mut bits, &mut bytes);
        crc = combine(crc, own);
        text.clear();
    }
    let len = 8 * bytes.len() + bits.len();
    bits.align(&mut bytes);
    Piece {
        bytes,
        bits: len,
        blocks: count,
        crc,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text with some noise and some runs in it.
    fn sample(len: usize) -> Vec<u8> {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut out = Vec::with_capacity(len + 600);
        while out.len() < len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            out.extend_from_slice(b"a block of the input: ");
            out.extend_from_slice(&state.to_le_bytes()[..(state >> 61) as usize]);
            if state >> 50 & 15 == 0 {
                let run = (state >> 40) as usize % 600;
                out.resize(out.len() + run, state as u8);
            }
        }
        out.truncate(len);
        out
    }

    /// The starts of all tokens, in the input and in the text, from the
    /// definition.
    fn tokens(input: &[u8]) -> Vec<(usize, usize)> {
        let (mut pos, mut text) = (0, 0);
        let mut tokens = Vec::new();
        for run in input.chunk_by(|a, b| a == b) {
            for token in run.chunks(255) {
                tokens.push((pos, text));
                pos += token.len();
                text += if token.len() < 4 { token.len() } else { 5 };
            }
        }
        tokens
    }

    #[test]
    fn a_plan_finds_the_first_token_of_every_block() {
        // Runs of all lengths that matter, next to each other, and one that
        // goes over many parts.
        let lengths = [
            1, 4, 2, 5, 3, 3, 1, 255, 1, 256, 254, 4, 257, 2000, 258, 259, 1, 1, 600,
        ];
        let mut input = Vec::new();
        for (i, len) in lengths.into_iter().enumerate() {
            input.resize(input.len() + len, i as u8 % 3);
        }
        for input in [&input[..], &input[7..2000], &input[..1], b"aaaa", b"ab"] {
            let tokens = tokens(input);
            for share in [5, 6, 7, 8, 9, 11, 13, 20, 41, 1000] {
                let blocks = tokens.chunk_by(|a, b| a.1 / share == b.1 / share);
                let expected: Vec<_> = blocks.map(|b| (b[0].0, b[0].1 % share)).collect();
                for part_len in [1, 2, 3, 4, 5, 100, 254, 255, 256, 700, 5000] {
                    let plan = Plan::new(input, share, part_len, 2);
                    let found: Vec<_> = (0..plan.blocks).map(|k| plan.find(k)).collect();
                    assert_eq!(found, expected, "{} {share} {part_len}", input.len());
                }
            }
        }
    }

    #[test]
    fn jobs_of_any_length_and_room_give_the_same_bytes() {
        let level = Level::FASTEST;
        let input = sample(750_000);
        let whole = compress(&input, level);
        let plan = Plan::new(&input, share(level), 70_000, 2);
        assert_eq!(plan.blocks, 5);
        for (room, threads, blocks) in [
            // No room at all, for less than one or for some of the blocks.
            (4, 2, 1),
            (1000, 3, 2),
            (whole.len() * 2 / 3, 3, 1),
            // Room for all of them, with the end or without it.
            (whole.len() - 11, 1, 1),
            (whole.len(), 2, 3),
            (2 * whole.len(), 3, 9),
        ] {
            let output = compress_into(vec![0; room], &plan, level, threads, blocks);
            assert!(output == whole, "{room} {threads} {blocks}");
        }
    }

    #[test]
    fn jobs_get_longer_with_many_threads() {
        for (blocks, threads, expected) in [
            // One block for up to 63 threads.
            (1, 1, 1),
            (2, 2, 1),
            (1 << 30, 63, 1),
            (1 << 30, 64, 2),
            (1 << 30, 1000, 16),
            // Eight jobs are left for each thread.
            (512, 64, 1),
            (1024, 64, 2),
            (100, 1000, 1),
            (usize::MAX, usize::MAX, 1),
        ] {
            assert_eq!(job_len(blocks, threads), expected, "{blocks} {threads}");
        }
    }

    #[test]
    fn pieces_settle_in_any_order() {
        // The pieces have 12, 13, 14, 41 and 9 bits, all of them ones.
        let piece = |bits: usize| {
            let mut bytes = vec![0xff; bits.div_ceil(8)];
            bytes[bits / 8] = !(0xff >> (bits % 8));
            Piece {
                bytes,
                bits,
                blocks: 1,
                crc: 1,
            }
        };
        let mut output = vec![0; 8];
        let mut places = Places {
            next: 0,
            rest: &mut output[..],
            before: Bits::new(),
            crc: 0,
            waiting: BTreeMap::new(),
            overflow: Vec::new(),
        };
        let mut lengths = Vec::new();
        for (job, bits) in [(2, 14), (1, 13), (0, 12), (4, 9), (3, 41)] {
            for settled in places.settle(job, piece(bits)) {
                settled.before.copy(&settled.bytes, settled.place);
                lengths.push(settled.place.len());
            }
        }
        // 12, 25 and 39 bits. The piece of job 3 does not fit, and then that
        // of job 4 may not either.
        assert_eq!(lengths, [1, 2, 1]);
        assert_eq!(places.overflow, [0xff; 7]);
        assert_eq!(places.before.len(), (39 + 41 + 9) % 8);
        assert_eq!(places.crc, 0b11111);
        assert_eq!(places.rest.len(), 4);
        assert_eq!(output, [0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0]);
    }

    #[test]
    fn noise_does_not_exceed_the_bound() {
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let input: Vec<u8> = (0..250_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 32) as u8
            })
            .collect();
        for len in [1, 5, 1000, 20_000, 100_000, input.len()] {
            let output = compress(&input[..len], Level::FASTEST);
            assert!(output.len() > len && output.len() <= bound(len), "{len}");
        }
    }
}
