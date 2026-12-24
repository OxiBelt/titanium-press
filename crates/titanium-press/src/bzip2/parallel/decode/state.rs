//! What the threads share.

use alloc::collections::VecDeque;
use alloc::collections::btree_map::{BTreeMap, Entry};
use alloc::vec::{IntoIter, Vec};
use core::mem;

use super::front::{Front, Next};
use crate::bzip2::decode::{DecodeOptions, Expander, Measure, append};

/// What a waiting block counts besides its text, and a place that a thread
/// has taken. So there is a limit for the shortest blocks, too.
const OVERHEAD: usize = (1 << 10) / super::FINER;
/// So little data is written at once by the thread that moves the front.
const SHORT: u64 = 1 << 10;

/// A block that was decoded ahead of the front.
pub(super) struct Ahead {
    /// What it stands for, before the runs in it are expanded.
    pub(super) text: Vec<u8>,
    pub(super) data: Measure,
    /// The checksum that it says its data has.
    pub(super) checksum: u32,
    /// The bit of the input after it.
    pub(super) end: u64,
    /// The work that it took.
    pub(super) work: u64,
}

/// What is known about a place that a thread has taken.
enum Found {
    /// The thread decodes what starts there.
    Taken,
    Block(Ahead),
    /// It is no block, or has an error.
    Nothing,
}

/// The places where a block may start that no thread has taken. Those that
/// the front has passed may still be among them.
#[derive(Default)]
pub(super) struct Open {
    /// Lists of them in order, but for a fuzzer, each by the first one that
    /// is left in it. No place is in two of them.
    lists: BTreeMap<u64, IntoIter<u64>>,
    /// The list that the last one was taken from.
    list: IntoIter<u64>,
    /// The number of all.
    pub(super) count: usize,
}

impl Open {
    /// Adds places in order.
    pub(super) fn add(&mut self, places: Vec<u64>) {
        self.count += places.len();
        self.keep(places.into_iter());
    }

    fn keep(&mut self, list: IntoIter<u64>) {
        if let Some(&first) = list.as_slice().first() {
            self.lists.insert(first, list);
        }
    }

    /// Takes the first one out. For a fuzzer, whose streams are so short
    /// that the front would be there before the others have started, that is
    /// a late one.
    pub(super) fn next(&mut self) -> Option<u64> {
        let place = if cfg!(fuzzing) {
            if self.list.as_slice().is_empty() {
                (_, self.list) = self.lists.pop_last()?;
            }
            self.list.next_back()
        } else {
            let first = self.list.as_slice().first().copied();
            let other = self.lists.first_key_value().map(|(&first, _)| first);
            if other.is_some_and(|other| first.is_none_or(|first| other < first)) {
                let (_, list) = self.lists.pop_first()?;
                let last = mem::replace(&mut self.list, list);
                self.keep(last);
            }
            self.list.next()
        };
        self.count -= usize::from(place.is_some());
        place
    }
}

/// Text to be expanded to its place in the output.
pub(super) struct Job<'o> {
    text: Vec<u8>,
    place: Place<'o>,
}

enum Place<'o> {
    There(&'o mut [u8]),
    /// There was no room. The piece has this number and length.
    Alone(usize, u64),
}

/// A job that was done: the [`weight`] of its text, and the piece with its
/// number if there was no room for that.
pub(super) struct Written {
    weight: usize,
    alone: Option<(usize, Vec<u8>)>,
}

impl Job<'_> {
    /// Expands the text. Its memory goes to `spare` if that has less.
    pub(super) fn run(self, spare: &mut Vec<u8>) -> Written {
        let alone = match self.place {
            Place::There(place) => {
                let is_all = Expander::default().write(&self.text, place, &mut 0);
                debug_assert!(is_all);
                None
            }
            Place::Alone(number, len) => {
                let mut piece = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
                append(&self.text, &mut piece, len);
                Some((number, piece))
            }
        };
        let weight = weight(&self.text);
        if self.text.capacity() > spare.capacity() {
            *spare = self.text;
        }
        Written { weight, alone }
    }
}

/// What a text counts for the limit of what waits.
fn weight(text: &Vec<u8>) -> usize {
    text.capacity() + OVERHEAD
}

pub(super) struct Shared<'o> {
    pub(super) front: Front,
    /// The places from the front on that a thread has taken.
    found: BTreeMap<u64, Found>,
    pub(super) open: Open,
    /// The number of the next part of the input to be searched.
    pub(super) part: usize,
    /// The [`weight`] of all text in `found` and `jobs`, and of that which a
    /// thread writes.
    text: usize,
    /// The average of the work for the blocks that the front has passed,
    /// where the last ones count most.
    pub(super) average: u64,
    /// The work for what is no block, or is one that the front never came
    /// to.
    in_vain: u64,
    /// The output from the front on.
    pub(super) rest: &'o mut [u8],
    /// The pieces, from the first one that `rest` had no room for. The last
    /// one takes short data.
    pub(super) alone: Vec<Vec<u8>>,
    pub(super) jobs: VecDeque<Job<'o>>,
    /// The threads that wait for work.
    pub(super) idle: usize,
    /// Set once the front does not go on. Then it is at the end, or the
    /// serial decoder has to go on.
    pub(super) end: Option<Next>,
    /// How often a thread has taken a place.
    #[cfg(test)]
    pub(super) taken: usize,
}

