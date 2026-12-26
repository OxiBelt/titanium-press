//! Trees that several threads grow together, for the levels whose trees go
//! on through a whole frame.
//!
//! The trees of a segment need those that the segment before left. But they
//! are divided into parts that have nothing to do with each other, so the
//! next segment can start in the parts that are done with this one. And the
//! parser of a segment needs the matches in it and nothing else from the
//! segments before.
//!
//! So each thread takes the next segment, and before it can parse that, it
//! waits for the matches there. Meanwhile it does what is left to do for
//! them, the oldest segment first, together with all other threads that
//! wait.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::mem;
use std::sync::{Condvar, Mutex};
use std::thread;

use super::forest::{TEXT, epoch};
use crate::deflate::parallel::lock;
use crate::trees::{Input, Layout, Limits, Lists, Order, Tree};

/// A segment of a frame, for the trees.
#[derive(Clone, Copy, Debug)]
pub(super) struct Spot<'a> {
    pub(super) frame: &'a [u8],
    /// Where it starts and ends in the frame.
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) limits: Limits,
    pub(super) layout: Layout,
}

impl<'a> Spot<'a> {
    /// The offset in the frame of position 0.
    fn epoch(&self) -> usize {
        epoch(self.start as u64, self.limits.window) as usize
    }

    fn input(&self) -> Input<'a> {
        let epoch = self.epoch();
        let end = self.frame.len().min(self.end + TEXT);
        Input {
            data: &self.frame[epoch..end],
            base: 0,
            limits: self.limits,
            layout: self.layout,
            report: (self.start - epoch) as u32,
            unfinished: u32::MAX,
            tail: 0,
        }
    }
}

/// A segment whose matches are not all found, or not all taken.
#[derive(Default)]
struct Open {
    /// Its sorted positions, for the parts.
    order: Option<Arc<Order>>,
    /// The lists of the parts that are done, and the number of the others.
    lists: Lists,
    missing: usize,
    /// The parts whose trees have the segment before.
    ready: Vec<usize>,
    taken: bool,
}

/// The trees of a part and the segment that they get next, unless a thread
/// has them.
struct Part {
    next: usize,
    tree: Option<Tree>,
}

struct State {
    /// The open segments, of which the first one has this number.
    first: usize,
    open: VecDeque<Open>,
    parts: Vec<Part>,
    /// The number after that of the last segment that a thread waits for.
    wanted: usize,
    /// Memory to use again.
    spare: Vec<Lists>,
    failed: bool,
}

enum Task {
    /// Sort the positions of the segment with this number.
    Sort(usize, Lists),
    /// Add those of a part to its trees, and find their matches.
    Insert {
        number: usize,
        part: usize,
        tree: Tree,
        order: Arc<Order>,
        list: Vec<u32>,
    },
}

/// The trees for the segments that `spot` gives, by their numbers.
pub(super) struct Grove<S> {
    spot: S,
    state: Mutex<State>,
    /// Wakes a thread that waits for a task or for its segment.
    wake: Condvar,
}

/// Lets the other threads go if one panics, since they may wait for it.
struct Alarm<'g, S>(&'g Grove<S>);

impl<S> Drop for Alarm<'_, S> {
    fn drop(&mut self) {
        if thread::panicking() {
            lock(&self.0.state).failed = true;
            self.0.wake.notify_all();
        }
    }
}

impl<'a, S: Fn(usize) -> Spot<'a>> Grove<S> {
    /// Trees with so many parts. All segments must have as many.
    pub(super) fn new(parts: usize, spot: S) -> Self {
        let part = |_| Part {
            next: 0,
            tree: Some(Tree::default()),
        };
        Self {
            spot,
            state: Mutex::new(State {
                first: 0,
                open: VecDeque::new(),
                parts: (0..parts).map(part).collect(),
                wanted: 0,
                spare: Vec::new(),
                failed: false,
            }),
            wake: Condvar::new(),
        }
    }

