//! What the threads share, and what each does next.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::mem;
use core::ops::Range;

use super::group::{Group, Memory};
use super::target::{Draft, PIECE};
use super::walk::{Blocks, Walk};
use super::{Checksum, Front, HASH, Place};
use crate::zstd::decode::execute::SLACK;

/// The most runs of missing bytes that a thread looks for at a time. Fuzzing
/// uses few, so that small groups need several threads.
pub(super) const RUNS: usize = if cfg!(fuzzing) { 8 } else { 1 << 10 };

/// What does not change.
#[derive(Clone, Copy)]
pub(super) struct Plan {
    /// The most bytes that the frame may decode to.
    pub(super) size: usize,
    /// The length of the output.
    pub(super) room: usize,
    /// About how many bytes a portion decodes to.
    pub(super) portion: usize,
    /// The most portions that are taken and whose place is not reached, and
    /// the most groups in drafts.
    pub(super) ahead: usize,
    /// Whether the first group that waits is left for the output.
    pub(super) leave: bool,
    /// So many groups in a row are a set. The drafts of a set complete each
    /// other before the bytes that come before the set are known.
    pub(super) set: usize,
    /// Threads look for the missing bytes of so many groups at the same time.
    pub(super) early: usize,
    pub(super) runs: usize,
}

/// What a thread does next.
pub(super) enum Work<'i, 'o> {
    Urgent(Urgent<'i, 'o>),
    /// Fill a part of the output from drafts.
    Fill(Task<'o>),
    /// Move the checksum on.
    Hash(Checksum),
    /// Decode the portion of this number.
    Decode(usize, Blocks<'i>, Memory),
    /// Copy the group of this number to drafts.
    Draft(usize, Group<'i>, Place),
    /// Complete the drafts of a group with those before it in its set.
    Link(Link),
}

/// The drafts of a group, for one thread to link.
pub(super) struct Link {
    /// The number of the group.
    pub(super) group: usize,
    pub(super) drafts: Vec<Draft>,
    /// The drafts before it in the set, from `base` in the output on.
    pub(super) sources: Vec<Arc<Draft>>,
    pub(super) base: usize,
}

/// A step that others wait for.
pub(super) enum Urgent<'i, 'o> {
    /// Copy the first group to the output, up to which all is there.
    Write(Group<'i>, Place, End<'o>),
    /// Find missing bytes.
    Find(Search),
}

/// Drafts in a row, for several threads.
type Row = Arc<Vec<Arc<Draft>>>;

/// Missing bytes for one thread to find.
pub(super) struct Search {
    /// The number of the group.
    group: usize,
    pub(super) draft: Arc<Draft>,
    pub(super) runs: Range<usize>,
    /// The drafts whose bytes are known.
    pub(super) known: Row,
}

/// A draft whose missing bytes are not all found.
struct Pending {
    draft: Arc<Draft>,
    /// The number of its missing runs, from the first one on, that no thread
    /// has taken.
    left: usize,
    /// The number of threads that look for others.
    busy: usize,
}

/// The output after the pieces that are full or that a task fills.
pub(super) struct End<'o> {
    /// The output from the piece of number `index` on.
    pub(super) out: &'o mut [u8],
    pub(super) index: usize,
    /// How many bytes of that piece are there.
    pub(super) written: usize,
    /// The bytes after them that are in drafts.
    parts: Vec<Part>,
}

/// Bytes of a draft that belong to the same piece.
struct Part {
    draft: Arc<Draft>,
    /// Their place in the output.
    from: usize,
    to: usize,
}

/// Bytes in a row that are only in drafts.
pub(super) struct Task<'o> {
    /// The number of the piece that they are in.
    index: usize,
    /// The piece, or all of the output from it on if it is not full.
    out: &'o mut [u8],
    parts: Vec<Part>,
}

impl<'o> End<'o> {
    /// Adds a draft, which starts here. The pieces that are full with it
    /// become tasks.
    fn add(&mut self, draft: &Arc<Draft>, tasks: &mut VecDeque<Task<'o>>) {
        let mut from = draft.start;
        while from < draft.end {
            let full = (self.index + 1) * PIECE;
            let to = draft.end.min(full);
            self.parts.push(Part {
                draft: draft.clone(),
                from,
                to,
            });
            if to < full {
                break;
            }
            from = to;
            let (piece, rest) = mem::take(&mut self.out).split_at_mut(PIECE);
            tasks.push_back(Task {
                index: self.index,
                out: piece,
                parts: mem::take(&mut self.parts),
            });
            self.out = rest;
            self.index += 1;
            self.written = 0;
        }
    }

