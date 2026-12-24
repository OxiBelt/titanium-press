//! Decompression on several threads.
//!
//! A thread can only start where LZMA2 resets the dictionary: at every
//! block, and inside a block where the encoder chose to. A reset of the LZMA
//! state alone is not enough. Which models decode a literal depends on the
//! byte before it, so without that byte nobody can tell the bits of the
//! next symbol from those that follow. That is why no thread can decode
//! ahead without the window, as in DEFLATE.
//!
//! [`scan`] finds these places. It runs the [`Machine`] of the other
//! decoders over the whole input, but goes past the data of the chunks,
//! whose headers say how long it and its output are. That takes one short
//! step for each chunk, and it checks the container by the rules of the
//! serial decoder. Then the threads take [`Job`]s: runs of whole blocks, or
//! parts of a long block. For each of them they run the same machine again,
//! which decodes straight into the place of the output.
//!
//! All of this is for valid files. If there is anything wrong with the
//! input, [`decode`] gives up, and the caller starts over with the serial
//! decoder to get the right error.

use alloc::vec;
use alloc::vec::Vec;
use core::mem;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use super::DecodeOptions;
use super::chunk::resets_dictionary;
use super::lzma::Window;
use super::machine::{Machine, Stage};
use super::sink::{Sink, Sum, Whole};
use crate::deflate::Status;
use crate::deflate::parallel::{lock, on_threads};
use crate::xz::filter::{Chain, Pieces};
use crate::xz::header::BlockHeader;
use crate::xz::{Check, FormatError};

/// The least cost of a job that others follow: some 0.1 ms, and so far more
/// than it takes to hand out a job. `cargo fuzz` builds with `--cfg
/// fuzzing`: then much less is enough, for the short files that a fuzzer
/// makes.
pub(super) const LEAST: u64 = if cfg!(fuzzing) { 1 << 5 } else { 1 << 12 };

/// With more jobs or parts than this, or than a job for each
/// [`LEAST_INPUT`] bytes of a long input, the serial decoder does the work.
/// So the lists of them stay small, whatever a file claims.
const MAX_JOBS: usize = 1 << 17;
const LEAST_INPUT: usize = 1 << 10;

/// Larger vectors are not allocated without asking whether there is so much
/// memory.
const MAX_UNASKED: usize = 1 << 20;

/// The data that goes through the filters of a divided block at once.
const PIECE: usize = if cfg!(fuzzing) { 1 << 8 } else { 1 << 16 };

/// The filters of an undivided block undo all of it in one step, in which a
/// thread does not notice an error elsewhere. A longer block counts as
/// divided, into one part.
const MAX_FILTERED: usize = 16 * PIECE;

/// Decodes `input` on up to `threads` threads, in jobs that cost at least
/// `least` where possible. `None` if there is an error in the input or too
/// much output, or if it is no work for several threads.
pub(super) fn decode(
    input: &[u8],
    options: &DecodeOptions,
    threads: usize,
    least: u64,
) -> Option<Vec<u8>> {
    // Longer jobs for a long file, which would have too many.
    let least = least.max(input.len() as u64 / (MAX_JOBS as u64 / 2));
    let Plan { jobs, blocks, end } = scan(input, options, least)?;
    let enough = usize::try_from(end.cost / least).unwrap_or(usize::MAX);
    let threads = threads.min(jobs.len()).min(enough);
    if threads < 2 {
        return None;
    }
    // So far the size is only a claim, but data of that length could decode
    // to as much.
    let mut output = zeroed(end.output, threads)?;
    let mut rest = &mut output[..];
    let mut jobs: Vec<_> = jobs
        .into_iter()
        .map(|job| {
            let size = job.end.output - job.start.output;
            let (place, later) = mem::take(&mut rest).split_at_mut(size);
            rest = later;
            (job, Mutex::new(place))
        })
        .collect();
    // In stream order, a long job near the end would keep one thread busy
    // when the others have nothing left to do. The longest jobs first would
    // avoid that, but a damaged file might then be decoded nearly to its end
    // before the error at its start is found. So this is the order of the
    // stream, but a job that is longer than a thread's share of all that is
    // left goes ahead, just in time to end with the others. Any job has fewer
    // of those ahead of it than there are threads, so it starts no later than
    // the serial decoder would get there.
    jobs.sort_by_key(|(job, _)| job.start_by(end, threads));
    let failed = {
        let shared = Shared {
            input,
            options,
            jobs,
            next: AtomicUsize::new(0),
            blocks,
            failed: AtomicBool::new(false),
        };
        on_threads(threads, || shared.work());
        shared.failed.into_inner()
    };
    if failed && cfg!(fuzzing) {
        // Otherwise the serial decoder would hide the mistake.
        let result = super::decompress(input, options);
        assert!(
            result.is_err(),
            "the threads found an error in a valid file"
        );
    }
    (!failed).then_some(output)
}

