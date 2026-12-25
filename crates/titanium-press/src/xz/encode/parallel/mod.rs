//! Compression of one input on several threads.
//!
//! The threads share the steps of the serial encoder
//! ([`super::segment::Serial`]) and give the same output. The steps of a
//! segment are tasks, and these depend on each other only as the encoder
//! really needs it:
//!
//! - Its positions are sorted by the part that has them. This needs
//!   nothing else.
//! - Each part adds its positions to its trees and finds their matches.
//!   It needs its trees as the segment before left them, but nothing of
//!   other parts.
//! - The segment is parsed when all its matches are there.
//! - It is coded when the state behind the segment before is known. That
//!   comes with the output of the segment before, or without it from a
//!   [`Map`].
//! - Its output is copied to its place when the sizes of all output before
//!   it are known.
//!
//! The levels without trees make an index in place of the first two steps.
//!
//! A thread that has finished a task takes the one that brings the oldest
//! segment forward, so that few segments are open at a time. A new one is
//! started if there is no such task, unless too many are open. Only a
//! thread that finds nothing else makes a map: it takes twice the time of
//! coding the segment, and pays if the threads wait for the state.

mod output;

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::mem;
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread;

use super::chains::{Chains, Index};
use super::container::{Digest, stream_header};
use super::level::{Search, Settings};
use super::maps::Map;
use super::matches::Source;
use super::parse::{Finder, Parsed, Parser, WARM_UP};
use super::range::Carry;
use super::segment::{SEGMENT, Serial, code};
use super::trees::{Input, Layout, Lists, Order, Tree};
use super::{EncodeOptions, Writer};
use crate::checksum::Sha256;
use crate::deflate::parallel::{lock, on_threads};
use crate::xz::{Check, zeroed};
use output::{Copy, Output, Piece};

/// More threads than this for each segment find nothing to do.
const THREADS_PER_SEGMENT: usize = 32;

/// So many segments may be open for each that may wait for its parser. The
/// tokens of the others take little memory, and they keep the threads busy
/// while one segment takes longer than the rest.
const AHEAD: usize = 4;

/// Compresses `input` on up to `threads` threads into the stream that
/// [`super::compress_with`] makes of it.
pub(super) fn compress(input: &[u8], options: &EncodeOptions, threads: usize) -> Vec<u8> {
    let plan = Plan::new(input, options, SEGMENT);
    let threads = threads.min(plan.count.saturating_mul(THREADS_PER_SEGMENT));
    compress_with(plan, options, threads, |state| {
        let shared = Shared {
            state: Mutex::new(state),
            wake: Condvar::new(),
        };
        on_threads(threads, || shared.work());
        let state = shared.state.into_inner();
        state.unwrap_or_else(PoisonError::into_inner)
    })
}

/// Research: the same with blocks that end at the given places, and the
/// compressed size of each segment.
pub(super) fn compress_cuts(
    input: &[u8],
    options: &EncodeOptions,
    cuts: &[usize],
    threads: usize,
) -> (Vec<u8>, Vec<(usize, u32, u32)>) {
    let plan = Plan::with_cuts(input, cuts, SEGMENT);
    let mut log = Vec::new();
    let out = compress_with(plan, options, threads, |state| {
        let shared = Shared {
            state: Mutex::new(state),
            wake: Condvar::new(),
        };
        on_threads(threads, || shared.work());
        let state = shared.state.into_inner();
        let mut state = state.unwrap_or_else(PoisonError::into_inner);
        log = mem::take(&mut state.output.log);
        state
    });
    (out, log)
}

/// Compresses the input of `plan`. `run` has to do all tasks, up to
/// `threads` at the same time.
fn compress_with<'a>(
    plan: Plan<'a>,
    options: &EncodeOptions,
    threads: usize,
    run: impl FnOnce(State<'_>) -> State<'_>,
) -> Vec<u8> {
    let mut header = Vec::new();
    stream_header(options.check, &mut header);
    let start = header.len();
    // The part that stays empty is never touched, so it takes no memory
    // and no time where the system hands out zeroed pages on demand. A
    // system that has less than that can still have enough for the output:
    // then the pieces wait for the end, where their sizes are known.
    let room = zeroed(start + bound(plan.input.len(), options), threads);
    let mut out = room.unwrap_or_else(|| vec![0; start]);
    out[..start].copy_from_slice(&header);
    let (settings, dictionary) = options.settings(None);
    let output = Output::new(options, dictionary, start, &mut out[start..]);
    let state = run(State::new(plan, options, settings, output, threads));
    let (closed, hashes) = (state.output.close(), state.hashes);
    closed.finish(&hashes, &mut out);
    out
}

