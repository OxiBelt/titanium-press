//! Decodes the blocks of a frame on several threads.
//!
//! The literals and the sequences of a block can be decoded without the
//! blocks before it, but for the tables that it takes from them
//! ([`walk`]). Only copying needs the output before it. So a thread takes a
//! portion of the blocks and decodes it to one or more groups ([`group`]).
//! Once the portions before it are decoded as well, the place of a group in
//! the output is known. Then there are two ways to copy it:
//!
//! - If all bytes before it are there, it is written to the output.
//! - If not, it is copied to drafts ([`target`]), with numbers for the bytes
//!   that are missing. These are found once all bytes of the groups before
//!   it are known: in the output, or in drafts whose own missing bytes are
//!   found. Then the draft has all it needs, and any thread can fill the
//!   pieces of the output from it, at any time.
//!
//! The first way takes less time, but only one thread can go it at a time.
//! In the second one, only finding the missing bytes goes from group to
//! group. This work comes first ([`state`]), and a thread that does
//! something else looks for it after every block. The missing bytes of a
//! draft are sorted by how far before it they are. So once more bytes are
//! known, threads find those that come from there, in each of the next
//! groups. When it is the turn of a group, only those that come from the
//! group just before it are left, and several threads share them.
//!
//! Nothing here makes an error. Where anything is not as it should be, the
//! output ends before the portion that has it, and the serial decoder goes
//! on from there.

mod group;
mod knobs;
mod state;
#[cfg(test)]
mod stats;
mod target;
mod walk;

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use core::time::Duration;
use core::{hint, mem};
use std::sync::Condvar;
use std::time::Instant;

use group::{Before, Worker, draft, write};
use knobs::{Held, Kind, Shared, Timer, env, lock};
use state::{Plan, RUNS, State, Urgent, Work};
use target::{Earlier, PIECE, link};

pub(super) use group::Place;
pub(super) use walk::Walk;

use super::block::Start;
use super::literals::Code;
use super::sequences::{FIRST_OFFSETS, Tables};
use crate::checksum::Xxh64;
use crate::deflate::parallel::on_threads;
use crate::zstd::FormatError;

/// About how many bytes a portion decodes to, at least: a full block. What a
/// thread needs for a few of them fits in its cache. Fuzzing uses small ones,
/// so that small frames have many.
const PORTION: usize = if cfg!(fuzzing) { 4 << 10 } else { 128 << 10 };

/// The output for each thread that makes it worth to start it, and the least
/// input. The latter bounds the cost of threads for many tiny frames, whose
/// headers do not tell how little they decode to.
pub(super) const PER_THREAD: usize = 2 * PORTION;
pub(super) const INPUT_PER_THREAD: usize = if cfg!(fuzzing) { 16 } else { 4 << 10 };

/// Up to this many threads, the first group that waits is left for the
/// output: with few threads that saves more than the others lose by waiting.
const FEW: usize = 4;

/// The groups of a set.
const SET: usize = 4;

/// So many threads look for new work for so long before they wait.
const LOOKING: usize = 4;
const LOOK: Duration = Duration::from_micros(50);

/// The pieces that a thread adds to the checksum at a time.
const HASH: usize = 16;

/// How far a frame is decoded: up to a place between two blocks.
#[derive(Clone, Copy)]
pub(super) struct Front<'i> {
    pub(super) walk: Walk<'i>,
    pub(super) place: Place,
}

impl<'i> Front<'i> {
    /// The start of a frame whose first block is at `at`.
    pub(super) fn new(input: &'i [u8], at: usize, block_max: usize) -> Self {
        Self {
            walk: Walk::new(input, at, block_max),
            place: Place {
                start: 0,
                offsets: FIRST_OFFSETS,
            },
        }
    }

    /// What the next block starts with.
    pub(super) fn start(&self) -> Result<Start, FormatError> {
        let mut start = Start {
            code: Code::new(),
            tables: Tables::new(),
            offsets: self.place.offsets,
        };
        let sources = &self.walk.sources;
        sources.code(&mut start.code)?;
        for kind in 0..3 {
            sources.table(kind, &mut start.tables)?;
        }
        Ok(start)
    }
}

