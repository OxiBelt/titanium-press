//! Compression on several threads.
//!
//! What the serial encoder writes for a segment depends on the segment, on
//! its place and on the window in front of it, but not on what it wrote for
//! others, and it ends at a byte boundary ([`Coder`]). So the threads write
//! the segments at the same time, and the output is that of the serial
//! encoder.
//!
//! A thread that goes on behind its last segment has the window in its
//! tables. Anywhere else it first has to enter the window, which can take as
//! long as a segment. So a thread gets some segments in a row, a run. When
//! no run is left, it takes over half of what another thread has not begun
//! yet ([`Queue`]).
//!
//! The place of an output is known once all segments in front of it are done
//! ([`Places`]). Each thread copies its own outputs there, outside the lock:
//! after each segment those whose places are known by then, and the others
//! when it has no more segments. So there is no step at the end in which one
//! thread joins the output.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::mem::{forget, take};
use core::num::NonZeroUsize;
use core::ops::Range;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};

use super::segment::{Coder, Layout, SEGMENT_OVERHEAD};
use super::{Level, compress_with};
use crate::brotli::marker::Marker;
use crate::deflate::parallel::{lock, on_threads};
use crate::dictionary::PreparedDictionary;

/// Compresses `input` into a Brotli stream on up to `threads` threads, one
/// of which is the calling one.
///
/// The stream is the same as that of [`compress`](super::compress) for any
/// number of threads. More threads than processors save no more time. Input
/// of up to 1 MiB takes the time of one thread. Each thread needs tables of
/// its own, as large as those of an [`Encoder`](super::Encoder). What it has
/// written waits in memory for all that comes in front of it. That is mostly
/// the output of at most one [stripe](super::Encoder#stripes) for each
/// thread, and never more than the stream.
///
/// ```
/// use std::thread::available_parallelism;
/// use titanium_press::brotli::{Level, compress, compress_parallel};
///
/// let input = b"hello, hello ".repeat(200_000);
/// let threads = available_parallelism()?;
/// let stream = compress_parallel(&input, Level::FASTEST, threads);
/// assert!(stream == compress(&input, Level::FASTEST));
/// # Ok::<(), std::io::Error>(())
/// ```
#[must_use]
pub fn compress_parallel(input: &[u8], level: Level, threads: NonZeroUsize) -> Vec<u8> {
    let layout = Layout::new(level);
    if threads.get() == 1 || input.len() <= layout.segment {
        return compress_with(Coder::new(level), input);
    }
    let segments = input.len().div_ceil(layout.segment);
    let queue = Queue::new(
        segments,
        threads.get(),
        longest_run(&layout),
        takes_last(level),
    );
    compress_queue(input, level, layout, queue)
}

/// Append the shared Brotli stream to the dcb header. Marker lengths
/// count from the beginning of the Brotli stream, excluding that header.
pub(crate) fn compress_prefixed(
    input: &[u8],
    level: Level,
    dictionary: &PreparedDictionary,
    threads: NonZeroUsize,
    output: &mut Vec<u8>,
) {
    let layout = Layout::for_dcb(level);
    let coder = || Coder::with_layout(level, layout);
    if threads.get() == 1 || input.len() <= layout.segment {
        let mut coder = coder();
        coder.start(Some(input.len()), output);
        if input.is_empty() {
            coder.finish(input, 0, output);
        } else {
            coder.segments(input, 0..input.len(), output, Some(dictionary));
        }
        return;
    }
    let segments = input.len().div_ceil(layout.segment);
    let queue = Queue::new(
        segments,
        threads.get(),
        longest_run(&layout),
        takes_last(level),
    );
    let start = output.len();
    output.resize(start + input.len() + segments * SEGMENT_OVERHEAD, 0);
    let len = share(&mut output[start..], queue, || {
        writer_with(input, coder(), Some(dictionary))
    });
    output.truncate(start + len);
}

/// The most segments of a run: those of a stripe, since no window has to be
/// entered at its start. But the output of a run waits for that of the runs
/// in front of it. So a run is at most 16 windows long, which is less at
/// levels 0 and 1: to enter a window for each of these takes hardly any time.
pub(super) fn longest_run(layout: &Layout) -> usize {
    let len = layout.stripe.min(16 * layout.window());
    len.div_ceil(layout.segment)
}

/// Whether a thread takes over even the only segment that another one has
/// left. The other one would begin it after half the time for a segment, on
/// average. The thread first has to enter the window: that takes at most a
/// third of the time for a segment, but 0.4 to 1.4 times that time at levels
/// 6, 10 and 11.
pub(super) const fn takes_last(level: Level) -> bool {
    !matches!(level.get(), 6 | 10 | 11)
}

