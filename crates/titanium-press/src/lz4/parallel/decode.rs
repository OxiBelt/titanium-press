//! Decompression on several threads.
//!
//! The length of a block comes before it, so all blocks of a frame are found
//! without decoding them ([`super::scan`]). If they are independent, any
//! thread can decode any of them. A job is some blocks in a row, or some
//! small frames.
//!
//! Where the output of a job starts depends on all blocks before it, which
//! may be shorter than the header allows. In practice only the last one of
//! a frame is. So each job gets its place as if all blocks were full, and a
//! thread decodes right into it. If the guess was right, the output is
//! complete as soon as the last job is. Otherwise the pieces are copied
//! together at the end, by all threads. If the place of a job depends on a
//! length that is not known, such as that of a frame without a content size,
//! all jobs make such pieces from the start.
//!
//! The result is that of the serial decoder, also for damaged input. For
//! that, the state of the serial decoder goes over the input once: the
//! front. Headers, end marks and whatever does not look regular it reads
//! itself. Over a job it jumps: it adds up the length, checks the output
//! limit, takes the error if there is one, and puts the output through the
//! checksum of the content. One thread at a time moves it, as far as the
//! jobs before it are done.

#[cfg(test)]
mod tests;

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::mem;
use core::num::NonZeroUsize;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};

use super::scan::{Item, Job, RATIO, scan};
use crate::deflate::parallel::{lock, on_threads};
use crate::deflate::{DecodeError, HistoryPolicy, Status, Window, WindowTransfer};
use crate::lz4::decode::{Core, RESERVE_CAP, grow, zeroed};
use crate::lz4::{DecodeOptions, decompress};

/// The output of a job, unless its blocks are longer.
const JOB_ROOM: usize = if cfg!(fuzzing) { 1 << 12 } else { 1 << 20 };
/// So many threads for each [`JOB_ROOM`] more in a job.
const THREADS_PER_ROOM: usize = 64;
/// The jobs for each thread that longer jobs must leave, so that the threads
/// come to the end at about the same time.
const JOBS_PER_THREAD: usize = 4;
/// The bytes that a thread copies at a time to join the pieces.
const COPY: usize = 1 << 20;

/// Decodes `input` like [`decompress`], on up to `threads` threads at the
/// same time.
///
/// The output or the error is the same for any number of threads. The
/// threads live only as long as the call.
///
/// How much faster it gets depends on the stream. Independent blocks can be
/// decoded at the same time, and so can whole frames. With blocks of 4 MiB,
/// it takes that much data for each thread. Frames of linked blocks are
/// decoded on one thread. If a frame has a checksum of its content, that has
/// to be computed from the first byte to the last. One thread does it while
/// the others decode, but no number of threads makes it faster.
///
/// If the lengths in the frames do not tell where the output of a thread
/// belongs, it is copied there at the end. So the call can hold the output
/// twice for a while. [`DecodeOptions::max_output`] limits both. If it leaves
/// too little room for blocks that may be longer than they are, they are
/// decoded on one thread.
///
/// The allocator of the system may set aside address space for each thread,
/// such as 64 MiB with glibc. If the process may use only little of it, a
/// call on many threads can run out where [`decompress`] does not.
///
/// # Errors
///
/// Those of [`decompress`].
///
/// ```
/// use std::thread::available_parallelism;
/// use titanium_press::lz4::{compress, decompress_parallel};
///
/// let data = b"hello, world".repeat(1_000_000);
/// let stream = compress(&data, &Default::default());
/// let threads = available_parallelism()?;
/// let output = decompress_parallel(&stream, &Default::default(), threads)?;
/// assert!(output == data);
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn decompress_parallel(
    input: &[u8],
    options: &DecodeOptions,
    threads: NonZeroUsize,
) -> Result<Vec<u8>, DecodeError> {
    match threads.get() {
        1 => decompress(input, options),
        threads => decode(input, options, threads, job_room(input.len(), threads)),
    }
}

/// The output of a job if `threads` threads decode `len` bytes. The
/// bookkeeping takes as long for a long job as for a short one. So it keeps
/// the same share of the time for any number of threads.
fn job_room(len: usize, threads: usize) -> usize {
    // The output is hardly ever shorter than the input.
    let enough = len / JOB_ROOM / threads.saturating_mul(JOBS_PER_THREAD);
    JOB_ROOM * enough.clamp(1, 1 + threads / THREADS_PER_ROOM)
}