/// What a frame allows.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    /// The most bytes that it may decode to.
    pub(super) size: usize,
    pub(super) window: usize,
}

/// A checksum of the first `len` bytes of a frame.
#[derive(Clone, Copy)]
pub(super) struct Checksum {
    pub(super) hash: Xxh64,
    pub(super) len: usize,
}

/// Decodes blocks from `front` on with `threads` threads, and moves it as
/// far as possible. `out` starts with the frame, and has its bytes up to
/// `front`. The checksum gets most of the new bytes, if there is one.
///
/// If the output does not have the room for the next blocks, the result is
/// the size that it needs.
pub(super) fn decode(
    front: &mut Front<'_>,
    checksum: &mut Option<Checksum>,
    out: &mut [u8],
    limits: Limits,
    threads: usize,
) -> Option<usize> {
    let start = Instant::now();
    let sets = threads >= env("TP_FROM", 0);
    let set = if sets { env("TP_SET", SET) } else { 1 };
    let plan = Plan {
        size: limits.size,
        room: out.len(),
        portion: env("TP_PORTION", PORTION),
        // Some more than there are threads, so that none has to wait for the
        // group before its own.
        percent: env("TP_AHEAD", 125),
        more: env("TP_MORE", 2),
        leave: threads <= FEW,
        set,
        early: env("TP_EARLY", (2 * set).max(4)),
        runs: env("TP_RUNS", RUNS),
        threads,
        own_memory: env("TP_OWN", 0) & 1 > 0,
        own_groups: env("TP_OWN", 0) & 2 > 0,
        own_drafts: env("TP_OWN", 0) & 4 > 0,
        free: env("TP_FREE", 1) > 0,
    };
    let state = State::new(plan, *front, *checksum, out);
    let run = Run::new(state, limits.window, plan.portion);
    on_threads(threads, || {
        let timer = Timer::new(Kind::All);
        run.work();
        drop(timer);
        knobs::flush();
    });
    let done = start.elapsed();
    let state = run.state.into_inner();
    *front = state.front;
    *checksum = state.checksum;
    let needed = state.needed;
    drop(state);
    if env("TP_TIMES", 0) > 0 {
        knobs::print(threads, done, start.elapsed() - done);
    }
    needed
}

/// The decoding of the blocks.
struct Run<'i, 'o> {
    window: usize,
    portion: usize,
    state: Shared<State<'i, 'o>>,
    /// Told when there is work for a thread that waits, or the end.
    wake: Condvar,
    /// Whether there is work that others wait for. Threads look at this in
    /// the middle of other work.
    urgent: AtomicBool,
    /// Whether there is any work that no thread has taken.
    ready: AtomicBool,
    ids: AtomicUsize,
    looking: usize,
    look: Duration,
    /// The sequences that a thread copies until it looks for other work.
    every: usize,
    /// Whether threads do urgent work in the middle of other work.
    helps: bool,
    /// A thread leaves if it waited for more than so many percent of its time,
    /// and at least for so long, while there are more than so many threads.
    leave: u32,
    least: Duration,
    stay: usize,
}

impl<'i, 'o> Run<'i, 'o> {
    fn new(state: State<'i, 'o>, window: usize, portion: usize) -> Self {
        Self {
            window,
            portion,
            state: Shared::new(state),
            wake: Condvar::new(),
            urgent: AtomicBool::new(false),
            ready: AtomicBool::new(true),
            ids: AtomicUsize::new(0),
            looking: env("TP_LOOKING", LOOKING),
            look: Duration::from_micros(env("TP_LOOK", LOOK.as_micros() as usize) as u64),
            every: env("TP_EVERY", 1 << 20),
            helps: env("TP_HELP", 1) > 0,
            leave: env("TP_LEAVE", 0) as u32,
            least: Duration::from_micros(env("TP_LEAST", 1000) as u64),
            stay: env("TP_STAY", 8),
        }
    }