/// The segments that no thread has begun yet, and who gets them.
#[derive(Debug)]
pub(super) struct Queue {
    segments: usize,
    /// The most segments of a run.
    longest: usize,
    /// Whether a thread takes over even the only segment that another one
    /// has left.
    takes_last: bool,
    /// The number of runs that threads have got.
    runs: usize,
    /// For each thread, what is left of its run.
    left: Vec<Range<usize>>,
}

impl Queue {
    pub(super) fn new(segments: usize, threads: usize, longest: usize, takes_last: bool) -> Self {
        Self {
            segments,
            longest,
            takes_last,
            runs: 0,
            left: vec![0..0; threads.min(segments)],
        }
    }

    /// The segment that `thread` compresses next, if possible the one behind
    /// its last one. `None` if the others do the rest. Each run is for the
    /// thread that comes first, so it does not matter if some never come.
    pub(super) fn next(&mut self, thread: usize) -> Option<usize> {
        if self.left[thread].is_empty() {
            self.left[thread] = self.run().or_else(|| self.half())?;
        }
        self.left[thread].next()
    }

    /// The first run that no thread has got.
    fn run(&mut self) -> Option<Range<usize>> {
        let run = self.start(self.runs)..self.start(self.runs + 1);
        if run.is_empty() {
            return None;
        }
        self.runs += 1;
        Some(run)
    }

    /// Where a run starts. There is one for each thread, all of about the same
    /// length, or more of them if they would get too long.
    fn start(&self, run: usize) -> usize {
        let even = run * self.segments / self.left.len();
        even.min(run * self.longest).min(self.segments)
    }

    /// The second half of what the thread with the most segments has left.
    fn half(&mut self) -> Option<Range<usize>> {
        let left = self.left.iter_mut().max_by_key(|left| left.len())?;
        let half = (left.len() + usize::from(self.takes_last)) / 2;
        let end = left.end;
        left.end -= half;
        (half > 0).then_some(left.end..end)
    }
}

/// The output of a segment.
pub(super) struct Piece {
    pub(super) bytes: Vec<u8>,
    /// Where the marker behind a stripe ends, if the segment ends one.
    pub(super) marker: Option<usize>,
}

/// A piece and its place in the output, to be copied there.
type Settled<'a> = (&'a mut [u8], Vec<u8>);

/// The output, in which every piece gets the place behind the one before.
pub(super) struct Places<'a> {
    /// The segment whose piece gets the next place.
    next: usize,
    /// The output from that place on.
    pub(super) rest: &'a mut [u8],
    /// The pieces of later segments that are already done, with the threads
    /// that wrote them.
    waiting: BTreeMap<usize, (usize, Piece)>,
    /// The bytes since the start of the stripe that the next segment is in,
    /// or starts.
    stripe: usize,
    /// For each thread, those of its pieces whose places are known.
    pub(super) settled: Vec<Vec<Settled<'a>>>,
}

impl<'a> Places<'a> {
    pub(super) fn new(output: &'a mut [u8], threads: usize) -> Self {
        Self {
            next: 0,
            rest: output,
            waiting: BTreeMap::new(),
            stripe: 0,
            settled: (0..threads).map(|_| Vec::new()).collect(),
        }
    }

    /// Takes note of the piece of a segment that `thread` has written, and
    /// settles all places that are known now. Returns whether other threads
    /// have pieces among them.
    pub(super) fn settle(&mut self, thread: usize, segment: usize, piece: Piece) -> bool {
        self.waiting.insert(segment, (thread, piece));
        let mut others = false;
        while let Some((owner, piece)) = self.waiting.remove(&self.next) {
            let Piece { mut bytes, marker } = piece;
            self.next += 1;
            if let Some(end) = marker {
                // The coder did not count the segments in front of it.
                Marker::lengthen_stripe(&mut bytes[..end], self.stripe);
                self.stripe = 0;
            } else {
                self.stripe += bytes.len();
            }
            let (place, rest) = take(&mut self.rest).split_at_mut(bytes.len());
            self.rest = rest;
            self.settled[owner].push((place, bytes));
            others |= owner != thread;
        }
        others
    }
}

/// What the threads share.
struct Shared<'a> {
    state: Mutex<State<'a>>,
    /// Wakes the threads that wait for places.
    changed: Condvar,
}

struct State<'a> {
    queue: Queue,
    places: Places<'a>,
    /// Whether a thread has panicked. Then some places never get known.
    failed: bool,
}

impl<'a> Shared<'a> {
    /// The segment that `thread` compresses next. `None` if there is none for
    /// it, or if another thread has panicked.
    fn next(&self, thread: usize) -> Option<usize> {
        let mut state = lock(&self.state);
        if state.failed {
            return None;
        }
        state.queue.next(thread)
    }