/// [`decompress_parallel`] with jobs of at least `job_room` bytes of output.
pub(in crate::lz4) fn decode(
    input: &[u8],
    options: &DecodeOptions,
    threads: usize,
    job_room: usize,
) -> Result<Vec<u8>, DecodeError> {
    let items = scan(input, options.multi_frame, job_room);
    let jobs = || items.iter().filter_map(Item::job);
    let limit = options.max_output.map_or(usize::MAX, |limit| {
        usize::try_from(limit).unwrap_or(usize::MAX)
    });
    let threads = threads.min(jobs().count());
    let threads = threads.min(at_a_time(jobs(), limit));
    if threads < 2 {
        return decompress(input, options);
    }
    let most = RESERVE_CAP.max(input.len().saturating_mul(32));
    let mut output = places(jobs(), most, limit, 0);
    let shared = Shared::new(input, &items, &mut output, limit, options.multi_frame);
    on_threads(threads, || shared.work());
    let (pieces, total) = shared.end()?;
    match join(output, pieces, total, threads) {
        Some(output) => Ok(output),
        // One thread needs less memory.
        None => decompress(input, options),
    }
}

/// How many of the jobs can be under way at the same time, on average, before
/// they might exceed the output limit together. The others have to wait then.
/// Those are most of them if the blocks may be far longer than they are and
/// the limit is tight.
fn at_a_time<'a>(jobs: impl Iterator<Item = &'a Job>, limit: usize) -> usize {
    let (mut count, mut most, mut last) = (0u128, 0u128, 0u128);
    for job in jobs {
        count += 1;
        last = job.most as u128;
        most += last;
    }
    // A job may start as long as those before it stay within the limit.
    let limit = limit as u128;
    if most - last <= limit {
        return usize::MAX;
    }
    usize::try_from(count * limit / most).unwrap_or(usize::MAX)
}

/// The memory for the output with a place for every job, up to the `limit`.
/// Empty if that is not possible: one job without a place is enough to have
/// all output copied at the end, wherever it is. The same goes if the places
/// take more than `most` bytes, or if the system does not have that many and
/// `besides` more. Then the lengths are likely to be wrong.
fn places<'a>(
    mut jobs: impl Iterator<Item = &'a Job>,
    most: usize,
    limit: usize,
    besides: usize,
) -> Vec<u8> {
    let room = jobs.try_fold(0usize, |room, job| {
        let room = room.checked_add(job.room)?;
        (job.placed && room <= most).then_some(room)
    });
    let room = room.map_or(0, |room| room.min(limit));
    zeroed(room, besides).unwrap_or_default()
}

/// The one-shot decoders have their history in the output.
fn no_window() -> Window {
    Window::new(0, HistoryPolicy::Eager, WindowTransfer::Compact)
}

/// What the threads share.
struct Shared<'a> {
    input: &'a [u8],
    items: &'a [Item],
    /// The output limit.
    limit: usize,
    queue: Mutex<Queue<'a>>,
    /// For the threads that wait until fewer jobs are under way.
    wake: Condvar,
    /// The jobs that are done and that the front has not reached yet, by
    /// their number among the items.
    done: Mutex<BTreeMap<usize, Done<'a>>>,
    /// No more jobs are needed: there is an error in one, or before one.
    stop: AtomicBool,
    front: Mutex<Front>,
}

/// The jobs that are still to be done.
struct Queue<'a> {
    /// The next item.
    next: usize,
    /// The places of the jobs from there on: where they start in the output,
    /// and all of it from there on.
    at: usize,
    rest: &'a mut [u8],
    /// The output of the jobs that are done, and the most that the ones
    /// under way can add to it.
    made: u64,
    under_way: u64,
}

/// The output of a job, or of the front itself.
enum Piece<'a> {
    /// In its place in the output, which starts there.
    Place(usize, &'a mut [u8]),
    Own(Vec<u8>),
}

impl Piece<'_> {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Place(_, bytes) => bytes,
            Self::Own(bytes) => bytes,
        }
    }
}

/// A job that is done.
struct Done<'a> {
    /// All output, or the output before the error.
    piece: Piece<'a>,
    error: Option<DecodeError>,
    /// The state of its decoder at the end.
    core: Core,
}

/// Ends the work of all threads if it is dropped: one of them panics then,
/// and the others may wait for it.
struct Alarm<'s, 'a>(&'s Shared<'a>);

impl Drop for Alarm<'_, '_> {
    fn drop(&mut self) {
        self.0.stop();
    }
}

impl<'a> Shared<'a> {
    /// The threads have not started yet.
    fn new(
        input: &'a [u8],
        items: &'a [Item],
        output: &'a mut [u8],
        limit: usize,
        multi_frame: bool,
    ) -> Self {
        Self {
            input,
            items,
            limit,
            queue: Mutex::new(Queue {
                next: 0,
                at: 0,
                rest: output,
                made: 0,
                under_way: 0,
            }),
            wake: Condvar::new(),
            done: Mutex::new(BTreeMap::new()),
            stop: AtomicBool::new(false),
            front: Mutex::new(Front {
                core: Core::new(multi_frame),
                window: no_window(),
                next: 0,
                total: 0,
                pieces: Vec::new(),
                error: None,
            }),
        }
    }