/// A zeroed vector, or `None` if there is not enough memory for it and
/// `threads` threads. Nothing is written here where the system hands out
/// zeroed pages on demand.
fn zeroed(size: usize, threads: usize) -> Option<Vec<u8>> {
    // A failed allocation of `vec!` would end the program, and the size may
    // be a false claim.
    if size > MAX_UNASKED {
        let mut probe = Vec::<u8>::new();
        let besides = threads.saturating_mul(1 << 22);
        let result = probe.try_reserve_exact(size.saturating_add(besides));
        // Keeps the compiler from leaving the allocation out.
        core::hint::black_box(&probe);
        result.ok()?;
    }
    Some(vec![0; size])
}

/// A place in the input, and the one in the output that belongs to it.
#[derive(Clone, Copy, Debug, Default)]
struct Place {
    input: usize,
    output: usize,
    /// About how long it takes to decode all that comes before: 1 for each
    /// byte of LZMA data and for 32 bytes of output.
    cost: u64,
}

/// A part of the input that a thread decodes in one go.
#[derive(Debug)]
struct Job {
    start: Place,
    end: Place,
    kind: Kind,
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    /// Whole blocks of a stream with this check.
    Blocks(Check),
    /// Some of the chunks of the block with this number in [`Plan::blocks`].
    Part(usize),
}

impl Job {
    fn cost(&self) -> u64 {
        self.end.cost - self.start.cost
    }

    /// How much of the input `threads` threads may have decoded, up to
    /// `end`, when this job starts at the latest: its place in the stream,
    /// or less if they would have to wait for it at the end.
    fn start_by(&self, end: Place, threads: usize) -> u64 {
        let meanwhile = self.cost().saturating_mul(threads as u64);
        self.start.cost.min(end.cost.saturating_sub(meanwhile))
    }
}

/// The jobs of an input, in its order.
#[derive(Debug, Default)]
struct Plan<'i, 'o> {
    jobs: Vec<Job>,
    /// The blocks that are divided.
    blocks: Vec<Block<'i, 'o>>,
    end: Place,
}

/// Divides `input` into jobs that cost at least `least` where possible.
/// `None` if the container is damaged, if the output is beyond the limit or
/// beyond what data of that length can decode to, or if there are too many
/// jobs.
fn scan<'i, 'o>(input: &'i [u8], options: &DecodeOptions, least: u64) -> Option<Plan<'i, 'o>> {
    let most = MAX_JOBS.max(input.len() / LEAST_INPUT);
    let mut machine = Machine::new(*options);
    let mut headers = Headers::default();
    let mut plan = Plan::default();
    // Where the block starts, and where its parts do.
    let mut start = Place::default();
    let mut parts: Vec<Place> = Vec::new();
    // The data of all stored chunks so far.
    let mut stored = 0;
    let mut rest = input;
    loop {
        let stage = machine.stage;
        let at = input.len() - rest.len();
        let output = usize::try_from(machine.total()).ok()?;
        let here = Place {
            input: at,
            output,
            cost: (at - stored) as u64 + output as u64 / 32,
        };
        match stage {
            Stage::Block => start = here,
            Stage::Control if rest.first().is_some_and(|&byte| resets_dictionary(byte)) => {
                let is_long = |last: &Place| here.cost - last.cost >= least;
                if parts.last().is_none_or(is_long) {
                    parts.push(here);
                }
            }
            Stage::Stored | Stage::Packed(_) => {
                if !machine.skip(&mut rest) {
                    return None;
                }
                if stage == Stage::Stored {
                    stored += input.len() - rest.len() - at;
                }
                continue;
            }
            _ => {}
        }
        match machine.step(&mut rest, &mut headers) {
            Ok(None) => {}
            Ok(Some(Status::Done)) if rest.is_empty() => {
                plan.end = here;
                return Some(plan);
            }
            _ => return None,
        }
        if stage == Stage::BlockCheck {
            let (header, check) = headers.last.take()?;
            let end = input.len() - rest.len();
            let fits = header.filters.is_empty() || output - start.output <= MAX_FILTERED;
            if parts.len() < 2 && fits {
                plan.add_block(start, Place { input: end, ..here }, check, least);
            } else {
                // The end marker belongs to no part.
                parts.push(Place {
                    input: at - 1,
                    ..here
                });
                let block = Block {
                    header: &input[start.input..parts[0].input],
                    dictionary: header.dictionary,
                    filtered: !header.filters.is_empty(),
                    check,
                    stored: &input[end - check.size()..end],
                    parts: parts.len() - 1,
                    done: Mutex::default(),
                };
                plan.add_parts(&parts, block);
            }
            parts.clear();
        }
        if plan.jobs.len() + parts.len() > most {
            return None;
        }
    }
}

