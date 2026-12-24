//! The threads of a call, which help each other (feature `std`).
//!
//! If the input has several frames, each thread decodes some of them
//! ([`frames`](super::frames)). That is the fastest way, but the last frames
//! may be fewer than the threads. So a thread that finds no more frames says
//! that it is free. One that is in the middle of a frame looks for free ones
//! after each block, and they decode the rest of the frame together
//! ([`parallel`](super::parallel)). If there is only one frame, all threads
//! do that from its start on.

use core::cell::Cell;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::one_shot::{Current, OneShot, Output, frame_max};
use super::parallel::{Checksum, Front, INPUT_PER_THREAD, Limits, PER_THREAD, Place, Walk, decode};
use crate::deflate::DecodeError;

/// Frames that have more than one in so many of the bytes that are left get
/// their share of the threads rounded up, others rounded down. A thread that
/// helps does less than one with a frame of its own, and it slows the others
/// down. Measured on 16 cores: with 2 frames on 3 threads, or 3 frames on 4 or
/// 5, rounding down takes 9% to 17% more time, as some threads have no work.
/// With 5 to 13 frames on 10 to 30 threads, rounding up takes up to 27% more.
const FEW: usize = 4;

/// Threads for one frame or for some at the same time.
pub(super) struct Crew {
    /// The number of them.
    pub(super) threads: usize,
    /// The number of those that have nothing to do.
    free: AtomicUsize,
    /// How many bytes the frames still decode to. This only helps to share
    /// the free threads, so it need not be exact.
    left: AtomicUsize,
    /// The number of the first job that has gone wrong, or `usize::MAX`.
    failed: AtomicUsize,
}

impl Crew {
    /// `threads` threads for frames that decode to `size` bytes. `busy` of
    /// them have frames to decode.
    pub(super) const fn new(threads: usize, busy: usize, size: usize) -> Self {
        Self {
            threads,
            free: AtomicUsize::new(threads - busy),
            left: AtomicUsize::new(size),
            failed: AtomicUsize::new(usize::MAX),
        }
    }

    /// Notes that `count` more threads have nothing to do.
    pub(super) fn give(&self, count: usize) {
        self.free.fetch_add(count, Ordering::Relaxed);
    }

    /// Notes that the job of number `job` has gone wrong.
    pub(super) fn fail(&self, job: usize) {
        self.failed.fetch_min(job, Ordering::Relaxed);
    }

    /// The number of the first job that has gone wrong, or `usize::MAX`, when
    /// all of them are done.
    pub(super) fn end(self) -> usize {
        let failed = self.failed.into_inner();
        // The system may have refused some of the threads.
        debug_assert!(self.free.into_inner() <= self.threads);
        debug_assert!(failed < usize::MAX || self.left.into_inner() == 0);
        failed
    }

    /// Takes free threads for a frame that `have` threads decode and that has
    /// `left` bytes to go. With them, it has at most its share of all threads,
    /// and no more than `most`.
    fn take(&self, left: usize, have: usize, most: usize) -> usize {
        if most <= have || self.free.load(Ordering::Relaxed) == 0 {
            return 0;
        }
        let all = self.left.load(Ordering::Relaxed).max(left).max(1);
        let parts = self.threads as u128 * left as u128;
        let share = if left > all / FEW {
            parts.div_ceil(all as u128)
        } else {
            parts / all as u128
        };
        let more = most.min(share as usize).saturating_sub(have);
        let relaxed = Ordering::Relaxed;
        let free = (self.free).update(relaxed, relaxed, |free| free.saturating_sub(more));
        more.min(free)
    }
}

/// A thread that decodes frames.
pub(super) struct Member<'a> {
    pub(super) crew: &'a Crew,
    /// The number of its job.
    job: Cell<usize>,
    /// The length of the output of the job that the others know of.
    noted: Cell<usize>,
}

