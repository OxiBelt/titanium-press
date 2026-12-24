//! Decompression on several threads.
//!
//! The input is cut into parts. A thread takes a part and looks for the
//! first sync marker in it, the bytes `00 00 FF FF` at the end of an empty
//! stored block, which an encoder writes when it flushes. From there it
//! decodes without knowing the window ([`Planes`]), up to the first marker
//! after its part, where another thread starts. The output is a
//! [`Chain`](state::Chain) of [`Run`]s of a bounded length. All of them
//! refer to the window before the first one.
//!
//! The [`Front`] is the serial decoder: all output before it is certain.
//! Where a chain starts at the front, the front moves over its runs at
//! once. Then their output is filled in, at the same time as that of
//! others ([`Job`]), if possible by the thread that decoded it, because
//! the planes may still be in its cache. All that the front has to find
//! out is the window after the chain, with a lookup for each of its 32 KiB.
//! Where no chain starts, the front decodes as usual until it comes to a
//! marker in another part. It also takes over a chain that no thread goes
//! on with, because it is faster with the window.
//!
//! So a run counts only if the serial decoder gets to its start. The four
//! bytes may well stand elsewhere, for instance in the data of a stored
//! block, or a run may end in an error or have too much output: then the
//! front decodes that part itself, with the output, the errors and the
//! limits of the serial decoder. What the threads find out ahead of the
//! front only saves time. With a core for each thread, no input can make it
//! slow down the front much instead: that waits for a thread only if this
//! decodes the very output that comes next, or looks for the marker where a
//! chain starts. Nor can it take much memory: besides runs that wait to be
//! filled in, only the end of the chain that the front is in keeps its
//! planes, and there is a limit for the runs ([`Plan`]).
//!
//! Any thread moves the front, but one at a time. That takes 10 to 40 us
//! for a chain and far less for a run in it, whatever their length. So the
//! threads wait for each other only if parts and runs are too short for
//! their number. Both are therefore longer for very many threads. They are
//! as short as possible for the others: what the threads decode ahead of
//! the front should fit in the cache.

use alloc::borrow::Cow;
use alloc::collections::BTreeSet;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::mem;
use core::num::NonZeroUsize;
use core::ops::Range;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use front::{Front, Next, Place};
pub(crate) use plan::zeroed;
use plan::{HEAD, MIN_INPUT, PIECE, Plan, guess_size};
use state::{Ahead, Job, Piece, Run, Scratch, Shared, Source, Tail, Task};

use super::{lock, on_threads};
use crate::checksum::Check;
use crate::deflate::fast::OUT_MARGIN;
use crate::deflate::inflate::Core;
use crate::deflate::planes::Planes;
use crate::deflate::{DecodeError, Expect, Midway, inflate_rest};

/// The end of an empty stored block.
const MARKER: [u8; 4] = [0, 0, 0xff, 0xff];
/// The chains that the front has not reached, for each thread, at most.
/// One that nobody could decode takes little memory, but not none.
const CHAINS: usize = 64;
/// The allocations that a thread keeps for its next runs, at most.
const SPARES: usize = 4;
/// A job fills in and checksums this much at a time, so that it stays in
/// the cache in between.
const BLOCK: usize = 1 << 14;

/// Decodes one raw DEFLATE stream from the start of `input` on up to
/// `threads` threads, like [`inflate_append`](super::super::inflate_append)
/// into an empty vector. Returns the output, the input bytes consumed and
/// the checksum of the output.
pub(crate) fn inflate<C: Check>(
    input: &[u8],
    limit: Option<u64>,
    ceiling: usize,
    dict: Option<&[u8]>,
    expect: Expect,
    threads: NonZeroUsize,
) -> Result<(Vec<u8>, usize, C), DecodeError> {
    let mut out = Vec::new();
    let mut rest = Midway::start(ceiling, 0);
    if threads.get() > 1 && input.len() >= MIN_INPUT {
        let limit = limit.map_or(usize::MAX, |l| usize::try_from(l).unwrap_or(usize::MAX));
        let mut front = Front::new(ceiling, dict);
        let (done, head) = front.decode(input, limit, PIECE, |_, _, len| len >= HEAD)?;
        out = head.into_bytes();
        // Without a marker the other threads would find nothing to do.
        if !done && find_marker(input, front.ip, input.len()).is_some() {
            let (output, room) = guess_size(input.len(), expect, (front.ip, front.len));
            let plan = Plan::new(output, threads.get());
            let decoder = Decoder::new(input, limit, ceiling, plan);
            return decoder.decode(front, out, room.min(limit));
        }
        (rest.core, rest.ip) = (front.core, front.ip);
    }
    let used = inflate_rest(rest, input, &mut out, limit, dict, expect)?;
    let mut check = C::default();
    check.update(&out);
    Ok((out, used, check))
}