    /// Whether a thread that waited for so long of its time leaves, so that
    /// the others share fewer drafts among fewer caches.
    fn leaves(&self, state: &mut State<'_, '_>, waited: Duration, all: Duration) -> bool {
        let much = waited >= self.least && waited * 100 > all * self.leave;
        self.leave > 0 && much && state.leave(self.stay)
    }

    /// Works until there is nothing left.
    fn work(&self) {
        let alarm = Alarm(self);
        let mut worker = Worker::new();
        worker.me = self.ids.fetch_add(1, Ordering::Relaxed);
        let mut before = Before::default();
        let mut looked = false;
        let begun = Instant::now();
        let mut waited = Duration::ZERO;
        let mut state = lock(&self.state);
        loop {
            if let Some(work) = state.next(worker.me) {
                before.update(&state.pieces);
                self.release(state);
                let timer = Timer::of(&work);
                let new = self.step(work, &mut worker, &mut before);
                drop(timer);
                state = new;
                looked = false;
            } else if state.is_done() {
                break;
            } else if state.looking < self.looking && !looked {
                // There is often new work before a thread could sleep and
                // wake up.
                state.looking += 1;
                self.ready.store(false, Ordering::Relaxed);
                drop(state);
                let timer = Timer::new(Kind::Look);
                let start = Instant::now();
                while !self.ready.load(Ordering::Relaxed) && start.elapsed() < self.look {
                    hint::spin_loop();
                }
                drop(timer);
                state = lock(&self.state);
                state.looking -= 1;
                looked = !self.ready.load(Ordering::Relaxed);
            } else if self.leaves(&mut state, waited, begun.elapsed()) {
                drop(state);
                mem::forget(alarm);
                return;
            } else {
                state.sleep();
                let since = Instant::now();
                state = state.wait(&self.wake);
                waited += since.elapsed();
                state.wake_up();
                looked = false;
            }
        }
        drop(state);
        mem::forget(alarm);
        self.ready.store(true, Ordering::Relaxed);
        self.wake.notify_all();
    }

    /// Gives the state back, and calls threads for the work that is left.
    fn release(&self, mut state: Held<'_, State<'i, 'o>>) {
        let (count, urgent) = state.count();
        self.urgent.store(urgent, Ordering::Relaxed);
        self.ready.store(count > 0, Ordering::Relaxed);
        let calls = state.call(count);
        drop(state);
        for _ in 0..calls {
            self.wake.notify_one();
        }
    }

    /// Does the work that others wait for, if there is any.
    fn help(&self, before: &mut Before<'o>, me: usize) {
        if !self.helps || !self.urgent.load(Ordering::Relaxed) {
            return;
        }
        let mut state = lock(&self.state);
        while let Some(work) = state.next_urgent() {
            before.update(&state.pieces);
            self.release(state);
            let work = Work::Urgent(work);
            let timer = Timer::of(&work);
            let Work::Urgent(work) = work else {
                return;
            };
            let new = self.step_urgent(work, before, me);
            drop(timer);
            state = new;
        }
        self.release(state);
    }

