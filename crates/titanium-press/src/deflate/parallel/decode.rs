//! Decompression on several threads.
//!
//! The input is cut into parts. A thread takes a part and looks for the
//! first sync marker in it, the bytes `00 00 FF FF` at the end of an empty
//! stored block, which an encoder writes when it flushes. From there it
//! decodes without knowing the window ([`Planes`]), up to the first marker
//! after its part, where another thread starts. The output comes in pieces
//! of a bounded length: a chain of [`Run`]s.
//!
//! The [`Front`] is the serial decoder: all output before it is certain.
//! Where a run starts at the front, the front moves over the whole run at
//! once. All it needs is the window after the run, which takes a lookup
//! for each of its last 32 KiB. The output of the run is filled in later,
//! at the same time as that of others ([`Job`]). Where no run starts, the
//! front decodes as usual until it comes to a marker in another part. It
//! also takes over a chain that is not complete, because it is faster with
//! the window.
//!
//! So a run counts only if the serial decoder gets to its start. The four
//! bytes may well stand elsewhere, for instance in the data of a stored
//! block, or a run may end in an error or have too much output: then the
//! front decodes that part itself, with the output, the errors and the
//! limits of the serial decoder. What the threads find out ahead of the
//! front only saves time.
//!
//! Any thread moves the front, but one at a time. For a run that takes
//! about 10 us whatever its length, so the threads wait for each other
//! only if the runs are too short for their number. The runs are
//! therefore longer the more threads there are.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;
use core::mem;
use core::num::NonZeroUsize;
use core::ops::Range;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::thread;

use super::{lock, on_threads};
use crate::checksum::Check;
use crate::deflate::fast::OUT_MARGIN;
use crate::deflate::inflate::{Core, Status};
use crate::deflate::planes::{History, Planes};
use crate::deflate::window::Window;
use crate::deflate::{
    DecodeError, Expect, HistoryPolicy, RESERVE_CAP, WindowTransfer, inflate_append,
};

/// The end of an empty stored block.
const MARKER: [u8; 4] = [0, 0, 0xff, 0xff];
/// `cargo fuzz` builds with `--cfg fuzzing`: then the work is cut so many
/// times finer, for the short streams that a fuzzer makes.
const FINER: usize = if cfg!(fuzzing) { 1 << 8 } else { 1 };
/// Shorter inputs are not worth a second thread.
const MIN_INPUT: usize = (1 << 18) / FINER;
/// The least output that is worth a thread.
const MIN_SHARE: usize = (1 << 18) / FINER;
/// The output that the calling thread decodes before the others start, at
/// least. It tells how well the data compresses.
const HEAD: usize = (1 << 15) / FINER;
/// The most output of a run: this, or the other one for each thread.
const RUN: usize = (1 << 18) / FINER;
const RUN_PER_THREAD: usize = (1 << 16) / FINER;
/// The output of a part, about, unless a run is longer.
const PART: usize = (1 << 20) / FINER;
/// The most output in runs that wait for the front, for each thread.
const AHEAD: usize = (1 << 22) / FINER;
/// The front gives its output to a job after about this much.
const PIECE: usize = (1 << 20) / FINER;
/// A job fills in and checksums this much at a time, so that it stays in
/// the cache in between.
const BLOCK: usize = 1 << 14;
/// The start of a stream may compress so many times better or worse than
/// all of it. Room that is not used costs next to nothing where the system
/// hands out memory on demand. Too little of it costs a copy of the output.
const SPREAD: u64 = 4;

/// How the work is cut up.
#[derive(Clone, Copy, Debug)]
struct Plan {
    threads: usize,
    /// The output of a part, about.
    part: usize,
    /// The most output of a run.
    run: usize,
    /// No run starts while so many wait for the front.
    ahead: usize,
}

impl Plan {
    /// The plan for about `output` bytes.
    fn new(output: usize, threads: usize) -> Self {
        let threads = threads.min(output / MIN_SHARE).max(1);
        let run = RUN.max(threads.saturating_mul(RUN_PER_THREAD));
        Self {
            threads,
            part: PART.max(run),
            run,
            ahead: threads * (AHEAD / run).max(2),
        }
    }
}

