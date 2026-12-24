//! Compression on several threads.
//!
//! The serial encoder starts over after every [`SEGMENT_LEN`] bytes of
//! input, so a segment can be compressed by an encoder of its own that
//! knows only the 32 KiB before it
//! ([segments](crate::deflate::Deflater#segments)).
//!
//! A job is a segment, or some of them in a row for very many threads
//! ([`job_len`]). The threads take the jobs in order and compress each one
//! into a buffer of its own. The place of its output is known once all
//! jobs before it are done. The thread that finds this out gives the
//! places away and copies the output of these jobs, outside the lock and
//! while the others compress on. So there is no step at the end that joins
//! the output: only that of the last jobs is still to be copied then. What
//! the threads do one after the other is a little bookkeeping per job.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::num::NonZeroUsize;
use core::ops::Range;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use super::{lock, on_threads};
use crate::checksum::Check;
use crate::deflate::{Deflater, Level, WINDOW_SIZE};

const SEGMENT_LEN: usize = Deflater::SEGMENT_LEN;
/// So many threads for each segment more in a job. The bookkeeping for a
/// job takes far less than this fraction of the time for a segment.
const THREADS_PER_SEGMENT: usize = 64;
/// The jobs for each thread that a longer job must leave, so that the
/// threads come to the end at about the same time.
const JOBS_PER_THREAD: usize = 8;

/// Whether `len` bytes of input keep several threads busy. Level 0 only
/// copies its input, and one thread does that as fast.
pub(crate) fn splits(len: usize, level: Level, threads: NonZeroUsize) -> bool {
    threads.get() > 1 && level != Level::NONE && len > SEGMENT_LEN
}

/// The input of a job when `threads` threads compress `len` bytes: whole
/// segments of `segment` bytes. The bookkeeping takes as long for a long job
/// as for a short one. So it keeps the same share of the time for any number
/// of threads, and the throughput has no upper limit of its own.
pub(crate) fn job_len(len: usize, threads: usize, segment: usize) -> usize {
    let enough = len / segment / threads.saturating_mul(JOBS_PER_THREAD).max(1);
    segment * enough.clamp(1, 1 + threads / THREADS_PER_SEGMENT)
}

/// The output of a job.
pub(crate) struct Piece<C> {
    pub(crate) bytes: Vec<u8>,
    /// The checksum of its input, and the length of that.
    pub(crate) check: C,
    pub(crate) len: usize,
}

/// The output, in which every piece gets the place after the one before.
struct Places<'a, C> {
    /// The job whose piece gets the next place.
    next: usize,
    /// The output from that place on.
    rest: &'a mut [u8],
    /// The pieces of later jobs that are already done.
    waiting: BTreeMap<usize, Piece<C>>,
    /// The pieces from the first one on that `rest` has no room for.
    overflow: Vec<Vec<u8>>,
    /// The checksum of the input of all jobs before `next`.
    check: C,
}

impl<'a, C: Check> Places<'a, C> {
    /// Takes note of the piece of a job and returns the pieces whose place
    /// this settles, to be copied there.
    fn settle(&mut self, job: usize, piece: Piece<C>) -> Vec<(&'a mut [u8], Vec<u8>)> {
        self.waiting.insert(job, piece);
        let mut settled = Vec::new();
        while let Some(piece) = self.waiting.remove(&self.next) {
            self.next += 1;
            self.check.append(piece.check, piece.len as u64);
            if self.overflow.is_empty() && piece.bytes.len() <= self.rest.len() {
                let rest = core::mem::take(&mut self.rest);
                let (place, rest) = rest.split_at_mut(piece.bytes.len());
                self.rest = rest;
                settled.push((place, piece.bytes));
            } else {
                self.overflow.push(piece.bytes);
            }
        }
        settled
    }
}

/// More bytes than the encoder makes of `len` bytes. A block takes at most
/// the size of its input and 5 bytes, as a stored block, and a segment has
/// at most 24 of them, with the marker at its end.
const fn bound(len: usize) -> usize {
    len.saturating_add(len / SEGMENT_LEN * 24 * 5 + 24 * 5)
}

