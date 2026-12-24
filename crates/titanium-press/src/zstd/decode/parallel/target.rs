//! What a group is copied to: the output, or drafts if the bytes before the
//! group are not all known.
//!
//! A draft has a number of 16 bits for each byte. The numbers below 256
//! stand for the bytes themselves. A byte that is missing gets one of the
//! others, which is its place in a list of the bytes that the draft needs
//! from before. Matches copy numbers, so a number always leads out of the
//! draft, however many matches it went through. A draft ends when it runs
//! out of numbers, and the next one starts there.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::array;
use core::mem;
use core::ops::Range;
use core::sync::atomic::{AtomicU8, Ordering};

use crate::zstd::decode::execute::{SLACK, copy_literals, copy_match};
use crate::zstd::prefetch::prefetch;

/// The size of a piece of the output, which starts at a multiple of it.
/// Fuzzing uses small ones, so that small outputs have many.
pub(super) const PIECE: usize = if cfg!(fuzzing) { 1 << 10 } else { 1 << 16 };

/// The size of the list of a draft: the bytes that stand for themselves, and
/// the missing ones. Fuzzing uses a small one, so that small groups need
/// many drafts.
const LIST: usize = if cfg!(fuzzing) { 1 << 10 } else { 1 << 16 };

/// The bytes that stand for themselves.
pub(super) const BYTES: usize = 1 << 8;

/// The longest match that fits in every draft without another one.
pub(super) const LONGEST: usize = LIST / 2;

/// A draft does not keep more memory than so many times what it needs.
const MUCH: usize = 4;

/// The size of the chunks that are copied. They may go past the end of a
/// copy, by less than [`SLACK`].
const CHUNK: usize = 16;

/// From this length on, a copy that does not overlap goes in one piece.
const LONG: usize = 96;

/// How many missing runs are on the way from the memory at the same time.
const AHEAD: usize = 12;

/// `1 << SHIFT` numbers share an entry of [`Draft::index`].
const SHIFT: u32 = 5;

/// The missing runs are sorted by pages of so many bits, or by larger ones if
/// there would be more than so many pages.
const PAGE_BITS: u32 = if cfg!(fuzzing) { 4 } else { 12 };
const PAGES: usize = 1 << 11;

/// Where copies go. [`Target::put`], [`Target::copy`] and [`Target::refer`]
/// may write up to [`SLACK`] bytes after their end.
pub(super) trait Target {
    /// Whether all `len` bytes of the next match may be missing.
    fn has_room(&self, len: usize) -> bool;

    /// Writes `len` bytes of `from`, from `at` on, to `to`. There are at
    /// least [`SLACK`] bytes after them.
    fn put(&mut self, from: &[u8], at: usize, to: usize, len: usize);

    /// Writes `bytes` to `to`.
    fn write(&mut self, to: usize, bytes: &[u8]);

    /// Writes `len` times the same byte to `to`.
    fn fill(&mut self, to: usize, byte: u8, len: usize);

    /// Copies a match that starts in the target.
    fn copy(&mut self, offset: usize, to: usize, len: usize);

    /// Notes that `len` bytes at `to` are those from `from` on in the
    /// output, which are missing.
    fn refer(&mut self, from: usize, to: usize, len: usize);
}

/// The output itself.
pub(super) struct Direct<'a>(pub(super) &'a mut [u8]);

impl Target for Direct<'_> {
    #[inline(always)]
    fn has_room(&self, _len: usize) -> bool {
        true
    }

    #[inline(always)]
    fn put(&mut self, from: &[u8], at: usize, to: usize, len: usize) {
        copy_literals(from, at, self.0, to, len);
    }

    fn write(&mut self, to: usize, bytes: &[u8]) {
        self.0[to..to + bytes.len()].copy_from_slice(bytes);
    }

    fn fill(&mut self, to: usize, byte: u8, len: usize) {
        self.0[to..to + len].fill(byte);
    }

    #[inline(always)]
    fn copy(&mut self, offset: usize, to: usize, len: usize) {
        copy_match(self.0, to, offset, len);
    }

    fn refer(&mut self, _from: usize, _to: usize, _len: usize) {
        debug_assert!(false, "no byte before the output is missing");
    }
}

