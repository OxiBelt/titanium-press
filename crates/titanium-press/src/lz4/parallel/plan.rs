//! What each thread does next, and the windows between linked jobs.
//!
//! A job that needs nothing from the one before it can be decoded at any
//! time. A linked one needs the window before it: the last 64 KiB of the
//! output so far. That is known when the job before it is decoded, or
//! earlier: when the window before that one is known and a scout has made a
//! map of it ([`super::ahead`]).
//!
//! So a thread decodes the first job that is ready. If there is none, it
//! goes ahead of the others as a scout.
//!
//! The plan also keeps the output limit. If the tasks under way might exceed
//! it, the other threads wait until it is known what they make.

use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::mem;

use super::ahead::{Map, WINDOW};
use super::decode::{Done, Piece};
use super::scan::Job;
use crate::deflate::{HistoryPolicy, Window, WindowTransfer};
use crate::lz4::block::MAX_DISTANCE;

/// What is before a linked job.
pub(super) struct Before {
    /// 64 KiB.
    pub(super) window: Window,
    /// So many of them are of the same frame.
    pub(super) reach: usize,
}

impl Before {
    /// `bytes` are 64 KiB.
    pub(super) fn new(bytes: &[u8], reach: usize) -> Self {
        let mut window = Window::new(WINDOW, HistoryPolicy::Eager, WindowTransfer::Compact);
        window.update(bytes);
        Self { window, reach }
    }

    /// What is before the next job if this one gives `output`.
    pub(super) fn after(before: Option<&Self>, output: &[u8]) -> Self {
        let reach = before.map_or(0, |before| before.reach);
        let reach = (reach + output.len()).min(MAX_DISTANCE);
        if output.len() >= WINDOW {
            return Self::new(output, reach);
        }
        let mut next = match before {
            Some(before) => Self::new(&before.bytes(), reach),
            None => Self::new(&[0; WINDOW], reach),
        };
        next.window.update(output);
        next
    }

    /// The same by the map of this one.
    pub(super) fn mapped(&self, map: &Map) -> Self {
        let reach = (self.reach + map.output).min(MAX_DISTANCE);
        Self::new(&map.apply(self.bytes()), reach)
    }

    fn bytes(&self) -> Vec<u8> {
        let mut bytes = vec![0; WINDOW];
        self.window.copy_back(WINDOW, &mut bytes);
        bytes
    }
}

/// Something to do for a thread.
pub(super) enum Task<'a> {
    Decode(Work<'a>),
    /// To go ahead over the job with this number.
    Scout(usize, &'a Job),
}

/// A job to decode.
pub(super) struct Work<'a> {
    pub(super) number: usize,
    pub(super) job: &'a Job,
    /// It does not make more than this many bytes of output.
    pub(super) most: usize,
    pub(super) place: Option<Piece<'a>>,
    /// `None` if it is not linked.
    pub(super) before: Option<Arc<Before>>,
    pub(super) rest: Option<Box<Rest<'a>>>,
}

/// The rest of a job, which the scout has decoded.
pub(super) struct Rest<'a> {
    /// Where it starts in the input.
    pub(super) start: usize,
    /// The length of the output before it.
    pub(super) before: usize,
    pub(super) done: Done<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Not looked at yet.
    Open,
    /// A scout goes over it.
    Scouted,
    /// Waits for the window before it.
    Waiting,
    /// Decoded, or a thread is at it.
    Taken,
}

/// A job and what is known about it.
struct Slot<'a> {
    job: &'a Job,
    place: Option<Piece<'a>>,
    state: State,
    before: Option<Arc<Before>>,
    map: Option<Map>,
    rest: Option<Box<Rest<'a>>>,
}

/// The jobs in their order.
pub(super) struct Plan<'a> {
    slots: Vec<Slot<'a>>,
    /// The first open job.
    next: usize,
    /// The waiting jobs with a known window.
    ready: BTreeSet<usize>,
    /// The tasks under way that can make a job ready.
    pending: usize,
    /// The maps in the slots, and how many there may be.
    maps: usize,
    most_maps: usize,
    /// The output of the tasks that are over, the most that the ones under
    /// way can add to it, and the output limit.
    made: u64,
    under_way: u64,
    limit: u64,
}