/// About the most bytes that an input of `len` bytes becomes.
fn bound(len: usize, options: &EncodeOptions) -> usize {
    let blocks = len / options.block_bytes() as usize + 1;
    len.saturating_add(len / 4096)
        .saturating_add(blocks.saturating_mul(64))
}

/// How the input is divided.
struct Plan<'a> {
    input: &'a [u8],
    /// The length of the segments: [`SEGMENT`], but for tests.
    segment: usize,
    /// The length of the blocks. Several small ones together count as one.
    block: usize,
    /// The segments of a block, and of the input.
    per_block: usize,
    count: usize,
    /// Whether a segment has several blocks.
    small: bool,
    /// Research: the start and the end of each block and the number of its
    /// first segment, for blocks of any length.
    given: Vec<(usize, usize, usize)>,
}

/// A segment and the block that it is in.
#[derive(Clone, Copy)]
struct Spot<'a> {
    number: usize,
    data: &'a [u8],
    start: u32,
    end: u32,
}

impl<'a> Plan<'a> {
    fn new(input: &'a [u8], options: &EncodeOptions, segment: usize) -> Self {
        let block = options.block_bytes() as usize;
        let small = block < segment;
        let block = if small {
            segment / block * block
        } else {
            block
        };
        let per_block = block.div_ceil(segment);
        let rest = (input.len() % block).div_ceil(segment);
        Self {
            input,
            segment,
            block,
            per_block,
            count: input.len() / block * per_block + rest,
            small,
            given: Vec::new(),
        }
    }

    /// Research: with blocks that end at the given places.
    fn with_cuts(input: &'a [u8], cuts: &[usize], segment: usize) -> Self {
        let (mut given, mut start, mut count) = (Vec::new(), 0, 0);
        for &end in cuts.iter().chain([&input.len()]) {
            if end > start {
                given.push((start, end, count));
                count += (end - start).div_ceil(segment);
                start = end;
            }
        }
        Self {
            input,
            segment,
            block: input.len(),
            per_block: count,
            count,
            small: false,
            given,
        }
    }

    /// The segment with this number, if there is one.
    fn spot(&self, number: usize) -> Option<Spot<'a>> {
        if !self.given.is_empty() {
            let block = self.given.partition_point(|given| given.2 <= number) - 1;
            let (from, to, first) = self.given[block];
            let data = &self.input[from..to];
            let start = (number - first) * self.segment;
            return (start < data.len()).then(|| Spot {
                number,
                data,
                start: start as u32,
                end: data.len().min(start + self.segment) as u32,
            });
        }
        let data = self.input.chunks(self.block).nth(number / self.per_block)?;
        let start = number % self.per_block * self.segment;
        (start < data.len()).then(|| Spot {
            number,
            data,
            start: start as u32,
            end: data.len().min(start + self.segment) as u32,
        })
    }
}

impl<'a> Spot<'a> {
    fn bytes(&self) -> &'a [u8] {
        &self.data[self.start as usize..self.end as usize]
    }

    fn ends_block(&self) -> bool {
        self.end as usize == self.data.len()
    }
}

/// The memory of a thread.
#[derive(Default)]
struct Local {
    parser: Option<Parser>,
    /// For small blocks.
    serial: Option<Serial>,
}

/// A task, which is run without the lock. What it returns is then run with
/// it.
type Task<'a> = Box<dyn FnOnce(&mut Local) -> Commit<'a> + Send + 'a>;
type Commit<'a> = Box<dyn FnOnce(&mut State<'a>) + Send + 'a>;

/// What the threads share.
struct Shared<'a> {
    state: Mutex<State<'a>>,
    /// Wakes a thread that waits for a task, or all of them at the end.
    wake: Condvar,
}

/// Lets the other threads go if one panics, since they may wait for it.
struct Alarm<'s, 'a>(&'s Shared<'a>);

