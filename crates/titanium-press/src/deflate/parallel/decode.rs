//! Decompression on several threads.
//!
//! The input is cut into parts. A thread takes a part and looks for the
//! first sync marker in it, the bytes `00 00 FF FF` at the end of an empty
//! stored block, which an encoder writes when it flushes. From there it
//! decodes without knowing the window ([`Planes`]), up to the first marker
//! after its part, where another thread starts. The output is a [`Chain`]
//! of [`Run`]s of a bounded length. All of them refer to the window before
//! the first one.
//!
//! The [`Front`] is the serial decoder: all output before it is certain.
//! Where a chain starts at the front, the front moves over its runs at
//! once, and their output is filled in later, at the same time as that of
//! others ([`Job`]). All that the front has to find out is the window
//! after the chain, with a lookup for each of its 32 KiB. Where no chain
//! starts, the front decodes as usual until it comes to a marker in
//! another part. It also takes over a chain that no thread goes on with,
//! because it is faster with the window.
//!
//! So a run counts only if the serial decoder gets to its start. The four
//! bytes may well stand elsewhere, for instance in the data of a stored
//! block, or a run may end in an error or have too much output: then the
//! front decodes that part itself, with the output, the errors and the
//! limits of the serial decoder. What the threads find out ahead of the
//! front only saves time.
//!
//! Any thread moves the front, but one at a time. That takes about 20 us
//! for a chain and far less for a run in it, whatever their length. So the
//! threads wait for each other only if parts and runs are too short for
//! their number. Both are therefore longer for very many threads.

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::sync::Arc;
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

/// Measurement only: where the time of the threads goes.
mod trace {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::Instant;

    pub(super) const NAMES: [&str; 14] = [
        "lock_us", "jump_us", "front_us", "fill_us", "ahead_us", "lost_us", "start_us", "idle_us",
        "jumps", "front_kib", "fills", "aheads", "steps", "idles",
    ];
    pub(super) const LOCK: usize = 0;
    pub(super) const JUMP: usize = 1;
    pub(super) const FRONT: usize = 2;
    pub(super) const FILL: usize = 3;
    pub(super) const AHEAD: usize = 4;
    pub(super) const LOST: usize = 5;
    pub(super) const START: usize = 6;
    pub(super) const IDLE: usize = 7;
    pub(super) const JUMPS: usize = 8;
    pub(super) const FRONT_KIB: usize = 9;
    pub(super) const FILLS: usize = 10;
    pub(super) const AHEADS: usize = 11;
    pub(super) const STEPS: usize = 12;
    pub(super) const IDLES: usize = 13;
    static SUMS: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];
    static ON: OnceLock<bool> = OnceLock::new();

    pub(super) fn on() -> bool {
        *ON.get_or_init(|| std::env::var_os("TP_TRACE").is_some())
    }

    pub(super) fn now() -> Option<Instant> {
        on().then(Instant::now)
    }

    /// Adds the time since `start` in nanoseconds.
    pub(super) fn time(what: usize, start: Option<Instant>) {
        if let Some(start) = start {
            SUMS[what].fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
        }
    }

    pub(super) fn count(what: usize, n: usize) {
        if on() {
            SUMS[what].fetch_add(n as u64, Relaxed);
        }
    }

    pub(super) fn print(text: std::fmt::Arguments<'_>) {
        if !on() {
            return;
        }
        let mut line = std::string::String::new();
        for (name, sum) in NAMES.iter().zip(&SUMS) {
            let mut sum = sum.swap(0, Relaxed);
            if name.ends_with("_us") {
                sum /= 1000;
            }
            line += &std::format!(" {name}={sum}");
        }
        std::eprintln!("trace {text}{line}");
    }
}

