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
mod state;
mod target;
mod walk;

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use core::{hint, mem};
use std::panic::resume_unwind;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Instant;

use group::{Before, Worker, draft, write};
use state::{Plan, State, Urgent, Work};
use target::{Earlier, PIECE};

pub(super) use group::Place;
pub(super) use walk::Walk;

use super::block::Start;
use super::execute::History;
use super::literals::Code;
use super::sequences::Tables;
use crate::checksum::Xxh64;
use crate::deflate::parallel::lock;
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

impl Front<'_> {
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
pub(super) struct Limits<'a> {
    /// The most bytes that it may decode to.
    pub(super) size: usize,
    pub(super) history: History<'a>,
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
/// Again and again, this asks `more` how many more threads to start, with how
/// far it is and the number of threads, to which it adds them. If the system
/// does not give that many, the others do the work. If there is no answer,
/// nobody needs the output, and all threads end with what they are doing.
///
/// If the output does not have the room for the next blocks, the result is
/// the size that it needs.
pub(super) fn decode(
    front: &mut Front<'_>,
    checksum: &mut Option<Checksum>,
    out: &mut [u8],
    limits: Limits<'_>,
    threads: &mut usize,
    more: impl Fn(&Front<'_>, usize) -> Option<usize>,
) -> Option<usize> {
    let mut plan = Plan {
        size: limits.size,
        room: out.len(),
        portion: PORTION,
        ahead: 0,
        leave: false,
    };
    plan.set_threads(*threads);
    let state = State::new(plan, *front, *checksum, out);
    let run = Run::new(state, limits.history, plan.portion);
    thread::scope(|scope| {
        let start = |_| {
            let work = || run.work(|state| state);
            thread::Builder::new().spawn_scoped(scope, work).ok()
        };
        let mut others: Vec<_> = (1..*threads).map_while(start).collect();
        run.work(|mut state| {
            let count = more(&state.front, *threads);
            state.quit |= count.is_none();
            let count = count.unwrap_or(0);
            if count == 0 {
                return state;
            }
            *threads += count;
            state.plan.set_threads(*threads);
            drop(state);
            others.extend((0..count).map_while(start));
            lock(&run.state)
        });
        for other in others {
            if let Err(panic) = other.join() {
                resume_unwind(panic);
            }
        }
    });

    let state = run.state.into_inner();
    let state = state.unwrap_or_else(PoisonError::into_inner);
    *front = state.front;
    *checksum = state.checksum;
    state.needed.filter(|_| !state.quit)
}

type Guard<'r, 'i, 'o> = MutexGuard<'r, State<'i, 'o>>;

/// The decoding of the blocks.
struct Run<'i, 'o> {
    history: History<'o>,
    portion: usize,
    state: Mutex<State<'i, 'o>>,
    /// Told when there is work for a thread that waits, or the end.
    wake: Condvar,
    /// Whether there is work that others wait for. Threads look at this in
    /// the middle of other work.
    urgent: AtomicBool,
    /// Whether there is any work that no thread has taken.
    ready: AtomicBool,
}

impl<'i, 'o> Run<'i, 'o> {
    const fn new(state: State<'i, 'o>, history: History<'o>, portion: usize) -> Self {
        Self {
            history,
            portion,
            state: Mutex::new(state),
            wake: Condvar::new(),
            urgent: AtomicBool::new(false),
            ready: AtomicBool::new(true),
        }
    }

    /// Works until there is nothing left. Calls `pause` before each step.
    fn work<'r>(&'r self, mut pause: impl FnMut(Guard<'r, 'i, 'o>) -> Guard<'r, 'i, 'o>) {
        let alarm = Alarm(self);
        let mut worker = Worker::new();
        let mut before = Before::default();
        let mut looked = false;
        let mut state = lock(&self.state);
        loop {
            state = pause(state);
            if let Some(work) = state.next() {
                before.update(&state.pieces);
                self.release(state);
                state = self.step(work, &mut worker, &mut before);
                looked = false;
            } else if state.is_done() {
                break;
            } else if state.looking < LOOKING && !looked {
                // There is often new work before a thread could sleep and
                // wake up.
                state.looking += 1;
                self.ready.store(false, Ordering::Relaxed);
                drop(state);
                let start = Instant::now();
                while !self.ready.load(Ordering::Relaxed) && start.elapsed() < LOOK {
                    hint::spin_loop();
                }
                state = lock(&self.state);
                state.looking -= 1;
                looked = !self.ready.load(Ordering::Relaxed);
            } else {
                state.sleep();
                state = (self.wake.wait(state)).unwrap_or_else(PoisonError::into_inner);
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
    fn release(&self, mut state: Guard<'_, 'i, 'o>) {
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
    fn help(&self, before: &mut Before<'o>) {
        if !self.urgent.load(Ordering::Relaxed) {
            return;
        }
        let mut state = lock(&self.state);
        while let Some(work) = state.next_urgent() {
            before.update(&state.pieces);
            self.release(state);
            state = self.step_urgent(work, before);
        }
        self.release(state);
    }

    /// Does `work`, and returns the state with the result.
    fn step(
        &self,
        work: Work<'i, 'o>,
        worker: &mut Worker,
        before: &mut Before<'o>,
    ) -> Guard<'_, 'i, 'o> {
        match work {
            Work::Decode(number, blocks, memory) => {
                let size = 2 * self.portion;
                let groups = worker.decode(&blocks, size, memory, || self.help(before));
                let mut state = lock(&self.state);
                state.decoded(number, groups);
                state
            }
            Work::Draft(number, group, place) => {
                let refresh = |before: &mut Before<'o>| {
                    self.help(before);
                    before.update(&lock(&self.state).pieces);
                };
                let new = || lock(&self.state).spare();
                let mut drafts = draft(&group, place, self.history, before, refresh, new);
                for draft in drafts.iter_mut().flatten() {
                    draft.sort(&mut worker.missing);
                }
                let mut state = lock(&self.state);
                state.drafted(number, drafts);
                state.copied(group);
                state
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
            Work::Urgent(work) => self.step_urgent(work, before),
        }
    }

    /// Does `work`, and returns the state with the result.
    fn step_urgent(&self, work: Urgent<'i, 'o>, before: &mut Before<'o>) -> Guard<'_, 'i, 'o> {
        match work {
            Urgent::Write(group, place, mut end) => {
                let drafts = end.fill();
                let origin = end.index * PIECE;
                let written = write(&group, place, self.history, origin, before, end.out);
                let after = written.map(|()| place.start + group.size);
                let mut state = lock(&self.state);
                state.wrote(end, after);
                state.copied(group);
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
        lock(&self.0.state).quit = true;
        self.0.wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;
    use core::cell::Cell;

    use super::*;
    use crate::zstd::decode::crew::tests::sample;
    use crate::zstd::decode::execute::SLACK;
    use crate::zstd::decode::sequences::FIRST_OFFSETS;
    use crate::zstd::frame::{Header, Parsed, read_header};
    use crate::zstd::{DecodeOptions, Encoder, Level, compress, decompress};

    /// Blocks with a literal and a match of 131,071 bytes: one with the last
    /// offset, and one with an offset of about 2^27, which is too far.
    const LONG: &[u8] = b"\x54\0\0\x08\x07\x01\x54\x01\x00\x34\xFC\xFF\x01";
    const FAR: &[u8] = b"\x6C\0\0\x08\x07\x01\x54\x01\x1B\x34\xFC\xFF\0\0\0\x08";
    /// A block of 30,000 equal bytes, enough to end a portion.
    const EQUAL: &[u8] = b"\x82\xA9\x03\x07";

    /// The start of the blocks of `frame`, and its history.
    fn start(frame: &[u8]) -> (Front<'_>, History<'static>) {
        let Ok(Parsed::Header(Header::Frame(header), start)) = read_header(frame) else {
            unreachable!("the header is not damaged");
        };
        let front = Front {
            walk: Walk::new(frame, start, header.block_max()),
            place: Place {
                start: 0,
                offsets: FIRST_OFFSETS,
            },
        };
        let history = History {
            before: &[],
            window: header.window as usize,
            later: false,
        };
        (front, history)
    }

    #[test]
    fn threads_that_join_later() {
        let data = sample(3_000_000);
        let frame = compress(&data, Level::FASTEST);
        for (first, most) in [(1, 2), (1, 7), (2, 4), (4, 5)] {
            let (mut front, history) = start(&frame);
            let size = data.len();
            let limits = Limits { size, history };
            let mut out = alloc::vec![0; size + SLACK];
            // Another one before each step, up to so many.
            let joined = Cell::new(0);
            let more = |_: &Front<'_>, threads| {
                let more = usize::from(threads < most);
                joined.set(joined.get() + more);
                Some(more)
            };
            let mut threads = first;
            let needed = decode(&mut front, &mut None, &mut out, limits, &mut threads, more);
            assert_eq!((needed, threads), (None, first + joined.get()));
            assert!(joined.get() > 0 && front.walk.ended);
            assert!(out[..size] == data);
        }
    }

    #[test]
    fn a_run_that_nobody_needs_ends() {
        let data = sample(3_000_000);
        let frame = compress(&data, Level::FASTEST);
        let (mut front, history) = start(&frame);
        let size = data.len();
        let mut out = alloc::vec![0; size + SLACK];
        let steps = Cell::new(0);
        let more = |_: &Front<'_>, _| {
            steps.set(steps.get() + 1);
            (steps.get() < 5).then_some(0)
        };
        let limits = Limits { size, history };
        let needed = decode(&mut front, &mut None, &mut out, limits, &mut 1, more);
        assert_eq!((needed, steps.get()), (None, 5));
        assert!(!front.walk.ended);
    }

    /// Does the steps of `threads` threads, and of some more later on, in any
    /// order. When all that were taken are done, there has to be a new one,
    /// or nothing left.
    fn run(run: &Run<'_, '_>, mut threads: usize, below: &mut impl FnMut(usize) -> usize) {
        let mut worker = Worker::new();
        let mut taken = Vec::new();
        loop {
            let mut state = lock(&run.state);
            if below(100) == 0 {
                threads += below(4);
                state.plan.ahead += below(4);
                state.plan.leave &= below(2) > 0;
            }
            let more = taken.is_empty() || taken.len() < threads && below(3) > 0;
            if more && let Some(work) = state.next() {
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
            let (mut front, history) = start(&frame);
            let expected = decompress(&frame, &DecodeOptions::default());
            let size = expected.as_ref().map_or(4 << 20, Vec::len);
            let mut out = alloc::vec![0; size + SLACK];
            // The output may have to grow soon after that place.
            let near = size.min(place + below(1 << 20));
            let mut room = [size, near][below(2)] + SLACK;
            let mut checksum = Some(Checksum {
                hash: Xxh64::new(),
                len: 0,
            });
            let threads = 1 + below(8);
            let mut plan = Plan {
                size,
                room,
                portion: [1000, 1000, 30_000][below(3)],
                ahead: [1, 2, 1 + below(10)][below(3)],
                leave: below(4) == 0,
            };
            loop {
                plan.room = room;
                let state = State::new(plan, front, checksum, &mut out[..room]);
                let threads_run = Run::new(state, history, plan.portion);
                run(&threads_run, threads, &mut below);
                let state = threads_run.state.into_inner();
                let state = state.unwrap_or_else(PoisonError::into_inner);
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