    /// Does `work`, and returns the state with the result.
    fn step(
        &self,
        work: Work<'i, 'o>,
        worker: &mut Worker,
        before: &mut Before<'o>,
    ) -> Held<'_, State<'i, 'o>> {
        match work {
            Work::Decode(number, blocks, memory) => {
                let size = 2 * self.portion;
                let me = worker.me;
                let groups = worker.decode(&blocks, size, memory, || self.help(before, me));
                let mut state = lock(&self.state);
                state.decoded(number, groups);
                state
            }
            Work::Draft(number, group, place) => {
                let me = worker.me;
                let refresh = |before: &mut Before<'o>| {
                    self.help(before, me);
                    before.update(&lock(&self.state).pieces);
                };
                let every = (self.every, |before: &mut Before<'o>| self.help(before, me));
                let new = || lock(&self.state).spare(me);
                let drafts = draft(&group, place, self.window, before, refresh, every, new);
                let mut state = lock(&self.state);
                state.drafted(number, drafts);
                state.copied(group, me);
                state
            }
            Work::Link(work) => {
                let last = work.last;
                let drafts = link(work.drafts, last.as_ref(), &mut worker.missing);
                let mut state = lock(&self.state);
                state.linked(work.group, drafts);
                if let Some(draft) = last {
                    state.recycle(draft);
                }
                state
            }
            Work::Free(draft, memory) => {
                drop((draft, memory));
                lock(&self.state)
            }
            Work::Hash(mut checksum) => {
                for piece in before.pieces[checksum.len / PIECE..].iter().take(HASH) {
                    let done = checksum.len % PIECE;
                    checksum.hash.update(&piece[done..]);
                    checksum.len += PIECE - done;
                }
                let mut state = lock(&self.state);
                state.hashed(checksum);
                state
            }
            Work::Fill(mut task) => {
                task.run();
                let mut state = lock(&self.state);
                state.filled(task);
                state
            }
            Work::Urgent(work) => self.step_urgent(work, before, worker.me),
        }
    }

    /// Does `work`, and returns the state with the result.
    fn step_urgent(
        &self,
        work: Urgent<'i, 'o>,
        before: &mut Before<'o>,
        me: usize,
    ) -> Held<'_, State<'i, 'o>> {
        match work {
            Urgent::Write(group, place, mut end) => {
                let drafts = end.fill();
                let origin = end.index * PIECE;
                let written = write(&group, place, self.window, origin, before, end.out);
                let after = written.map(|()| place.start + group.size);
                let mut state = lock(&self.state);
                state.wrote(end, after);
                state.copied(group, me);
                for draft in drafts {
                    state.recycle(draft);
                }
                state
            }
            Urgent::Find(search) => {
                let earlier = Earlier::new(&before.pieces, &search.known);
                search.draft.find(&earlier, search.runs.clone());
                let mut state = lock(&self.state);
                state.found(search);
                state
            }
        }
    }
}

/// Ends the work of all threads if one of them panics.
struct Alarm<'r, 'i, 'o>(&'r Run<'i, 'o>);

