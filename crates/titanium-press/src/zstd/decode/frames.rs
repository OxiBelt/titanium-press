//! Decodes several frames at the same time (feature `std`).
//!
//! No frame needs the ones before it. But a thread can write a frame to its
//! place in the output only if it knows where that is, so the headers of the
//! frames before have to say how much each of them decodes to. The frames for
//! which that is so are cut into jobs, which the threads take one after the
//! other: a job is a large frame or some small ones, and has a part of the
//! output for itself.
//!
//! This makes no errors. If there is something wrong in a job, all that
//! comes before it is kept, and the decoder of one frame after the other goes
//! on from there. It also does what the headers do not allow to do here:
//! frames that do not say how long they are, and the ones that would exceed
//! the output limit or the room that there is for output so far.

use alloc::vec::Vec;
use core::mem;
use core::num::NonZeroUsize;
use std::sync::Mutex;

use super::DecodeOptions;
use super::crew::{Crew, Member};
use super::one_shot::{OneShot, check_window, decompress, frame_max};
use super::parallel::{INPUT_PER_THREAD, PER_THREAD};
use crate::deflate::DecodeError;
use crate::deflate::parallel::{lock, on_threads};
use crate::zstd::frame::{Header, Parsed, read_header};

/// The output, or the input, after which a job ends.
const JOB: usize = PER_THREAD;

/// Decodes all frames of `input` like [`decompress`], on up to `threads`
/// threads, one of which is the calling one.
///
/// The result, or the error, is the same as that of [`decompress`]. The
/// frames may come from any encoder. Those whose headers say how long their
/// content is are decoded at the same time, and threads that find no more of
/// them can help with the ones that are not done yet. Other frames are
/// decoded one after the other, by all threads together. That is up to about
/// four times as fast as one thread, while many frames have no such limit
/// ([`frame_size`](crate::zstd::EncodeOptions::frame_size)).
///
/// Threads share the work only if there are 8 KiB of input and 512 KiB of
/// output for it: of a single frame, or of the frames that go at the same
/// time.
///
/// ```
/// use std::num::{NonZeroU64, NonZeroUsize};
/// use titanium_press::zstd::{DecodeOptions, EncodeOptions, compress_with, decompress_parallel};
///
/// let input = b"hello, hello ".repeat(200_000);
/// let options = EncodeOptions {
///     frame_size: NonZeroU64::new(1 << 20),
///     ..EncodeOptions::default()
/// };
/// let frames = compress_with(&input, &options);
/// let threads = NonZeroUsize::new(3).unwrap();
/// let output = decompress_parallel(&frames, &DecodeOptions::default(), threads);
/// assert!(output == Ok(input));
/// ```
///
/// # Errors
///
/// As [`decompress`].
pub fn decompress_parallel(
    input: &[u8],
    options: &DecodeOptions,
    threads: NonZeroUsize,
) -> Result<Vec<u8>, DecodeError> {
    if threads.get() == 1 {
        return decompress(input, options);
    }
    run(input, options, threads, None)
}

/// Decodes the body after a verified dcz header. Raw dictionary bytes
/// precede every frame, without any preset entropy tables.
pub(crate) fn decompress_dcz_parallel(
    input: &[u8],
    options: &DecodeOptions,
    threads: NonZeroUsize,
    dictionary: &[u8],
) -> Result<Vec<u8>, DecodeError> {
    run(input, options, threads, Some(dictionary))
}

fn run(
    input: &[u8],
    options: &DecodeOptions,
    threads: NonZeroUsize,
    dcz: Option<&[u8]>,
) -> Result<Vec<u8>, DecodeError> {
    // One frame after the other has all threads.
    let crew = Crew::new(threads.get(), 1, 0);
    let member = Member::new(&crew);
    let mut decoder = OneShot::new(input, Vec::new(), options, None);
    decoder.dcz = dcz;
    if threads.get() > 1 {
        decoder.member = Some(&member);
    }
    decoder.run()
}

/// The end of a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Job {
    /// Where it is in the input.
    at: usize,
    /// How much all jobs up to this one decode to.
    len: usize,
}

/// Makes jobs of the frames of `input` from `at` on whose size is known, as
/// long as they decode to at most `room` bytes together. Also returns where
/// the first of the other frames starts.
fn plan(input: &[u8], at: usize, options: &DecodeOptions, room: usize) -> (Vec<Job>, usize) {
    let mut jobs = Vec::new();
    let mut last = Job { at, len: 0 };
    let mut next = last;
    while let Some((len, size)) = known_size(&input[next.at..], options)
        && size <= room - next.len
    {
        next.at += len;
        next.len += size;
        if next.len - last.len >= JOB || next.at - last.at >= JOB {
            jobs.push(next);
            last = next;
        }
    }
    if next.len > last.len {
        jobs.push(next);
    } else if let Some(job) = jobs.last_mut() {
        // Nothing is left but skippable frames and empty ones.
        *job = next;
    }
    (jobs, next.at)
}

