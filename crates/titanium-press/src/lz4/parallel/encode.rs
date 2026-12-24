//! Compression on several threads.
//!
//! The parser starts over at every segment ([`SEGMENT_LEN`]), so the
//! matches in a segment can be found by a thread of its own that sees only
//! the 64 KiB before it. A job is a segment, or many in a row for very many
//! threads ([`job_len`]).
//!
//! A job of whole blocks writes them as they are in the frame. But a block
//! of 4 MiB holds up to 4 segments, and its length comes before its bytes.
//! There, each job writes the sequences of its segment as if the segment
//! was a block. Where two of them meet, only the first sequence of the
//! second one changes: it takes the literals after the last match of the
//! first one in front of its own. So the thread that ends the last job of a
//! block writes new tokens for these sequences, adds up the length and goes
//! through the parts for the checksum. The parts are not copied for that.
//!
//! The place of a block, or of the blocks of a job, is known once all before
//! it are done. The thread that finds this out gives the places away and
//! copies the parts there, outside the lock and while the others compress
//! on. So there is no step at the end that joins the output. What the
//! threads do one after the other is a little bookkeeping per job, and the
//! checksum of the content if there is one.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::num::NonZeroUsize;
use core::ops::Range;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::checksum::Xxh32;
use crate::deflate::parallel::{lock, on_threads};
use crate::lz4::block::MAX_CODE;
use crate::lz4::decode::STORED;
use crate::lz4::encode::sequence::put_token;
use crate::lz4::encode::{BlockEncoder, SEGMENT_LEN, end_frame};
use crate::lz4::{EncodeOptions, compress};

/// So many threads for each segment more in a job. The bookkeeping for a
/// job takes far less than this fraction of the time for a segment.
const THREADS_PER_SEGMENT: usize = 64;
/// The jobs for each thread that a longer job must leave, so that the
/// threads come to the end at about the same time.
const JOBS_PER_THREAD: usize = 8;

/// The input of a job when `threads` threads compress `len` bytes in blocks
/// of `block` bytes: a segment, or whole blocks of whole segments. The
/// bookkeeping takes as long for a long job as for a short one. So it keeps
/// the same share of the time for any number of threads, and the throughput
/// has no upper limit of its own.
fn job_len(len: usize, block: usize, threads: usize) -> usize {
    let enough = len / SEGMENT_LEN / threads.saturating_mul(JOBS_PER_THREAD).max(1);
    let segments = enough.clamp(1, 1 + threads / THREADS_PER_SEGMENT);
    let whole = block.max(SEGMENT_LEN);
    if segments * SEGMENT_LEN < whole {
        SEGMENT_LEN
    } else {
        segments * SEGMENT_LEN / whole * whole
    }
}

/// A part of the output.
enum Part<'a> {
    /// Literals, straight from the input.
    Input(&'a [u8]),
    /// A range of bytes that a thread wrote.
    Bytes(Vec<u8>, Range<usize>),
}

impl Part<'_> {
    fn new(bytes: Vec<u8>) -> Self {
        let all = 0..bytes.len();
        Self::Bytes(bytes, all)
    }

    fn bytes(&self) -> &[u8] {
        match self {
            Self::Input(bytes) => bytes,
            Self::Bytes(bytes, range) => &bytes[range.clone()],
        }
    }
}

/// The sequences of a segment that is a part of a block, as if it was one.
struct Segment {
    /// The sequences are in `bytes[..len]`.
    bytes: Vec<u8>,
    len: usize,
    /// The literals after the last match.
    literals: usize,
}