/// What a call decodes, and how.
struct Decoder<'i> {
    input: &'i [u8],
    /// The most bytes of output.
    limit: usize,
    /// The farthest that a match may reach.
    ceiling: usize,
    plan: Plan,
    /// The front needs no run of a part that starts before this position,
    /// a copy of the first of [`Shared::parts`].
    floor: AtomicUsize,
}

/// What a thread does next.
enum Work<'o> {
    /// It moves the front.
    Front,
    /// It completes the piece of the output with this number.
    Job(usize, Job<'o>),
    /// It looks for the first marker of the part.
    Find(Range<usize>),
    /// It decodes ahead of the front.
    Decode(Task),
    Nothing,
}

/// How the front moves.
enum Step {
    /// Over a run, to go on like that.
    Over(Run, Next),
    /// By decoding. In a chain, the planes follow the output so far.
    Decode(Option<Scratch>),
}

impl<'i> Decoder<'i> {
    fn new(input: &'i [u8], limit: usize, ceiling: usize, plan: Plan) -> Self {
        Self {
            input,
            limit,
            ceiling,
            plan,
            floor: AtomicUsize::new(0),
        }
    }

    /// Decodes the rest of the stream. The output so far is `head`, and
    /// `room` is the room to allocate for all of it.
    fn decode<C: Check>(
        &self,
        front: Front<'_>,
        head: Vec<u8>,
        room: usize,
    ) -> Result<(Vec<u8>, usize, C), DecodeError> {
        let mut output = zeroed(room.max(head.len()), self.plan.memory());
        let (place, rest) = output.split_at_mut(head.len());
        place.copy_from_slice(&head);
        // The start of the stream may be unlike the rest of it, so the
        // usual ratio counts as much.
        let mut state = Shared::new((front.ip + HEAD / 3, front.len + HEAD));
        state.add_job(Job {
            owner: 0,
            place: Place::There(place),
            source: Source::Place,
        });
        // The first part belongs to the front. It is a short one: the front
        // goes on to the first marker after it.
        if let Some(part) = self.take_part(&mut state) {
            let end = (part.end / 2).max(front.ip + 1);
            state.parts = BTreeSet::from([end]);
            self.pass(&mut state, end);
        }
        state.front = Some(Front { rest, ..front });
        let shared = Mutex::new(state);
        let wake = Condvar::new();
        on_threads(self.plan.threads, || self.work::<C>(&shared, &wake));
        let shared = shared.into_inner().unwrap_or_else(PoisonError::into_inner);
        debug_assert!(shared.waiting == 0 || !matches!(shared.end, Some(Ok(_))));
        let used = match shared.end {
            Some(end) => end?,
            // Not reached: the threads work until the end is set.
            None => return Err(DecodeError::Truncated),
        };
        let pieces: Vec<Piece<C>> = shared.pieces.into_iter().flatten().collect();
        let mut check = C::default();
        for piece in &pieces {
            check.append(piece.check, piece.len as u64);
        }
        Ok((self.join(output, pieces), used, check))
    }