/// A part of the output for which bytes before it are missing.
#[derive(Default)]
pub(super) struct Draft {
    /// Its place in the output.
    pub(super) start: usize,
    pub(super) end: usize,
    /// Whether it is the last one of its group.
    pub(super) last: bool,
    /// The numbers of its bytes, and [`SLACK`] more.
    numbers: Vec<u16>,
    /// What the numbers stand for: [`LIST`] bytes. Several threads may find
    /// some of them at the same time.
    list: Vec<AtomicU8>,
    /// How many of these are in use.
    used: usize,
    /// The missing bytes. The nearest ones come first, by pages.
    missing: Vec<Missing>,
    /// The number of runs in nearer pages, for each page.
    nearer: Vec<u32>,
    page_bits: u32,
    /// How many bytes a page of number 0 has less than others, so that a
    /// page starts where the set of the draft does.
    shift: usize,
    /// The missing bytes in the order of their numbers, and the first run
    /// that ends after each multiple of `1 << SHIFT` numbers. The numbers
    /// that are in no run stand for bytes that are known.
    ordered: Vec<Missing>,
    index: Vec<u16>,
}

/// Missing bytes in a row.
#[derive(Clone, Copy, Default)]
pub(super) struct Missing {
    /// How far before the draft the first one is.
    offset: u32,
    /// Its number.
    number: u16,
    len: u16,
}

impl Missing {
    #[cfg(test)]
    pub(super) const fn parts(self) -> (usize, usize, usize) {
        (
            self.offset as usize,
            self.number as usize,
            self.len as usize,
        )
    }

    /// The page that they end in: how many whole pages of `bits` bits are
    /// between them and the draft, or `shift` bytes after its start.
    const fn page(self, shift: usize, bits: u32) -> usize {
        ((self.offset - self.len as u32) as usize + shift) >> bits
    }

    /// The end of their numbers.
    const fn end(self) -> usize {
        self.number as usize + self.len as usize
    }
}

/// Loads a chunk.
#[inline(always)]
fn load<T: Copy + Default>(from: &[T], at: usize) -> [T; CHUNK] {
    from[at..at + CHUNK].try_into().unwrap_or_default()
}

/// Stores a chunk.
#[inline(always)]
fn store<T: Copy>(to: &mut [T], at: usize, chunk: [T; CHUNK]) {
    to[at..at + CHUNK].copy_from_slice(&chunk);
}

impl Draft {
    #[cfg(test)]
    pub(super) fn parts(&self) -> (&[u16], &[Missing]) {
        (&self.numbers[..self.end - self.start], &self.missing)
    }

    /// Starts a new draft of up to `size` bytes at `start` in the output.
    pub(super) fn reset(&mut self, start: usize, size: usize) {
        self.start = start;
        self.end = start;
        self.last = false;
        let len = size + SLACK;
        if !(len..=MUCH * len).contains(&self.numbers.len()) {
            self.numbers = alloc::vec![0; len];
        }
        if self.list.is_empty() {
            // Only the first ones have a meaning.
            self.list = (0..LIST).map(|byte| AtomicU8::new(byte as u8)).collect();
        }
        self.used = BYTES;
        self.missing.clear();
    }

    /// Makes this a draft of `bytes`, which are at `start` in the output.
    pub(super) fn copy_from(&mut self, start: usize, bytes: &[u8]) {
        self.reset(start, bytes.len());
        self.write(0, bytes);
        self.end = start + bytes.len();
    }

    /// Copies a match that overlaps itself soon, or that is long.
    fn copy_exactly(&mut self, offset: usize, to: usize, len: usize) {
        // What there is repeats with the period `offset`, so each copy can
        // take more than the one before.
        let (mut done, mut period) = (0, offset);
        while done < len {
            let at = to + done;
            let count = period.min(len - done);
            (self.numbers).copy_within(at - period..at - period + count, at);
            done += count;
            if period <= done {
                period *= 2;
            }
        }
    }

