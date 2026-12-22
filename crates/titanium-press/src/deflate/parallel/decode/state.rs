//! What the threads share: what they found ahead of the front, and the
//! output that waits to be filled in.

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

use super::BLOCK;
use super::front::{Front, Next, Place};
use crate::checksum::Check;
use crate::deflate::DecodeError;
use crate::deflate::inflate::Core;
use crate::deflate::planes::{History, Planes};

/// What a thread needs to decode without the window.
pub(super) struct Scratch {
    pub(super) core: Core,
    pub(super) planes: Planes,
}

/// A run to be decoded.
pub(super) struct Task {
    /// The part whose chain it belongs to. The chain goes on to a marker
    /// after the part.
    pub(super) part: Range<usize>,
    /// Where it starts in the input.
    pub(super) start: usize,
    /// The decoder after the last run, with planes that follow those of
    /// the run. `None` for the first run of the chain.
    pub(super) from: Option<Scratch>,
}

/// Output that was decoded without the window.
pub(super) struct Run {
    /// The thread that decoded it.
    pub(super) owner: usize,
    /// The output and, in `core`, the state of the decoder after it.
    pub(super) scratch: Scratch,
    /// The input that the decoder used.
    pub(super) input: Range<usize>,
}

/// The output that starts at the first marker of a part. All of it refers
/// to the window there.
pub(super) struct Chain {
    /// Where it starts in the input, once a thread has found that out and
    /// until the front comes there.
    pub(super) start: Option<usize>,
    /// The runs that the front has not passed yet.
    pub(super) runs: VecDeque<Run>,
    pub(super) tail: Tail,
}

/// How a chain goes on after the runs that it has.
pub(super) enum Tail {
    /// With a run that a thread decodes or that is in [`Shared::tasks`],
    /// if a thread does not still look for the start of the chain.
    Open,
    /// Only the front can go on. Where it waits for that, after the last
    /// run, this has planes that follow those of the run.
    Lost(Option<Scratch>),
    /// Not at all: it ends at a marker, where the next chain may start.
    Marker,
}

/// What a thread found ahead of the front.
pub(super) struct Ahead {
    pub(super) run: Option<Run>,
    pub(super) tail: Tail,
    /// The next run, if the chain is open.
    pub(super) task: Option<Task>,
}

/// Where a piece of the output comes from.
pub(super) enum Source {
    /// It is in its place already.
    Place,
    /// A run, and the window that it refers to.
    Run(Scratch, Arc<History>),
}

/// A piece of the output to be written and checksummed.
pub(super) struct Job<'o> {
    /// The thread that decoded it.
    pub(super) owner: usize,
    pub(super) place: Place<'o>,
    pub(super) source: Source,
}

/// A piece of the output that is complete.
pub(super) struct Piece<C> {
    pub(super) check: C,
    pub(super) len: usize,
    /// Its bytes, unless they are in the vector for all of the output.
    pub(super) alone: Option<Vec<u8>>,
}

/// What the threads share.
pub(super) struct Shared<'o, C> {
    /// The number of threads that have begun.
    pub(super) threads: usize,
    /// `None` while a thread moves the front.
    pub(super) front: Option<Front<'o>>,
    /// Where the parts start that the front may still need, and at last
    /// where the input starts that no thread has taken.
    pub(super) parts: BTreeSet<usize>,
    /// The parts in a row, up to now, that had no marker.
    pub(super) empty: usize,
    /// Input and output of the last runs, for the length of the next parts.
    pub(super) sample: (usize, usize),
    /// Whether the front passed a chain without a stop at its start, so
    /// there was no marker. From then on, only output that the front has
    /// passed counts for `sample`: the ratio of what is no part of the
    /// stream may be anything, and could make the parts too short.
    pub(super) misled: bool,
    /// The chains that the front may still need, by the start of the part.
    pub(super) chains: BTreeMap<usize, Chain>,
    /// The number of runs in them and in the jobs.
    pub(super) waiting: usize,
    /// The next runs of open chains that no thread has started.
    pub(super) tasks: BTreeMap<usize, Task>,
    /// By the thread that decoded the output, and the number of the piece.
    pub(super) jobs: BTreeMap<(usize, usize), Job<'o>>,
    /// The output so far; `None` for a piece that a job still writes.
    pub(super) pieces: Vec<Option<Piece<C>>>,
    /// The input consumed by the whole stream, or the error in it.
    pub(super) end: Option<Result<usize, DecodeError>>,
    /// Allocations to use again.
    pub(super) scratches: Vec<Scratch>,
    pub(super) histories: Vec<History>,
    /// The number of threads that wait for something to do.
    pub(super) idle: usize,
    /// Whether the front moved since the last time that they were woken.
    pub(super) moved: bool,
}

impl<'o, C> Shared<'o, C> {
    /// No work so far, for an input that decodes at the ratio of `sample`.
    pub(super) fn new(sample: (usize, usize)) -> Self {
        Self {
            threads: 0,
            front: None,
            parts: BTreeSet::from([0]),
            empty: 0,
            sample,
            misled: false,
            chains: BTreeMap::new(),
            waiting: 0,
            tasks: BTreeMap::new(),
            jobs: BTreeMap::new(),
            pieces: Vec::new(),
            end: None,
            scratches: Vec::new(),
            histories: Vec::new(),
            idle: 0,
            moved: false,
        }
    }