impl<'i, 'o> Plan<'i, 'o> {
    /// Adds a block that one thread decodes, to the last job if that is
    /// short and ends where the block starts.
    fn add_block(&mut self, start: Place, end: Place, check: Check, least: u64) {
        if let Some(last) = self.jobs.last_mut()
            && last.end.input == start.input
            && last.cost() < least
        {
            last.end = end;
        } else {
            let kind = Kind::Blocks(check);
            self.jobs.push(Job { start, end, kind });
        }
    }

    /// Adds a block with the places where its parts start, and the end of
    /// the last one.
    fn add_parts(&mut self, places: &[Place], block: Block<'i, 'o>) {
        let kind = Kind::Part(self.blocks.len());
        self.blocks.push(block);
        for (&start, &end) in places.iter().zip(&places[1..]) {
            self.jobs.push(Job { start, end, kind });
        }
    }
}

/// Takes the headers of the blocks, for [`scan`], but no data.
#[derive(Default)]
struct Headers {
    last: Option<(BlockHeader, Check)>,
}

impl Sink for Headers {
    fn start(&mut self, header: BlockHeader, check: Check) {
        self.last = Some((header, check));
    }

    fn reset(&mut self) {}

    fn room(&mut self, _: usize) -> Result<Option<(Window<'_>, usize)>, FormatError> {
        Ok(None)
    }

    fn take(&mut self, _: usize) {}

    fn finish(&mut self) -> bool {
        true
    }

    /// The threads find out.
    fn matches(&self, _: &[u8]) -> bool {
        true
    }
}