    /// The matches in the segment with this number. A thread has to ask for
    /// each one once, and for a lower number first if both are for the same
    /// thread.
    pub(super) fn lists(&self, number: usize) -> Lists {
        let _alarm = Alarm(self);
        let mut state = lock(&self.state);
        state.wanted = state.wanted.max(number + 1);
        loop {
            if let Some(lists) = state.finished(number) {
                return lists;
            }
            if state.failed {
                return Lists::default();
            }
            if let Some(task) = state.take() {
                drop(state);
                let done = self.run(task);
                state = lock(&self.state);
                self.commit(&mut state, done);
            } else {
                state = self
                    .wake
                    .wait(state)
                    .unwrap_or_else(|error| error.into_inner());
            }
        }
    }

    /// Takes lists back that are not needed anymore.
    pub(super) fn recycle(&self, lists: Lists) {
        lock(&self.state).spare.push(lists);
    }

    /// Does a task, without the lock, and returns it with its result.
    fn run(&self, task: Task) -> Task {
        match task {
            Task::Sort(number, mut lists) => {
                let spot = (self.spot)(number);
                let input = spot.input();
                let end = input.report + (spot.end - spot.start) as u32;
                lists.start(input.layout, input, input.report, end);
                Task::Sort(number, lists)
            }
            Task::Insert {
                number,
                part,
                mut tree,
                order,
                mut list,
            } => {
                let spot = (self.spot)(number);
                if spot.start == 0 {
                    tree.reset(spot.layout);
                } else {
                    let before = (self.spot)(number - 1).epoch();
                    let by = spot.epoch() - before;
                    if by > 0 {
                        let position = (spot.start - before) as u32;
                        tree.rebase(position, spot.limits.window, by as u32);
                    }
                }
                tree.insert::<TEXT, 2>(spot.input(), order.positions(part), &mut list);
                Task::Insert {
                    number,
                    part,
                    tree,
                    order,
                    list,
                }
            }
        }
    }

    /// Takes note of what a task has done.
    fn commit(&self, state: &mut State, task: Task) {
        match task {
            Task::Sort(number, mut lists) => {
                let parts = state.parts.iter().enumerate();
                let ready = parts.filter(|(_, part)| part.next == number && part.tree.is_some());
                let ready = ready.map(|(part, _)| part).collect();
                if let Some(open) = state.segment(number) {
                    open.order = Some(Arc::new(mem::take(&mut lists.order)));
                    open.lists = lists;
                    open.ready = ready;
                }
                self.wake.notify_all();
            }
            Task::Insert {
                number,
                part,
                tree,
                order,
                list,
            } => {
                state.parts[part] = Part {
                    next: number + 1,
                    tree: Some(tree),
                };
                if let Some(next) = state.segment(number + 1)
                    && next.order.is_some()
                {
                    next.ready.push(part);
                    self.wake.notify_one();
                }
                drop(order);
                if let Some(open) = state.segment(number) {
                    open.lists.parts[part] = list;
                    open.missing -= 1;
                    if open.missing == 0 {
                        // The other tasks have let go of it.
                        let order = open.order.take().map(Arc::unwrap_or_clone);
                        open.lists.order = order.unwrap_or_default();
                        self.wake.notify_all();
                    }
                }
            }
        }
    }
}

impl State {
    /// The open segment with this number.
    fn segment(&mut self, number: usize) -> Option<&mut Open> {
        self.open.get_mut(number.checked_sub(self.first)?)
    }

    /// The matches of a segment, if they are all there.
    fn finished(&mut self, number: usize) -> Option<Lists> {
        let open = self.segment(number)?;
        if open.missing > 0 || open.taken {
            return None;
        }
        let lists = mem::take(&mut open.lists);
        open.taken = true;
        while self.open.front().is_some_and(|open| open.taken) {
            self.open.pop_front();
            self.first += 1;
        }
        Some(lists)
    }