    /// The part whose chain `front` goes on with, if there is one.
    pub(super) fn part_at(&self, front: &Front<'_>) -> Option<usize> {
        match front.next {
            Next::Chain(part) => Some(part),
            // The part that the front is in.
            Next::Marker => self.parts.range(..=front.ip).next_back().copied(),
            Next::Here => None,
        }
    }

    /// Whether the front is free and waits for no thread. It waits only
    /// for one that looks for the start of a chain, which takes next to no
    /// time, or that decodes the very output that comes next. So whatever
    /// is in the input, the front is not much later than without them.
    pub(super) fn front_can_move(&self) -> bool {
        let Some(front) = &self.front else {
            return false;
        };
        let part = self.part_at(front);
        let Some((part, chain)) = part.and_then(|part| self.chains.get_key_value(&part)) else {
            return true;
        };
        let start = match front.next {
            Next::Marker => chain.start,
            _ => None,
        };
        let open = matches!(chain.tail, Tail::Open);
        start.is_some_and(|start| start != front.ip)
            || !chain.runs.is_empty()
            || !open
            || self.tasks.contains_key(part)
    }

    /// Opens a chain for `part`, whose start a thread will look for.
    pub(super) fn open(&mut self, part: usize) {
        let chain = Chain {
            start: None,
            runs: VecDeque::new(),
            tail: Tail::Open,
        };
        self.chains.insert(part, chain);
    }

    /// The chain of `part` starts at `start`, or has no marker to start at.
    pub(super) fn begin(&mut self, part: Range<usize>, start: Option<usize>) {
        self.empty = if start.is_some() { 0 } else { self.empty + 1 };
        // Otherwise the front has passed the part in the meantime.
        let Some(chain) = self.chains.get_mut(&part.start) else {
            return;
        };
        chain.start = start;
        if let Some(start) = start {
            let from = None;
            self.tasks.insert(part.start, Task { part, start, from });
        } else {
            chain.tail = Tail::Lost(None);
        }
    }

    /// Adds what a thread found to the chain of the part that starts at
    /// `part`.
    pub(super) fn keep(&mut self, part: usize, ahead: Ahead) {
        let Ahead { run, tail, task } = ahead;
        let Some(chain) = self.chains.get_mut(&part) else {
            // The front has passed the part in the meantime.
            self.scratches.extend(run.map(|run| run.scratch));
            self.reuse(tail, task);
            return;
        };
        self.waiting += usize::from(run.is_some());
        chain.runs.extend(run);
        let front = self.front.as_ref().map(|front| front.next);
        let waits = matches!(front, Some(Next::Chain(at)) if at == part);
        if matches!(tail, Tail::Lost(_)) && !(waits && chain.runs.is_empty()) {
            // On its way over the runs, the front finds out the window
            // after them.
            chain.tail = Tail::Lost(None);
            self.reuse(tail, task);
        } else {
            chain.tail = tail;
            self.tasks.extend(task.map(|task| (part, task)));
        }
    }

    /// Adds a job for the output that the front moved over.
    pub(super) fn add_job(&mut self, job: Job<'o>) {
        self.jobs.insert((job.owner, self.pieces.len()), job);
        self.pieces.push(None);
        self.moved = true;
    }

    /// Takes the job with this key: the thread that decoded the output and
    /// the number of the piece.
    pub(super) fn take_job(&mut self, key: (usize, usize)) -> Option<Job<'o>> {
        let job = self.jobs.remove(&key)?;
        self.waiting -= usize::from(matches!(job.source, Source::Run(..)));
        Some(job)
    }

    /// Drops the chains and tasks of all parts that start before `floor`.
    pub(super) fn pass(&mut self, floor: usize) {
        self.parts = self.parts.split_off(&floor);
        let chains = self.chains.split_off(&floor);
        for chain in core::mem::replace(&mut self.chains, chains).into_values() {
            self.misled |= chain.start.is_some();
            self.waiting -= chain.runs.len();
            let runs = chain.runs.into_iter().map(|run| run.scratch);
            self.scratches.extend(runs);
            self.reuse(chain.tail, None);
        }
        let tasks = self.tasks.split_off(&floor);
        for task in core::mem::replace(&mut self.tasks, tasks).into_values() {
            self.scratches.extend(task.from);
        }
    }

    /// Keeps the allocations of the end of a chain.
    fn reuse(&mut self, tail: Tail, task: Option<Task>) {
        if let Tail::Lost(scratch) = tail {
            self.scratches.extend(scratch);
        }
        self.scratches.extend(task.and_then(|task| task.from));
    }
}

impl Job<'_> {
    /// Writes the piece. Returns it, and where it came from.
    pub(super) fn run<C: Check>(self) -> (Piece<C>, Source) {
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
        (Piece { check, len, alone }, self.source)
    }
}