    /// Ends the draft at `end` in the output, before it is full.
    pub(super) fn cut(&mut self, end: usize) {
        self.end = end;
        let len = end - self.start + SLACK;
        if self.numbers.len() > MUCH * len {
            self.numbers.truncate(len);
            self.numbers.shrink_to_fit();
        }
    }

    /// Follows the missing runs that are in `sources`: to the bytes, if
    /// these are known, or to the runs there, which are before `sources`.
    /// These are the drafts from `base` in the output up to this one, and
    /// went through this before. The runs are in the order of their numbers
    /// before that, and after it. `spare` is memory for that.
    pub(super) fn link(&mut self, sources: &[Arc<Self>], base: usize, spare: &mut Vec<Missing>) {
        let sources: Vec<_> = sources
            .iter()
            .filter_map(|draft| Source::new(draft))
            .collect();
        if sources.is_empty() {
            return;
        }
        let mut link = Link {
            start: self.start,
            base,
            sources: &sources,
            list: &mut self.list,
            missing: spare,
        };
        link.missing.clear();
        // As in [`Self::find`], the runs go through some steps: get the
        // numbers, the place of the run of the first one, and that run.
        let mut places = [None; 4 * AHEAD];
        let runs = self.missing.as_slice();
        for index in 0..runs.len() + 3 * AHEAD {
            if let Some(run) = runs.get(index) {
                places[index % places.len()] = link.place(*run);
            }
            if let Some(index) = index.checked_sub(AHEAD)
                && index < runs.len()
                && let Some((source, at)) = places[index % places.len()]
            {
                sources[source].prefetch_index(at);
            }
            if let Some(index) = index.checked_sub(2 * AHEAD)
                && index < runs.len()
                && let Some((source, at)) = places[index % places.len()]
            {
                sources[source].prefetch_run(at);
            }
            if let Some(index) = index.checked_sub(3 * AHEAD) {
                link.follow(runs[index]);
            }
        }
        mem::swap(&mut self.missing, spare);
    }

    /// Keeps the missing runs in the order of their numbers, for the drafts
    /// after this one.
    fn keep_order(&mut self, spare: &mut Vec<Missing>) {
        self.index.clear();
        for (index, run) in spare.iter().enumerate() {
            let end = (run.end() - BYTES).div_ceil(1 << SHIFT);
            self.index.resize(end.max(self.index.len()), index as u16);
        }
        let end = (self.used - BYTES).div_ceil(1 << SHIFT);
        self.index.resize(end, spare.len() as u16);
        mem::swap(&mut self.ordered, spare);
    }

    /// Sorts the missing runs, once all of them are there: by the page that
    /// they end in, from the draft on. So those that are known first are at
    /// the end, and runs next to each other mostly come from the same few
    /// pages. A page starts at `base` in the output, so that all runs before
    /// it are known as soon as the bytes up to there are. `spare` is memory
    /// for that.
    pub(super) fn sort(&mut self, base: usize, spare: &mut Vec<Missing>) {
        let mut bits = PAGE_BITS;
        let most = self.missing.iter().map(|run| run.page(0, 0)).max();
        while (most.unwrap_or(0) >> bits) + 1 >= PAGES {
            bits += 1;
        }
        self.page_bits = bits;
        let shift = (base.wrapping_sub(self.start)) % (1 << bits);
        self.shift = shift;

        // Where the runs of each page start.
        let mut places = [0_usize; PAGES];
        for run in &self.missing {
            places[run.page(shift, bits)] += 1;
        }
        let mut sum = 0;
        for place in &mut places {
            sum += mem::replace(place, sum);
        }
        self.nearer.clear();
        self.nearer.extend(places.iter().map(|place| *place as u32));
        spare.clear();
        spare.resize(self.missing.len(), Missing::default());
        for run in &self.missing {
            let place = &mut places[run.page(shift, bits)];
            spare[*place] = *run;
            *place += 1;
        }
        mem::swap(&mut self.missing, spare);
        self.keep_order(spare);
    }

    /// The number of runs of missing bytes.
    pub(super) const fn missing(&self) -> usize {
        self.missing.len()
    }