/// What the threads share.
struct Shared<'i, 'o> {
    input: &'i [u8],
    options: &'i DecodeOptions,
    /// The jobs in the order in which they start, and the places of their
    /// output.
    jobs: Vec<(Job, Mutex<&'o mut [u8]>)>,
    next: AtomicUsize,
    blocks: Vec<Block<'i, 'o>>,
    /// Whether there was an error. Then all threads stop.
    failed: AtomicBool,
}

impl<'o> Shared<'_, 'o> {
    /// What each thread does.
    fn work(&self) {
        let mut machine = Machine::new(*self.options);
        while !self.failed.load(Ordering::Relaxed)
            && let Some((job, place)) = self.jobs.get(self.next.fetch_add(1, Ordering::Relaxed))
        {
            let place = mem::take(&mut *lock(place));
            if !self.run(job, place, &mut machine) {
                self.failed.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Decodes a job to its place. Returns whether there was no error.
    fn run(&self, job: &Job, place: &'o mut [u8], machine: &mut Machine) -> bool {
        let mut sink = Whole::new(place);
        let (stage, check) = match job.kind {
            Kind::Blocks(check) => (Stage::Block, check),
            Kind::Part(number) => {
                let (header, check) = self.blocks[number].for_part();
                sink.start(header, check);
                (Stage::Control, check)
            }
        };
        machine.start_at(stage, check);
        let mut rest = &self.input[job.start.input..job.end.input];
        loop {
            match machine.step(&mut rest, &mut sink) {
                Ok(None) if !self.failed.load(Ordering::Relaxed) => {}
                Ok(Some(Status::NeedsInput)) if machine.stage == stage => break,
                _ => return false,
            }
        }
        let Some((data, sum)) = sink.into_full() else {
            return false;
        };
        let start = job.start.output;
        match job.kind {
            Kind::Blocks(_) => true,
            Kind::Part(number) => self.blocks[number].add(Part { start, data, sum }, &self.failed),
        }
    }
}

/// A block whose parts are decoded apart. There can be many of them, so it
/// leaves the memory for its filters to the thread that undoes them.
#[derive(Debug)]
struct Block<'i, 'o> {
    header: &'i [u8],
    dictionary: u32,
    /// Whether it has filters besides LZMA2.
    filtered: bool,
    check: Check,
    /// The check that the stream has for it.
    stored: &'i [u8],
    parts: usize,
    /// The parts that are ready, in any order.
    done: Mutex<Vec<Part<'o>>>,
}

/// A part of a block after LZMA2.
#[derive(Debug)]
struct Part<'o> {
    /// Where it is in the output.
    start: usize,
    data: &'o mut [u8],
    sum: Sum,
}

impl<'o> Block<'_, 'o> {
    /// Whether the check of the block follows from those of its parts.
    /// SHA-256 has to see all data in order, and the filters come first.
    fn sums_parts(&self) -> bool {
        !self.filtered && self.check != Check::Sha256
    }

    /// The header and the check to decode a part with: only what does not
    /// have to wait for the whole block.
    fn for_part(&self) -> (BlockHeader, Check) {
        let header = BlockHeader {
            packed: None,
            size: None,
            dictionary: self.dictionary,
            filters: Chain::default(),
        };
        let check = if self.sums_parts() {
            self.check
        } else {
            Check::None
        };
        (header, check)
    }

    /// Adds a part. The thread that brings the last one completes the
    /// block, unless another one has `failed`. Returns whether there was no
    /// error.
    fn add(&self, part: Part<'o>, failed: &AtomicBool) -> bool {
        let mut done = lock(&self.done);
        done.push(part);
        if done.len() < self.parts {
            return true;
        }
        let mut parts = mem::take(&mut *done);
        drop(done);
        parts.sort_unstable_by_key(|part| part.start);
        let mut sum = Sum::new(self.check);
        if self.sums_parts() {
            for part in &parts {
                sum.append(&part.sum, part.data.len() as u64);
            }
        } else {
            // The scan has read it before.
            let Ok(header) = BlockHeader::parse(self.header, self.check) else {
                return false;
            };
            if !undo(header.filters, &mut parts, &mut sum, failed) {
                return false;
            }
        }
        sum.matches(self.stored)
    }
}

/// Undoes the filters of a block, whose data is in several places, and adds
/// the result to `sum`. Returns `false` if it stops because a thread has
/// `failed`.
fn undo(filters: Chain, parts: &mut [Part<'_>], sum: &mut Sum, failed: &AtomicBool) -> bool {
    let mut pieces = Pieces::new(filters);
    // Where the next bytes go: into which part, and where in it. They only
    // replace bytes that have been read.
    let (mut to, mut at) = (0, 0);
    for from in 0..parts.len() {
        let len = parts[from].data.len();
        for start in (0..len).step_by(PIECE) {
            if failed.load(Ordering::Relaxed) {
                return false;
            }
            let end = len.min(start + PIECE);
            let last = from + 1 == parts.len() && end == len;
            pieces.push(&parts[from].data[start..end], last);
            let mut ready = pieces.ready();
            let count = ready.len();
            sum.update(ready);
            while !ready.is_empty() {
                let place = &mut parts[to].data[at..];
                let (now, later) = ready.split_at(ready.len().min(place.len()));
                place[..now.len()].copy_from_slice(now);
                ready = later;
                at += now.len();
                if at == parts[to].data.len() {
                    (to, at) = (to + 1, 0);
                }
            }
            pieces.take(count);
        }
    }
    true
}

#[cfg(test)]
mod tests;