/// The parts of the block `data` with these segments, from its length to
/// its checksum.
fn join<'a>(data: &'a [u8], segments: Vec<Segment>, checksum: bool) -> Vec<Part<'a>> {
    let mut parts = vec![Part::new(Vec::new())];
    // The length of the parts, the start of the segment and the literals
    // before it that have no match after them yet.
    let mut stored = 0;
    let mut start = 0;
    let mut pending = 0;
    for segment in segments {
        let end = data.len().min(start + SEGMENT_LEN);
        if segment.len == 0 {
            pending += end - start;
        } else {
            let (code, run, rest) = first_sequence(&segment.bytes);
            let literals = &data[start - pending..start + run];
            stored += head(literals, code, &mut parts) + segment.len - rest;
            parts.push(Part::Bytes(segment.bytes, rest..segment.len));
            pending = segment.literals;
        }
        start = end;
    }
    stored += head(&data[data.len() - pending..], 0, &mut parts);
    let mut bit = 0;
    if stored >= data.len() {
        parts.truncate(1);
        parts.push(Part::Input(data));
        (stored, bit) = (data.len(), STORED);
    }
    parts[0] = Part::new((stored as u32 | bit).to_le_bytes().to_vec());
    if checksum {
        let mut hash = Xxh32::new();
        for part in &parts[1..] {
            hash.update(part.bytes());
        }
        parts.push(Part::new(hash.value().to_le_bytes().to_vec()));
    }
    parts
}

/// Adds a token, the rest of the literal length and the literals. Returns
/// the length of all that.
fn head<'a>(literals: &'a [u8], code: u8, parts: &mut Vec<Part<'a>>) -> usize {
    let run = literals.len();
    let mut token = vec![0; run / 255 + 2];
    let len = put_token(&mut token, 0, run, code);
    parts.push(Part::Bytes(token, 0..len));
    parts.push(Part::Input(literals));
    len + run
}

/// The match length code in the token of the first sequence, its literals,
/// and where the bytes after them start.
fn first_sequence(sequences: &[u8]) -> (u8, usize, usize) {
    let mut run = usize::from(sequences[0] >> 4);
    let mut at = 1;
    if run == MAX_CODE {
        loop {
            let more = sequences[at];
            at += 1;
            run += usize::from(more);
            if more < 255 {
                break;
            }
        }
    }
    (sequences[0] & 15, run, at + run)
}

/// What the threads share.
struct Shared<'a> {
    /// The unit that gets the next place in the output: the blocks of a job,
    /// or a block of several jobs.
    next: usize,
    /// The output from that place on.
    rest: &'a mut [u8],
    /// The later units that are already done.
    waiting: BTreeMap<usize, Vec<Part<'a>>>,
    /// The blocks of several jobs that are not all done: those that are.
    open: BTreeMap<usize, Vec<Option<Segment>>>,
    /// Buffers to use again. They keep their lengths.
    spare: Vec<Vec<u8>>,
}

impl<'a> Shared<'a> {
    /// Takes note of a segment, number `at` of the `count` of its block.
    /// Returns them all if it was the last one.
    fn collect(
        &mut self,
        block: usize,
        (at, count): (usize, usize),
        segment: Segment,
    ) -> Option<Vec<Segment>> {
        let new = || (0..count).map(|_| None).collect();
        let segments = self.open.entry(block).or_insert_with(new);
        segments[at] = Some(segment);
        if segments.iter().any(Option::is_none) {
            return None;
        }
        self.open.remove(&block)?.into_iter().collect()
    }

    /// Takes note of a unit and returns those whose places this settles, to
    /// be copied there.
    fn settle(&mut self, unit: usize, parts: Vec<Part<'a>>) -> Vec<(&'a mut [u8], Vec<Part<'a>>)> {
        self.waiting.insert(unit, parts);
        let mut settled = Vec::new();
        while let Some(parts) = self.waiting.remove(&self.next) {
            self.next += 1;
            let len = parts.iter().map(|part| part.bytes().len()).sum();
            let rest = core::mem::take(&mut self.rest);
            let (place, rest) = rest.split_at_mut(len);
            self.rest = rest;
            settled.push((place, parts));
        }
        settled
    }
}

/// Copies the parts of a unit to their place. Returns the buffers that can
/// be used again.
fn copy(mut place: &mut [u8], parts: Vec<Part<'_>>) -> Vec<Vec<u8>> {
    for part in &parts {
        let bytes = part.bytes();
        let (start, rest) = place.split_at_mut(bytes.len());
        start.copy_from_slice(bytes);
        place = rest;
    }
    let large = |part| match part {
        Part::Bytes(bytes, _) if bytes.len() >= SEGMENT_LEN / 64 => Some(bytes),
        _ => None,
    };
    parts.into_iter().filter_map(large).collect()
}