    /// The number of missing runs, from the first one on, that may not be
    /// known if only the bytes before `end` in the output are.
    pub(super) fn unknown(&self, end: usize) -> usize {
        if end >= self.start {
            return 0;
        }
        let page = (self.start - end + self.shift).div_ceil(1 << self.page_bits);
        let nearer = self.nearer.get(page);
        nearer.map_or(self.missing.len(), |runs| *runs as usize)
    }

    /// Finds missing bytes, `runs` of them. All of these are known.
    pub(super) fn find(&self, earlier: &Earlier<'_, '_>, runs: Range<usize>) {
        // Most of what this reads is not in the cache. So each run goes
        // through three steps, and others do so at the same time: get its
        // bytes, or its numbers; get what these stand for; copy that.
        let missing = &self.missing[runs];
        let from = |run: &Missing| self.start - run.offset as usize;
        let mut places = [Place::Missing; 2 * AHEAD];
        for index in 0..missing.len() + 2 * AHEAD - 1 {
            if let Some(run) = missing.get(index) {
                let place = earlier.place(from(run));
                place.prefetch();
                places[index % places.len()] = place;
            }
            if let Some(index) = index.checked_sub(AHEAD)
                && index < missing.len()
            {
                places[index % places.len()].prefetch_list();
            }
            if let Some(index) = index.checked_sub(2 * AHEAD - 1) {
                let run = missing[index];
                let number = usize::from(run.number);
                let out = &self.list[number..number + usize::from(run.len)];
                earlier.read(places[index % places.len()], from(&run), out);
            }
        }
    }

    /// Writes the bytes from `from` in the output on to `out`. All of them
    /// are in the draft, and none is missing any more.
    pub(super) fn look_up(&self, from: usize, out: &mut [u8]) {
        if let Some(list) = self.list.first_chunk() {
            look_up(list, &self.numbers[from - self.start..], out);
        }
    }
}

impl Target for Draft {
    #[inline(always)]
    fn has_room(&self, len: usize) -> bool {
        len <= LIST - self.used
    }

    #[inline(always)]
    fn put(&mut self, from: &[u8], at: usize, to: usize, len: usize) {
        if len >= LONG {
            self.write(to, &from[at..at + len]);
            return;
        }
        let mut done = 0;
        loop {
            let bytes: [u8; CHUNK] = load(from, at + done);
            store(&mut self.numbers, to + done, bytes.map(u16::from));
            done += CHUNK;
            if done >= len {
                break;
            }
        }
    }

    fn write(&mut self, to: usize, bytes: &[u8]) {
        let numbers = &mut self.numbers[to..to + bytes.len()];
        for (number, byte) in numbers.iter_mut().zip(bytes) {
            *number = u16::from(*byte);
        }
    }

    fn fill(&mut self, to: usize, byte: u8, len: usize) {
        self.numbers[to..to + len].fill(u16::from(byte));
    }

    #[inline(always)]
    fn copy(&mut self, offset: usize, to: usize, len: usize) {
        if offset < CHUNK || len >= LONG {
            self.copy_exactly(offset, to, len);
            return;
        }
        let mut done = 0;
        loop {
            let at = to + done;
            let numbers = load(&self.numbers, at - offset);
            store(&mut self.numbers, at, numbers);
            done += CHUNK;
            if done >= len {
                break;
            }
        }
    }

    #[inline(always)]
    fn refer(&mut self, from: usize, to: usize, len: usize) {
        let number = self.used;
        self.used += len;
        // All of these fit: matches have offsets of 32 bits, and the others
        // are not larger than the list.
        self.missing.push(Missing {
            offset: (self.start - from) as u32,
            number: number as u16,
            len: len as u16,
        });
        let mut done = 0;
        while done < len {
            // Those after the end may be too large. They are not used.
            let first = (number + done) as u16;
            let numbers = array::from_fn(|index| first.wrapping_add(index as u16));
            store(&mut self.numbers, to + done, numbers);
            done += CHUNK;
        }
    }
}

/// Links the drafts of a group, which come after `sources`. These are the
/// drafts from `base` in the output on, and went through this before.
pub(super) fn link(
    drafts: Vec<Draft>,
    mut sources: Vec<Arc<Draft>>,
    base: usize,
    spare: &mut Vec<Missing>,
) -> (Vec<Arc<Draft>>, Vec<Arc<Draft>>) {
    let count = sources.len();
    for mut draft in drafts {
        draft.link(&sources, base, spare);
        draft.sort(base, spare);
        sources.push(Arc::new(draft));
    }
    let drafts = sources.split_off(count);
    (drafts, sources)
}