/// Measurement only: a number from the environment.
fn tune(name: &str, usual: usize) -> usize {
    let set = std::env::var(name).ok().and_then(|v| v.parse::<usize>().ok());
    set.unwrap_or(usual)
}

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
const RUN_PER_THREAD: usize = (1 << 13) / FINER;
/// The output of a part, about: this, or the other one for each thread.
const PART: usize = (1 << 20) / FINER;
const PART_PER_THREAD: usize = (1 << 15) / FINER;
/// The parts that may wait for the front, for each thread.
const AHEAD: usize = 2;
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
        let kib = |name: &str, usual: usize| tune(name, usual >> 10) << 10;
        let run = kib("TP_RUN", RUN).max(threads * kib("TP_PER_THREAD", RUN_PER_THREAD));
        let part = kib("TP_PART", PART).max(threads * kib("TP_PART_PER_THREAD", PART_PER_THREAD));
        Self {
            threads,
            part,
            run,
            ahead: threads * tune("TP_AHEAD", AHEAD) * (part / run).max(1),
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
    /// Measurement only: when the threads were started.
    start: Option<std::time::Instant>,
}

/// A run to be decoded.
struct Task {
    /// The start and the end of the part. The chain goes on to a marker
    /// after it.
    part: Range<usize>,
    /// The decoder after the last run, with planes that follow those of
    /// the run, and its position in the input. `None` for the first run:
    /// its start is still to be found.
    from: Option<(Scratch, usize)>,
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
}

/// The output that starts at the first marker of a part. All of it refers
/// to the window there.
struct Chain {
    /// The runs that the front has not passed yet.
    runs: VecDeque<Run>,
    tail: Tail,
}

/// How a chain goes on after the runs that it has.
enum Tail {
    /// With a run that a thread decodes or that is in [`Shared::tasks`].
    Open,
    /// Only the front can go on. For a chain that has a run already, the
    /// planes follow the last one.
    Lost(Option<Scratch>),
    /// Not at all: it ends at a marker, where the next chain may start.
    Marker,
}

/// What a thread found ahead of the front.
struct Ahead {
    run: Option<Run>,
    tail: Tail,
    /// The next run, if the chain is open.
    task: Option<Task>,
}

/// The serial decoder.
struct Front<'o> {
    core: Core,
    ip: usize,
    next: Next,
    /// The window here, or at the start of the chain that the front is in.
    history: Arc<History>,
    /// The length of the output so far.
    len: usize,
    /// The room for the output from here on.
    rest: &'o mut [u8],
}

/// Where the front goes on.
#[derive(Clone, Copy)]
enum Next {
    /// In the chain of the part that starts there.
    Chain(usize),
    /// After a marker: with the chain that starts there, if one does.
    Marker,
    /// Without a chain.
    Here,
}

/// How the front moves.
enum Step {
    /// Over a run, to go on like that.
    Over(Run, Next),
    /// By decoding. In a chain, the planes follow the output so far.
    Decode(Option<Scratch>),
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
    /// A run, and the window that it refers to.
    Run(Scratch, Arc<History>),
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
    /// The chains that the front may still need, by the start of the part.
    chains: BTreeMap<usize, Chain>,
    /// The number of runs in them.
    waiting: usize,
    /// The next runs of open chains that no thread has started.
    tasks: BTreeMap<usize, Task>,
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
    /// Whether the front moved since the last time that they were woken.
    moved: bool,
}