impl<'a> Member<'a> {
    pub(super) const fn new(crew: &'a Crew) -> Self {
        Self {
            crew,
            job: Cell::new(0),
            noted: Cell::new(0),
        }
    }

    /// Starts the job of number `job`.
    pub(super) fn start(&self, job: usize) {
        self.job.set(job);
        self.noted.set(0);
    }

    /// Makes an error if the job is of no use, because one before it has gone
    /// wrong. Nobody looks at that error.
    fn check(&self) -> Result<(), DecodeError> {
        if self.job.get() < self.crew.failed.load(Ordering::Relaxed) {
            Ok(())
        } else {
            Err(DecodeError::Truncated)
        }
    }

    /// Notes that there are `len` bytes of output.
    pub(super) fn note(&self, len: usize) {
        let new = len.saturating_sub(self.noted.get());
        self.noted.set(self.noted.get() + new);
        let relaxed = Ordering::Relaxed;
        (self.crew.left).update(relaxed, relaxed, |left| left.saturating_sub(new));
    }
}

impl<O: Output> OneShot<'_, O> {
    /// Decodes blocks of a frame as long as no other thread is free, and then
    /// goes on together with some, as far as that is possible.
    pub(super) fn with_others(&mut self, current: &mut Current<'_>) -> Result<(), DecodeError> {
        let Some(member) = self.member else {
            return Ok(());
        };
        let extent = frame_max(&self.input[self.at..], &current.frame);
        let size = usize::try_from(extent.size).unwrap_or(usize::MAX);
        if size < 2 * PER_THREAD || extent.len < 2 * INPUT_PER_THREAD {
            return Ok(());
        }
        let end = self.at + extent.len;
        // Takes more threads for the frame, which has `threads`, after `done`
        // bytes of its output. The next block is at `at`.
        let take = |done: usize, at: usize, threads: usize| {
            member.check()?;
            let (left, input) = (size.saturating_sub(done), end.saturating_sub(at));
            let most = (left / PER_THREAD).min(input / INPUT_PER_THREAD);
            Ok(member.crew.take(left, threads, most))
        };
        let mut walk = Walk::new(self.input, self.at, current.frame.block_max());
        while !current.ended {
            let others = take(self.len - current.start, self.at, 1)?;
            if others > 0 {
                return self.on_threads(member, 1 + others, take, walk, current);
            }
            if walk.one().is_none() {
                break;
            }
            self.block(current)?;
            member.note(self.len);
        }
        Ok(())
    }

    /// Decodes the rest of a frame, whose next block is at `walk`, on
    /// `threads` threads, and on more if `take` gets some. This ends before
    /// anything that is not as it should be.
    fn on_threads(
        &mut self,
        member: &Member<'_>,
        mut threads: usize,
        take: impl Fn(usize, usize, usize) -> Result<usize, DecodeError>,
        walk: Walk<'_>,
        current: &mut Current<'_>,
    ) -> Result<(), DecodeError> {
        let start = current.start;
        let done = self.len - start;
        let limits = Limits {
            size: done.saturating_add(current.budget.room(usize::MAX)),
            window: current.history.window,
        };
        let mut front = Front {
            walk,
            place: Place {
                start: done,
                offsets: self.blocks.offsets(),
            },
        };
        let mut checksum = current.frame.checksum.then_some(Checksum {
            hash: current.hash,
            len: current.hashed - start,
        });
        let more = |front: &Front<'_>, threads| {
            let done = front.place.start;
            member.note(start + done);
            take(done, front.walk.at, threads).ok()
        };
        while let Some(needed) = decode(
            &mut front,
            &mut checksum,
            &mut self.out[start..],
            limits,
            &mut threads,
            more,
        ) {
            self.out.grow_to(start + needed, start + front.place.start);
            if self.out.len() < start + needed {
                // There has to be some room after the last blocks. One thread
                // can do without.
                break;
            }
        }
        member.crew.give(threads - 1);
        member.check()?;
        self.at = front.walk.at;
        self.len = start + front.place.start;
        current.budget.take(front.place.start - done)?;
        if let Some(checksum) = checksum {
            current.hash = checksum.hash;
            current.hashed = start + checksum.len;
        }
        current.ended = front.walk.ended;
        if !current.ended {
            self.blocks.start(Some(&front.start()?));
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use alloc::vec::Vec;
    use core::num::NonZeroU64;
    use core::ops::{Deref, DerefMut};

    use super::*;
    use crate::zstd::decode::execute::SLACK;
    use crate::zstd::{DecodeOptions, Encoder, Level};

    /// Copies from anywhere before, with some new bytes between them.
    pub(in crate::zstd::decode) fn sample(len: usize) -> Vec<u8> {
        let mut state = 1_u32;
        let mut below = |n: usize| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 8) as usize % n
        };
        let mut data: Vec<u8> = (0..100).map(|_| below(256) as u8).collect();
        while data.len() < len {
            let count = (4 + below(20)).min(data.len());
            let from = below(data.len() - count + 1);
            data.extend_from_within(from..from + count);
            data.push(below(256) as u8);
        }
        data.truncate(len);
        data
    }

    #[test]
    fn threads_are_shared_by_what_is_left() {
        // One frame gets all of them, but no more than are of use.
        let crew = Crew::new(8, 1, 0);
        assert_eq!(crew.take(1000, 1, 3), 2);
        assert_eq!(crew.take(1000, 3, 100), 5);
        assert_eq!(crew.take(1000, 8, 100), 0);
        crew.give(7);
        assert_eq!(crew.take(0, 1, 0), 0);
        assert_eq!(crew.take(1, 1, 1), 0);
        assert_eq!(crew.take(1, 1, 2), 1);
        // Two frames, one of which has three times as much to go.
        let crew = Crew::new(16, 2, 400);
        assert_eq!(crew.take(300, 1, 100), 11);
        assert_eq!(crew.take(100, 1, 100), 3);
        assert_eq!(crew.take(100, 4, 100), 0);
        // The first one gets more once the other one is done.
        let member = Member::new(&crew);
        member.note(60);
        member.note(100);
        member.note(100);
        assert_eq!(crew.left.load(Ordering::Relaxed), 300);
        crew.give(4);
        assert_eq!(crew.take(300, 12, 100), 4);
        // With few frames, shares are rounded up, so that no thread is idle.
        let crew = Crew::new(4, 3, 300);
        assert_eq!(crew.take(100, 1, 100), 1);
        assert_eq!(crew.take(100, 1, 100), 0);
        // With more frames they are rounded down, as long as none of them has
        // more than a quarter of what is left.
        let crew = Crew::new(7, 4, 400);
        assert_eq!(crew.take(100, 1, 100), 0);
        assert_eq!(crew.take(101, 1, 100), 1);
        Member::new(&crew).note(10);
        assert_eq!(crew.take(100, 1, 100), 1);
        // Nobody gets more than there are.
        assert_eq!(Crew::new(4, 3, 300).take(300, 1, 100), 1);
    }

    #[test]
    fn a_crew_may_be_smaller_than_planned() {
        let crew = Crew::new(3, 3, 0);
        crew.give(1);
        assert_eq!(crew.end(), usize::MAX);
        let crew = Crew::new(3, 3, 1);
        crew.fail(5);
        crew.fail(7);
        assert_eq!(crew.end(), 5);
    }

    /// Output that calls a function whenever something is written to it, with
    /// how often that was so. One block after the other, this is once each.
    struct Watched<'a, F> {
        out: &'a mut [u8],
        writes: usize,
        call: F,
    }

    impl<F> Deref for Watched<'_, F> {
        type Target = [u8];

        fn deref(&self) -> &[u8] {
            self.out
        }
    }

    impl<F: FnMut(usize)> DerefMut for Watched<'_, F> {
        fn deref_mut(&mut self) -> &mut [u8] {
            self.writes += 1;
            (self.call)(self.writes);
            self.out
        }
    }

    impl<F: FnMut(usize)> Output for Watched<'_, F> {
        fn grow_to(&mut self, _: usize, _: usize) {}
    }

    /// Decodes a frame of `data`, whose size is known, as the first job of
    /// `crew`, with `slack` bytes after the output. Returns how often
    /// something is written to the output.
    fn decode_with(
        frame: &[u8],
        data: &[u8],
        slack: usize,
        crew: &Crew,
        call: impl FnMut(usize),
    ) -> Result<usize, DecodeError> {
        let options = DecodeOptions::default();
        let mut out = alloc::vec![0; data.len() + slack];
        let watched = Watched {
            out: &mut out,
            writes: 0,
            call,
        };
        let member = Member::new(crew);
        let mut decoder = OneShot::new(frame, watched, &options, None);
        decoder.member = Some(&member);
        decoder.frame()?;
        assert_eq!((decoder.at, decoder.len), (frame.len(), data.len()));
        let writes = decoder.out.writes;
        assert!(out[..data.len()] == *data);
        Ok(writes)
    }

    /// A frame of `data` that says how long that is.
    fn frame(data: &[u8], checksum: bool) -> Vec<u8> {
        let builder = Encoder::builder().checksum(checksum);
        let size = NonZeroU64::new(data.len() as u64);
        let mut encoder = builder.frame_size(size).build(Level::FASTEST);
        let mut frame = Vec::new();
        encoder.write(data, &mut frame);
        encoder.finish(&mut frame);
        frame
    }

    #[test]
    fn frames_go_on_with_more_threads() {
        // 14 blocks.
        let data = sample(1_800_000);
        // All matches have the same offset, so a block starts with the last
        // one of the block before.
        let mut same = sample(1000);
        while same.len() < data.len() {
            let from = same.len() - 1000;
            same.extend_from_within(from..from + 90);
            same.push((from >> 5) as u8);
        }
        for (data, checksum) in [(&data, false), (&data, true), (&same, false)] {
            let frame = frame(data, checksum);
            // Some threads get free after so many blocks, or are from the
            // start on. Then they write the others together.
            for (blocks, count) in [(0, 3), (1, 1), (2, 6), (5, 2), (9, 4)] {
                let free = if blocks == 0 { count } else { 0 };
                for slack in [SLACK, 0] {
                    let crew = Crew::new(count + 1, count + 1 - free, data.len());
                    let writes = decode_with(&frame, data, slack, &crew, |writes| {
                        if writes == blocks {
                            crew.give(count);
                        }
                    });
                    let writes = writes.unwrap();
                    // Without slack, one thread has to decode the last portion.
                    assert!(slack == 0 || writes == blocks + 1, "{blocks} {count}");
                    assert_eq!(crew.free.load(Ordering::Relaxed), count);
                }
            }
            // What is left then is too little for two threads.
            let crew = Crew::new(4, 4, data.len());
            let writes = decode_with(&frame, data, SLACK, &crew, |writes| {
                if writes == 10 {
                    crew.give(3);
                }
            });
            assert_eq!(writes, Ok(14));
        }
    }

    #[test]
    fn nothing_goes_on_after_an_earlier_error() {
        let data = sample(1_800_000);
        let frame = frame(&data, false);
        // It comes at any time: with one thread, and with several.
        for error in [1, 2, 3, 4] {
            // The other threads may be at the end before this one looks.
            let stops = (0..50).any(|_| {
                let crew = Crew::new(3, 3, data.len());
                let mut last = 0;
                let result = decode_with(&frame, &data, SLACK, &crew, |writes| {
                    last = writes;
                    if writes == 3 {
                        crew.give(2);
                    }
                    if writes == error {
                        crew.fail(0);
                    }
                });
                assert_eq!((result, last), (Err(DecodeError::Truncated), error));
                crew.left.load(Ordering::Relaxed) > 0
            });
            assert!(stops, "{error}");
        }
    }
}