    /// The whole output: the pieces in `output`, then the ones that found
    /// no room there.
    fn join<C>(&self, mut output: Vec<u8>, mut pieces: Vec<Piece<C>>) -> Vec<u8> {
        let there = pieces.iter().take_while(|p| p.alone.is_none());
        output.truncate(there.map(|p| p.len).sum());
        let alone: Vec<Vec<u8>> = pieces.iter_mut().filter_map(|p| p.alone.take()).collect();
        if alone.is_empty() {
            output.shrink_to_fit();
            return output;
        }
        let len = output.len() + alone.iter().map(Vec::len).sum::<usize>();
        let mut all = vec![0; len];
        let mut rest = &mut all[..];
        let mut copies = Vec::new();
        let there = output.chunks(PIECE).map(Cow::Borrowed);
        for bytes in there.chain(alone.into_iter().map(Cow::Owned)) {
            let (place, later) = mem::take(&mut rest).split_at_mut(bytes.len());
            copies.push((place, bytes));
            rest = later;
        }
        let copies = Mutex::new(copies);
        on_threads(self.plan.threads, || {
            loop {
                let Some((place, bytes)) = lock(&copies).pop() else {
                    break;
                };
                place.copy_from_slice(&bytes);
            }
        });
        all
    }

    /// What each thread does until the stream ends.
    fn work<'o, C: Check>(&self, shared: &Mutex<Shared<'o, C>>, wake: &Condvar) {
        // If a thread panics while it has the front, the others would wait
        // for it forever.
        let alarm = Alarm { shared, wake };
        let mut spares = Vec::new();
        let mut state = lock(shared);
        let me = state.threads;
        state.threads += 1;
        loop {
            match self.next_work(&mut state, me) {
                Work::Front => state = self.move_front(state, shared, wake, me),
                Work::Job(index, job) => {
                    release(state, wake);
                    let (piece, source) = job.run::<C>();
                    state = lock(shared);
                    state.pieces[index] = Some(piece);
                    if let Source::Run(scratch, history) = source {
                        if spares.len() < SPARES {
                            spares.push(scratch);
                        } else {
                            state.scratches.push(scratch);
                        }
                        state.histories.extend(Arc::into_inner(history));
                    }
                }
                Work::Find(part) => {
                    release(state, wake);
                    let start = find_marker(self.input, part.start, part.end);
                    state = lock(shared);
                    state.begin(part, start);
                }
                Work::Decode(task) => {
                    // One for the run and one for the next in the chain.
                    while spares.len() < 2
                        && let Some(scratch) = state.scratches.pop()
                    {
                        spares.push(scratch);
                    }
                    release(state, wake);
                    let part = task.part.start;
                    let ahead = self.decode_ahead(task, &mut spares, me);
                    state = lock(shared);
                    self.keep(&mut state, part, ahead);
                }
                Work::Nothing if state.end.is_some() => break,
                Work::Nothing => {
                    state.idle += 1;
                    state = wake.wait(state).unwrap_or_else(PoisonError::into_inner);
                    state.idle -= 1;
                }
            }
        }
        // To give back the memory takes a while, so the threads share it.
        while let Some(scratch) = state.scratches.pop() {
            drop(state);
            drop(scratch);
            state = lock(shared);
        }
        mem::forget(alarm);
    }

    /// What the thread `me` does next.
    fn next_work<'o, C>(&self, state: &mut Shared<'o, C>, me: usize) -> Work<'o> {
        // The streams of a fuzzer are so short that the front would be at
        // the end of them before the other threads have started.
        if cfg!(fuzzing)
            && let Some(work) = self.next_ahead(state)
        {
            return work;
        }
        // Everything waits for the front, so it comes first.
        if state.end.is_none() && state.front_can_move() {
            return Work::Front;
        }
        // The planes of its own runs may still be in its cache, those of
        // the last one most likely.
        let own = state.jobs.range((me, 0)..(me + 1, 0)).next_back();
        let own = own.map(|(&key, _)| key);
        if let Some(work) = own.and_then(|key| take_job(state, key)) {
            return work;
        }
        if let Some(work) = self.next_ahead(state) {
            return work;
        }
        let first = state.jobs.keys().next().copied();
        first
            .and_then(|key| take_job(state, key))
            .unwrap_or(Work::Nothing)
    }

    /// What is to be done ahead of the front.
    fn next_ahead<'o, C>(&self, state: &mut Shared<'o, C>) -> Option<Work<'o>> {
        if state.end.is_some() || state.waiting >= self.plan.ahead {
            return None;
        }
        // The front comes to the first parts first.
        if let Some((_, task)) = state.tasks.pop_first() {
            return Some(Work::Decode(task));
        }
        if state.chains.len() / CHAINS >= self.plan.threads {
            return None;
        }
        let part = self.take_part(state)?;
        state.open(part.start);
        Some(Work::Find(part))
    }

    /// Takes the next part of the input, if there is more of it.
    fn take_part<C>(&self, state: &mut Shared<'_, C>) -> Option<Range<usize>> {
        let start = *state.parts.last()?;
        let rest = self.input.len().checked_sub(start).filter(|&n| n > 0)?;
        // Parts with about the same output. The last ones are shorter, so
        // that all threads come to the end at about the same time.
        let (used, got) = (state.sample.0 as u128, state.sample.1.max(1) as u128);
        let left = rest as u128 * got / used.max(1);
        let most = self.plan.part as u128;
        let output = (left / (2 * self.plan.threads as u128)).clamp(most / 8, most);
        // Where there are few markers, longer parts find them sooner.
        let double = (state.empty / self.plan.threads).min(63);
        let len = (output * used / got) << double;
        let len = usize::try_from(len).unwrap_or(usize::MAX).clamp(1, rest);
        state.parts.insert(start + len);
        Some(start..start + len)
    }

    /// Decodes a run without the window, on the thread `me`.
    fn decode_ahead(&self, task: Task, spares: &mut Vec<Scratch>, me: usize) -> Ahead {
        let mut spare = || {
            spares.pop().unwrap_or_else(|| Scratch {
                core: Core::new(self.ceiling),
                planes: Planes::new(self.plan.run + OUT_MARGIN),
            })
        };
        let Task { part, start, from } = task;
        let mut scratch = from.unwrap_or_else(|| {
            let mut scratch = spare();
            scratch.core.reset(self.ceiling);
            scratch.planes.clear();
            scratch
        });
        let Scratch { core, planes } = &mut scratch;
        let mut ip = start;
        let tail = loop {
            match planes.decode_block(core, self.input, &mut ip) {
                Ok(false) if planes.is_full() => break Tail::Open,
                // The front decodes the end of the input.
                Ok(false) => break Tail::Lost(None),
                Ok(true) if core.is_done() => break Tail::Lost(None),
                Ok(true) if ip >= part.end && self.after_marker(core, ip) => break Tail::Marker,
                Ok(true) if part.start >= self.floor.load(Ordering::Relaxed) => {}
                // The front has passed the part already. Or it has to see
                // for itself if it gets to the error.
                _ => {
                    return Ahead {
                        run: None,
                        tail: Tail::Lost(Some(scratch)),
                        task: None,
                    };
                }
            }
        };
        let task = matches!(tail, Tail::Open).then(|| {
            let mut next = spare();
            next.core = core.clone();
            next.planes.follow(planes);
            Task {
                part,
                start: ip,
                from: Some(next),
            }
        });
        let run = Some(Run {
            owner: me,
            scratch,
            input: start..ip,
        });
        Ahead { run, tail, task }
    }

    /// Whether `core` ended a block with a sync marker at `ip`.
    fn after_marker(&self, core: &Core, ip: usize) -> bool {
        core.is_aligned() && self.input[..ip].ends_with(&MARKER)
    }

    /// Adds what a thread found to the chain of the part that starts at
    /// `part`.
    fn keep<C>(&self, state: &mut Shared<'_, C>, part: usize, ahead: Ahead) {
        if !state.misled
            && let Some(run) = &ahead.run
        {
            self.add_sample(state, run.input.len(), run.scratch.planes.len());
        }
        state.keep(part, ahead);
    }

    /// Counts `got` bytes of output from `used` bytes of input.
    fn add_sample<C>(&self, state: &mut Shared<'_, C>, used: usize, got: usize) {
        state.sample.0 += used;
        state.sample.1 += got;
        // The ratio follows that of the last few parts.
        if state.sample.1 > self.plan.part.saturating_mul(4) {
            state.sample.0 /= 2;
            state.sample.1 /= 2;
        }
    }

    /// Drops what the front does not need, if it needs no chain of a part
    /// that starts before `floor`.
    fn pass<C>(&self, state: &mut Shared<'_, C>, floor: usize) {
        // Threads that decode for such a chain stop after the block.
        self.floor.store(floor, Ordering::Relaxed);
        state.pass(floor);
    }

    /// Moves the front over the run that starts there, or decodes a piece
    /// if there is none.
    fn move_front<'s, 'o, C: Check>(
        &self,
        mut state: MutexGuard<'s, Shared<'o, C>>,
        shared: &'s Mutex<Shared<'o, C>>,
        wake: &Condvar,
        me: usize,
    ) -> MutexGuard<'s, Shared<'o, C>> {
        let Some(mut front) = state.front.take() else {
            return state;
        };
        let step = self.next_step(&mut state, &front);
        if state.misled
            && let Step::Over(run, _) = &step
        {
            self.add_sample(&mut state, run.input.len(), run.scratch.planes.len());
        }
        match step {
            // This takes no longer than to let go of the lock.
            Step::Over(run, next @ Next::Chain(_)) => state.add_job(front.jump(run, next)),
            Step::Over(run, next) => {
                // What follows the chain refers to the window after it.
                let fresh = state.histories.pop();
                release(state, wake);
                let history = front.history_after(&run.scratch.planes, fresh);
                let job = front.jump(run, next);
                front.history = history;
                state = lock(shared);
                state.add_job(job);
                if let Some(part) = state.part_at(&front) {
                    self.pass(&mut state, part);
                }
            }
            Step::Decode(lost) => {
                let fresh = lost.as_ref().and_then(|_| state.histories.pop());
                release(state, wake);
                if let Some(lost) = &lost {
                    front.history = front.history_after(&lost.planes, fresh);
                }
                let before = (front.ip, front.len);
                let decoded = self.decode_piece(&mut front);
                state = lock(shared);
                state.scratches.extend(lost);
                self.add_sample(&mut state, front.ip - before.0, front.len - before.1);
                match decoded {
                    Ok((done, place)) => {
                        state.add_job(Job {
                            owner: me,
                            place,
                            source: Source::Place,
                        });
                        // But for a panic, the end is not set yet.
                        if done {
                            state.end = Some(Ok(front.ip));
                        }
                    }
                    Err(error) => {
                        state.jobs.clear();
                        state.end = Some(Err(error));
                    }
                }
                if state.end.is_some() {
                    // Nothing after the end is needed.
                    self.pass(&mut state, usize::MAX);
                    wake.notify_all();
                } else if let Some(part) = state.part_at(&front) {
                    self.pass(&mut state, part);
                }
            }
        }
        state.front = Some(front);
        state
    }

    /// How the front goes on. Takes what it needs for that.
    fn next_step<C>(&self, state: &mut Shared<'_, C>, front: &Front<'_>) -> Step {
        let part = state.part_at(front);
        let mut lost = None;
        if let Some(part) = part
            && let Some(chain) = state.chains.get_mut(&part)
        {
            chain.start = chain.start.filter(|&start| start != front.ip);
            if let Some(run) = chain.runs.pop_front() {
                if self.accepts(front, &run) {
                    let next = match chain.tail {
                        Tail::Marker if chain.runs.is_empty() => Next::Marker,
                        Tail::Lost(_) if chain.runs.is_empty() => {
                            self.leave(state, part);
                            Next::Here
                        }
                        _ => Next::Chain(part),
                    };
                    return Step::Over(run, next);
                }
                state.waiting -= 1;
                lost = Some(run.scratch);
            } else if let Tail::Lost(scratch) = &mut chain.tail {
                lost = scratch.take();
            } else if let Some(task) = state.tasks.remove(&part) {
                lost = task.from;
            }
        }
        match front.next {
            Next::Chain(part) => {
                self.leave(state, part);
                // Only these planes tell the window here. The front has not
                // passed the output that is in them.
                assert!(lost.is_some(), "no window");
                lost.iter_mut().for_each(|lost| lost.planes.rewind());
                Step::Decode(lost)
            }
            Next::Marker => {
                self.leave(state, front.ip);
                // The front knows the window at the start of a chain.
                state.scratches.extend(lost);
                Step::Decode(None)
            }
            Next::Here => Step::Decode(None),
        }
    }

    /// Drops the chain of the part around `ip`: the front goes on without
    /// it, up to a marker in a later part.
    fn leave<C>(&self, state: &mut Shared<'_, C>, ip: usize) {
        // Maybe no thread has taken this part of the input yet.
        while state.parts.last().is_some_and(|&last| last <= ip) {
            if self.take_part(state).is_none() {
                break;
            }
        }
        let end = state.parts.range(ip + 1..).next().copied();
        self.pass(state, end.unwrap_or(self.input.len()));
    }

    /// Whether the run is what the serial decoder gives at the front. It
    /// did not check its matches against the start of the stream, nor its
    /// output against the limit.
    fn accepts(&self, front: &Front<'_>, run: &Run) -> bool {
        run.input.start == front.ip
            && front.history.window().len() >= self.ceiling
            && run.scratch.planes.len() <= self.limit - front.len
    }

    /// Decodes at the front, with the history, up to a marker in a part
    /// that has runs, or a piece of the output.
    fn decode_piece<'o>(&self, front: &mut Front<'o>) -> Result<(bool, Place<'o>), DecodeError> {
        let floor = self.floor.load(Ordering::Relaxed);
        let mut next = Next::Here;
        let decoded = front.decode(self.input, self.limit, self.plan.piece, |core, ip, _| {
            if ip >= floor && self.after_marker(core, ip) {
                next = Next::Marker;
            }
            matches!(next, Next::Marker)
        });
        front.next = next;
        decoded
    }
}