/// Compresses `input` on up to `threads` threads into the DEFLATE stream
/// that one encoder writes, after `header`. Returns it with the checksum of
/// `input`; the vector has room for `trailer` more bytes. For an input
/// that [`splits`].
pub(crate) fn compress<C: Check>(
    header: &[u8],
    input: &[u8],
    level: Level,
    threads: NonZeroUsize,
    trailer: usize,
) -> (Vec<u8>, C) {
    // The part of it that stays empty is never touched, so it takes no
    // memory where the system hands out zeroed pages on demand.
    let room = header.len() + bound(input.len()) + trailer;
    let job = job_len(input.len(), threads.get(), SEGMENT_LEN);
    compress_into(vec![0; room], header, input, level, threads.get(), job)
}

/// [`compress`] into a zeroed vector, which grows if it is too short, in
/// jobs of `job_len` bytes of input.
fn compress_into<C: Check>(
    mut output: Vec<u8>,
    header: &[u8],
    input: &[u8],
    level: Level,
    threads: usize,
    job_len: usize,
) -> (Vec<u8>, C) {
    output[..header.len()].copy_from_slice(header);
    let jobs = input.len().div_ceil(job_len);
    join_jobs(
        output,
        header.len(),
        threads,
        jobs,
        |deflater, job, bytes| {
            let start = job * job_len;
            let end = input.len().min(start + job_len);
            compress_job(input, start..end, level, deflater, bytes)
        },
    )
}

/// Does `jobs` jobs on up to `threads` threads. Puts their output, in order,
/// into the zeroed vector `output` from `start` on, which grows if it is too
/// short, and returns it with the checksum of all input.
///
/// `work` gets what it left for the next job of the same thread, `None` at
/// first, the number of the job and an empty vector for the output.
pub(crate) fn join_jobs<C: Check, S>(
    mut output: Vec<u8>,
    start: usize,
    threads: usize,
    jobs: usize,
    work: impl Fn(&mut Option<S>, usize, Vec<u8>) -> Piece<C> + Sync,
) -> (Vec<u8>, C) {
    let room = output.len();
    let places = Mutex::new(Places {
        next: 0,
        rest: &mut output[start..],
        waiting: BTreeMap::new(),
        overflow: Vec::new(),
        check: C::default(),
    });
    let next = AtomicUsize::new(0);
    on_threads(threads.min(jobs), || {
        let mut state = None;
        // One buffer is enough: the thread that settles many pieces gets
        // the buffers of all of them.
        let mut spare = None;
        loop {
            let job = next.fetch_add(1, Ordering::Relaxed);
            if job >= jobs {
                break;
            }
            let bytes = spare.take().unwrap_or_default();
            let piece = work(&mut state, job, bytes);
            let settled = lock(&places).settle(job, piece);
            for (place, mut bytes) in settled {
                place.copy_from_slice(&bytes);
                bytes.clear();
                spare = Some(bytes);
            }
        }
    });
    let places = places.into_inner().unwrap_or_else(|e| e.into_inner());
    let (left, check, overflow) = (places.rest.len(), places.check, places.overflow);
    output.truncate(room - left);
    for bytes in overflow {
        output.extend_from_slice(&bytes);
    }
    (output, check)
}