impl Drop for Alarm<'_, '_> {
    fn drop(&mut self) {
        if thread::panicking() {
            lock(&self.0.state).failed = true;
            self.0.wake.notify_all();
        }
    }
}

impl Shared<'_> {
    /// What each thread does.
    fn work(&self) {
        let _alarm = Alarm(self);
        let mut local = Local::default();
        let mut state = lock(&self.state);
        while !state.is_done() {
            if let Some(task) = state.take() {
                // If there is more to do, the next thread finds it.
                if state.idle > 0 {
                    self.wake.notify_one();
                }
                drop(state);
                let commit = task(&mut local);
                state = lock(&self.state);
                commit(&mut state);
            } else {
                state.idle += 1;
                let waited = self.wake.wait(state);
                state = waited.unwrap_or_else(PoisonError::into_inner);
                state.idle -= 1;
            }
        }
        drop(state);
        self.wake.notify_all();
        // To give back all the memory takes time, so the threads share that.
        loop {
            let mut state = lock(&self.state);
            let found = (state.spare_found.pop(), state.found.pop_first());
            let unused = (state.parts.pop(), found);
            drop(state);
            if matches!(unused, (None, (None, None))) {
                return;
            }
        }
    }
}

/// What the finder has made of a segment: one or the other.
#[derive(Default)]
struct Found {
    lists: Lists,
    index: Index,
}

/// A segment that has started and is not coded yet.
struct Segment<'a> {
    spot: Spot<'a>,
    /// Its sorted positions, for the parts.
    order: Option<Arc<Order>>,
    /// The lists of the parts that are done, and the number of the others.
    lists: Lists,
    missing: usize,
    /// The parts whose trees have the segment before.
    ready: Vec<usize>,
    /// Whether all its matches are there, or its index.
    found: bool,
    parsing: bool,
    parsed: Option<Arc<Parsed>>,
    mapping: bool,
    map: Option<Map>,
    /// The state before the segment, from when it is known until a thread
    /// codes with it.
    carry: Option<Box<Carry>>,
    /// Whether a thread works out the state for the next segment, or has.
    passed: bool,
    coded: bool,
}

/// The trees of a part and the segment that they get next, unless a thread
/// has them.
struct Part {
    next: usize,
    tree: Option<Tree>,
}

struct State<'a> {
    plan: Plan<'a>,
    options: EncodeOptions,
    settings: Settings,
    layout: Layout,
    /// The open segments, of which the first one has this number. So many
    /// of them are not parsed yet, and may be.
    first: usize,
    open: VecDeque<Segment<'a>>,
    unparsed: usize,
    limit: usize,
    /// What was found in segments, by their numbers, as long as a parser
    /// can need it: that of the segment or of so many after it.
    found: BTreeMap<usize, Arc<Found>>,
    keep: usize,
    parts: Vec<Part>,
    /// The state before the segment that starts next, if it is known.
    carry: Option<Box<Carry>>,
    output: Output<'a>,
    copies: Vec<Copy<'a>>,
    /// The running SHA-256 if that is the check, unless a thread has it,
    /// the segment that it gets next, and the results of the blocks.
    hash: Option<Sha256>,
    hashed: usize,
    hashes: Vec<Digest>,
    /// Memory to use again.
    spare_found: Vec<Found>,
    spare_parsed: Vec<Parsed>,
    spare_chunks: Vec<Vec<u8>>,
    /// How many threads wait.
    idle: usize,
    failed: bool,
}

impl<'a> State<'a> {
    fn new(
        plan: Plan<'a>,
        options: &EncodeOptions,
        settings: Settings,
        output: Output<'a>,
        threads: usize,
    ) -> Self {
        let layout = Layout::new(settings.dictionary as usize).for_threads(threads);
        let (parts, keep) = match settings.search {
            Search::Tree => (layout.parts(), 1),
            Search::Chain => (0, (settings.dictionary as usize).div_ceil(plan.segment)),
        };
        let hashes = options.check == Check::Sha256 && !plan.small;
        Self {
            hash: hashes.then(Sha256::new),
            hashed: if hashes { 0 } else { plan.count },
            hashes: Vec::new(),
            plan,
            options: *options,
            settings,
            layout,
            first: 0,
            open: VecDeque::new(),
            unparsed: 0,
            limit: threads.saturating_add(3),
            found: BTreeMap::new(),
            keep,
            parts: (0..parts)
                .map(|_| Part {
                    next: 0,
                    tree: Some(Tree::default()),
                })
                .collect(),
            carry: None,
            output,
            copies: Vec::new(),
            spare_found: Vec::new(),
            spare_parsed: Vec::new(),
            spare_chunks: Vec::new(),
            idle: 0,
            failed: false,
        }
    }