/// Decodes one raw DEFLATE stream from the start of `input` on up to
/// `threads` threads, like [`inflate_append`] into an empty vector.
/// Returns the output, the input bytes consumed and the checksum of the
/// output.
pub(crate) fn inflate<C: Check>(
    input: &[u8],
    limit: Option<u64>,
    ceiling: usize,
    dict: Option<&[u8]>,
    expect: Expect,
    threads: NonZeroUsize,
) -> Result<(Vec<u8>, usize, C), DecodeError> {
    // Without a marker the other threads would find nothing to do.
    if threads.get() > 1 && input.len() >= MIN_INPUT && find_marker(input, 0, input.len()).is_some()
    {
        let limit = limit.map_or(usize::MAX, |l| usize::try_from(l).unwrap_or(usize::MAX));
        let mut front = Front::new(ceiling, dict);
        let head = front.decode(input, limit, |_, _, len| len >= HEAD);
        // Otherwise the stream is short, as far as it is valid.
        if let Ok((false, head)) = head {
            let (output, room) = guess_size(input.len(), expect, (front.ip, front.len));
            let plan = Plan::new(output, threads.get());
            let decoder = Decoder::new(input, limit, ceiling, plan);
            return decoder.decode(front, head.into_bytes(), room.min(limit));
        }
    }
    let mut out = Vec::new();
    let used = inflate_append(input, &mut out, limit, ceiling, dict, expect)?;
    let mut check = C::default();
    check.update(&out);
    Ok((out, used, check))
}

/// Guesses the size of the output of `len` bytes of input, which starts
/// with the output `sample.1` from the input `sample.0`. Returns the likely
/// size and the room to allocate.
fn guess_size(len: usize, expect: Expect, sample: (usize, usize)) -> (usize, usize) {
    let len = len as u64;
    let claim = match expect {
        Expect::Claimed(size) => size,
        _ => 0,
    };
    let guess = u128::from(len) * sample.1 as u128 / sample.0.max(1) as u128;
    let guess = u64::try_from(guess).unwrap_or(u64::MAX).min(1 << 60);
    // A claim is the size modulo 2^32.
    let wraps = (guess + (1 << 31)).saturating_sub(claim) >> 32;
    let claimed = claim + (wraps << 32);
    let (size, room) = if claimed / SPREAD <= guess && guess / SPREAD <= claimed {
        (claimed, claimed)
    } else {
        (guess, guess * SPREAD)
    };
    // Neither a claim nor the start of a stream proves anything about the
    // rest of it.
    let most = len.saturating_mul(32).max(RESERVE_CAP as u64);
    let to_usize = |size: u64| usize::try_from(size).unwrap_or(usize::MAX);
    (to_usize(size.min(most)), to_usize(room.min(most)))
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

/// A run: the start of the part that its chain belongs to, and the number
/// of runs before it in the chain.
type Id = (usize, usize);

/// A run to be decoded.
struct Task {
    id: Id,
    /// The end of the part. The chain goes on to a marker after it.
    end: usize,
    /// The decoder after the run before this one, and its position. `None`
    /// for the first run: its start is still to be found.
    from: Option<(Core, usize)>,
}

/// What a thread needs to decode without the window.
struct Scratch {
    core: Core,
    planes: Planes,
}

/// Output that was decoded without the window.
struct Run {
    /// The output and, in `core`, the state of the decoder after it.
    scratch: Scratch,
    /// The input that the decoder used.
    input: Range<usize>,
    next: Next,
}

/// Where the front goes on.
#[derive(Clone, Copy)]
enum Next {
    /// With this run, if there is one.
    Run(Id),
    /// After a marker: with the run that starts there, if one does.
    Marker,
    /// Without a run.
    Here,
}

/// The serial decoder.
struct Front<'o> {
    core: Core,
    ip: usize,
    next: Next,
    history: History,
    /// The length of the output so far.
    len: usize,
    /// The room for the output from here on.
    rest: &'o mut [u8],
}

/// Where a piece of the output goes.
enum Place<'o> {
    /// Into the vector for all of the output.
    There(&'o mut [u8]),
    /// Into a vector of its own, of this length, because the other one is
    /// too short.
    Alone(Vec<u8>, usize),
}

/// Where a piece of the output comes from.
enum Source {
    /// It is in its place already.
    Place,
    /// A run, and the window before it.
    Run(Scratch, History),
}

/// A piece of the output to be written and checksummed.
struct Job<'o> {
    /// Its number, in the order of the output.
    index: usize,
    place: Place<'o>,
    source: Source,
}

