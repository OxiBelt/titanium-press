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
    /// the most groups in drafts: so many percent of the threads that are
    /// there, and some more.
    pub(super) percent: usize,
    pub(super) more: usize,
    /// Whether the first group that waits is left for the output.
    pub(super) leave: bool,
    /// So many groups in a row are a set. The drafts of a set complete each
    /// other before the bytes that come before the set are known.
    pub(super) set: usize,
    /// Threads look for the missing bytes of so many groups at the same time.
    pub(super) early: usize,
    pub(super) runs: usize,
    /// Whether a thread gets the memory that it had before, copies the groups
    /// that it decoded, and fills the output from its own drafts, if it can.
    pub(super) threads: usize,
    pub(super) own_memory: bool,
    pub(super) own_groups: bool,
    pub(super) own_drafts: bool,
    /// Whether threads that are done give memory back.
    pub(super) free: bool,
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
    /// Give memory back that is not needed any longer.
    Free(Option<Draft>, Option<Memory>),
}

/// The drafts of a group, for one thread to link.
pub(super) struct Link {
    /// The number of the group.
    pub(super) group: usize,
    pub(super) drafts: Vec<Draft>,
    /// The last draft before it in the set, if that is not known yet.
    pub(super) last: Option<Arc<Draft>>,
}

/// A step that others wait for.
pub(super) enum Urgent<'i, 'o> {
    /// Copy the first group to the output, up to which all is there.
    Write(Group<'i>, Place, End<'o>),
    /// Find missing bytes.
    Find(Search),
}

/// Missing bytes for one thread to find.
pub(super) struct Search {
    /// The number of the group.
    group: usize,
    pub(super) draft: Arc<Draft>,
    pub(super) runs: Range<usize>,
    /// The drafts that have bytes of these runs.
    pub(super) known: Vec<Arc<Draft>>,
}

/// A draft whose bytes are known, and its place in the output.
struct Kept {
    start: usize,
    end: usize,
    draft: Arc<Draft>,
}

/// A draft whose missing bytes are not all found.
struct Pending {
    draft: Arc<Draft>,
    /// The first of its missing runs that can be found.
    first: usize,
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
    /// The thread that made the last of the drafts.
    owner: usize,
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
                owner: draft.owner,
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
            owner: 0,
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
    /// How many groups wait to be copied.
    waits: usize,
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
    drafts: VecDeque<Kept>,
    /// The tasks that no thread has taken.
    tasks: VecDeque<Task<'o>>,

    pub(super) checksum: Option<Checksum>,
    /// Whether a thread moves the checksum on.
    hashing: bool,

    /// Memory for the next groups.
    memories: Vec<Vec<Memory>>,
    spare: Vec<Vec<Draft>>,

    /// The number of threads that are there.
    threads: usize,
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
    /// The thread that decodes them.
    owner: usize,
    /// What they decode to, once that is done.
    groups: Option<Vec<Group<'i>>>,
}