    /// What each thread does.
    fn work(&self) {
        let alarm = Alarm(self);
        while let Some((number, job, place)) = self.take() {
            let done = self.run(job, place);
            let made = done.piece.bytes().len();
            if done.error.is_some() {
                self.stop();
            }
            lock(&self.done).insert(number, done);
            let mut queue = lock(&self.queue);
            queue.under_way -= job.most as u64;
            queue.made += made as u64;
            drop(queue);
            self.wake.notify_all();
            self.move_front();
        }
        mem::forget(alarm);
    }

    /// Lets no thread start another job.
    fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        // A thread that has not seen it waits by now.
        drop(lock(&self.queue));
        self.wake.notify_all();
    }

    /// Takes the next job, with its number and its place. All jobs before it
    /// have been taken, so an error or too much output in the ones that are
    /// done means that no other is needed.
    fn take(&self) -> Option<(usize, &'a Job, Option<Piece<'a>>)> {
        let mut queue = lock(&self.queue);
        loop {
            if self.stop.load(Ordering::Relaxed) || queue.made > self.limit as u64 {
                return None;
            }
            // If those under way might exceed the limit, one more would take
            // memory for output that may not be needed.
            if queue.made + queue.under_way <= self.limit as u64 {
                break;
            }
            let woken = self.wake.wait(queue);
            queue = woken.unwrap_or_else(PoisonError::into_inner);
        }
        loop {
            let number = queue.next;
            let item = self.items.get(number)?;
            queue.next += 1;
            let Some(job) = item.job() else { continue };
            queue.under_way += job.most as u64;
            // The place at the end of the output may be too short.
            let len = if job.placed {
                job.room.min(queue.rest.len())
            } else {
                0
            };
            let (place, rest) = mem::take(&mut queue.rest).split_at_mut(len);
            queue.rest = rest;
            let place = (len > 0).then_some(Piece::Place(queue.at, place));
            queue.at += len;
            return Some((number, job, place));
        }
    }

    /// Does a job, in its place if it has one and needs no more. If it gives
    /// more than the output limit, the result is one byte more than that.
    fn run(&self, job: &Job, place: Option<Piece<'a>>) -> Done<'a> {
        let input = &self.input[..job.range.end];
        let window = no_window();
        let start = match job.frame {
            Some(header) => Core::in_frame(header),
            None => Core::between_frames(job.range.start == 0),
        };
        if let Some(Piece::Place(at, bytes)) = place {
            let mut core = start.clone();
            let (mut ip, mut op) = (job.range.start, 0);
            let result = core.run(input, &mut ip, bytes, &mut op, &window);
            if result != Ok(Status::NeedsOutput) {
                return Done {
                    piece: Piece::Place(at, &mut bytes[..op]),
                    error: result.err(),
                    core,
                };
            }
        }
        let mut core = start;
        let most = self.limit.saturating_add(1);
        let room = job.room.min(job.range.len().saturating_mul(RATIO));
        let mut bytes = vec![0; room.min(most)];
        let (mut ip, mut op) = (job.range.start, 0);
        let error = loop {
            match core.run(input, &mut ip, &mut bytes, &mut op, &window) {
                // The front ends with an error here, or before.
                Ok(Status::NeedsOutput) if op == most => break None,
                Ok(Status::NeedsOutput) => grow(&mut bytes, None, 0, most),
                result => break result.err(),
            }
        };
        bytes.truncate(op);
        bytes.shrink_to_fit();
        Done {
            piece: Piece::Own(bytes),
            error,
            core,
        }
    }

    /// Moves the front on, unless another thread does.
    fn move_front(&self) {
        while let Ok(mut front) = self.front.try_lock() {
            if front.advance(self).is_err() {
                self.stop();
                return;
            }
            // Jobs that got done in the meantime found the front locked.
            let next = front.next;
            drop(front);
            if !lock(&self.done).contains_key(&next) {
                return;
            }
        }
    }

    /// Moves the front to the end. Returns the pieces of the output and
    /// their length.
    fn end(&self) -> Result<(Vec<Kept>, usize), DecodeError> {
        let mut front = lock(&self.front);
        while let Some(job) = front.advance(self)? {
            // The threads leave out no job before an error or before the
            // limit, so this only makes sure that the result does not depend
            // on that.
            let done = self.run(job, None);
            lock(&self.done).insert(front.next, done);
        }
        Ok((mem::take(&mut front.pieces), front.total))
    }
}