    /// Takes note of a piece that `thread` has written. Returns those of its
    /// pieces whose places are known now.
    fn settle(&self, thread: usize, segment: usize, piece: Piece) -> Vec<Settled<'a>> {
        let mut state = lock(&self.state);
        let others = state.places.settle(thread, segment, piece);
        let own = take(&mut state.places.settled[thread]);
        drop(state);
        if others {
            self.changed.notify_all();
        }
        own
    }

    /// Waits until more places are known for pieces of `thread`, and returns
    /// these. `None` if another thread has panicked.
    fn wait(&self, thread: usize) -> Option<Vec<Settled<'a>>> {
        let is_early =
            |state: &mut State<'_>| !state.failed && state.places.settled[thread].is_empty();
        let state = self.changed.wait_while(lock(&self.state), is_early);
        let mut state = state.unwrap_or_else(PoisonError::into_inner);
        (!state.failed).then(|| take(&mut state.places.settled[thread]))
    }
}

/// Keeps the others from waiting for a thread that panics, which drops this.
/// A thread that gets to its end forgets it.
struct Alarm<'a, 'b>(&'a Shared<'b>);

impl Drop for Alarm<'_, '_> {
    fn drop(&mut self) {
        lock(&self.0.state).failed = true;
        self.0.changed.notify_all();
    }
}

/// Joins the pieces of all segments of `queue` at the start of `output` and
/// returns their length. For each thread, `worker` makes the function that
/// writes the piece of a segment into an empty vector.
pub(super) fn share<W: FnMut(usize, Vec<u8>) -> Piece>(
    output: &mut [u8],
    queue: Queue,
    worker: impl Fn() -> W + Sync,
) -> usize {
    let room = output.len();
    let threads = queue.left.len();
    let shared = Shared {
        state: Mutex::new(State {
            queue,
            places: Places::new(output, threads),
            failed: false,
        }),
        changed: Condvar::new(),
    };
    let number = AtomicUsize::new(0);
    on_threads(threads, || {
        let alarm = Alarm(&shared);
        let thread = number.fetch_add(1, Ordering::Relaxed);
        let mut write = worker();
        let mut buffers = Vec::new();
        // The number of pieces of this thread that are not at their places.
        let mut waiting = 0;
        while let Some(segment) = shared.next(thread) {
            let piece = write(segment, buffers.pop().unwrap_or_default());
            waiting += 1;
            for (place, mut bytes) in shared.settle(thread, segment, piece) {
                place.copy_from_slice(&bytes);
                bytes.clear();
                buffers.push(bytes);
                waiting -= 1;
            }
        }
        // The tables are not needed any more.
        drop((write, buffers));
        while waiting > 0
            && let Some(settled) = shared.wait(thread)
        {
            waiting -= settled.len();
            for (place, bytes) in settled {
                place.copy_from_slice(&bytes);
            }
        }
        forget(alarm);
    });
    let left = lock(&shared.state).places.rest.len();
    room - left
}

/// Compresses the segments of `input` as `queue` shares them out.
pub(super) fn compress_queue(input: &[u8], level: Level, layout: Layout, queue: Queue) -> Vec<u8> {
    // The part of it that stays empty is never touched, so it takes no
    // memory where the system hands out zeroed pages on demand.
    let mut output = vec![0; input.len() + queue.segments * SEGMENT_OVERHEAD];
    let len = share(&mut output, queue, || writer(input, level, layout));
    output.truncate(len);
    output
}

/// A function that writes the pieces of segments of `input`, in any order.
pub(super) fn writer(
    input: &[u8],
    level: Level,
    layout: Layout,
) -> impl FnMut(usize, Vec<u8>) -> Piece {
    writer_with(input, Coder::with_layout(level, layout), None)
}

fn writer_with(
    input: &[u8],
    mut coder: Coder,
    prefix: Option<&PreparedDictionary>,
) -> impl FnMut(usize, Vec<u8>) -> Piece {
    let layout = *coder.layout();
    // Where the last segment ended.
    let mut end = 0;
    move |segment, mut bytes| {
        let start = segment * layout.segment;
        coder.go_to(start, end);
        end = input.len().min(start + layout.segment);
        if start == 0 {
            coder.start(Some(input.len()), &mut bytes);
        }
        coder.segments(input, start..end, &mut bytes, prefix);
        let marker = if end == input.len() {
            // Behind the marker is the end of the stream, in one byte.
            (end > layout.stripe).then(|| bytes.len() - 1)
        } else {
            end.is_multiple_of(layout.stripe).then_some(bytes.len())
        };
        Piece { bytes, marker }
    }
}