/// Compresses the segments of `input` in `range` into the empty vector
/// `bytes`, with the encoder that the previous job of this thread left, if
/// any.
fn compress_job<C: Check>(
    input: &[u8],
    range: Range<usize>,
    level: Level,
    deflater: &mut Option<Deflater>,
    mut bytes: Vec<u8>,
) -> Piece<C> {
    let data = &input[range.clone()];
    let mut check = C::default();
    check.update(data);

    let before = &input[range.start.saturating_sub(WINDOW_SIZE)..range.start];
    let mut encoder = match deflater.take() {
        Some(mut encoder) => {
            encoder.restart(before);
            encoder
        }
        None => Deflater::for_segment(level, before),
    };
    encoder.write(data, &mut bytes);
    if range.end == input.len() {
        encoder.finish(&mut bytes);
    } else {
        encoder.flush(&mut bytes);
        *deflater = Some(encoder);
    }
    Piece {
        bytes,
        check,
        len: data.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checksum::Crc32;
    use crate::deflate::deflate;

    /// Text with some noise in it.
    fn sample(len: usize) -> Vec<u8> {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut out = Vec::with_capacity(len + 24);
        while out.len() < len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            out.extend_from_slice(b"a segment of the input: ");
            out.extend_from_slice(&state.to_le_bytes()[..(state >> 61) as usize]);
        }
        out.truncate(len);
        out
    }

    #[test]
    fn jobs_of_any_length_and_room_give_the_same_bytes() {
        let input = sample(3 * SEGMENT_LEN + 5);
        let level = Level::FASTEST;
        let whole = deflate(&input, level);
        // No room at all, for less than one, two or all of the segments.
        for room in [0, 1000, whole.len() * 2 / 3, whole.len() - 1, whole.len()] {
            for (threads, segments) in [(1, 1), (3, 1), (2, 2), (2, 3), (3, 4)] {
                let out = vec![0; room + 3];
                let job = segments * SEGMENT_LEN;
                let (out, crc): (_, Crc32) =
                    compress_into(out, b"abc", &input, level, threads, job);
                assert!(
                    out[..3] == *b"abc" && out[3..] == whole,
                    "{room} {threads} {segments}"
                );
                assert_eq!(crc.value(), Crc32::checksum(&input));
            }
        }
    }

    #[test]
    fn jobs_get_longer_with_many_threads() {
        let segments = |len: usize, threads| {
            let job = job_len(len, threads, SEGMENT_LEN);
            assert_eq!(job % SEGMENT_LEN, 0);
            job / SEGMENT_LEN
        };
        for (len, threads, expected) in [
            // One segment for up to 63 threads.
            (1, 1, 1),
            (SEGMENT_LEN + 1, 2, 1),
            (1 << 40, 63, 1),
            (1 << 40, 64, 2),
            (1 << 40, 1000, 16),
            // Eight jobs are left for each thread.
            (512 * SEGMENT_LEN, 64, 1),
            (1024 * SEGMENT_LEN, 64, 2),
            (100 * SEGMENT_LEN, 1000, 1),
            (usize::MAX, usize::MAX, 1),
        ] {
            assert_eq!(segments(len, threads), expected, "{len} {threads}");
        }
    }

    #[test]
    fn pieces_settle_in_any_order() {
        let piece = |byte: u8, len: usize| Piece {
            bytes: vec![byte; len],
            check: (),
            len: 1,
        };
        let mut output = vec![0; 10];
        let mut places = Places {
            next: 0,
            rest: &mut output[..],
            waiting: BTreeMap::new(),
            overflow: Vec::new(),
            check: (),
        };
        let mut copied = Vec::new();
        for (job, len) in [(2, 3), (1, 2), (0, 1), (4, 1), (3, 5)] {
            for (place, bytes) in places.settle(job, piece(job as u8, len)) {
                place.copy_from_slice(&bytes);
                copied.push(bytes[0]);
            }
        }
        // The piece of job 3 does not fit, and then that of job 4 may not
        // either.
        assert_eq!(copied, [0, 1, 2]);
        assert_eq!(places.overflow, [vec![3; 5], vec![4; 1]]);
        assert_eq!(places.rest.len(), 4);
        assert_eq!(output, [0, 1, 1, 2, 2, 2, 0, 0, 0, 0]);
    }

    #[test]
    fn no_input_exceeds_the_bound() {
        // Noise takes the most room: every block is stored.
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let input: Vec<u8> = (0..SEGMENT_LEN + 70_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 32) as u8
            })
            .collect();
        for level in [Level::FASTEST, Level::DEFAULT] {
            for len in [1, 5, 70_000, SEGMENT_LEN, input.len()] {
                let out = deflate(&input[..len], level);
                assert!(out.len() > len && out.len() <= bound(len), "{len}");
            }
        }
    }
}