impl<'a> Plan<'a> {
    /// The jobs whose places are known get them in the `output` as far as it
    /// goes. The scouts go no further than `most_maps` maps ahead.
    pub(super) fn new(
        jobs: impl Iterator<Item = &'a Job>,
        output: &'a mut [u8],
        most_maps: usize,
        limit: usize,
    ) -> Self {
        let (mut at, mut rest) = (0, output);
        let slot = |job: &'a Job| {
            // The place at the end of the output may be too short.
            let len = if job.placed {
                job.room.min(rest.len())
            } else {
                0
            };
            let (place, later) = mem::take(&mut rest).split_at_mut(len);
            rest = later;
            let place = (len > 0).then_some(Piece::Place(at, place));
            at += len;
            Slot {
                job,
                place,
                state: State::Open,
                before: None,
                map: None,
                rest: None,
            }
        };
        Self {
            slots: jobs.map(slot).collect(),
            next: 0,
            ready: BTreeSet::new(),
            pending: 0,
            maps: 0,
            most_maps,
            made: 0,
            under_way: 0,
            limit: limit as u64,
        }
    }

    /// The next task, if there is one at the moment.
    pub(super) fn take(&mut self) -> Option<Task<'a>> {
        if self.is_full() {
            return None;
        }
        if let Some(number) = self.ready.pop_first() {
            return Some(self.decode(number));
        }
        loop {
            let number = self.next;
            let leads = self.leads(number);
            let slot = self.slots.get_mut(number)?;
            if !slot.job.linked || slot.before.is_some() {
                self.next += 1;
                return Some(self.decode(number));
            }
            if leads && self.maps >= self.most_maps {
                return None;
            }
            self.next += 1;
            if leads {
                slot.state = State::Scouted;
                self.pending += 1;
                self.under_way += slot.job.most as u64;
                return Some(Task::Scout(number, slot.job));
            }
            // Nothing needs the window after it.
            slot.state = State::Waiting;
        }
    }

    fn decode(&mut self, number: usize) -> Task<'a> {
        let leads = self.leads(number);
        self.pending += usize::from(leads);
        // The window is needed as long as the next one is not known.
        let keep = leads && self.wants(number + 1);
        let slot = &mut self.slots[number];
        slot.state = State::Taken;
        let most = slot.rest.as_ref().map_or(slot.job.most, |rest| rest.before);
        self.under_way += most as u64;
        Task::Decode(Work {
            number,
            job: slot.job,
            most,
            place: slot.place.take(),
            before: if keep {
                slot.before.clone()
            } else {
                slot.before.take()
            },
            rest: slot.rest.take(),
        })
    }

    /// Whether the job after this one is linked to it.
    pub(super) fn leads(&self, number: usize) -> bool {
        self.slots
            .get(number + 1)
            .is_some_and(|slot| slot.job.linked)
    }

    /// Whether a linked job still needs the window before it.
    pub(super) fn wants(&self, number: usize) -> bool {
        let slot = &self.slots[number];
        slot.before.is_none() && slot.state != State::Taken
    }

    /// Takes note of the window before a linked job.
    pub(super) fn know(&mut self, number: usize, before: Before) {
        if !self.wants(number) {
            return;
        }
        let slot = &mut self.slots[number];
        slot.before = Some(Arc::new(before));
        if slot.state == State::Waiting {
            self.ready.insert(number);
        }
        let last = &mut self.slots[number - 1];
        if last.state == State::Taken {
            last.before = None;
        }
        self.maps -= usize::from(last.map.take().is_some());
    }

    /// The window before a job and the map of it, if both are known and the
    /// next window is not.
    pub(super) fn step(&mut self, number: usize) -> Option<(Arc<Before>, Map)> {
        if !self.leads(number) || !self.wants(number + 1) {
            return None;
        }
        let slot = &mut self.slots[number];
        let before = slot.before.clone()?;
        let map = slot.map.take()?;
        self.maps -= 1;
        Some((before, map))
    }

    /// Takes note of the map of a job, if it is still of use.
    pub(super) fn keep_map(&mut self, number: usize, map: Map) {
        if self.wants(number + 1) {
            self.slots[number].map = Some(map);
            self.maps += 1;
        }
    }

    /// The place for the rest of a job after `before` bytes of its output.
    pub(super) fn split_place(&mut self, number: usize, before: usize) -> Option<Piece<'a>> {
        let slot = &mut self.slots[number];
        let Some(Piece::Place(at, bytes)) = slot.place.take() else {
            return None;
        };
        let (first, rest) = bytes.split_at_mut_checked(before)?;
        slot.place = Some(Piece::Place(at, first));
        Some(Piece::Place(at + before, rest))
    }

    /// The scout is back from a job, maybe with the rest of it.
    pub(super) fn scouted(&mut self, number: usize, rest: Option<Box<Rest<'a>>>) {
        let slot = &mut self.slots[number];
        slot.rest = rest;
        slot.state = State::Waiting;
        if slot.before.is_some() {
            self.ready.insert(number);
        }
    }

    /// A task with a job is over, which was to make `most` bytes of output
    /// and made `len`. All that follows from it is known.
    pub(super) fn end(&mut self, number: usize, most: usize, len: usize) {
        self.pending -= usize::from(self.leads(number));
        self.under_way -= most as u64;
        self.made += len as u64;
    }

    /// Whether the tasks under way may exceed the output limit. One more
    /// would take memory for output that may not be needed.
    fn is_full(&self) -> bool {
        self.made + self.under_way > self.limit
    }

    /// Whether the tasks that are over exceed the output limit. The front
    /// does what is still missing up to there.
    pub(super) fn is_over(&self) -> bool {
        self.made > self.limit
    }

    /// Whether there can be another task once one of those under way ends.
    pub(super) fn goes_on(&self) -> bool {
        !self.is_over() && (self.pending > 0 || self.under_way > 0 && self.is_full())
    }
}
