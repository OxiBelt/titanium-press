//! Compression of a whole input.

use alloc::vec::Vec;
#[cfg(feature = "std")]
use core::num::NonZeroUsize;
use core::ops::Range;

#[cfg(feature = "std")]
use super::grove::{Grove, Spot};
use super::level::{Config, Level};
use super::segment::Segments;
use super::{Effort, EncodeOptions, frame_limit};
#[cfg(feature = "std")]
use crate::deflate::parallel::{Piece, join_jobs};
use crate::zstd::frame::{BLOCK_HEADER, BLOCK_MAX, FRAME_HEADER};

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
    compress_with(input, &level.into())
}

/// Compresses `input` with `options`, into one frame or several.
///
/// Each frame is the one that [`compress`] makes of its part of the input. An
/// empty input gives one empty frame.
///
/// ```
/// use std::num::NonZeroU64;
/// use titanium_press::zstd::{DecodeOptions, EncodeOptions, Level, compress_with, decompress};
///
/// let input = b"hello, hello ".repeat(100_000);
/// let options = EncodeOptions {
///     frame_size: NonZeroU64::new(1 << 20),
///     ..EncodeOptions::from(Level::BEST)
/// };
/// // Two frames, which decoders read one after the other.
/// let frames = compress_with(&input, &options);
/// assert_eq!(decompress(&frames, &DecodeOptions::default())?, input);
/// # Ok::<(), titanium_press::deflate::DecodeError>(())
/// ```
#[must_use]
pub fn compress_with(input: &[u8], options: &EncodeOptions) -> Vec<u8> {
    Frames::new(options).compress(input)
}

/// Compresses `input` into one frame on up to `threads` threads, one of
/// which is the calling one.
///
/// The result is the same as that of [`compress`]. A thread compresses whole
/// segments of the input, of 2 MiB at levels up to 8 and of 4 MiB above. So a
/// shorter input uses one thread only, and one of many segments keeps any
/// number of threads busy. Each thread needs the memory of an encoder, up to
/// about 45 MiB at level 12, and that of the output it is working on, which
/// is that of a few segments.
///
/// From level 16 on, the segments have 1 MiB, or 2 MiB from level 20 on, and
/// the threads share the largest part of the memory ([`Level`]). Each one
/// needs about 50 to 100 MiB of its own.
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
    compress_parallel_with(input, &level.into(), threads)
}

/// [`compress_with`] on up to `threads` threads, as [`compress_parallel`].
///
/// The threads do not need several frames for this, and the result does not
/// depend on their number either.
#[cfg(feature = "std")]
#[must_use]
pub fn compress_parallel_with(
    input: &[u8],
    options: &EncodeOptions,
    threads: NonZeroUsize,
) -> Vec<u8> {
    let frames = Frames::new(options);
    if threads.get() == 1 || input.len() <= frames.config.segment {
        return frames.compress(input);
    }
    let mut output = frames.compress_jobs(input, threads.get());
    output.shrink_to_fit();
    output
}

/// The most segments in a job, but for one more for so many threads.
#[cfg(feature = "std")]
const LONGEST_JOB: usize = 4;
#[cfg(feature = "std")]
const THREADS_PER_SEGMENT: usize = 64;

/// How an input becomes frames.
#[derive(Clone, Copy)]
struct Frames {
    /// The settings for a long frame.
    config: Config,
    /// The input of each frame but the last.
    size: usize,
}

impl Frames {
    fn new(options: &EncodeOptions) -> Self {
        Self {
            config: options.level.config(),
            size: usize::try_from(frame_limit(options.frame_size)).unwrap_or(usize::MAX),
        }
    }

    fn compress(&self, input: &[u8]) -> Vec<u8> {
        let capacity = match self.config.effort {
            // Without a code for the literals, the output is often longer
            // than half of the input.
            Effort::Least => self.most(input.len()),
            _ => input.len() / 2,
        };
        let mut out = Vec::with_capacity(capacity.saturating_add(64));
        self.encode(&mut None, input, 0..input.len(), &mut out);
        out
    }

    /// Appends what `input[range]` becomes, which starts and ends where
    /// segments do. `segments` is an encoder to start with, if there is one,
    /// and gets the last one.
    fn encode(
        &self,
        segments: &mut Option<Segments>,
        input: &[u8],
        range: Range<usize>,
        out: &mut Vec<u8>,
    ) {
        let mut at = range.start;
        loop {
            let start = at - at % self.size;
            let len = self.size.min(input.len() - start);
            let config = self.config.for_len(len);
            if at == start {
                let frame = config.frame(Some(len as u64), false);
                frame.write_header(out);
            }
            let end = range.end.min(start + len);
            Segments::reuse(segments, config).encode(
                &input[start..start + len],
                at - start..end - start,
                out,
            );
            at = end;
            if at == range.end {
                break;
            }
        }
    }