    /// Whether no thread will find a task anymore.
    fn is_done(&self) -> bool {
        self.failed
            || self.output.settled() == self.plan.count
                && self.copies.is_empty()
                && self.hashed == self.plan.count
    }

    /// The task that a thread should do next, if there is one.
    fn take(&mut self) -> Option<Task<'a>> {
        if let Some((place, mut chunks)) = self.copies.pop() {
            return Some(Box::new(move |_| {
                place.copy_from_slice(&chunks);
                chunks.clear();
                Box::new(move |state| state.spare_chunks.push(chunks))
            }));
        }
        let next = self.first + self.open.len();
        if self.hashed < next
            && let Some(task) = self.hash()
        {
            return Some(task);
        }
        for k in 0..self.open.len() {
            if let Some(task) = self.advance(k) {
                return Some(task);
            }
        }
        if self.unparsed < self.limit
            && self.open.len() / AHEAD < self.limit
            && let Some(spot) = self.plan.spot(next)
        {
            return Some(self.start(spot));
        }
        (0..self.open.len()).find_map(|k| self.map(k))
    }

    /// The next step of the open segment `k`, if it is ready for one.
    fn advance(&mut self, k: usize) -> Option<Task<'a>> {
        let segment = &mut self.open[k];
        if segment.parsed.is_some() {
            segment.carry.as_ref()?;
            if !segment.passed && segment.map.is_some() {
                self.pass(k)
            } else {
                self.code(k)
            }
        } else if segment.parsing {
            None
        } else if segment.found {
            self.parse(k)
        } else {
            let part = segment.ready.pop()?;
            self.insert(k, part)
        }
    }

    /// The open segment with this number.
    fn segment(&mut self, number: usize) -> Option<&mut Segment<'a>> {
        self.open.get_mut(number.checked_sub(self.first)?)
    }

    /// Adds the next segment to the open ones and starts with it.
    fn start(&mut self, spot: Spot<'a>) -> Task<'a> {
        let mut found = self.spare_found.pop().unwrap_or_default();
        let carry = self.carry.take();
        self.unparsed += 1;
        self.open.push_back(Segment {
            spot,
            order: None,
            lists: Lists::default(),
            missing: self.parts.len(),
            ready: Vec::new(),
            found: false,
            parsing: false,
            parsed: None,
            mapping: false,
            map: None,
            carry: if spot.start == 0 {
                Some(Box::new(Carry::new()))
            } else {
                carry
            },
            passed: false,
            coded: false,
        });
        let Spot {
            number,
            data,
            start,
            end,
        } = spot;
        if self.plan.small {
            return self.small_blocks(spot);
        }
        match self.settings.search {
            Search::Chain => {
                let log = self.settings.chain_log();
                Box::new(move |_| {
                    found.index.make(data, 0, start, end, log);
                    Box::new(move |state| state.has_found(number, found))
                })
            }
            Search::Tree => {
                let input = self.input(spot);
                Box::new(move |_| {
                    found.lists.start(input.layout, input, start, end);
                    Box::new(move |state| state.sorted(number, found.lists))
                })
            }
        }
    }

    /// What the trees need to know for a segment.
    fn input(&self, spot: Spot<'a>) -> Input<'a> {
        Input {
            data: spot.data,
            base: 0,
            settings: self.settings,
            layout: self.layout,
            report: spot.start,
            tail: spot.end.saturating_sub(WARM_UP as u32).max(spot.start),
        }
    }

    /// The positions of a segment are sorted.
    fn sorted(&mut self, number: usize, mut lists: Lists) {
        let parts = self.parts.iter().enumerate();
        let ready = parts.filter(|(_, part)| part.next == number && part.tree.is_some());
        let ready = ready.map(|(number, _)| number).collect();
        if let Some(segment) = self.segment(number) {
            segment.order = Some(Arc::new(mem::take(&mut lists.order)));
            segment.lists = lists;
            segment.ready = ready;
        }
    }

    /// Adds the positions of a part to its trees and finds the matches.
    fn insert(&mut self, k: usize, part: usize) -> Option<Task<'a>> {
        let mut tree = self.parts[part].tree.take()?;
        let segment = &mut self.open[k];
        let spot = segment.spot;
        let order = Arc::clone(segment.order.as_ref()?);
        let mut list = mem::take(&mut segment.lists.parts[part]);
        let input = self.input(spot);
        Some(Box::new(move |_| {
            if spot.start == 0 {
                tree.reset(input.layout);
            }
            let tail = tree.insert(input, order.positions(part), &mut list);
            // The last thread that is done takes the order back.
            drop(order);
            Box::new(move |state| state.inserted(spot.number, part, tree, (list, tail)))
        }))
    }

    /// A part has found the matches of its positions in a segment.
    fn inserted(&mut self, number: usize, part: usize, tree: Tree, list: (Vec<u32>, usize)) {
        self.parts[part] = Part {
            next: number + 1,
            tree: Some(tree),
        };
        if let Some(next) = self.segment(number + 1)
            && next.order.is_some()
        {
            next.ready.push(part);
        }
        let Some(segment) = self.segment(number) else {
            return;
        };
        (segment.lists.parts[part], segment.lists.tails[part]) = list;
        segment.missing -= 1;
        if segment.missing == 0
            && let Some(order) = segment.order.take()
        {
            let mut lists = mem::take(&mut segment.lists);
            lists.order = Arc::unwrap_or_clone(order);
            let index = Index::default();
            self.has_found(number, Found { lists, index });
        }
    }

    /// The search in a segment is done.
    fn has_found(&mut self, number: usize, found: Found) {
        self.found.insert(number, Arc::new(found));
        if let Some(segment) = self.segment(number) {
            segment.found = true;
        }
    }

    /// Lets go of what no segment that is still to be parsed can need.
    fn forget(&mut self) {
        let parsing = self.open.iter().take_while(|segment| segment.parsing);
        let next = self.first + parsing.count();
        while let Some(oldest) = self.found.first_entry()
            && oldest.key() + self.keep < next
        {
            self.spare_found.extend(Arc::into_inner(oldest.remove()));
        }
    }

    /// Parses a segment if everything is there that the parser reads.
    fn parse(&mut self, k: usize) -> Option<Task<'a>> {
        let spot = self.open[k].spot;
        let earlier = self.keep.min(spot.start as usize / self.plan.segment);
        let numbers = spot.number - earlier..=spot.number;
        let found = numbers.map(|number| self.found.get(&number).cloned());
        let found = found.collect::<Option<Vec<_>>>()?;
        let settings = self.settings;
        let mut parsed = self.spare_parsed.pop().unwrap_or_default();
        self.open[k].parsing = true;
        self.forget();
        Some(Box::new(move |local| {
            let source = Source {
                block: spot.data,
                end: spot.end as usize,
                nice: settings.nice,
                base: 0,
            };
            let finder = match (settings.search, &found[..]) {
                (Search::Tree, [before, now]) => Finder::Lists(&now.lists, Some(&before.lists)),
                (Search::Tree, [now, ..]) => Finder::Lists(&now.lists, None),
                (_, all) => Finder::Chains(Chains {
                    indexes: all.iter().map(|found| &found.index).collect(),
                    dictionary: settings.dictionary,
                    depth: settings.depth,
                }),
            };
            let parser = local.parser.get_or_insert_with(Parser::new);
            let fresh = spot.start == 0;
            parser.parse(source, &finder, spot.start as usize, fresh, &mut parsed);
            Box::new(move |state| {
                state.unparsed -= 1;
                if let Some(segment) = state.segment(spot.number) {
                    segment.parsed = Some(Arc::new(parsed));
                }
                let unused = found.into_iter().filter_map(Arc::into_inner);
                state.spare_found.extend(unused);
            })
        }))
    }

    /// Works out what a segment does to a state that is not known yet, if
    /// the next one needs that.
    fn map(&mut self, k: usize) -> Option<Task<'a>> {
        let segment = &mut self.open[k];
        let spot = segment.spot;
        if segment.mapping || segment.passed || segment.carry.is_some() || spot.ends_block() {
            return None;
        }
        let parsed = Arc::clone(segment.parsed.as_ref()?);
        segment.mapping = true;
        Some(Box::new(move |_| {
            let map = Map::new(spot.data, spot.start as usize, &parsed);
            drop(parsed);
            Box::new(move |state| {
                if let Some(segment) = state.segment(spot.number) {
                    segment.map = Some(map);
                }
            })
        }))
    }

    /// Takes the state from before a segment to the next one with its map.
    fn pass(&mut self, k: usize) -> Option<Task<'a>> {
        let segment = &mut self.open[k];
        let spot = segment.spot;
        let map = segment.map.take()?;
        let mut carry = segment.carry.clone()?;
        let parsed = Arc::clone(segment.parsed.as_ref()?);
        segment.passed = true;
        Some(Box::new(move |_| {
            map.apply(&mut carry, spot.data, spot.start as usize, &parsed);
            drop(parsed);
            Box::new(move |state| state.hand_on(spot.number + 1, carry))
        }))
    }

    /// The state before the segment with this number is known.
    fn hand_on(&mut self, number: usize, carry: Box<Carry>) {
        if number == self.first + self.open.len() {
            self.carry = Some(carry);
        } else if let Some(segment) = self.segment(number)
            && segment.spot.start != 0
        {
            segment.carry = Some(carry);
        }
    }

    /// Codes a segment, which also gives the state for the next one.
    fn code(&mut self, k: usize) -> Option<Task<'a>> {
        let segment = &mut self.open[k];
        let spot = segment.spot;
        let parsed = Arc::clone(segment.parsed.as_ref()?);
        let mut carry = segment.carry.take()?;
        let passed = mem::replace(&mut segment.passed, true);
        let mut chunks = self.spare_chunks.pop().unwrap_or_default();
        // A SHA-256 cannot be joined from those of the parts.
        let mut digest = Digest::new(match self.options.check {
            Check::Sha256 => Check::None,
            check => check,
        });
        Some(Box::new(move |_| {
            digest.update(spot.bytes());
            let start = spot.start as usize;
            code(&mut carry, spot.data, start, &parsed, &mut chunks);
            drop(parsed);
            Box::new(move |state| {
                if !passed {
                    state.hand_on(spot.number + 1, carry);
                }
                state.coded(Piece {
                    spot,
                    chunks,
                    digest,
                    records: None,
                });
            })
        }))
    }

    /// Compresses the small blocks that count as a segment.
    fn small_blocks(&mut self, spot: Spot<'a>) -> Task<'a> {
        let (options, settings) = (self.options, self.settings);
        let dictionary = self.output.dictionary();
        let mut chunks = self.spare_chunks.pop().unwrap_or_default();
        Box::new(move |local| {
            let serial = local.serial.get_or_insert_with(Serial::new);
            let mut writer = Writer::new(&options);
            writer.dictionary = dictionary;
            writer.blocks(serial, settings, spot.data, &mut chunks);
            Box::new(move |state| {
                state.unparsed -= 1;
                state.coded(Piece {
                    spot,
                    chunks,
                    digest: Digest::None,
                    records: Some(writer.records),
                });
            })
        })
    }

    /// A segment is coded.
    fn coded(&mut self, piece: Piece<'a>) {
        if let Some(segment) = self.segment(piece.spot.number) {
            segment.coded = true;
            let parsed = segment.parsed.take().and_then(Arc::into_inner);
            self.spare_parsed.extend(parsed);
        }
        self.output.settle(piece, &mut self.copies);
        while self.open.front().is_some_and(|oldest| oldest.coded) {
            self.open.pop_front();
            self.first += 1;
        }
    }

    /// Continues the SHA-256 with the next segment.
    fn hash(&mut self) -> Option<Task<'a>> {
        let spot = self.plan.spot(self.hashed)?;
        let mut hash = self.hash.take()?;
        Some(Box::new(move |_| {
            if spot.start == 0 {
                hash = Sha256::new();
            }
            hash.update(spot.bytes());
            Box::new(move |state| {
                if spot.ends_block() {
                    state.hashes.push(Digest::Sha256(hash.clone()));
                }
                state.hash = Some(hash);
                state.hashed += 1;
            })
        }))
    }
}

#[cfg(test)]
mod tests;