/// Takes the job with this key: the thread that decoded the output and the
/// number of the piece.
fn take_job<'o, C>(state: &mut Shared<'o, C>, key: (usize, usize)) -> Option<Work<'o>> {
    state.take_job(key).map(|job| Work::Job(key.1, job))
}

/// Lets go of the lock. If the front moved, some of the threads that wait
/// have something to do then: the jobs, and one more run may start.
fn release<C>(mut state: MutexGuard<'_, Shared<'_, C>>, wake: &Condvar) {
    let moved = mem::take(&mut state.moved);
    let (idle, work) = (state.idle, state.jobs.len() + 1);
    drop(state);
    if !moved || idle == 0 {
        return;
    }
    if idle <= work {
        wake.notify_all();
    } else {
        (0..work).for_each(|_| wake.notify_one());
    }
}

/// Ends the work of all threads if it is dropped: one of them panics then.
struct Alarm<'s, 'o, C> {
    shared: &'s Mutex<Shared<'o, C>>,
    wake: &'s Condvar,
}

impl<C> Drop for Alarm<'_, '_, C> {
    fn drop(&mut self) {
        let mut state = lock(self.shared);
        // The panic goes on to the caller, who never sees this error.
        state.end = Some(Err(DecodeError::Truncated));
        state.jobs.clear();
        self.wake.notify_all();
    }
}

/// The first position in `from..to` that a marker ends right before.
fn find_marker(input: &[u8], from: usize, to: usize) -> Option<usize> {
    const STRIDE: usize = 128;
    let from = from.max(MARKER.len());
    if from >= to {
        return None;
    }
    // The bytes of the markers that end before `from`, `from + 1`, ...
    let bytes = &input[from - MARKER.len()..to - 1];
    let first = |bytes: &[u8]| bytes.windows(MARKER.len()).position(|w| *w == MARKER);
    let mut at = 0;
    while let Some(block) = bytes[at..].first_chunk::<{ STRIDE + 3 }>() {
        // Two bytes `ff` in a row are rare in compressed data.
        let pairs = block[2..].iter().zip(&block[3..]);
        let most = pairs.fold(0, |most, (third, fourth)| most.max(third & fourth));
        if most == 0xff
            && let Some(first) = first(block)
        {
            return Some(from + at + first);
        }
        at += STRIDE;
    }
    first(&bytes[at..]).map(|first| from + at + first)
}

mod front;
mod plan;
mod state;

#[cfg(test)]
mod tests;