    /// Writes what is in drafts here, and returns these.
    pub(super) fn fill(&mut self) -> Vec<Arc<Draft>> {
        let start = self.index * PIECE;
        for part in &self.parts {
            part.fill(start, self.out);
            self.written = part.to - start;
        }
        let parts = mem::take(&mut self.parts).into_iter();
        parts.map(|part| part.draft).collect()
    }

    /// The task for what is in drafts here.
    fn into_task(self) -> Task<'o> {
        Task {
            index: self.index,
            out: self.out,
            parts: self.parts,
        }
    }
}

impl Part {
    /// Writes the bytes to `out`, which starts at `start` in the output.
    fn fill(&self, start: usize, out: &mut [u8]) {
        let out = &mut out[self.from - start..self.to - start];
        self.draft.look_up(self.from, out);
    }
}

impl<'o> Task<'o> {
    /// Fills the output.
    pub(super) fn run(&mut self) {
        for part in &self.parts {
            part.fill(self.index * PIECE, self.out);
        }
    }

    /// The end of the output, if this was the last part of it.
    fn into_end(self) -> (End<'o>, Vec<Part>) {
        let start = self.index * PIECE;
        let end = End {
            out: self.out,
            index: self.index,
            written: self.parts.last().map_or(0, |part| part.to - start),
            parts: Vec::new(),
        };
        (end, self.parts)
    }
}

pub(super) struct State<'i, 'o> {
    plan: Plan,
    /// The end of the last portion that is known.
    pub(super) front: Front<'i>,

    /// The blocks that no thread has taken.
    walk: Walk<'i>,
    /// Whether no thread takes more blocks, because of a problem.
    stopped: bool,
    /// The room that the output needs, if that is the problem.
    pub(super) needed: Option<usize>,
    /// The portions whose groups have no place yet.
    portions: Queue<Portion<'i>>,
    /// The number of portions that are taken and not known yet.
    active: usize,

    /// The place of the next group.
    place: Place,
    /// The groups that have a place and are not known yet.
    groups: Queue<Placed<'i>>,
    /// All groups from this number on wait to be copied.
    later: usize,
    /// So does this one before it, if there is one. It is left out because
    /// it is likely to be copied to the output soon.
    skipped: Option<usize>,
    /// The number of groups that are in drafts, or on the way there.
    drafted: usize,
    /// The numbers of the groups whose drafts can be linked, as all those
    /// before them in their sets are.
    links: VecDeque<usize>,

    /// The pieces of the output that are final, from the first one on.
    pub(super) pieces: Vec<&'o [u8; PIECE]>,
    /// The pieces after them that have tasks, if these are done.
    full: VecDeque<Option<&'o [u8; PIECE]>>,
    /// The output after them, unless a thread has it.
    end: Option<End<'o>>,
    /// The drafts whose bytes are known. They have at least all bytes after
    /// the final pieces up to the end of the last one.
    drafts: VecDeque<Arc<Draft>>,
    /// These drafts, for threads that look for missing bytes. It may have
    /// some more that are not needed any longer.
    row: Option<Row>,
    /// The tasks that no thread has taken.
    tasks: VecDeque<Task<'o>>,

    pub(super) checksum: Option<Checksum>,
    /// Whether a thread moves the checksum on.
    hashing: bool,

    /// Memory for the next groups.
    memories: Vec<Memory>,
    spare: Vec<Draft>,