/// A piece of the output that is complete.
struct Piece<C> {
    check: C,
    len: usize,
    /// Its bytes, unless they are in the vector for all of the output.
    alone: Option<Vec<u8>>,
}

/// What the threads share.
struct Shared<'o, C> {
    /// `None` while a thread moves the front.
    front: Option<Front<'o>>,
    /// Where the parts start that the front may still need, and at last
    /// where the input starts that no thread has taken.
    parts: BTreeSet<usize>,
    /// The parts in a row, up to now, that had no marker.
    empty: usize,
    /// Input and output of the last runs, for the length of the next parts.
    sample: (usize, usize),
    /// The runs that are not started, but the first ones of new parts.
    tasks: BTreeMap<Id, Task>,
    /// The runs in progress.
    busy: Vec<Id>,
    /// The runs that wait for the front.
    runs: BTreeMap<Id, Run>,
    jobs: Vec<Job<'o>>,
    /// The output so far; `None` for a piece that a job still writes.
    pieces: Vec<Option<Piece<C>>>,
    /// The input consumed by the whole stream, or the error in it.
    end: Option<Result<usize, DecodeError>>,
    /// Allocations to use again.
    scratches: Vec<Scratch>,
    histories: Vec<History>,
    /// The number of threads that wait for something to do.
    idle: usize,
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
        let mut output = zeroed(room.max(head.len()));
        let (place, rest) = output.split_at_mut(head.len());
        place.copy_from_slice(&head);
        let mut state = Shared {
            parts: BTreeSet::from([0]),
            empty: 0,
            // The start of the stream may be unlike the rest of it, so the
            // usual ratio counts as much.
            sample: (front.ip + HEAD / 3, front.len + HEAD),
            tasks: BTreeMap::new(),
            busy: Vec::new(),
            runs: BTreeMap::new(),
            jobs: vec![Job {
                index: 0,
                place: Place::There(place),
                source: Source::Place,
            }],
            pieces: vec![None],
            end: None,
            scratches: Vec::new(),
            histories: Vec::new(),
            idle: 0,
            front: None,
        };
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
        let shared = shared.into_inner().unwrap_or_else(|e| e.into_inner());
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
        let mut alone: Vec<Vec<u8>> = pieces.iter_mut().filter_map(|p| p.alone.take()).collect();
        if alone.is_empty() {
            output.shrink_to_fit();
            return output;
        }
        alone.insert(0, output);
        let mut all = vec![0; alone.iter().map(Vec::len).sum()];
        let mut rest = &mut all[..];
        let mut copies = Vec::new();
        for bytes in alone.iter().flat_map(|bytes| bytes.chunks(PIECE)) {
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
                place.copy_from_slice(bytes);
            }
        });
        all
    }

    /// What each thread does until the stream ends.
    fn work<'o, C: Check>(&self, shared: &Mutex<Shared<'o, C>>, wake: &Condvar) {
        // If a thread panics while it has the front, the others would wait
        // for it forever.
        let _alarm = Alarm { shared, wake };
        let mut state = lock(shared);
        loop {
            // Everything waits for the front, so it comes first.
            if state.end.is_none() && state.front_can_move() {
                state = self.move_front(state, shared, wake);
            } else if let Some(job) = state.jobs.pop() {
                drop(state);
                let (index, piece, source) = job.run::<C>();
                state = lock(shared);
                state.pieces[index] = Some(piece);
                if let Source::Run(scratch, history) = source {
                    state.scratches.push(scratch);
                    state.histories.push(history);
                }
            } else if state.end.is_some() {
                break;
            } else if let Some(task) = self.next_task(&mut state) {
                let id = task.id;
                state.busy.push(id);
                let scratch = state.scratches.pop();
                drop(state);
                let ahead = self.decode_ahead(task, scratch);
                state = lock(shared);
                state.busy.retain(|busy| *busy != id);
                self.keep(&mut state, id, ahead);
            } else {
                state.idle += 1;
                state = wake.wait(state).unwrap_or_else(|e| e.into_inner());
                state.idle -= 1;
            }
        }
    }

    /// The next run to be decoded ahead of the front.
    fn next_task<C>(&self, state: &mut Shared<'_, C>) -> Option<Task> {
        if state.runs.len() >= self.plan.ahead {
            return None;
        }
        // The front comes to the runs of the first parts first.
        if let Some((_, task)) = state.tasks.pop_first() {
            return Some(task);
        }
        let part = self.take_part(state)?;
        Some(Task {
            id: (part.start, 0),
            end: part.end,
            from: None,
        })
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

    /// Decodes a run without the window. Returns the run and the task for
    /// the next one in its chain, if they exist, and otherwise the scratch.
    fn decode_ahead(&self, task: Task, scratch: Option<Scratch>) -> Ahead {
        let (part, link) = task.id;
        let start = match &task.from {
            Some((_, ip)) => *ip,
            None => match find_marker(self.input, part, task.end) {
                Some(start) => start,
                None => return Ahead::Empty(scratch),
            },
        };
        let mut scratch = scratch.unwrap_or_else(|| Scratch {
            core: Core::new(self.ceiling),
            planes: Planes::new(self.plan.run + OUT_MARGIN),
        });
        let Scratch { core, planes } = &mut scratch;
        planes.clear();
        match task.from {
            Some((from, _)) => *core = from,
            None => core.reset(self.ceiling),
        }
        let mut ip = start;
        let next = loop {
            match planes.decode_block(core, self.input, &mut ip) {
                // The front has to see for itself if it gets there.
                Err(_) => return Ahead::Useless(scratch),
                Ok(false) if planes.is_full() => break Next::Run((part, link + 1)),
                // The front decodes the end of the input.
                Ok(false) => break Next::Here,
                Ok(true) if core.is_done() => break Next::Here,
                Ok(true) if ip >= task.end && self.after_marker(core, ip) => break Next::Marker,
                Ok(true) => {}
            }
            if part < self.floor.load(Ordering::Relaxed) {
                return Ahead::Useless(scratch);
            }
        };
        let rest = match next {
            Next::Run(id) => Some(Task {
                id,
                end: task.end,
                from: Some((core.clone(), ip)),
            }),
            _ => None,
        };
        let run = Run {
            scratch,
            input: start..ip,
            next,
        };
        Ahead::Run(run, rest)
    }

    /// Whether `core` ended a block with a sync marker at `ip`.
    fn after_marker(&self, core: &Core, ip: usize) -> bool {
        core.is_aligned() && self.input[..ip].ends_with(&MARKER)
    }

    /// Takes what a thread found ahead of the front.
    fn keep<C>(&self, state: &mut Shared<'_, C>, id: Id, ahead: Ahead) {
        match ahead {
            Ahead::Empty(scratch) => {
                state.empty += 1;
                state.scratches.extend(scratch);
            }
            Ahead::Useless(scratch) => state.scratches.push(scratch),
            Ahead::Run(run, rest) => {
                state.empty = 0;
                self.add_sample(state, run.input.len(), run.scratch.planes.len());
                if id.0 < self.floor.load(Ordering::Relaxed) {
                    state.scratches.push(run.scratch);
                    return;
                }
                state.runs.insert(id, run);
                state.tasks.extend(rest.map(|task| (task.id, task)));
            }
        }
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

    /// Drops what the front does not need, if it needs no run of a part
    /// that starts before `floor`.
    fn pass<C>(&self, state: &mut Shared<'_, C>, floor: usize) {
        self.floor.store(floor, Ordering::Relaxed);
        state.parts = state.parts.split_off(&floor);
        state.tasks = state.tasks.split_off(&(floor, 0));
        let runs = state.runs.split_off(&(floor, 0));
        let passed = mem::replace(&mut state.runs, runs);
        let passed = passed.into_values().map(|run| run.scratch);
        state.scratches.extend(passed);
    }

    /// Moves the front over the run that starts there, or decodes a piece
    /// if there is none.
    fn move_front<'s, 'o, C: Check>(
        &self,
        mut state: MutexGuard<'s, Shared<'o, C>>,
        shared: &'s Mutex<Shared<'o, C>>,
        wake: &Condvar,
    ) -> MutexGuard<'s, Shared<'o, C>> {
        let Some(mut front) = state.front.take() else {
            return state;
        };
        let id = state.run_at(&front);
        let run = id.and_then(|id| state.runs.remove(&id));
        let run = run.filter(|run| self.accepts(&front, run));
        let history = state.histories.pop();
        match (&run, front.next) {
            (Some(run), _) => {
                // If no thread goes on with the chain, the front does.
                if let Next::Run(next) = run.next {
                    state.tasks.remove(&next);
                }
            }
            (None, Next::Run((part, _))) => self.leave(&mut state, part),
            (None, Next::Marker) => self.leave(&mut state, front.ip),
            (None, Next::Here) => {}
        }
        drop(state);

        let before = (front.ip, front.len);
        let decoded = run.is_none();
        let moved = match run {
            Some(run) => Ok(front.jump(run, history)),
            None => self.decode_piece(&mut front),
        };

        state = lock(shared);
        match moved {
            Ok((done, place, source)) => {
                let index = state.pieces.len();
                state.pieces.push(None);
                state.jobs.push(Job {
                    index,
                    place,
                    source,
                });
                if done {
                    state.end = Some(Ok(front.ip));
                }
            }
            Err(error) => {
                state.jobs.clear();
                state.end = Some(Err(error));
            }
        }
        if decoded {
            self.add_sample(&mut state, front.ip - before.0, front.len - before.1);
        }
        if state.end.is_some() {
            // Nothing after the end is needed.
            self.pass(&mut state, usize::MAX);
        } else if let Some((part, _)) = state.run_at(&front) {
            self.pass(&mut state, part);
        }
        state.front = Some(front);
        // This thread goes on as well.
        if state.end.is_some() || state.idle <= 1 + state.jobs.len() {
            wake.notify_all();
        } else {
            for _ in 0..=state.jobs.len() {
                wake.notify_one();
            }
        }
        state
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
    /// that has runs or for about [`PIECE`] bytes of output.
    fn decode_piece<'o>(
        &self,
        front: &mut Front<'o>,
    ) -> Result<(bool, Place<'o>, Source), DecodeError> {
        let floor = self.floor.load(Ordering::Relaxed);
        let mut next = Next::Here;
        let (done, place) = front.decode(self.input, self.limit, |core, ip, len| {
            if ip >= floor && self.after_marker(core, ip) {
                next = Next::Marker;
                return true;
            }
            len >= PIECE
        })?;
        front.next = next;
        Ok((done, place, Source::Place))
    }
}

/// What a thread found ahead of the front.
enum Ahead {
    /// The part has no marker.
    Empty(Option<Scratch>),
    /// An error, or the front has passed the part already.
    Useless(Scratch),
    /// A run, and the next one of its chain.
    Run(Run, Option<Task>),
}

impl<'o> Front<'o> {
    /// A decoder at the start of a stream.
    fn new(ceiling: usize, dict: Option<&[u8]>) -> Self {
        let mut history = History::new();
        history.push(dict.unwrap_or_default());
        Self {
            core: Core::new(ceiling),
            ip: 0,
            next: Next::Here,
            history,
            len: 0,
            rest: &mut [],
        }
    }

    /// Decodes up to the end of the stream or of a block for which `stop`
    /// returns true: it takes the decoder, its position in the input and
    /// the length of the new output. Returns whether the stream ended, and
    /// the output.
    fn decode(
        &mut self,
        input: &[u8],
        limit: usize,
        mut stop: impl FnMut(&Core, usize, usize) -> bool,
    ) -> Result<(bool, Place<'o>), DecodeError> {
        let ceiling = self.core.ceiling;
        let mut window = Window::new(ceiling, HistoryPolicy::Eager, WindowTransfer::Compact);
        window.preset(self.history.window());
        let room = limit - self.len;
        // The output, once it does not fit the vector for all of it.
        let mut alone: Option<Vec<u8>> = None;
        let mut op = 0;
        let done = loop {
            let there = self.rest.len().min(room);
            let out = match &mut alone {
                Some(out) => &mut out[..],
                None => &mut self.rest[..there],
            };
            match self.core.step(input, &mut self.ip, out, &mut op, &window)? {
                Some(Status::Done) => break true,
                Some(Status::NeedsInput) => return Err(DecodeError::Truncated),
                Some(Status::NeedsOutput) if op >= room => return Err(DecodeError::OutputLimit),
                Some(Status::NeedsOutput) => {
                    let mut longer = match alone.take() {
                        Some(bytes) => bytes,
                        None => self.rest[..op].to_vec(),
                    };
                    longer.resize((2 * op).max(BLOCK).min(room), 0);
                    alone = Some(longer);
                }
                None if self.core.is_between_blocks() && stop(&self.core, self.ip, op) => {
                    break false;
                }
                None => {}
            }
        };
        self.len += op;
        let place = match alone {
            Some(mut bytes) => {
                bytes.truncate(op);
                self.history.push(&bytes);
                // What follows has to stay behind it.
                self.rest = &mut [];
                Place::Alone(bytes, op)
            }
            None => {
                self.history.push(&self.rest[..op]);
                self.place(op)
            }
        };
        Ok((done, place))
    }

    /// Moves over `run`. Returns whether the stream ended, and the output.
    fn jump(&mut self, mut run: Run, history: Option<History>) -> (bool, Place<'o>, Source) {
        let len = run.scratch.planes.len();
        let mut window = history.unwrap_or_else(History::new);
        window.follow(&self.history, &run.scratch.planes);
        let before = mem::replace(&mut self.history, window);
        mem::swap(&mut self.core, &mut run.scratch.core);
        self.ip = run.input.end;
        self.next = run.next;
        self.len += len;
        let place = self.place(len);
        (self.core.is_done(), place, Source::Run(run.scratch, before))
    }

    /// The place of the next `len` bytes of the output.
    fn place(&mut self, len: usize) -> Place<'o> {
        let rest = mem::take(&mut self.rest);
        if len > rest.len() {
            // What follows has to stay behind it.
            return Place::Alone(Vec::new(), len);
        }
        let (place, rest) = rest.split_at_mut(len);
        self.rest = rest;
        Place::There(place)
    }
}