impl Drop for Alarm<'_, '_, '_> {
    fn drop(&mut self) {
        lock(&self.0.state).panicked = true;
        self.0.wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;
    use crate::zstd::decode::execute::SLACK;
    use crate::zstd::frame::{Header, Parsed, read_header};
    use crate::zstd::{DecodeOptions, Encoder, Level, decompress};

    /// Blocks with a literal and a match of 131,071 bytes: one with the last
    /// offset, and one with an offset of about 2^27, which is too far.
    const LONG: &[u8] = b"\x54\0\0\x08\x07\x01\x54\x01\x00\x34\xFC\xFF\x01";
    const FAR: &[u8] = b"\x6C\0\0\x08\x07\x01\x54\x01\x1B\x34\xFC\xFF\0\0\0\x08";
    /// A block of 30,000 equal bytes, enough to end a portion.
    const EQUAL: &[u8] = b"\x82\xA9\x03\x07";

    /// Does the steps of `threads` threads in any order. When all that were
    /// taken are done, there has to be a new one, or nothing left.
    fn run(run: &Run<'_, '_>, mut threads: usize, below: &mut impl FnMut(usize) -> usize) {
        let mut worker = Worker::new();
        let mut taken = Vec::new();
        loop {
            let mut state = lock(&run.state);
            if below(50) == 0 && taken.len() < threads && state.leave(1) {
                threads -= 1;
            }
            let more = taken.is_empty() || taken.len() < threads && below(3) > 0;
            if more && let Some(work) = state.next(worker.me) {
                let mut before = Before::default();
                before.update(&state.pieces);
                run.release(state);
                taken.push((work, before));
                continue;
            }
            let done = state.is_done();
            drop(state);
            if taken.is_empty() {
                assert!(done, "nothing goes on");
                return;
            }
            let (work, mut before) = taken.swap_remove(below(taken.len()));
            worker.me = below(threads);
            drop(run.step(work, &mut worker, &mut before));
        }
    }

    #[test]
    fn steps_in_any_order() {
        let mut state = 1_u32;
        let mut below = |n: usize| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 8) as usize % n
        };
        // Copies from anywhere before, with some new bytes between them.
        let mut data: Vec<u8> = (0..100).map(|_| below(256) as u8).collect();
        while data.len() < 200_000 {
            let len = (4 + below(20)).min(data.len());
            let from = below(data.len() - len + 1);
            data.extend_from_within(from..from + len);
            data.push(below(256) as u8);
        }
        let mut whole = 0;
        for round in 0..200 {
            let mut encoder = Encoder::builder().build(Level::FASTEST);
            let mut frame = Vec::new();
            let mut rest = data.as_slice();
            let damage = below(9);
            // The length of the output, and where the first match may be bad.
            let (mut len, mut place) = (0, 0);
            while !rest.is_empty() {
                let most = [500, 5000, 100_000][below(3)];
                let (part, after) = rest.split_at((1 + below(most)).min(rest.len()));
                encoder.write(part, &mut frame);
                encoder.flush(&mut frame);
                len += part.len();
                if below(12) == 0 {
                    let count = below(8);
                    len += count << 17;
                    place = if place == 0 { len } else { place };
                    frame.extend(LONG.repeat(count));
                    frame.extend(if damage < 4 { FAR } else { LONG });
                    // So the output has to grow for blocks of a portion that
                    // comes after the one with the bad match.
                    frame.extend(EQUAL);
                    frame.extend(LONG.repeat(4));
                    len += 30_000 + (5 << 17);
                }
                rest = after;
            }
            encoder.finish(&mut frame);
            let at = 20 + below(frame.len() - 20);
            match damage {
                4 => frame[at] ^= 1 << below(8),
                5 => frame.truncate(at),
                _ => {}
            }
            let Ok(Parsed::Header(Header::Frame(header), start)) = read_header(&frame) else {
                unreachable!("the header is not damaged");
            };
            let expected = decompress(&frame, &DecodeOptions::default());
            let size = expected.as_ref().map_or(4 << 20, Vec::len);
            let mut out = alloc::vec![0; size + SLACK];
            // The output may have to grow soon after that place.
            let near = size.min(place + below(1 << 20));
            let mut room = [size, near][below(2)] + SLACK;
            let mut front = Front::new(&frame, start, header.block_max());
            let mut checksum = Some(Checksum {
                hash: Xxh64::new(),
                len: 0,
            });
            let threads = 1 + below(8);
            let mut plan = Plan {
                size,
                room,
                portion: [1000, 1000, 30_000][below(3)],
                percent: [0, 125][below(2)],
                more: [1, 2, 1 + below(10)][below(3)],
                leave: below(4) == 0,
                set: 1 + below(5),
                early: 1 + below(8),
                runs: RUNS,
                threads,
                own_memory: below(2) > 0,
                own_groups: below(2) > 0,
                own_drafts: below(2) > 0,
                free: below(2) > 0,
            };
            loop {
                plan.room = room;
                let state = State::new(plan, front, checksum, &mut out[..room]);
                let threads_run = Run::new(state, header.window as usize, plan.portion);
                run(&threads_run, threads, &mut below);
                let state = threads_run.state.into_inner();
                (front, checksum) = (state.front, state.checksum);
                let Some(needed) = state.needed else {
                    break;
                };
                let hashed = checksum.map_or(0, |checksum| checksum.len);
                assert!(hashed <= front.place.start, "{round}");
                assert!(needed > room && needed <= out.len(), "{round}");
                room = needed + below(out.len() - needed + 1);
            }
            if let Ok(expected) = expected {
                whole += 1;
                let hashed = checksum.map_or(0, |checksum| checksum.len);
                assert_eq!(hashed, size - size % PIECE, "{round}");
                assert!(front.walk.ended && front.place.start == size, "{round}");
                assert!(out[..size] == expected, "{round}");
            }
        }
        assert!(whole > 50, "{whole}");
    }
}