impl<'i> Decoder<'i> {
    fn new(input: &'i [u8], limit: usize, ceiling: usize, plan: Plan) -> Self {
        Self {
            input,
            limit,
            ceiling,
            plan,
            floor: AtomicUsize::new(0),
            start: trace::now(),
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
            chains: BTreeMap::new(),
            waiting: 0,
            tasks: BTreeMap::new(),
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
            moved: false,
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
        let start = trace::now();
        on_threads(self.plan.threads, || self.work::<C>(&shared, &wake));
        let threads_time = start.map(|s| s.elapsed());
        let mut shared = shared.into_inner().unwrap_or_else(|e| e.into_inner());
        if trace::on() {
            let start = trace::now();
            let scratches = shared.scratches.len();
            let histories = shared.histories.len();
            shared.scratches = Vec::new();
            shared.histories = Vec::new();
            let freed = start.map(|s| s.elapsed());
            trace::print(format_args!(
                "threads={} run_kib={} part_kib={} ahead={} span={:?} free_time={:?} scratches={} histories={}",
                self.plan.threads,
                self.plan.run >> 10,
                self.plan.part >> 10,
                self.plan.ahead,
                threads_time.unwrap_or_default(),
                freed.unwrap_or_default(),
                scratches,
                histories,
            ));
        }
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
        let local = std::env::var_os("TP_LOCAL").is_some();
        trace::time(trace::START, self.start);
        let mut spares = Vec::new();
        let mut state = lock(shared);
        loop {
            // Everything waits for the front, so it comes first.
            if state.end.is_none() && state.front_can_move() {
                state = self.move_front(state, shared, wake);
            } else if let Some(job) = state.jobs.pop() {
                release(state, wake);
                let start = trace::now();
                let (index, piece, source) = job.run::<C>();
                trace::time(trace::FILL, start);
                trace::count(trace::FILLS, 1);
                let start = trace::now();
                state = lock(shared);
                trace::time(trace::LOCK, start);
                state.pieces[index] = Some(piece);
                if let Source::Run(scratch, history) = source {
                    if local && spares.len() < 2 {
                        spares.push(scratch);
                    } else {
                        state.scratches.push(scratch);
                    }
                    state.histories.extend(Arc::into_inner(history));
                }
            } else if state.end.is_some() {
                break;
            } else if let Some(task) = self.next_task(&mut state) {
                // One for the run and one for the next in the chain.
                while spares.len() < 2 && !state.scratches.is_empty() {
                    spares.extend(state.scratches.pop());
                }
                release(state, wake);
                let part = task.part.start;
                let start = trace::now();
                let ahead = self.decode_ahead(task, &mut spares);
                let got = ahead.run.is_some();
                trace::time(if got { trace::AHEAD } else { trace::LOST }, start);
                trace::count(trace::AHEADS, usize::from(got));
                let start = trace::now();
                state = lock(shared);
                trace::time(trace::LOCK, start);
                self.keep(&mut state, part, ahead);
            } else {
                state.idle += 1;
                let start = trace::now();
                state = wake.wait(state).unwrap_or_else(|e| e.into_inner());
                trace::time(trace::IDLE, start);
                trace::count(trace::IDLES, 1);
                state.idle -= 1;
            }
        }
    }

    /// The next run to be decoded ahead of the front.
    fn next_task<C>(&self, state: &mut Shared<'_, C>) -> Option<Task> {
        if state.waiting >= self.plan.ahead {
            return None;
        }
        // The front comes to the first parts first.
        if let Some((_, task)) = state.tasks.pop_first() {
            return Some(task);
        }
        let part = self.take_part(state)?;
        let chain = Chain {
            runs: VecDeque::new(),
            tail: Tail::Open,
        };
        state.chains.insert(part.start, chain);
        Some(Task { part, from: None })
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

    /// Decodes a run without the window.
    fn decode_ahead(&self, task: Task, spares: &mut Vec<Scratch>) -> Ahead {
        let mut spare = || {
            spares.pop().unwrap_or_else(|| Scratch {
                core: Core::new(self.ceiling),
                planes: Planes::new(self.plan.run + OUT_MARGIN),
            })
        };
        let lost = |scratch| Ahead {
            run: None,
            tail: Tail::Lost(scratch),
            task: None,
        };
        let part = task.part;
        let (mut scratch, start) = match task.from {
            Some(from) => from,
            None => {
                let Some(start) = find_marker(self.input, part.start, part.end) else {
                    return lost(None);
                };
                let mut scratch = spare();
                scratch.core.reset(self.ceiling);
                scratch.planes.clear();
                (scratch, start)
            }
        };
        let Scratch { core, planes } = &mut scratch;
        let mut ip = start;
        let tail = loop {
            match planes.decode_block(core, self.input, &mut ip) {
                Ok(false) if planes.is_full() => break Tail::Open,
                // The front decodes the end of the input.
                Ok(false) => break Tail::Lost(None),
                Ok(true) if core.is_done() => break Tail::Lost(None),
                Ok(true) if ip >= part.end && self.after_marker(core, ip) => break Tail::Marker,
                // An error: the front has to see for itself if it gets
                // there. Or it has passed the part already.
                result => {
                    if result.is_err() || part.start < self.floor.load(Ordering::Relaxed) {
                        planes.rewind();
                        return lost(Some(scratch));
                    }
                }
            }
        };
        let next = |mut next: Scratch| {
            next.core = core.clone();
            next.planes.follow(planes);
            next
        };
        let (tail, task) = match tail {
            Tail::Open => {
                let from = Some((next(spare()), ip));
                (Tail::Open, Some(Task { part, from }))
            }
            Tail::Lost(_) => (Tail::Lost(Some(next(spare()))), None),
            Tail::Marker => (Tail::Marker, None),
        };
        let input = start..ip;
        Ahead {
            run: Some(Run { scratch, input }),
            tail,
            task,
        }
    }

    /// Whether `core` ended a block with a sync marker at `ip`.
    fn after_marker(&self, core: &Core, ip: usize) -> bool {
        core.is_aligned() && self.input[..ip].ends_with(&MARKER)
    }

    /// Adds what a thread found to the chain of the part that starts at
    /// `part`.
    fn keep<C>(&self, state: &mut Shared<'_, C>, part: usize, ahead: Ahead) {
        let Ahead { run, tail, task } = ahead;
        match &run {
            Some(run) => {
                state.empty = 0;
                self.add_sample(state, run.input.len(), run.scratch.planes.len());
            }
            None if matches!(tail, Tail::Lost(None)) => state.empty += 1,
            None => {}
        }
        if let Some(chain) = state.chains.get_mut(&part) {
            state.waiting += usize::from(run.is_some());
            chain.runs.extend(run);
            chain.tail = tail;
            state.tasks.extend(task.map(|task| (part, task)));
        } else {
            // The front has passed the part in the meantime.
            state.reuse(Chain {
                runs: run.into_iter().collect(),
                tail,
            });
            state.reuse_task(task);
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

    /// Drops what the front does not need, if it needs no chain of a part
    /// that starts before `floor`.
    fn pass<C>(&self, state: &mut Shared<'_, C>, floor: usize) {
        self.floor.store(floor, Ordering::Relaxed);
        state.parts = state.parts.split_off(&floor);
        let chains = state.chains.split_off(&floor);
        for chain in mem::replace(&mut state.chains, chains).into_values() {
            state.waiting -= chain.runs.len();
            state.reuse(chain);
        }
        let tasks = state.tasks.split_off(&floor);
        for task in mem::replace(&mut state.tasks, tasks).into_values() {
            state.reuse_task(Some(task));
        }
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
        let step = self.next_step(&mut state, &front);
        if let Step::Over(run, next @ Next::Chain(_)) = step {
            // This takes no longer than to let go of the lock.
            let (place, source) = front.pass(run, next);
            state.add_job(place, source);
            state.front = Some(front);
            trace::count(trace::STEPS, 1);
            return state;
        }
        let fresh = state.histories.pop();
        release(state, wake);

        let start = trace::now();
        let before = (front.ip, front.len);
        let decoded = matches!(step, Step::Decode(_));
        let moved = match step {
            Step::Over(run, next) => {
                // The next chain refers to the window at its own start.
                let history = front.history_after(&run.scratch.planes, fresh);
                let (place, source) = front.pass(run, next);
                front.history = history;
                Ok((false, place, source))
            }
            Step::Decode(scratch) => {
                if let Some(scratch) = &scratch {
                    front.history = front.history_after(&scratch.planes, fresh);
                }
                self.decode_piece(&mut front)
            }
        };
        if decoded {
            trace::time(trace::FRONT, start);
            trace::count(trace::FRONT_KIB, (front.len - before.1) >> 10);
        } else {
            trace::time(trace::JUMP, start);
            trace::count(trace::JUMPS, 1);
        }

        let start = trace::now();
        state = lock(shared);
        trace::time(trace::LOCK, start);
        match moved {
            Ok((done, place, source)) => {
                state.add_job(place, source);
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
            wake.notify_all();
        } else if let Some(part) = state.part_at(&front) {
            self.pass(&mut state, part);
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
            if let Some(run) = chain.runs.pop_front() {
                state.waiting -= 1;
                if self.accepts(front, &run) {
                    let ends = chain.runs.is_empty() && matches!(chain.tail, Tail::Marker);
                    let next = if ends { Next::Marker } else { Next::Chain(part) };
                    return Step::Over(run, next);
                }
                lost = Some(run.scratch);
            } else if let Tail::Lost(scratch) = &mut chain.tail {
                lost = scratch.take();
            } else if let Some(task) = state.tasks.remove(&part) {
                lost = task.from.map(|(scratch, _)| scratch);
            }
        }
        match front.next {
            Next::Chain(part) => {
                self.leave(state, part);
                // Without the output of a run that was too long.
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

impl<'o> Front<'o> {
    /// A decoder at the start of a stream.
    fn new(ceiling: usize, dict: Option<&[u8]>) -> Self {
        let mut history = History::new();
        history.push(dict.unwrap_or_default());
        Self {
            core: Core::new(ceiling),
            ip: 0,
            next: Next::Here,
            history: Arc::new(history),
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
                Arc::make_mut(&mut self.history).push(&bytes);
                // What follows has to stay behind it.
                self.rest = &mut [];
                Place::Alone(bytes, op)
            }
            None => {
                Arc::make_mut(&mut self.history).push(&self.rest[..op]);
                self.place(op)
            }
        };
        Ok((done, place))
    }

    /// The history after `planes`, which refer to this one, in `fresh` if
    /// there is one.
    fn history_after(&self, planes: &Planes, fresh: Option<History>) -> Arc<History> {
        let mut history = fresh.unwrap_or_else(History::new);
        history.follow(&self.history, planes);
        Arc::new(history)
    }

    /// Moves over `run`, but for the history. Returns the output.
    fn pass(&mut self, mut run: Run, next: Next) -> (Place<'o>, Source) {
        let len = run.scratch.planes.len();
        mem::swap(&mut self.core, &mut run.scratch.core);
        self.ip = run.input.end;
        self.next = next;
        self.len += len;
        let history = Arc::clone(&self.history);
        (self.place(len), Source::Run(run.scratch, history))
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

impl<'o, C> Shared<'o, C> {
    /// The part whose chain `front` goes on with, if there is one.
    fn part_at(&self, front: &Front<'_>) -> Option<usize> {
        match front.next {
            Next::Chain(part) => Some(part),
            // The part that the front is in.
            Next::Marker => self.parts.range(..=front.ip).next_back().copied(),
            Next::Here => None,
        }
    }

    /// Whether the front is free and does not wait for a run.
    fn front_can_move(&self) -> bool {
        let Some(front) = &self.front else {
            return false;
        };
        let Some(part) = self.part_at(front) else {
            return true;
        };
        self.chains.get(&part).is_none_or(|chain| {
            let open = matches!(chain.tail, Tail::Open);
            !chain.runs.is_empty() || !open || self.tasks.contains_key(&part)
        })
    }

    /// Adds a job for the output that the front moved over.
    fn add_job(&mut self, place: Place<'o>, source: Source) {
        self.jobs.push(Job {
            index: self.pieces.len(),
            place,
            source,
        });
        self.pieces.push(None);
        self.moved = true;
    }

    /// Keeps the allocations of a chain.
    fn reuse(&mut self, chain: Chain) {
        let runs = chain.runs.into_iter().map(|run| run.scratch);
        self.scratches.extend(runs);
        if let Tail::Lost(scratch) = chain.tail {
            self.scratches.extend(scratch);
        }
    }

    /// Keeps the allocations of a task.
    fn reuse_task(&mut self, task: Option<Task>) {
        let from = task.and_then(|task| task.from);
        self.scratches.extend(from.map(|(scratch, _)| scratch));
    }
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