/// A draft whose numbers stand for known bytes, or for ones before the first
/// source.
struct Source<'a> {
    draft: Known<'a>,
    runs: &'a [Missing],
    index: &'a [u16],
}

impl<'a> Source<'a> {
    fn new(draft: &'a Draft) -> Option<Self> {
        Some(Self {
            draft: Known {
                start: draft.start,
                end: draft.end,
                numbers: &draft.numbers,
                list: draft.list.first_chunk()?,
            },
            runs: &draft.ordered,
            index: &draft.index,
        })
    }

    /// The entry of the index for the number at `at`.
    #[inline(always)]
    fn entry(&self, at: usize) -> Option<&u16> {
        let number = usize::from(self.draft.numbers[at]);
        self.index.get(number.checked_sub(BYTES)? >> SHIFT)
    }

    /// Gets this entry to the cache.
    #[inline(always)]
    fn prefetch_index(&self, at: usize) {
        if let Some(entry) = self.entry(at) {
            prefetch(array::from_ref(entry));
        }
    }

    /// Gets the run of the number at `at` to the cache, or one shortly before
    /// it.
    #[inline(always)]
    fn prefetch_run(&self, at: usize) {
        if let Some(entry) = self.entry(at) {
            prefetch(&self.runs[usize::from(*entry)..]);
        }
    }

    /// The run with this number. If there is none, its byte is known.
    #[inline(always)]
    fn run(&self, number: usize) -> Option<Missing> {
        let entry = self.index.get((number - BYTES) >> SHIFT)?;
        let mut runs = self.runs.get(usize::from(*entry)..)?.iter();
        let run = runs.find(|run| run.end() > number)?;
        (usize::from(run.number) <= number).then_some(*run)
    }
}

/// The missing runs of a draft that are followed.
struct Link<'a> {
    /// The place of the draft in the output, and that of the first source.
    start: usize,
    base: usize,
    sources: &'a [Source<'a>],
    list: &'a mut [AtomicU8],
    /// The runs that are left.
    missing: &'a mut Vec<Missing>,
}

impl Link<'_> {
    /// The source that has the byte at `from` in the output.
    #[inline(always)]
    fn source(&self, from: usize) -> usize {
        let sources = self.sources.iter();
        let later = sources.rev().take_while(|source| source.draft.start > from);
        self.sources.len() - 1 - later.count()
    }

    /// Where the first bytes of `run` are that are not before the sources.
    /// Gets their numbers to the cache.
    #[inline(always)]
    fn place(&self, run: Missing) -> Option<(usize, usize)> {
        let from = self.start - run.offset as usize;
        if from + usize::from(run.len) <= self.base {
            return None;
        }
        let from = from.max(self.base);
        let index = self.source(from);
        let source = &self.sources[index];
        let at = from - source.draft.start;
        prefetch(&source.draft.numbers[at..]);
        prefetch(source.draft.numbers.get(at + CHUNK..).unwrap_or_default());
        Some((index, at))
    }

    /// Adds a run of `len` bytes from `from` in the output on.
    #[inline(always)]
    fn add(&mut self, from: usize, number: usize, len: usize) {
        let offset = (self.start - from) as u32;
        if let Some(last) = self.missing.last_mut()
            && last.end() == number
            && last.offset - u32::from(last.len) == offset
        {
            last.len += len as u16;
            return;
        }
        self.missing.push(Missing {
            offset,
            number: number as u16,
            len: len as u16,
        });
    }

    /// Follows a run.
    #[inline(always)]
    fn follow(&mut self, run: Missing) {
        let mut from = self.start - run.offset as usize;
        let mut to = usize::from(run.number);
        let end = run.end();
        if from < self.base {
            let count = (end - to).min(self.base - from);
            self.add(from, to, count);
            from += count;
            to += count;
        }
        while to < end {
            let sources = self.sources;
            let source = &sources[self.source(from)];
            let numbers = &source.draft.numbers[from - source.draft.start..];
            let numbers = &numbers[..(end - to).min(source.draft.end - from)];
            self.follow_in(source, numbers, to);
            from += numbers.len();
            to += numbers.len();
        }
    }

    /// Follows the missing bytes from number `to` on, which are those that
    /// `numbers` of `source` stand for.
    #[inline(always)]
    fn follow_in(&mut self, source: &Source<'_>, numbers: &[u16], to: usize) {
        let mut at = 0;
        while let Some(&number) = numbers.get(at) {
            let number = usize::from(number);
            if number < BYTES {
                *self.list[to + at].get_mut() = number as u8;
                at += 1;
                continue;
            }
            let Some(run) = source.run(number) else {
                let byte = source.draft.list[number].load(Ordering::Relaxed);
                *self.list[to + at].get_mut() = byte;
                at += 1;
                continue;
            };
            let most = (run.end() - number).min(numbers.len() - at);
            let same = numbers[at + 1..at + most].iter().zip(number + 1..);
            let count = 1 + same
                .take_while(|(have, number)| usize::from(**have) == *number)
                .count();
            let from = source.draft.start - run.offset as usize + number - usize::from(run.number);
            self.add(from, to + at, count);
            at += count;
        }
    }
}

