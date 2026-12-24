//! Compression of a whole input.

use alloc::vec::Vec;
#[cfg(feature = "std")]
use core::num::NonZeroUsize;

use super::level::{Config, Level};
use super::segment::Segments;
#[cfg(feature = "std")]
use crate::deflate::parallel::{Piece, join_jobs};
#[cfg(feature = "std")]
use crate::zstd::frame::{BLOCK_HEADER, BLOCK_MAX};

/// Compresses `input` into one frame.
///
/// The frame says how long its content is, and has no checksum. An
/// [`Encoder`](super::Encoder) can add one.
///
/// ```
/// use titanium_press::zstd::{DecodeOptions, Level, compress, decompress};
///
/// let input = b"hello, hello, hello, hello, hello";
/// let frame = compress(input, Level::DEFAULT);
/// assert!(frame.len() < input.len());
/// assert_eq!(decompress(&frame, &DecodeOptions::default())?, input);
/// # Ok::<(), titanium_press::deflate::DecodeError>(())
/// ```
#[must_use]
pub fn compress(input: &[u8], level: Level) -> Vec<u8> {
    compress_with(input, level.config().for_len(input.len()))
}

/// [`compress`] with these settings.
fn compress_with(input: &[u8], config: Config) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() / 2 + 64);
    let frame = config.frame(Some(input.len() as u64), false);
    frame.write_header(&mut out);
    Segments::new(config).encode(input, 0..input.len(), &mut out);
    out
}

/// Compresses `input` into one frame on up to `threads` threads, one of
/// which is the calling one.
///
/// The result is the same as that of [`compress`]. A thread compresses whole
/// segments of the input, of 2 MiB at levels 1 to 8 and of 4 MiB above. So a
/// shorter input uses one thread only, and one of many segments keeps any
/// number of threads busy. Each thread needs the memory of an encoder, up to
/// about 45 MiB at level 12, and that of the output it is working on, which
/// is that of a few segments.
///
/// ```
/// use std::num::NonZeroUsize;
/// use titanium_press::zstd::{Level, compress, compress_parallel};
///
/// let input = b"hello, hello ".repeat(400_000);
/// let threads = NonZeroUsize::new(3).unwrap();
/// let output = compress_parallel(&input, Level::DEFAULT, threads);
/// assert!(output == compress(&input, Level::DEFAULT));
/// ```
#[cfg(feature = "std")]
#[must_use]
pub fn compress_parallel(input: &[u8], level: Level, threads: NonZeroUsize) -> Vec<u8> {
    let config = level.config().for_len(input.len());
    if threads.get() == 1 || input.len() <= config.segment {
        return compress(input, level);
    }
    let mut output = compress_jobs(input, config, threads.get());
    output.shrink_to_fit();
    output
}

/// The most segments in a job, but for one more for so many threads.
#[cfg(feature = "std")]
const LONGEST_JOB: usize = 4;
#[cfg(feature = "std")]
const THREADS_PER_SEGMENT: usize = 64;

/// Where the jobs of `threads` threads end that compress `len` bytes.
///
/// From level 5 on, a thread that starts a job has to go over the history
/// of its first segment again. So the jobs have several segments while there
/// is much input left, and one at the end, where the threads should stop at
/// about the same time.
#[cfg(feature = "std")]
fn job_ends(len: usize, threads: usize, segment: usize) -> Vec<usize> {
    let most = LONGEST_JOB + threads / THREADS_PER_SEGMENT;
    let mut ends = Vec::new();
    let mut at = 0;
    while at < len {
        let left = (len - at) / segment;
        let count = (left / threads.saturating_mul(2)).clamp(1, most);
        at = len.min(at.saturating_add(count * segment));
        ends.push(at);
    }
    ends
}

/// [`compress_parallel`] with these settings.
#[cfg(feature = "std")]
fn compress_jobs(input: &[u8], config: Config, threads: usize) -> Vec<u8> {
    let mut header = Vec::new();
    let frame = config.frame(Some(input.len() as u64), false);
    frame.write_header(&mut header);
    // The most that the blocks take: they are full ones, but for the last.
    let blocks = input.len().div_ceil(BLOCK_MAX.min(config.segment));
    let room = header.len() + input.len() + blocks * BLOCK_HEADER;
    // The part of it that stays empty is never touched, so it takes no memory
    // where the system hands out zeroed pages on demand.
    let mut output = alloc::vec![0; room];
    output[..header.len()].copy_from_slice(&header);

    let ends = job_ends(input.len(), threads, config.segment);
    let jobs = ends.len();
    let (output, ()) = join_jobs(output, header.len(), threads, jobs, |state, job, bytes| {
        let mut piece = Piece {
            bytes,
            check: (),
            len: 0,
        };
        let range = if job > 0 { ends[job - 1] } else { 0 }..ends[job];
        state
            .get_or_insert_with(|| Segments::new(config))
            .encode(input, range, &mut piece.bytes);
        piece
    });
    output
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;
    use crate::zstd::encode::segment::tests::{configs, sample};

    #[test]
    fn jobs_get_shorter_at_the_end() {
        assert_eq!(job_ends(5, 2, 10), [5]);
        assert_eq!(job_ends(35, 1, 10), [10, 20, 30, 35]);
        let ends = job_ends(405, 2, 10);
        assert_eq!(ends[..3], [40, 80, 120]);
        assert_eq!(ends[ends.len() - 4..], [380, 390, 400, 405]);
        assert_eq!(job_ends(usize::MAX, 1 << 40, 1 << 62).len(), 4);
        assert_eq!(job_ends(1 << 30, 640, 1 << 10)[0], 14 << 10);
    }

    #[test]
    fn threads_do_not_change_the_output() {
        let input = sample(523_456);
        for config in configs() {
            let one = compress_with(&input, config);
            for threads in [1, 2, 3, 200] {
                assert!(compress_jobs(&input, config, threads) == one, "{config:?}");
            }
        }
        // At a real level, with two segments and a bit.
        let input = input.repeat(9);
        let level = Level::FASTEST;
        let one = compress(&input, level);
        for threads in [1, 2, 5] {
            let threads = NonZeroUsize::new(threads).unwrap();
            assert!(compress_parallel(&input, level, threads) == one);
            let short = &input[..100_000];
            assert!(compress_parallel(short, level, threads) == compress(short, level));
        }
    }
}