/// A group whose place is known.
struct Placed<'i> {
    place: Place,
    owner: usize,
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
            waits: 0,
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
            tasks: VecDeque::new(),
            checksum,
            hashing: false,
            memories: (0..plan.threads).map(|_| Vec::new()).collect(),
            spare: (0..plan.threads).map(|_| Vec::new()).collect(),
            threads: plan.threads,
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
                let runs = pending.first..pending.left;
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
        self.ahead().saturating_sub(self.active)
    }

    /// The number of groups that may be copied to drafts.
    fn may_draft(&self) -> usize {
        // One of them is left out, or will be.
        let waiting = self.waits.saturating_sub(usize::from(self.plan.leave));
        waiting.min(self.ahead().saturating_sub(self.drafted))
    }

    const fn ahead(&self) -> usize {
        self.threads * self.plan.percent / 100 + self.plan.more
    }

    /// Takes a thread away that finds no work, if there are more than `stay`.
    pub(super) const fn leave(&mut self, stay: usize) -> bool {
        let leaves = self.threads > stay;
        if leaves {
            self.threads -= 1;
        }
        leaves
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
            self.waits -= 1;
            if self.skipped.take_if(|skipped| *skipped == first).is_none() {
                self.later = self.later.max(first + 1);
            }
            return Some(Urgent::Write(group, place, end));
        }
        let (group, index, runs) = self.searches().next()?;
        let Step::Drafted(drafts) = &mut self.groups.get_mut(group)?.step else {
            return None;
        };
        let pending = drafts.get_mut(index)?;
        pending.left = runs.start.max(runs.end.saturating_sub(self.plan.runs));
        pending.busy += 1;
        let runs = pending.left..runs.end;
        let draft = pending.draft.clone();
        // Only those that have some of the bytes.
        let from = draft.sources(&runs);
        let last = self.pieces.len() * PIECE;
        let mut known = Vec::new();
        if from.end > last {
            let start = from.start.max(last);
            let first = self.drafts.partition_point(|kept| kept.end <= start);
            let end = self.drafts.partition_point(|kept| kept.start < from.end);
            let drafts = self.drafts.range(first..end.max(first));
            known.extend(drafts.map(|kept| kept.draft.clone()));
        }
        Some(Urgent::Find(Search {
            group,
            draft,
            runs,
            known,
        }))
    }

    /// Takes what is best to do next, if there is anything.
    pub(super) fn next(&mut self, me: usize) -> Option<Work<'i, 'o>> {
        if self.panicked {
            return None;
        }
        if let Some(work) = self.next_urgent() {
            return Some(Work::Urgent(work));
        }
        if let Some(link) = self.next_link() {
            return Some(Work::Link(link));
        }
        let own = self.tasks.iter().position(|task| task.owner == me);
        let own = own.filter(|_| self.plan.own_drafts);
        if let Some(task) = own.and_then(|own| self.tasks.remove(own)) {
            return Some(Work::Fill(task));
        }
        let later = self.plan.own_drafts && self.may_decode() > 0;
        if !later && let Some(task) = self.tasks.pop_front() {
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
        let own = self.plan.own_groups.then_some(me);
        if !self.plan.leave
            && let Some(work) = self.next_draft(own)
        {
            return Some(work);
        }
        if self.may_decode() > 0 {
            if let Some(blocks) = self.walk.next(self.plan.portion) {
                let number = self.portions.push(Portion {
                    after: self.walk,
                    owner: me,
                    groups: None,
                });
                self.active += 1;
                let memory = take(&mut self.memories, me, self.plan.own_memory);
                return Some(Work::Decode(number, blocks, memory));
            }
            // The last steps may wait for this.
            self.stopped = true;
            return self.next(me);
        }
        if let Some(task) = self.tasks.pop_front() {
            return Some(Work::Fill(task));
        }
        if let Some(work) = self.next_draft(None) {
            return Some(work);
        }
        // Nothing is left to copy, so others only fill the output now.
        let copied = self.walk.ended && self.portions.is_empty() && self.waits == 0;
        if self.plan.free && copied {
            let draft = self.spare.iter_mut().find_map(Vec::pop);
            let memory = self.memories.iter_mut().find_map(Vec::pop);
            if draft.is_some() || memory.is_some() {
                return Some(Work::Free(draft, memory));
            }
        }
        None
    }

    /// Takes the next group to copy to drafts, if there is one, or the next
    /// one that this thread decoded.
    fn next_draft(&mut self, owner: Option<usize>) -> Option<Work<'i, 'o>> {
        if self.may_draft() == 0 {
            return None;
        }
        if self.plan.leave && self.skipped.is_none() {
            self.skipped = Some(self.later);
            self.later += 1;
        }
        let first = self.later.max(self.groups.first);
        let mut waiting = (first..).zip(self.groups.entries.range(first - self.groups.first..));
        let (number, _) = waiting.find(|(_, group)| {
            let own = owner.is_none_or(|owner| owner == group.owner);
            own && matches!(group.step, Step::Waiting(_))
        })?;
        if number == self.later {
            self.later += 1;
        }
        let group = self.groups.get_mut(number)?;
        let place = group.place;
        let Step::Waiting(group) = mem::replace(&mut group.step, Step::Taken) else {
            return None;
        };
        self.drafted += 1;
        self.waits -= 1;
        Some(Work::Draft(number, group, place))
    }

    /// Takes the next group whose drafts can be linked, if there is one.
    fn next_link(&mut self) -> Option<Link> {
        let group = self.links.pop_front()?;
        let mut last = None;
        if !group.is_multiple_of(self.plan.set)
            && let Some(before) = self.groups.get_mut(group - 1)
            && let Step::Drafted(drafts) = &before.step
        {
            last = drafts.back().map(|pending| pending.draft.clone());
        }
        let step = &mut self.groups.get_mut(group)?.step;
        let Step::Loose(drafts) = mem::replace(step, Step::Taken) else {
            return None;
        };
        Some(Link {
            group,
            drafts,
            last,
        })
    }

    /// Notes that the drafts of a group are linked.
    pub(super) fn linked(&mut self, number: usize, drafts: Vec<Arc<Draft>>) {
        let drafts = drafts.into_iter().map(|draft| Pending {
            first: draft.missing(),
            left: draft.missing(),
            draft,
            busy: 0,
        });
        if let Some(group) = self.groups.get_mut(number) {
            group.step = Step::Drafted(drafts.collect());
            self.may_link(number + 1);
        }
        self.go_on();
        self.look_again();
    }

    /// Notes which missing runs of the first groups can be found.
    fn look_again(&mut self) {
        let known = self.known();
        for group in self.groups.entries.iter_mut().take(self.plan.early) {
            if let Step::Drafted(drafts) = &mut group.step {
                for pending in drafts {
                    pending.first = pending.draft.unknown(known);
                }
            }
        }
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
            let (after, owner) = (portion.after, portion.owner);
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
                self.waits += 1;
                self.groups.push(Placed {
                    place,
                    owner,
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
        let steps = self.groups.entries.iter().map(|group| &group.step);
        self.waits = steps
            .filter(|step| matches!(step, Step::Waiting(_)))
            .count();
        self.later = self.later.min(self.groups.end());
        self.skipped = self.skipped.filter(|skipped| *skipped < number);
    }

    /// Takes the output back, which has the first group up to `end` now, or
    /// not if that is malformed.
    pub(super) fn wrote(&mut self, mut out: End<'o>, end: Option<usize>) {
        // The bytes in drafts are written, too.
        for kept in mem::take(&mut self.drafts) {
            self.final_now(kept.draft);
        }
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
        self.look_again();
    }

    /// Goes on with the first groups that are in drafts, up to the first
    /// draft whose missing bytes are not all found. Returns whether more
    /// bytes are known now.
    fn go_on(&mut self) -> bool {
        let mut new = false;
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
                let mut draft = take(&mut self.spare, 0, false);
                draft.copy_from(from, &end.out[from - piece..end.written]);
                Arc::new(draft)
            } else if let Some(first) = drafts.front() {
                if first.left > 0 || first.busy > 0 {
                    return new;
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
            new = true;
            self.drafts.push_back(Kept {
                start: draft.start,
                end: draft.end,
                draft,
            });
        }
        new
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
        for draft in search.known {
            self.recycle(draft);
        }
        if self.go_on() {
            self.look_again();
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
        while let Some(kept) = self.drafts.pop_front_if(|kept| kept.end <= known) {
            self.final_now(kept.draft);
        }
    }

    /// Notes that all bytes of a draft are in the output.
    fn final_now(&mut self, draft: Arc<Draft>) {
        self.drafted -= usize::from(draft.last);
        self.recycle(draft);
    }

    /// Takes the memory of a draft if no thread uses it any more.
    pub(super) fn recycle(&mut self, draft: Arc<Draft>) {
        if let Some(mut draft) = Arc::into_inner(draft) {
            let mates = draft.take_mates();
            let owner = if self.plan.own_memory { draft.owner } else { 0 };
            self.spare[owner].push(draft);
            for draft in mates {
                self.recycle(draft);
            }
        }
    }

    /// The memory for a draft.
    pub(super) fn spare(&mut self, me: usize) -> Draft {
        let mut draft = take(&mut self.spare, me, self.plan.own_memory);
        draft.owner = me;
        draft
    }

    /// Takes the checksum back.
    pub(super) const fn hashed(&mut self, checksum: Checksum) {
        self.checksum = Some(checksum);
        self.hashing = false;
    }

    /// Takes the memory of a group that is copied.
    pub(super) fn copied(&mut self, group: Group<'_>, me: usize) {
        let me = if self.plan.own_memory { me } else { 0 };
        let count: usize = self.memories.iter().map(Vec::len).sum();
        if count < self.ahead() {
            self.memories[me].push(group.into_memory());
        }
    }
}

/// Takes memory that this thread had before, or any other.
fn take<T: Default>(pools: &mut [Vec<T>], me: usize, own: bool) -> T {
    let mine = if own { pools[me].pop() } else { None };
    let mut others = pools.iter_mut();
    mine.or_else(|| others.find_map(Vec::pop))
        .unwrap_or_default()
}