/// A piece of the output without the borrow of its place.
enum Kept {
    Place(Range<usize>),
    Own(Vec<u8>),
}

/// The state of the serial decoder between two items.
struct Front {
    core: Core,
    window: Window,
    /// The next item.
    next: usize,
    /// The length of the output so far, and the pieces that it consists of.
    total: usize,
    pieces: Vec<Kept>,
    /// The error that it ended with.
    error: Option<DecodeError>,
}

impl Front {
    /// Goes on until the input ends, which returns `None`, or up to a job
    /// that is not done yet. An error is returned again by later calls.
    fn advance<'a>(&mut self, shared: &Shared<'a>) -> Result<Option<&'a Job>, DecodeError> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let result = self.pass_items(shared);
        self.error = result.as_ref().err().cloned();
        result
    }

    fn pass_items<'a>(&mut self, shared: &Shared<'a>) -> Result<Option<&'a Job>, DecodeError> {
        while let Some(item) = shared.items.get(self.next) {
            match item {
                Item::Front(range) => self.decode(shared, range)?,
                Item::Job(job) => {
                    let Some(done) = lock(&shared.done).remove(&self.next) else {
                        return Ok(Some(job));
                    };
                    self.jump(shared.limit, job, done)?;
                }
            }
            self.next += 1;
        }
        let mut end = shared.input.len();
        match self
            .core
            .run(shared.input, &mut end, &mut [], &mut 0, &self.window)?
        {
            Status::Done => Ok(None),
            _ => Err(DecodeError::Truncated),
        }
    }

    /// Decodes a part of the input like the serial decoder.
    fn decode(&mut self, shared: &Shared<'_>, range: &Range<usize>) -> Result<(), DecodeError> {
        let input = &shared.input[..range.end];
        let limit = shared.limit - self.total;
        let mut out = Vec::new();
        let (mut ip, mut op) = (range.start, 0);
        loop {
            match self
                .core
                .run(input, &mut ip, &mut out, &mut op, &self.window)?
            {
                Status::NeedsOutput if op == limit => return Err(DecodeError::OutputLimit),
                Status::NeedsOutput => grow(&mut out, self.core.content_size(), range.len(), limit),
                _ if ip < range.end => return Err(DecodeError::TrailingData),
                _ => break,
            }
        }
        if op > 0 {
            out.truncate(op);
            self.total += op;
            self.pieces.push(Kept::Own(out));
        }
        Ok(())
    }

    /// Goes on after a job.
    fn jump(&mut self, limit: usize, job: &Job, done: Done<'_>) -> Result<(), DecodeError> {
        let bytes = done.piece.bytes();
        if bytes.len() > limit - self.total {
            return Err(DecodeError::OutputLimit);
        }
        if let Some(error) = done.error {
            return Err(error);
        }
        self.total += bytes.len();
        if job.frame.is_some() {
            self.core.jump(bytes);
        } else {
            self.core.follow(done.core);
        }
        match done.piece {
            Piece::Place(at, bytes) => self.pieces.push(Kept::Place(at..at + bytes.len())),
            Piece::Own(bytes) if bytes.is_empty() => {}
            Piece::Own(bytes) => self.pieces.push(Kept::Own(bytes)),
        }
        Ok(())
    }
}

/// Puts the pieces of the output together, `total` bytes. Nothing is to be
/// done if all are in `output` without a gap. Returns `None` if there is no
/// memory for a copy.
fn join(mut output: Vec<u8>, pieces: Vec<Kept>, total: usize, threads: usize) -> Option<Vec<u8>> {
    let mut end = 0;
    let in_place = |piece: &Kept| match piece {
        Kept::Place(range) if range.start == end => {
            end = range.end;
            true
        }
        _ => false,
    };
    if pieces.iter().all(in_place) {
        output.truncate(total);
        output.shrink_to_fit();
        return Some(output);
    }
    let mut all = zeroed(total, 0)?;
    let mut rest = &mut all[..];
    let mut copies = Vec::new();
    for piece in &pieces {
        let bytes = match piece {
            Kept::Place(range) => &output[range.clone()],
            Kept::Own(bytes) => bytes,
        };
        for bytes in bytes.chunks(COPY) {
            let (place, later) = mem::take(&mut rest).split_at_mut(bytes.len());
            copies.push((place, bytes));
            rest = later;
        }
    }
    let copies = Mutex::new(copies);
    on_threads(threads, || {
        loop {
            let copy = lock(&copies).pop();
            let Some((place, bytes)) = copy else { break };
            place.copy_from_slice(bytes);
        }
    });
    Some(all)
}