    /// [`compress`](Self::compress) on several threads.
    #[cfg(feature = "std")]
    fn compress_jobs(&self, input: &[u8], threads: usize) -> Vec<u8> {
        if self.config.lookahead() > 0 && self.size > self.config.segment {
            return self.compress_with_grove(input, threads);
        }
        let ends = self.job_ends(input.len(), threads);
        self.join(input, threads, ends.len(), |segments, job, out| {
            let start = if job > 0 { ends[job - 1] } else { 0 };
            self.encode(segments, input, start..ends[job], out);
        })
    }

    /// The output of all jobs, one after the other. `work` gets an encoder
    /// as [`encode`](Self::encode) does, and the number of a job.
    #[cfg(feature = "std")]
    fn join(
        &self,
        input: &[u8],
        threads: usize,
        jobs: usize,
        work: impl Fn(&mut Option<Segments>, usize, &mut Vec<u8>) + Sync,
    ) -> Vec<u8> {
        // The part of it that stays empty is never touched, so it takes no
        // memory where the system hands out zeroed pages on demand.
        let output = alloc::vec![0; self.most(input.len())];
        let (output, ()) = join_jobs(output, 0, threads, jobs, |segments, job, bytes| {
            let mut piece = Piece {
                bytes,
                check: (),
                len: 0,
            };
            work(segments, job, &mut piece.bytes);
            piece
        });
        output
    }

    /// [`compress`](Self::compress) on several threads, for frames that are
    /// longer than a segment, at the levels whose trees go on through them.
    /// Each job is a segment.
    #[cfg(feature = "std")]
    fn compress_with_grove(&self, input: &[u8], threads: usize) -> Vec<u8> {
        let segment = self.config.segment;
        let (_, layout) = self.config.trees();
        let layout = layout.for_threads(threads);
        let frame = |number: usize| {
            let first = number * self.size;
            &input[first..input.len().min(first.saturating_add(self.size))]
        };
        let in_frame = self.size.min(input.len()).div_ceil(segment);
        let spot = |number: usize| {
            let frame = frame(number / in_frame);
            let (limits, own) = self.config.for_len(frame.len()).trees();
            let start = number % in_frame * segment;
            Spot {
                frame,
                start,
                end: frame.len().min(start + segment),
                limits,
                layout: own.with_parts_of(layout),
            }
        };
        let whole = input.len() / self.size;
        let rest = input.len() % self.size;
        let jobs = whole * in_frame + rest.div_ceil(segment);
        let grove = Grove::new(layout.parts(), spot);
        self.join(input, threads, jobs, |segments, job, out| {
            let Spot {
                frame, start, end, ..
            } = spot(job);
            let lists = grove.lists(job);
            let config = self.config.for_len(frame.len());
            if start == 0 {
                let header = config.frame(Some(frame.len() as u64), false);
                header.write_header(out);
            }
            let segments = Segments::reuse(segments, config);
            grove.recycle(segments.segment(frame, [start, end], lists, out));
        })
    }

    /// Where the jobs of `threads` threads end that compress `len` bytes.
    ///
    /// From level 5 on, a thread that starts a job has to go over the history
    /// of its first segment again. So the jobs have several segments while
    /// there is much input left, and one at the end, where the threads should
    /// stop at about the same time.
    #[cfg(feature = "std")]
    fn job_ends(&self, len: usize, threads: usize) -> Vec<usize> {
        let most = LONGEST_JOB + threads / THREADS_PER_SEGMENT;
        let mut ends = Vec::new();
        let mut at = 0;
        while at < len {
            let left = (len - at) / self.config.segment;
            let count = (left / threads.saturating_mul(2)).clamp(1, most);
            at = (0..count).fold(at, |at, _| self.segment_end(at)).min(len);
            ends.push(at);
        }
        ends
    }

    /// The end of the segment that starts at `at`. Frames that are shorter
    /// than a segment go together.
    #[cfg(feature = "std")]
    fn segment_end(&self, at: usize) -> usize {
        let segment = self.config.segment;
        if self.size < segment {
            return at.saturating_add(segment - segment % self.size);
        }
        let end = (at - at % self.size).saturating_add(self.size);
        end.min(at.saturating_add(segment))
    }