/// The output before a draft: the pieces that are final from the start of
/// the frame on, and after them drafts whose bytes are all known.
pub(super) struct Earlier<'a, 'o> {
    pieces: &'a [&'o [u8; PIECE]],
    drafts: Vec<Known<'a>>,
}

/// A draft whose bytes are all known.
#[derive(Clone, Copy)]
struct Known<'a> {
    start: usize,
    end: usize,
    numbers: &'a [u16],
    list: &'a [AtomicU8; LIST],
}

impl<'a, 'o> Earlier<'a, 'o> {
    pub(super) fn new(pieces: &'a [&'o [u8; PIECE]], drafts: &'a [Arc<Draft>]) -> Self {
        // The threads count the uses of a draft next to its fields, so
        // these are read only once.
        let known = drafts.iter().filter_map(|draft| {
            Some(Known {
                start: draft.start,
                end: draft.end,
                numbers: &draft.numbers,
                list: draft.list.first_chunk()?,
            })
        });
        Self {
            pieces,
            drafts: known.collect(),
        }
    }

    /// Where the bytes from `from` on are.
    #[inline(always)]
    fn place(&self, from: usize) -> Place<'a> {
        if let Some(piece) = self.pieces.get(from / PIECE) {
            let piece: &'o [u8; PIECE] = piece;
            return Place::Piece(&piece[from % PIECE..]);
        }
        let mut drafts = self.drafts.iter().rev();
        match drafts.find(|draft| draft.start <= from) {
            Some(draft) if from < draft.end => {
                let numbers = &draft.numbers[from - draft.start..draft.end - draft.start];
                Place::Draft(numbers, draft.list)
            }
            _ => Place::Missing,
        }
    }

    /// Writes the bytes from `from` on, which start at `place`, to `out`.
    #[inline(always)]
    fn read(&self, mut place: Place<'a>, mut from: usize, mut out: &[AtomicU8]) {
        loop {
            let count = place.read(out);
            if count == out.len() {
                return;
            }
            debug_assert!(count > 0, "every byte before a draft is known");
            from += count;
            out = &out[count..];
            place = self.place(from);
        }
    }
}

/// Where bytes are.
#[derive(Clone, Copy)]
enum Place<'a> {
    /// In a final piece, from here to its end.
    Piece(&'a [u8]),
    /// In a draft: their numbers, to its end, and its list.
    Draft(&'a [u16], &'a [AtomicU8; LIST]),
    /// They are not known.
    Missing,
}