    /// The number of threads that wait, of those that were called and are not
    /// awake yet, and of those that will look for work again soon.
    waiting: usize,
    called: usize,
    pub(super) looking: usize,
    pub(super) panicked: bool,
}

/// Blocks that a thread has taken.
struct Portion<'i> {
    /// The place after them.
    after: Walk<'i>,
    /// What they decode to, once that is done.
    groups: Option<Vec<Group<'i>>>,
}

/// A group whose place is known.
struct Placed<'i> {
    place: Place,
    step: Step<'i>,
    /// If it is the last one of a portion, the place after that.
    after: Option<Front<'i>>,
}

/// How far a group is.
enum Step<'i> {
    /// It waits to be copied.
    Waiting(Group<'i>),
    /// A thread works on it.
    Taken,
    /// It is in drafts that are not linked yet.
    Loose(Vec<Draft>),
    /// It is in drafts.
    Drafted(VecDeque<Pending>),
}

/// A queue whose entries keep their numbers.
struct Queue<T> {
    /// The number of the first entry.
    first: usize,
    entries: VecDeque<T>,
}

impl<T> Queue<T> {
    const fn new() -> Self {
        Self {
            first: 0,
            entries: VecDeque::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The number of the next entry.
    fn end(&self) -> usize {
        self.first + self.entries.len()
    }

    /// Adds an entry, and returns its number.
    fn push(&mut self, entry: T) -> usize {
        self.entries.push_back(entry);
        self.end() - 1
    }

    fn pop(&mut self) -> Option<T> {
        let entry = self.entries.pop_front()?;
        self.first += 1;
        Some(entry)
    }

    fn get_mut(&mut self, number: usize) -> Option<&mut T> {
        self.entries.get_mut(number.checked_sub(self.first)?)
    }

    /// Removes the entries from `number` on.
    fn truncate(&mut self, number: usize) {
        self.entries.truncate(number.saturating_sub(self.first));
    }
}

impl<'i, 'o> State<'i, 'o> {
    /// `out` is the output from the start of the frame on, and has its bytes
    /// up to `front`.
    pub(super) fn new(
        plan: Plan,
        front: Front<'i>,
        checksum: Option<Checksum>,
        out: &'o mut [u8],
    ) -> Self {
        let start = front.place.start;
        let (full, rest) = out.split_at_mut(start - start % PIECE);
        let full: &[u8] = full;
        Self {
            plan,
            front,
            walk: front.walk,
            stopped: false,
            needed: None,
            portions: Queue::new(),
            active: 0,
            place: front.place,
            groups: Queue::new(),
            later: 0,
            skipped: None,
            drafted: 0,
            links: VecDeque::new(),
            pieces: full.as_chunks().0.iter().collect(),
            full: VecDeque::new(),
            end: Some(End {
                out: rest,
                index: start / PIECE,
                written: start % PIECE,
                parts: Vec::new(),
            }),
            drafts: VecDeque::new(),
            row: None,
            tasks: VecDeque::new(),
            checksum,
            hashing: false,
            memories: Vec::new(),
            spare: Vec::new(),
            waiting: 0,
            called: 0,
            looking: 0,
            panicked: false,
        }
    }

    /// Whether all is done that can be done.
    pub(super) fn is_done(&self) -> bool {
        let end = self.end.as_ref();
        let filled = self.full.is_empty() && end.is_some_and(|end| end.parts.is_empty());
        let last = self.is_last() && filled && !self.hashing && !self.may_hash();
        self.panicked || last
    }

    /// Whether all bytes are known that will be.
    fn is_last(&self) -> bool {
        let ended = self.stopped || self.walk.ended;
        ended && self.portions.is_empty() && self.groups.is_empty()
    }

    /// Whether the first group can be copied to the output.
    fn may_write(&self) -> bool {
        let first = self.groups.entries.front().map(|group| &group.step);
        let waits = matches!(first, Some(Step::Waiting(_)));
        waits && self.end.is_some() && self.full.is_empty()
    }

    /// The missing bytes that can be found: the number of the group, that of
    /// its draft, and the runs.
    fn searches(&self) -> impl Iterator<Item = (usize, usize, Range<usize>)> {
        let known = self.known();
        let groups = (self.groups.first..)
            .zip(&self.groups.entries)
            .take(self.plan.early);
        groups.flat_map(move |(number, group)| {
            let drafts = match &group.step {
                Step::Drafted(drafts) => Some(drafts),
                Step::Waiting(_) | Step::Taken | Step::Loose(_) => None,
            };
            let drafts = drafts.into_iter().flatten().enumerate();
            drafts.filter_map(move |(index, pending)| {
                let runs = pending.draft.unknown(known)..pending.left;
                // A few of them wait until there are more, or the last ones.
                let enough = runs.start == 0 || runs.len() >= self.plan.runs;
                (enough && !runs.is_empty()).then_some((number, index, runs))
            })
        })
    }

    /// Whether the last piece has bytes that are only in drafts.
    fn may_end(&self) -> bool {
        let end = self.end.as_ref();
        self.is_last() && end.is_some_and(|end| !end.parts.is_empty())
    }

    /// Whether the checksum can take more pieces: some, or the last ones.
    fn may_hash(&self) -> bool {
        let done = self.checksum.map(|checksum| checksum.len / PIECE);
        let new = done.map_or(0, |done| self.pieces.len() - done);
        let last = self.is_last() && self.full.is_empty();
        !self.hashing && (new >= HASH / 4 || new > 0 && last)
    }

    /// The number of portions that threads may take.
    fn may_decode(&self) -> usize {
        if self.stopped || self.walk.ended {
            return 0;
        }
        self.plan.ahead.saturating_sub(self.active)
    }

    /// The number of groups that may be copied to drafts.
    fn may_draft(&self) -> usize {
        let later = self.later + usize::from(self.plan.leave && self.skipped.is_none());
        let waiting = self.groups.end().saturating_sub(later);
        waiting.min(self.plan.ahead.saturating_sub(self.drafted))
    }

    /// The number of threads that would find work, and whether others wait for
    /// some of it.
    pub(super) fn count(&self) -> (usize, bool) {
        if self.panicked {
            return (0, false);
        }
        let searches = self
            .searches()
            .map(|(.., runs)| runs.len().div_ceil(self.plan.runs));
        let urgent = searches.sum::<usize>() + usize::from(self.may_write());
        let others = usize::from(self.may_end()) + usize::from(self.may_hash());
        let others = others + self.links.len() + self.tasks.len();
        let count = urgent + others + self.may_decode() + self.may_draft();
        (count, urgent > 0)
    }

    /// The number of threads to call for the work of `count` threads. This
    /// counts them as called.
    pub(super) fn call(&mut self, count: usize) -> usize {
        let new = count.saturating_sub(self.called + self.looking);
        let new = new.min(self.waiting);
        self.waiting -= new;
        self.called += new;
        new
    }

    /// Notes that a thread waits from now on.
    pub(super) const fn sleep(&mut self) {
        self.waiting += 1;
    }

    /// Notes that a thread is awake again. Any thread may wake up without a
    /// call. So this does not have to be the one that was called.
    pub(super) const fn wake_up(&mut self) {
        if self.called > 0 {
            self.called -= 1;
        } else {
            self.waiting -= 1;
        }
    }

    /// The end of the bytes that are known: they are in the final pieces or
    /// in drafts.
    fn known(&self) -> usize {
        let pieces = self.pieces.len() * PIECE;
        self.drafts.back().map_or(pieces, |draft| draft.end)
    }

    /// Takes work that others wait for, if there is any.
    pub(super) fn next_urgent(&mut self) -> Option<Urgent<'i, 'o>> {
        if self.panicked {
            return None;
        }
        if self.may_write()
            && let first = self.groups.first
            && let Some(Placed { place, step, .. }) = self.groups.get_mut(first)
            && let Step::Waiting(group) = mem::replace(step, Step::Taken)
            && let Some(end) = self.end.take()
        {
            let place = *place;
            if self.skipped.take_if(|skipped| *skipped == first).is_none() {
                self.later = first + 1;
            }
            return Some(Urgent::Write(group, place, end));
        }
        let (group, index, runs) = self.searches().next()?;
        let drafts = &self.drafts;
        let row = (self.row).get_or_insert_with(|| Arc::new(drafts.iter().cloned().collect()));
        let known = row.clone();
        let Step::Drafted(drafts) = &mut self.groups.get_mut(group)?.step else {
            return None;
        };
        let pending = drafts.get_mut(index)?;
        pending.left = runs.start.max(runs.end.saturating_sub(self.plan.runs));
        pending.busy += 1;
        Some(Urgent::Find(Search {
            group,
            draft: pending.draft.clone(),
            runs: pending.left..runs.end,
            known,
        }))
    }

    /// Takes what is best to do next, if there is anything.
    pub(super) fn next(&mut self) -> Option<Work<'i, 'o>> {
        if self.panicked {
            return None;
        }
        if let Some(work) = self.next_urgent() {
            return Some(Work::Urgent(work));
        }
        if let Some(link) = self.next_link() {
            return Some(Work::Link(link));
        }
        if let Some(task) = self.tasks.pop_front() {
            return Some(Work::Fill(task));
        }
        if self.may_end()
            && let Some(end) = self.end.take()
        {
            self.full.push_back(None);
            return Some(Work::Fill(end.into_task()));
        }
        if self.may_hash()
            && let Some(checksum) = self.checksum
        {
            self.hashing = true;
            return Some(Work::Hash(checksum));
        }
        // What is decoded can still be copied in both ways. But it may be in
        // the cache of this thread now.
        if !self.plan.leave
            && let Some(work) = self.next_draft()
        {
            return Some(work);
        }
        if self.may_decode() > 0 {
            if let Some(blocks) = self.walk.next(self.plan.portion) {
                let number = self.portions.push(Portion {
                    after: self.walk,
                    groups: None,
                });
                self.active += 1;
                let memory = self.memories.pop().unwrap_or_default();
                return Some(Work::Decode(number, blocks, memory));
            }
            // The last steps may wait for this.
            self.stopped = true;
            return self.next();
        }
        self.next_draft()
    }

    /// Takes the next group to copy to drafts, if there is one.
    fn next_draft(&mut self) -> Option<Work<'i, 'o>> {
        if self.may_draft() == 0 {
            return None;
        }
        if self.plan.leave && self.skipped.is_none() {
            self.skipped = Some(self.later);
            self.later += 1;
        }
        let number = self.later;
        self.later += 1;
        let group = self.groups.get_mut(number)?;
        let place = group.place;
        let Step::Waiting(group) = mem::replace(&mut group.step, Step::Taken) else {
            return None;
        };
        self.drafted += 1;
        Some(Work::Draft(number, group, place))
    }

    /// Takes the next group whose drafts can be linked, if there is one.
    fn next_link(&mut self) -> Option<Link> {
        let group = self.links.pop_front()?;
        let known = self.known();
        let first = (group - group % self.plan.set).max(self.groups.first);
        // What is known needs no steps in between.
        let base = self.groups.get_mut(first)?.place.start.max(known);
        let mut sources = Vec::new();
        for number in first..group {
            if let Step::Drafted(drafts) = &self.groups.get_mut(number)?.step {
                sources.extend(drafts.iter().map(|pending| pending.draft.clone()));
            }
        }
        let step = &mut self.groups.get_mut(group)?.step;
        let Step::Loose(drafts) = mem::replace(step, Step::Taken) else {
            return None;
        };
        Some(Link {
            group,
            drafts,
            sources,
            base,
        })
    }

    /// Notes that the drafts of a group are linked.
    pub(super) fn linked(&mut self, number: usize, drafts: Vec<Arc<Draft>>) {
        let drafts = drafts.into_iter().map(|draft| Pending {
            left: draft.missing(),
            draft,
            busy: 0,
        });
        if let Some(group) = self.groups.get_mut(number) {
            group.step = Step::Drafted(drafts.collect());
            self.may_link(number + 1);
        }
        self.go_on();
    }

    /// Notes that a group can be linked, if it can be now.
    fn may_link(&mut self, number: usize) {
        let first = number.is_multiple_of(self.plan.set) || number <= self.groups.first;
        let before = number.checked_sub(1);
        let before = before.and_then(|before| self.groups.get_mut(before));
        let linked = before.is_some_and(|before| matches!(before.step, Step::Drafted(_)));
        let group = self.groups.get_mut(number).map(|group| &group.step);
        let loose = matches!(group, Some(Step::Loose(_)));
        if loose && (first || linked) && !self.links.contains(&number) {
            self.links.push_back(number);
        }
    }

    /// Notes the groups of a portion, or that it is malformed. Then finds
    /// the places of the groups, if those before them are known.
    pub(super) fn decoded(&mut self, number: usize, groups: Option<Vec<Group<'i>>>) {
        let Some(portion) = self.portions.get_mut(number) else {
            return;
        };
        if groups.is_none() {
            self.stopped = true;
            self.portions.truncate(number);
        } else {
            portion.groups = groups;
        }
        while let Some(portion) = self.portions.entries.front_mut()
            && let Some(groups) = portion.groups.take()
        {
            let after = portion.after;
            let size: usize = groups.iter().map(|group| group.size).sum();
            let end = self.place.start + size;
            if end > self.plan.size || end + SLACK > self.plan.room {
                if end <= self.plan.size {
                    self.needed = Some(end + SLACK);
                }
                self.stopped = true;
                self.portions.truncate(0);
                return;
            }
            self.portions.pop();
            for group in groups {
                let place = self.place;
                self.place = place.after(&group);
                self.groups.push(Placed {
                    place,
                    step: Step::Waiting(group),
                    after: None,
                });
            }
            if let Some(last) = self.groups.entries.back_mut() {
                last.after = Some(Front {
                    walk: after,
                    place: self.place,
                });
            }
        }
    }

    /// Notes the drafts of a group, or that it is malformed.
    pub(super) fn drafted(&mut self, number: usize, drafts: Option<Vec<Draft>>) {
        if let Some(drafts) = drafts {
            if let Some(group) = self.groups.get_mut(number) {
                group.step = Step::Loose(drafts);
                self.may_link(number);
            }
        } else {
            self.stop_at(number);
        }
    }

    /// Ends the output before the group of number `number`. It does not need
    /// more room then.
    fn stop_at(&mut self, number: usize) {
        self.stopped = true;
        self.needed = None;
        self.portions.truncate(0);
        self.groups.truncate(number);
        self.links.retain(|link| *link < number);
        self.later = self.later.min(self.groups.end());
        self.skipped = self.skipped.filter(|skipped| *skipped < number);
    }

    /// Takes the output back, which has the first group up to `end` now, or
    /// not if that is malformed.
    pub(super) fn wrote(&mut self, mut out: End<'o>, end: Option<usize>) {
        // The bytes in drafts are written, too.
        for draft in mem::take(&mut self.drafts) {
            self.final_now(draft);
        }
        self.forget_row();
        if let Some(end) = end {
            let count = end / PIECE - out.index;
            let (full, rest) = mem::take(&mut out.out).split_at_mut(count * PIECE);
            let full: &[u8] = full;
            self.pieces.extend(full.as_chunks().0);
            out.out = rest;
            out.index += count;
            out.written = end % PIECE;
            self.reached();
        } else {
            let first = self.groups.first;
            self.stop_at(first);
        }
        self.end = Some(out);
        self.go_on();
    }

    /// Goes on with the first groups that are in drafts, up to the first
    /// draft whose missing bytes are not all found.
    fn go_on(&mut self) {
        let mut known = self.known();
        while let Some(end) = &mut self.end
            && let Some(group) = self.groups.entries.front_mut()
            && let Step::Drafted(drafts) = &mut group.step
        {
            let piece = end.index * PIECE;
            let from = known.max(piece);
            let draft = if from < piece + end.written {
                // What was written there is not in a final piece, and may be
                // needed while a thread fills this one.
                let mut draft = self.spare.pop().unwrap_or_default();
                draft.copy_from(from, &end.out[from - piece..end.written]);
                Arc::new(draft)
            } else if let Some(first) = drafts.front() {
                if first.left > 0 || first.busy > 0 {
                    return;
                }
                let draft = first.draft.clone();
                drafts.pop_front();
                let count = self.tasks.len();
                end.add(&draft, &mut self.tasks);
                let new = self.tasks.len() - count;
                self.full.resize(self.full.len() + new, None);
                draft
            } else {
                self.reached();
                continue;
            };
            known = draft.end;
            self.drafts.push_back(draft);
            self.forget_row();
        }
    }

    /// Notes that missing bytes are found.
    pub(super) fn found(&mut self, search: Search) {
        if let Some(group) = self.groups.get_mut(search.group)
            && let Step::Drafted(drafts) = &mut group.step
        {
            let same = |pending: &&mut Pending| Arc::ptr_eq(&pending.draft, &search.draft);
            if let Some(pending) = drafts.iter_mut().find(same) {
                pending.busy -= 1;
            }
        }
        self.recycle(search.draft);
        self.forget(search.known);
        self.go_on();
    }

    /// Notes that the drafts whose bytes are known are not the same any more.
    fn forget_row(&mut self) {
        if let Some(row) = self.row.take() {
            self.forget(row);
        }
    }

    /// Takes the memory of drafts if no thread uses it any more.
    fn forget(&mut self, drafts: Row) {
        for draft in Arc::into_inner(drafts).into_iter().flatten() {
            self.recycle(draft);
        }
    }

    /// Notes that all bytes of the first group are known.
    fn reached(&mut self) {
        if let Some(group) = self.groups.pop()
            && let Some(after) = group.after
        {
            self.front = after;
            self.active -= 1;
        }
        self.may_link(self.groups.first);
    }

    /// Notes that a task is done.
    pub(super) fn filled(&mut self, task: Task<'o>) {
        let index = task.index - self.pieces.len();
        let (end, parts) = task.into_end();
        for part in parts {
            self.recycle(part.draft);
        }
        if end.written < PIECE {
            self.full.pop_back();
            self.end = Some(end);
        } else {
            let out: &'o [u8] = end.out;
            self.full[index] = out.first_chunk();
        }
        while let Some(Some(piece)) = self.full.front() {
            self.pieces.push(piece);
            self.full.pop_front();
        }
        let known = self.pieces.len() * PIECE;
        while let Some(draft) = self.drafts.pop_front_if(|draft| draft.end <= known) {
            self.final_now(draft);
        }
    }

    /// Notes that all bytes of a draft are in the output.
    fn final_now(&mut self, draft: Arc<Draft>) {
        self.drafted -= usize::from(draft.last);
        self.recycle(draft);
    }

    /// Takes the memory of a draft if no thread uses it any more.
    pub(super) fn recycle(&mut self, draft: Arc<Draft>) {
        self.spare.extend(Arc::into_inner(draft));
    }

    /// The memory for a draft.
    pub(super) fn spare(&mut self) -> Draft {
        self.spare.pop().unwrap_or_default()
    }

    /// Takes the checksum back.
    pub(super) const fn hashed(&mut self, checksum: Checksum) {
        self.checksum = Some(checksum);
        self.hashing = false;
    }

    /// Takes the memory of a group that is copied.
    pub(super) fn copied(&mut self, group: Group<'_>) {
        if self.memories.len() < self.plan.ahead {
            self.memories.push(group.into_memory());
        }
    }
}