/// The length of the frame at the start of `input`, and the size of its
/// content. `None` if the headers do not tell it, or if there is something
/// wrong with them or against `options`.
fn known_size(input: &[u8], options: &DecodeOptions) -> Option<(usize, usize)> {
    let Ok(Parsed::Header(header, len)) = read_header(input) else {
        return None;
    };
    let rest = &input[len..];
    match header {
        Header::Skippable(skipped) => {
            let after = rest.get(usize::try_from(skipped).ok()?..)?;
            Some((input.len() - after.len(), 0))
        }
        Header::Frame(frame) => {
            let size = frame.content_size?;
            if frame.dictionary != 0 || check_window(&frame, options).is_err() {
                return None;
            }
            let extent = frame_max(rest, &frame);
            // The blocks have to be able to decode to that much.
            let whole = extent.whole && extent.size == size;
            whole.then_some((len + extent.len, usize::try_from(size).ok()?))
        }
    }
}

/// The jobs that no thread has taken.
struct Queue<'j, 'o> {
    jobs: &'j [Job],
    /// The number of the first one.
    next: usize,
    /// The output from there on.
    rest: &'o mut [u8],
}

impl<'o> Queue<'_, 'o> {
    /// Takes the next job: its number and its output.
    fn take(&mut self) -> Option<(usize, &'o mut [u8])> {
        let number = self.next;
        let job = self.jobs.get(number)?;
        let before = number.checked_sub(1).map_or(0, |last| self.jobs[last].len);
        let (out, rest) = mem::take(&mut self.rest).split_at_mut(job.len - before);
        self.rest = rest;
        self.next += 1;
        Some((number, out))
    }

    /// Leaves all jobs that are left.
    fn stop(&mut self) {
        self.next = self.jobs.len();
    }
}

impl OneShot<'_, Vec<u8>> {
    /// Decodes some of the next frames at the same time, if that is possible
    /// and worth it. Returns whether it has decoded any.
    pub(super) fn frames(&mut self) -> bool {
        let Some(member) = self.member else {
            return false;
        };
        if !self.options.multi_frame || self.at < self.planned {
            return false;
        }
        let limit = self.options.max_output.unwrap_or(u64::MAX);
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let room = self.out.len().min(limit).saturating_sub(self.len);
        let (jobs, end) = plan(self.input, self.at, self.options, room);
        // Whatever comes of it, no frame is looked at here again.
        self.planned = end;
        let size = jobs.last().map_or(0, |job| job.len);
        let threads = (member.crew.threads)
            .min(size / PER_THREAD)
            .min((end - self.at) / INPUT_PER_THREAD);
        let busy = threads.min(jobs.len());
        if busy < 2 {
            return false;
        }

        let (input, at, dcz) = (self.input, self.at, self.dcz);
        let options = DecodeOptions {
            // The jobs stay within it.
            max_output: None,
            ..*self.options
        };
        let crew = Crew::new(threads, busy, size);
        let queue = Mutex::new(Queue {
            jobs: &jobs,
            next: 0,
            rest: &mut self.out[self.len..][..size],
        });
        on_threads(busy, || {
            let member = Member::new(&crew);
            let mut decoder = OneShot::new(input, <&mut [u8]>::default(), &options, None);
            decoder.dcz = dcz;
            decoder.member = Some(&member);
            let take = || lock(&queue).take();
            while let Some((number, out)) = take() {
                decoder.input = &input[..jobs[number].at];
                decoder.at = number.checked_sub(1).map_or(at, |last| jobs[last].at);
                (decoder.out, decoder.len) = (out, 0);
                member.start(number);
                if decoder.part().is_err() {
                    crew.fail(number);
                    lock(&queue).stop();
                }
            }
            crew.give(1);
        });
        // The threads took the jobs in order, so all before this one are done.
        let done = crew.end().min(jobs.len());
        if done < jobs.len() {
            // The next frames have an error, which ends the call.
            self.planned = usize::MAX;
        }
        let Some(last) = done.checked_sub(1).map(|last| jobs[last]) else {
            return false;
        };
        self.at = last.at;
        self.len += last.len;
        // A successful parallel batch always has nonempty output.
        self.data_frame |= last.len > 0;
        true
    }
}