impl<'o> Shared<'o> {
    /// The state at the start, if a block takes about `average` work.
    pub(super) fn new(front: Front, output: &'o mut [u8], average: u64) -> Self {
        Self {
            front,
            found: BTreeMap::new(),
            open: Open::default(),
            part: 0,
            text: 0,
            average,
            in_vain: 0,
            rest: output,
            alone: Vec::new(),
            jobs: VecDeque::new(),
            idle: 0,
            end: None,
            #[cfg(test)]
            taken: 0,
        }
    }

    /// The bytes that wait for the front or to be written, and some for each
    /// place that a thread has taken.
    pub(super) fn waiting(&self) -> usize {
        let places = self.found.len().saturating_mul(OVERHEAD);
        self.text.saturating_add(places)
    }

    /// Whether more than `limit` of the work was in vain. The 48 bits stand
    /// by chance where no block starts once in 2^48 bits. So somebody put
    /// them there, to waste time.
    pub(super) fn is_in_vain(&self, limit: u64) -> bool {
        self.in_vain > limit
    }

    /// Whether no thread has taken the block at the front.
    pub(super) fn is_front_open(&self) -> bool {
        !self.found.contains_key(&self.front.bit)
    }

    /// Takes a place for a thread, which decodes what starts there, unless
    /// it is before the front or a thread has taken it. Returns whether it
    /// did.
    pub(super) fn take(&mut self, place: u64) -> bool {
        if place < self.front.bit {
            return false;
        }
        let Entry::Vacant(entry) = self.found.entry(place) else {
            return false;
        };
        entry.insert(Found::Taken);
        #[cfg(test)]
        {
            self.taken += 1;
        }
        true
    }

    /// Takes note of what a thread found at the first of the places that it
    /// had taken: blocks, or the work in vain. It gives the others back.
    pub(super) fn note(&mut self, mut places: Vec<u64>, found: Vec<Result<Ahead, u64>>) {
        let others = places.split_off(found.len());
        for (place, result) in places.into_iter().zip(found) {
            let found = match result {
                Ok(ahead) => {
                    self.text += weight(&ahead.text);
                    Found::Block(ahead)
                }
                Err(work) => {
                    self.in_vain += work;
                    Found::Nothing
                }
            };
            match self.found.get_mut(&place) {
                Some(taken) => *taken = found,
                // The front has passed it, or does not go on.
                None => self.discard(found),
            }
        }
        for place in &others {
            self.found.remove(place);
        }
        self.open.add(others);
    }

    /// Moves the front as far as it goes, where `part` is the length of a
    /// part of the input.
    pub(super) fn advance(&mut self, input: &[u8], options: &DecodeOptions, part: usize) {
        while self.end.is_none() {
            let max = options.max_output;
            let next = match self.found.get(&self.front.bit) {
                None | Some(Found::Taken) => return,
                Some(Found::Nothing) => Next::Unknown,
                Some(Found::Block(ahead)) if !self.front.accepts(ahead, max) => Next::Unknown,
                Some(Found::Block(_)) => self.pass(input, options.multi_stream),
            };
            if next == Next::Block {
                self.forget_passed(part);
            } else {
                self.stop(next);
            }
        }
    }

    /// Moves the front over the block that starts there, and gives its data
    /// a place in the output.
    fn pass(&mut self, input: &[u8], multi_stream: bool) -> Next {
        let Some(Found::Block(ahead)) = self.found.remove(&self.front.bit) else {
            return Next::Unknown;
        };
        self.average = (15 * self.average + ahead.work) / 16;
        let next = self.front.pass(&ahead, input, multi_stream);
        let (text, len) = (ahead.text, ahead.data.len);
        let place = match usize::try_from(len) {
            Ok(len) if len <= self.rest.len() && self.alone.is_empty() => {
                let (place, rest) = mem::take(&mut self.rest).split_at_mut(len);
                self.rest = rest;
                Place::There(place)
            }
            _ if len <= SHORT => {
                // A piece for each would take more memory than the data.
                if self.alone.is_empty() {
                    self.alone.push(Vec::new());
                }
                if let Some(last) = self.alone.last_mut() {
                    append(&text, last, len);
                }
                self.text -= weight(&text);
                return next;
            }
            _ => {
                // One for this data, and one for short data after it.
                self.alone.extend([Vec::new(), Vec::new()]);
                Place::Alone(self.alone.len() - 2, len)
            }
        };
        let job = Job { text, place };
        if len <= SHORT {
            let written = job.run(&mut Vec::new());
            self.written(written);
        } else {
            self.jobs.push_back(job);
        }
        next
    }

    /// Takes note of a job that was done.
    pub(super) fn written(&mut self, written: Written) {
        self.text -= written.weight;
        if let Some((number, piece)) = written.alone {
            self.alone[number] = piece;
        }
    }

    /// Drops what is before the front.
    fn forget_passed(&mut self, part: usize) {
        let bit = self.front.bit;
        while let Some(entry) = self.found.first_entry()
            && *entry.key() < bit
        {
            let found = entry.remove();
            self.discard(found);
        }
        self.part = self.part.max((bit / 8) as usize / part);
    }

    /// Drops what counts for nothing.
    fn discard(&mut self, found: Found) {
        if let Found::Block(ahead) = found {
            self.text -= weight(&ahead.text);
            self.in_vain += ahead.work;
        }
    }

    /// Ends the work of the threads, but for what is to be written.
    pub(super) fn stop(&mut self, end: Next) {
        self.end = Some(end);
        self.found.clear();
        self.open = Open::default();
    }
}