impl Place<'_> {
    /// Gets the first bytes or numbers to the cache.
    #[inline(always)]
    fn prefetch(self) {
        match self {
            Self::Piece(bytes) => prefetch(bytes),
            Self::Draft(numbers, _) => {
                prefetch(numbers);
                prefetch(numbers.get(CHUNK - 1..).unwrap_or_default());
            }
            Self::Missing => {}
        }
    }

    /// Gets what the first number stands for to the cache.
    #[inline(always)]
    fn prefetch_list(self) {
        if let Self::Draft(&[number, ..], list) = self {
            prefetch(&list[usize::from(number)]);
        }
    }

    /// Writes as many bytes from here on to `out` as there are and fit.
    /// Returns their number.
    #[inline(always)]
    fn read(self, out: &[AtomicU8]) -> usize {
        match self {
            Self::Piece(bytes) => {
                for (out, byte) in out.iter().zip(bytes) {
                    out.store(*byte, Ordering::Relaxed);
                }
                bytes.len().min(out.len())
            }
            Self::Draft(numbers, list) => {
                for (out, number) in out.iter().zip(numbers) {
                    let byte = list[usize::from(*number)].load(Ordering::Relaxed);
                    out.store(byte, Ordering::Relaxed);
                }
                numbers.len().min(out.len())
            }
            // There is no way out of this but to leave the bytes.
            Self::Missing => out.len(),
        }
    }
}

/// Writes the bytes that `numbers` stand for to `out`.
#[inline(always)]
fn look_up(list: &[AtomicU8; LIST], numbers: &[u16], out: &mut [u8]) {
    let numbers = &numbers[..out.len()];
    for (byte, number) in out.iter_mut().zip(numbers) {
        *byte = list[usize::from(*number)].load(Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drafts, and the bytes that they stand for, by the same steps.
    #[test]
    fn drafts_give_the_bytes_of_plain_copies() {
        let mut state = 1_u32;
        let mut below = |n: usize| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 8) as usize % n
        };
        let before: Vec<u8> = (0..2 * PIECE + 5000).map(|_| below(256) as u8).collect();
        let (pieces, rest) = before.as_chunks::<PIECE>();
        let pieces: Vec<_> = pieces.iter().collect();
        let mut end = Draft::default();
        end.copy_from(2 * PIECE, rest);
        let drafts = [Arc::new(end)];
        let earlier = Earlier::new(&pieces, &drafts);
        let literals: Vec<u8> = (0..1000 + SLACK).map(|_| below(256) as u8).collect();
        let mut draft = Draft::default();
        for size in [1000, 70_000] {
            let mut expected = Vec::new();
            draft.reset(before.len(), size);
            while expected.len() < size {
                let to = expected.len();
                let most = [5, 20, 300][below(3)];
                let len = (1 + below(most)).min(size - to);
                match below(4) {
                    0 => {
                        let at = below(1000 - len);
                        draft.put(&literals, at, to, len);
                        expected.extend_from_slice(&literals[at..at + len]);
                    }
                    1 => {
                        draft.fill(to, 7, len);
                        expected.resize(to + len, 7);
                    }
                    2 if draft.has_room(len) => {
                        // Often over the end of a piece.
                        let at = [below(before.len() - len), PIECE - 1 - below(len)][below(2)];
                        draft.refer(at, to, len);
                        expected.extend_from_slice(&before[at..at + len]);
                    }
                    _ if to == 0 => {}
                    _ => {
                        let most = [3, 40, 5000][below(3)];
                        let offset = (1 + below(most)).min(to);
                        draft.copy(offset, to, len);
                        for at in to..to + len {
                            expected.push(expected[at - offset]);
                        }
                    }
                }
            }
            draft.sort(before.len(), &mut Vec::new());
            let mut left = draft.missing();
            for end in [0, PIECE - 3, 2 * PIECE, before.len()] {
                let unknown = draft.unknown(end);
                // The small draft may have none in a part.
                assert!(unknown < left || size == 1000 || end == 0);
                let mut nearest = draft.missing[unknown..left]
                    .iter()
                    .map(|run| run.page(0, 0));
                assert!(nearest.all(|bytes| before.len() - bytes <= end));
                draft.find(&earlier, unknown..left);
                left = unknown;
            }
            assert_eq!(left, 0);
            for from in [0, 1, 333] {
                let mut out = alloc::vec![0; size - from];
                draft.look_up(before.len() + from, &mut out);
                assert!(out == expected[from..], "{size} {from}");
            }
        }
    }
}