    /// The most bytes that `len` bytes of input become: raw blocks, which are
    /// full ones but for the last of each frame.
    fn most(&self, len: usize) -> usize {
        let frames = len.div_ceil(self.size).max(1);
        let blocks = len / BLOCK_MAX.min(self.config.segment) + frames;
        len.saturating_add(blocks.saturating_mul(BLOCK_HEADER))
            .saturating_add(frames.saturating_mul(FRAME_HEADER))
    }
}

#[cfg(all(test, feature = "std"))]
pub(super) mod tests {
    use core::num::NonZeroU64;

    use super::*;
    use crate::zstd::encode::segment::tests::{configs, sample};

    /// One frame with these settings.
    pub(in super::super) fn frame(config: Config, input: &[u8]) -> Vec<u8> {
        let size = usize::MAX;
        Frames { config, size }.compress(input)
    }

    /// Frames of `size` bytes with segments of `segment` bytes.
    fn frames(size: usize, segment: usize) -> Frames {
        let config = Config {
            segment,
            ..Level::FASTEST.config()
        };
        Frames { config, size }
    }

    #[test]
    fn jobs_get_shorter_at_the_end() {
        let job_ends = |len, threads, segment| frames(usize::MAX, segment).job_ends(len, threads);
        assert_eq!(job_ends(5, 2, 10), [5]);
        assert_eq!(job_ends(35, 1, 10), [10, 20, 30, 35]);
        let ends = job_ends(405, 2, 10);
        assert_eq!(ends[..3], [40, 80, 120]);
        assert_eq!(ends[ends.len() - 4..], [380, 390, 400, 405]);
        assert_eq!(job_ends(usize::MAX, 1 << 40, 1 << 62).len(), 4);
        assert_eq!(job_ends(1 << 30, 640, 1 << 10)[0], 14 << 10);
    }

    #[test]
    fn jobs_end_with_segments_or_frames() {
        let job_ends = |size, len| frames(size, 10).job_ends(len, 1);
        assert_eq!(job_ends(10, 25), [10, 20, 25]);
        assert_eq!(job_ends(25, 60), [25, 35, 45, 50, 60]);
        // Frames of 11 bytes have a segment of a single byte.
        assert_eq!(job_ends(11, 35), [10, 11, 21, 22, 32, 33, 35]);
        // Shorter ones go together.
        assert_eq!(job_ends(4, 31), [8, 16, 24, 31]);
        assert_eq!(job_ends(1, 25), [10, 20, 25]);
        assert_eq!(job_ends(4, 160)[..4], [32, 64, 96, 120]);
    }

    #[test]
    fn frames_have_up_to_2_gib() {
        let size = |size| {
            let frame_size = NonZeroU64::new(size);
            let level = Level::DEFAULT;
            Frames::new(&EncodeOptions { level, frame_size }).size
        };
        assert_eq!(size(0), usize::MAX);
        assert_eq!(size(1), 1);
        for more in [0, 1, u64::MAX - (1 << 31)] {
            assert_eq!(size((1 << 31) + more), 1 << 31);
        }
    }

    #[test]
    fn threads_do_not_change_the_output() {
        let input = sample(523_456);
        let sizes = [200_000, 120_001, 50_000, 7_000].into_iter().cycle();
        for (config, size) in configs().zip(sizes) {
            for size in [usize::MAX, size] {
                let frames = Frames { config, size };
                let one = frames.compress(&input);
                for threads in [1, 3, 200] {
                    let output = frames.compress_jobs(&input, threads);
                    assert!(output == one, "{config:?} {size}");
                }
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

    #[test]
    fn there_is_room_for_all_frames() {
        let noise: Vec<u8> = (0..90_000_u32)
            .map(|i| (i.wrapping_mul(0x9E37_79B9) >> 23) as u8)
            .collect();
        for size in [usize::MAX, 60_000, 50_001, 1000, 3] {
            for len in [0, 1, 50_000, 60_001, 90_000] {
                let frames = frames(size, 50_000);
                let input = &noise[..len];
                let output = frames.compress(input);
                assert!(output.len() <= frames.most(len), "{size} {len}");
                // The levels below 0 make that room at once.
                let config = Level::new(-1).unwrap().config();
                let output = Frames { config, size }.compress(input);
                assert!(output.capacity() <= frames.most(len) + 64);
            }
        }
    }
}