impl OneShot<'_, &mut [u8]> {
    /// Decodes all frames that are left.
    fn part(&mut self) -> Result<(), DecodeError> {
        while self.at < self.input.len() {
            self.frame()?;
        }
        if let Some(member) = self.member {
            member.note(self.len);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU64;

    use super::*;
    use crate::zstd::decode::crew::tests::sample;
    use crate::zstd::{EncodeOptions, Encoder, Level, compress, compress_with};

    const SKIPPABLE: &[u8] = b"\x50\x2A\x4D\x18\x03\0\0\0abc";
    /// One with a raw block of 5 bytes, which does not say so.
    const UNKNOWN: &[u8] = b"\x28\xB5\x2F\xFD\x00\x00\x29\x00\x00hello";
    /// One that says so, but needs the dictionary 7.
    const DICTIONARY: &[u8] = b"\x28\xB5\x2F\xFD\x21\x07\x05\x29\x00\x00hello";

    fn zeros(len: usize) -> Vec<u8> {
        compress(&alloc::vec![0; len], Level::FASTEST)
    }

    /// The jobs for `frames`, as the numbers of the frames that end them and
    /// what they decode to. Then the number of frames that are looked at.
    fn jobs(frames: &[&[u8]], room: usize) -> (Vec<(usize, usize)>, usize) {
        let mut ends = Vec::from([0]);
        for frame in frames {
            ends.push(ends[ends.len() - 1] + frame.len());
        }
        let number = |at| ends.iter().position(|end| *end == at).unwrap();
        // The start is not that of the input.
        let input = [b"abc", &frames.concat()[..]].concat();
        let options = DecodeOptions {
            max_window: 1 << 20,
            ..DecodeOptions::default()
        };
        let (jobs, end) = plan(&input, 3, &options, room);
        let jobs = jobs.iter().map(|job| (number(job.at - 3), job.len));
        (jobs.collect(), number(end - 3))
    }

    #[test]
    fn frames_go_together_up_to_the_size_of_a_job() {
        let any = usize::MAX;
        let (large, half) = (&zeros(JOB)[..], &zeros(JOB / 2)[..]);
        let empty = &zeros(0)[..];
        assert_eq!(jobs(&[], any), ([].into(), 0));
        assert_eq!(jobs(&[large, large], any).0, [(1, JOB), (2, 2 * JOB)]);
        let (ends, count) = jobs(&[half, SKIPPABLE, half, empty, half, large, half], any);
        assert_eq!(ends, [(3, JOB), (6, 5 * JOB / 2), (7, 3 * JOB)]);
        assert_eq!(count, 7);
        // What has no output goes with the last frame that has some.
        let (ends, count) = jobs(&[SKIPPABLE, large, SKIPPABLE, empty], any);
        assert_eq!((ends, count), ([(4, JOB)].into(), 4));
        assert_eq!(jobs(&[empty, SKIPPABLE], any), ([].into(), 2));
        // A lot of input ends a job as well.
        let mut long = b"\x50\x2A\x4D\x18".to_vec();
        long.extend((JOB as u32).to_le_bytes());
        long.resize(long.len() + JOB, 0);
        let (ends, count) = jobs(&[half, &long, half, SKIPPABLE], any);
        assert_eq!((ends, count), ([(2, JOB / 2), (4, JOB)].into(), 4));
    }

    #[test]
    fn frames_that_have_to_wait() {
        let any = usize::MAX;
        let large = &zeros(JOB)[..];
        let first = |frame: &[u8]| {
            let (jobs, count) = jobs(&[large, large, frame, large], any);
            assert_eq!(jobs, [(1, JOB), (2, 2 * JOB)]);
            assert_eq!(count, 2);
        };
        first(UNKNOWN);
        first(DICTIONARY);
        first(b"\x50\x2A\x4D\x18\xFF\xFF\xFF\xFF");
        first(b"no frame");
        // The window is larger than it may be.
        first(&zeros((1 << 20) + 1).as_slice()[..4]);
        let mut wide = b"\x28\xB5\x2F\xFD\x80\x58".to_vec();
        wide.extend(b"\x05\x00\x00\x00\x29\x00\x00hello");
        first(&wide);
        wide[5] = 0x50;
        assert_eq!(jobs(&[large, large, &wide], any).1, 3);
        // The blocks cannot decode to so much, or the last one is missing.
        first(b"\x28\xB5\x2F\xFD\x20\x06\x29\x00\x00hello");
        first(b"\x28\xB5\x2F\xFD\x20\x05\x28\x00\x00hello");
        // The output has room for one, or for two.
        for (room, count) in [(0, 0), (JOB - 1, 0), (JOB, 1), (2 * JOB, 2), (3 * JOB, 3)] {
            assert_eq!(jobs(&[large; 3], room).1, count);
            assert_eq!(jobs(&[large; 3], room).0.len(), count);
        }
    }

    /// The decoder of a call after its first step, and whether that decoded
    /// several frames at the same time.
    fn first_step(input: &[u8], options: &DecodeOptions, threads: usize) -> (usize, Vec<u8>, bool) {
        let crew = Crew::new(threads, 1, 0);
        let member = Member::new(&crew);
        let mut decoder = OneShot::new(input, Vec::new(), options, None);
        decoder.out = alloc::vec![0; 5_000_000];
        decoder.member = Some(&member);
        let some = decoder.frames();
        decoder.out.truncate(decoder.len);
        (decoder.at, decoder.out, some)
    }

    #[test]
    fn frames_at_the_same_time() {
        let data = sample(2_000_000);
        let options = DecodeOptions::default();
        // One that says that it has a byte more than it does.
        let mut bad = compress(&data[..400_000], Level::FASTEST);
        bad[5] ^= 1;
        // The last frame ends one byte after the limit. So it is left out,
        // and then there may be only one.
        for (size, limited) in [(10_000, 1_990_000), (300_000, 1_800_000), (1_100_000, 0)] {
            let encode = EncodeOptions {
                frame_size: NonZeroU64::new(size),
                ..Level::FASTEST.into()
            };
            let frames = compress_with(&data, &encode);
            for threads in [2, 3, 9] {
                let (at, out, some) = first_step(&frames, &options, threads);
                assert!(some && at == frames.len() && out == data);
            }
            assert!(!first_step(&frames, &options, 1).2);
            let one = DecodeOptions {
                multi_frame: false,
                ..options
            };
            assert!(!first_step(&frames, &one, 3).2);
            let limit = DecodeOptions {
                max_output: Some(1_999_999),
                ..options
            };
            let (at, out, some) = first_step(&frames, &limit, 3);
            assert_eq!((out.len(), some), (limited, limited > 0));
            assert!(at < frames.len() && data.starts_with(&out));
            // All frames before the bad one are done, but for some that are
            // in the same job.
            let more = [&frames[..], &bad, &frames].concat();
            for threads in [2, 3, 9] {
                let (at, out, some) = first_step(&more, &options, threads);
                assert!(some && at <= frames.len() && data.starts_with(&out));
                assert!(out.len() + JOB > data.len());
            }
            let more = [&bad[..], &frames].concat();
            assert_eq!(first_step(&more, &options, 3), (0, Vec::new(), false));
        }
    }

    #[test]
    fn no_frame_is_looked_at_twice() {
        let data = sample(400_000);
        let frames = compress(&data, Level::FASTEST).repeat(3);
        let mut bad = compress(&data, Level::FASTEST);
        bad[5] ^= 1;
        let options = DecodeOptions::default();
        let crew = Crew::new(4, 1, 0);
        let member = Member::new(&crew);
        for (last, planned) in [(UNKNOWN, frames.len()), (&bad[..], usize::MAX)] {
            let input = [&frames[..], last, &frames].concat();
            let mut decoder = OneShot::new(&input, Vec::new(), &options, None);
            decoder.out = alloc::vec![0; 5_000_000];
            decoder.member = Some(&member);
            assert!(decoder.frames());
            assert_eq!((decoder.at, decoder.planned), (frames.len(), planned));
            // The next one is known to be for one frame after the other. So
            // are the others up to there.
            assert!(!decoder.frames());
            decoder.at = 0;
            assert!(!decoder.frames());
            decoder.planned = 0;
            assert!(decoder.frames());
        }
    }

    #[test]
    fn a_single_frame_is_not_for_this() {
        let data = sample(600_000);
        let options = DecodeOptions::default();
        let mut frame = Vec::new();
        let mut encoder = Encoder::new(Level::FASTEST);
        encoder.write(&data, &mut frame);
        encoder.finish(&mut frame);
        assert!(!first_step(&frame, &options, 4).2);
        assert!(!first_step(&frame.repeat(3), &options, 4).2);
        let frame = compress(&data, Level::FASTEST);
        assert!(!first_step(&frame, &options, 4).2);
        assert!(!first_step(&[&frame[..], SKIPPABLE].concat(), &options, 4).2);
        assert!(first_step(&frame.repeat(3), &options, 4).2);
    }
}