/// Compresses `input` like [`compress`], on up to `threads` threads at the
/// same time.
///
/// The output is the same, byte for byte, for any number of threads. Each
/// one needs about 1 MiB of input to have work, so an input up to that size
/// is compressed on the calling thread. The threads live only as long as the
/// call.
///
/// A content checksum ([`EncodeOptions::content_checksum`]) has to be
/// computed from the first byte to the last. One of the threads does that
/// while the others compress, but no number of threads makes it faster. The
/// checksums of the blocks have no such limit.
///
/// ```
/// use std::thread::available_parallelism;
/// use titanium_press::lz4::{EncodeOptions, compress, compress_parallel};
///
/// let input = b"hello, world".repeat(200_000);
/// let options = EncodeOptions::default();
/// let threads = available_parallelism()?;
/// let stream = compress_parallel(&input, &options, threads);
/// assert!(stream == compress(&input, &options));
/// # Ok::<(), std::io::Error>(())
/// ```
#[must_use]
pub fn compress_parallel(input: &[u8], options: &EncodeOptions, threads: NonZeroUsize) -> Vec<u8> {
    let threads = threads.get();
    if threads == 1 || input.len() <= SEGMENT_LEN {
        return compress(input, options);
    }
    let block = options.header(Some(input.len() as u64)).block_size.bytes();
    encode(
        input,
        options,
        threads,
        job_len(input.len(), block, threads),
    )
}