    /// What a thread should do next, if there is something.
    fn take(&mut self) -> Option<Task> {
        for (number, open) in (self.first..).zip(&mut self.open) {
            if let Some(part) = open.ready.pop()
                && let Some(order) = &open.order
                && let Some(tree) = self.parts[part].tree.take()
            {
                return Some(Task::Insert {
                    number,
                    part,
                    tree,
                    order: Arc::clone(order),
                    list: mem::take(&mut open.lists.parts[part]),
                });
            }
        }
        let next = self.first + self.open.len();
        if next >= self.wanted {
            return None;
        }
        self.open.push_back(Open {
            missing: self.parts.len(),
            ..Open::default()
        });
        Some(Task::Sort(next, self.spare.pop().unwrap_or_default()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trees::Reader;
    use crate::trees::tests::sample;

    const SEGMENT: usize = 7000;

    /// The segments of `data` in frames of 60,000 bytes.
    fn spot(data: &[u8], parts: Layout, number: usize) -> Spot<'_> {
        let frame = data.chunks(60_000).nth(number / 9).unwrap_or_default();
        let start = number % 9 * SEGMENT;
        Spot {
            frame,
            start,
            end: frame.len().min(start + SEGMENT),
            limits: Limits {
                window: 5000,
                depth: 6,
                nice: 100,
            },
            layout: Layout::new(1 << 12).with_parts_of(parts),
        }
    }

    /// The matches at all positions of a segment.
    fn read(lists: &Lists, spot: &Spot<'_>) -> Vec<Vec<u32>> {
        let input = spot.input();
        let mut reader = Reader::new(lists, false);
        let end = input.report + (spot.end - spot.start) as u32;
        let positions = input.report..end;
        positions.map(|at| reader.matches(at).to_vec()).collect()
    }

    /// The tasks of `threads` threads, done and noted in an order that `seed`
    /// gives. Returns the matches in all segments.
    fn run(data: &[u8], threads: usize, parts: Layout, mut seed: u64) -> Vec<Vec<Vec<u32>>> {
        let count = 9 + (data.len() - 60_000).div_ceil(SEGMENT);
        let grove = Grove::new(parts.parts(), |number| spot(data, parts, number));
        let mut state = lock(&grove.state);
        let mut results = alloc::vec![Vec::new(); count];
        // The segment that a thread waits for, and the task that it does.
        let mut waiting: Vec<(usize, Option<Task>)> = (0..threads).map(|n| (n, None)).collect();
        let mut next = threads;
        let mut idle = 0;
        state.wanted = threads.min(count);
        while !waiting.is_empty() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let thread = (seed >> 20) as usize % waiting.len();
            let (number, task) = &mut waiting[thread];
            idle += 1;
            if let Some(task) = task.take() {
                grove.commit(&mut state, task);
            } else if *number >= count {
                waiting.swap_remove(thread);
            } else if let Some(lists) = state.finished(*number) {
                results[*number] = read(&lists, &spot(data, parts, *number));
                state.spare.push(lists);
                *number = next;
                next += 1;
                state.wanted = next.min(count);
            } else if let Some(new) = state.take() {
                *task = Some(grove.run(new));
            } else {
                assert!(idle < 200 * threads, "all threads wait");
                continue;
            }
            idle = 0;
        }
        assert!(state.open.is_empty() && state.first == count);
        results
    }

    #[test]
    fn steps_in_any_order() {
        let data = sample(100_000, 3);
        let one = Layout::new(1);
        let expected = run(&data, 1, one, 1);
        assert_eq!(expected.len(), 15);
        let matches: usize = expected.iter().flatten().map(Vec::len).sum();
        assert!(matches > 200_000, "{matches}");
        for (threads, seed) in [(1, 2), (2, 3), (3, 4), (5, 5), (5, 6), (20, 7)] {
            let parts = one.for_threads(threads);
            assert!(
                run(&data, threads, parts, seed) == expected,
                "{threads} {seed}"
            );
        }
    }

    #[test]
    fn a_panic_lets_the_others_go() {
        let data = sample(100_000, 3);
        let parts = Layout::new(1).for_threads(2);
        let grove = Grove::new(parts.parts(), |number| {
            assert!(number < 2, "no segment");
            spot(&data, parts, number)
        });
        thread::scope(|scope| {
            let grove = &grove;
            let others = [1, 2].map(|number| scope.spawn(move || grove.lists(number)));
            let failed = others.map(|other| other.join().is_err());
            assert!(failed.contains(&true));
        });
        assert!(lock(&grove.state).failed);
    }
}