impl Place<'_> {
    fn into_bytes(self) -> Vec<u8> {
        match self {
            Self::There(place) => place.to_vec(),
            Self::Alone(bytes, _) => bytes,
        }
    }
}

/// A zeroed vector of `size` bytes, or less if the system does not have
/// that many. Nothing is written here where it hands out zeroed pages on
/// demand.
fn zeroed(mut size: usize) -> Vec<u8> {
    // The size is a guess: that must not end the program, as a failed
    // allocation of `vec!` would.
    while size > RESERVE_CAP {
        let mut probe = Vec::<u8>::new();
        let result = probe.try_reserve_exact(size);
        // Keeps the compiler from leaving the allocation out.
        core::hint::black_box(&probe);
        if result.is_ok() {
            break;
        }
        size /= 2;
    }
    vec![0; size]
}

impl<C> Shared<'_, C> {
    /// The run that `front` goes on with, if there is one.
    fn run_at(&self, front: &Front<'_>) -> Option<Id> {
        match front.next {
            Next::Run(id) => Some(id),
            // The first one of the part that the front is in.
            Next::Marker => {
                let part = self.parts.range(..=front.ip).next_back();
                part.map(|&part| (part, 0))
            }
            Next::Here => None,
        }
    }

    /// Whether the front is free and does not wait for a run.
    fn front_can_move(&self) -> bool {
        let Some(front) = &self.front else {
            return false;
        };
        let id = self.run_at(front);
        id.is_none_or(|id| !self.busy.contains(&id))
    }
}