/// [`compress_parallel`] with jobs of `job_len` bytes of input, as
/// [`job_len`] gives them: a segment, or whole blocks of whole segments.
fn encode(input: &[u8], options: &EncodeOptions, threads: usize, job_len: usize) -> Vec<u8> {
    let header = options.header(Some(input.len() as u64));
    let block_len = header.block_size.bytes();
    let mut output = Vec::new();
    header.write(&mut output);
    let start = output.len();
    // A block takes at most its input, its length and its checksum. After
    // the last one come the end mark and the checksum of the content. The
    // part of it that stays empty is never touched, so it takes no memory
    // where the system hands out zeroed pages on demand.
    let room = start + input.len() + 8 * input.len().div_ceil(block_len) + 8;
    let head = core::mem::replace(&mut output, vec![0; room]);
    output[..start].copy_from_slice(&head);

    let shared = Mutex::new(Shared {
        next: 0,
        rest: &mut output[start..],
        waiting: BTreeMap::new(),
        open: BTreeMap::new(),
        spare: Vec::new(),
    });
    let jobs = input.len().div_ceil(job_len);
    // The checksum of the content is a job of its own, the longest one, so
    // the first thread takes it.
    let hash = Mutex::new(None);
    let extra = usize::from(options.content_checksum);
    let next = AtomicUsize::new(0);
    on_threads(threads.min(jobs + extra), || {
        let mut blocks = BlockEncoder::new(options);
        loop {
            let job = next.fetch_add(1, Ordering::Relaxed);
            let Some(job) = job.checked_sub(extra) else {
                *lock(&hash) = Some(Xxh32::checksum(input));
                continue;
            };
            if job >= jobs {
                break;
            }
            let range = job * job_len..input.len().min((job + 1) * job_len);
            let mut bytes = lock(&shared).spare.pop().unwrap_or_default();
            let (unit, parts) = if job_len >= block_len {
                bytes.clear();
                blocks.blocks(input, (range.start, range.end), block_len, &mut bytes);
                (job, vec![Part::new(bytes)])
            } else {
                let unit = range.start / block_len;
                let block = unit * block_len;
                let data = &input[block..input.len().min(block + block_len)];
                let place = (
                    (range.start - block) / job_len,
                    data.len().div_ceil(job_len),
                );
                let (len, literals) =
                    blocks.segment(input, block, (range.start, range.end), &mut bytes);
                let segment = Segment {
                    bytes,
                    len,
                    literals,
                };
                let Some(segments) = lock(&shared).collect(unit, place, segment) else {
                    continue;
                };
                (unit, join(data, segments, options.block_checksums))
            };
            let settled = lock(&shared).settle(unit, parts);
            for (place, parts) in settled {
                let buffers = copy(place, parts);
                lock(&shared).spare.extend(buffers);
            }
        }
    });
    let left = lock(&shared).rest.len();
    drop(shared);
    let hash = *lock(&hash);
    output.truncate(room - left);
    end_frame(hash, &mut output);
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lz4::encode::tests::mixed;
    use crate::lz4::tests::Random;
    use crate::lz4::{BlockSize, Level};

    /// Checks jobs of these numbers of segments on some threads.
    fn check(input: &[u8], options: &EncodeOptions, jobs: &[usize]) {
        let whole = compress(input, options);
        for &segments in jobs {
            for threads in [1, 3] {
                let output = encode(input, options, threads, segments * SEGMENT_LEN);
                assert!(output == whole, "{options:?}, {segments}, {threads}");
            }
        }
    }

    /// Segments that have matches, none at all, or only some.
    fn patches() -> Vec<u8> {
        let mut random = Random(7);
        let mut noise = |len| (0..len).map(|_| random.below(256) as u8).collect();
        let parts: [Vec<u8>; 6] = [
            noise(SEGMENT_LEN + 1000),
            mixed(SEGMENT_LEN / 2, 8),
            noise(2 * SEGMENT_LEN),
            vec![0; SEGMENT_LEN + 5],
            noise(5 * SEGMENT_LEN),
            mixed(SEGMENT_LEN, 9),
        ];
        parts.concat()
    }

    #[test]
    fn blocks_of_several_jobs_are_those_of_one_encoder() {
        let patches = patches();
        for block_checksums in [true, false] {
            let options = EncodeOptions {
                block_checksums,
                content_checksum: !block_checksums,
                linked_blocks: block_checksums,
                ..EncodeOptions::default()
            };
            check(&patches, &options, &[1, 4, 8]);
        }
        let data = mixed(5 * SEGMENT_LEN, 10);
        for len in [
            SEGMENT_LEN + 1,
            4 * SEGMENT_LEN - 1,
            4 * SEGMENT_LEN,
            4 * SEGMENT_LEN + 1,
            5 * SEGMENT_LEN,
        ] {
            for level in [1, 2, 3].map(|level| Level::new(level).unwrap()) {
                check(&data[..len], &level.into(), &[1]);
            }
        }
    }

    #[test]
    fn smaller_blocks_are_those_of_one_encoder() {
        let data = mixed(3 * SEGMENT_LEN + 70_000, 11);
        for block_size in [BlockSize::KiB64, BlockSize::KiB256, BlockSize::MiB1] {
            for linked_blocks in [false, true] {
                let options = EncodeOptions {
                    block_size,
                    linked_blocks,
                    ..EncodeOptions::default()
                };
                check(&data, &options, &[1, 2, 3]);
            }
        }
    }

    #[test]
    fn any_number_of_threads_gives_the_same_bytes() {
        let data = mixed(4 * SEGMENT_LEN + 1, 12);
        for len in [0, 1, SEGMENT_LEN, SEGMENT_LEN + 1, data.len()] {
            let options = EncodeOptions::default();
            let whole = compress(&data[..len], &options);
            for threads in [1, 2, 3, 100, usize::MAX] {
                let threads = NonZeroUsize::new(threads).unwrap();
                let output = compress_parallel(&data[..len], &options, threads);
                assert!(output == whole, "{len} bytes on {threads} threads");
            }
        }
    }

    #[test]
    fn jobs_get_longer_with_many_threads() {
        for (segments, block, threads, expected) in [
            // One segment for up to 63 threads, and until a longer job
            // holds a block.
            (1_000_000, 1 << 16, 63, 1),
            (1_000_000, 1 << 20, 64, 2),
            (1_000_000, 1 << 22, 64, 1),
            (1_000_000, 1 << 22, 191, 1),
            // Whole blocks after that.
            (1_000_000, 1 << 22, 192, 4),
            (1_000_000, 1 << 22, 640, 8),
            // Never so long that there are few of them.
            (3 * 8 * 128, 1 << 20, 128, 3),
            (8 * 128, 1 << 20, 128, 1),
            (1, 1 << 16, usize::MAX, 1),
        ] {
            let len = segments * SEGMENT_LEN;
            assert_eq!(job_len(len, block, threads), expected * SEGMENT_LEN);
        }
    }
}