impl Job<'_> {
    /// Writes the piece. Returns its number, the piece, and where it came
    /// from.
    fn run<C: Check>(self) -> (usize, Piece<C>, Source) {
        let mut alone = None;
        let out = match self.place {
            Place::There(place) => place,
            Place::Alone(mut bytes, len) => {
                bytes.resize(len, 0);
                &mut alone.insert(bytes)[..]
            }
        };
        let len = out.len();
        let mut check = C::default();
        let mut at = 0;
        for block in out.chunks_mut(BLOCK) {
            if let Source::Run(scratch, history) = &self.source {
                history.fill(&scratch.planes, at, block);
            }
            at += block.len();
            check.update(block);
        }
        (self.index, Piece { check, len, alone }, self.source)
    }
}

/// Ends the work of all threads if one panics.
struct Alarm<'s, 'o, C> {
    shared: &'s Mutex<Shared<'o, C>>,
    wake: &'s Condvar,
}

impl<C> Drop for Alarm<'_, '_, C> {
    fn drop(&mut self) {
        if thread::panicking() {
            let mut state = lock(self.shared);
            // The panic goes on to the caller, who never sees this error.
            state.end = Some(Err(DecodeError::Truncated));
            state.jobs.clear();
            self.wake.notify_all();
        }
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

#[cfg(test)]
mod tests;
