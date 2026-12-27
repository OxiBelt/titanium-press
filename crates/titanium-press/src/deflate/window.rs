//! The history window of the streaming decoder: a ring of the most recent
//! output, kept apart from the output the caller receives.
//!
//! The window keeps four quantities apart: the ceiling (the most history a
//! match may reach), the physical capacity of the ring, the occupied
//! count (live history bytes) and the cursor (the next cell to write).
//! Its capacity grows with the useful demand `min(total output, ceiling)`
//! along the schedule of a [`HistoryPolicy`]; growth materializes one new
//! ring holding the live history in order.

use alloc::vec;
use alloc::vec::Vec;

use super::{HistoryPolicy, WindowTransfer};

/// The history ring of a streaming decoder.
#[derive(Clone, Debug)]
pub(crate) struct Window {
    /// The cells; their number is the physical capacity.
    cells: Vec<u8>,
    /// The cell the next byte goes to (0 for an empty ring).
    cursor: usize,
    /// Live history bytes, at most the capacity; they end before the
    /// cursor.
    len: usize,
    /// The most history a match may reach.
    ceiling: usize,
    history: HistoryPolicy,
    transfer: WindowTransfer,
}

impl Window {
    #[cfg(feature = "tokio")]
    pub(crate) fn recycle(self) -> Vec<u8> {
        self.cells
    }

    // The only caller recycles another Brotli ring. No cell is live until
    // written by this stream. The first update sets its actual ceiling.
    #[cfg(feature = "tokio")]
    pub(crate) fn reuse(&mut self, cells: Vec<u8>) {
        self.cells = cells;
        self.len = 0;
        self.cursor = 0;
    }

    /// The window of a decoder that has all its history in its output.
    #[cfg(feature = "std")]
    pub(super) const EMPTY: Self = Self::new(0, HistoryPolicy::Eager, WindowTransfer::Compact);

    /// An empty window without cells.
    pub(crate) const fn new(
        ceiling: usize,
        history: HistoryPolicy,
        transfer: WindowTransfer,
    ) -> Self {
        Self {
            cells: Vec::new(),
            cursor: 0,
            len: 0,
            ceiling,
            history,
            transfer,
        }
    }

    /// Live history bytes.
    #[inline]
    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    /// The physical capacity.
    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.cells.len()
    }

    /// Forgets the history and sets a new ceiling; keeps the cells when
    /// they do not exceed it.
    pub(crate) fn clear(&mut self, ceiling: usize) {
        if self.cells.len() > ceiling {
            self.cells = Vec::new();
        }
        self.ceiling = ceiling;
        self.cursor = 0;
        self.len = 0;
    }

    /// Copies history into `dst`, starting `back` bytes before its end
    /// (`dst.len() <= back <= self.len()`).
    pub(crate) fn copy_back(&self, back: usize, dst: &mut [u8]) {
        let cap = self.cells.len();
        let start = self.start(back);
        let first = dst.len().min(cap - start);
        let (head, tail) = dst.split_at_mut(first);
        head.copy_from_slice(&self.cells[start..start + first]);
        tail.copy_from_slice(&self.cells[..tail.len()]);
    }

    /// The cell `back` bytes before the end of the history
    /// (`0 < back <= self.len()`).
    #[inline]
    fn start(&self, back: usize) -> usize {
        // The cursor is below the capacity, so one wrap at most.
        if back <= self.cursor {
            self.cursor - back
        } else {
            self.cursor + self.cells.len() - back
        }
    }

    /// The history from `back` bytes before its end on, as far as it is
    /// contiguous in the ring (`0 < back <= self.len()`), followed by
    /// older history of the same stream when the ring is full. A ring
    /// that is not full ends at the cursor: the cells past it hold no
    /// history of this stream (those kept by [`Window::clear`] hold an
    /// earlier stream's), and a copy that reads ahead must not expose
    /// them.
    #[inline]
    pub(crate) fn cells_back(&self, back: usize) -> &[u8] {
        let start = self.start(back);
        let end = if start <= self.cursor && self.len < self.cells.len() {
            self.cursor
        } else {
            self.cells.len()
        };
        &self.cells[start..end]
    }

    /// Appends a batch of output to the history.
    pub(crate) fn update(&mut self, data: &[u8]) {
        let n = data.len();
        if n == 0 || self.ceiling == 0 {
            return;
        }
        let demand = self.len.saturating_add(n).min(self.ceiling);
        if demand > self.cells.len() {
            self.grow(demand, data);
            return;
        }
        let w = self.cells.len();
        match self.transfer {
            WindowTransfer::Compact if n >= w => {
                // Only the last w bytes survive. Skipping the first n - w
                // bytes advances the cursor by (n - w) mod w; writing w
                // bytes from there brings it back to the same cell.
                let start = (self.cursor + (n - w) % w) % w;
                let (a, b) = self.cells.split_at_mut(start);
                let tail = &data[n - w..];
                b.copy_from_slice(&tail[..w - start]);
                a.copy_from_slice(&tail[w - start..]);
                self.cursor = start;
            }
            _ => {
                for chunk in data.chunks(w) {
                    self.put(chunk);
                }
            }
        }
        self.len = (self.len + n).min(w);
    }

    /// Writes at most a capacity's worth of bytes at the cursor.
    fn put(&mut self, chunk: &[u8]) {
        let w = self.cells.len();
        let first = chunk.len().min(w - self.cursor);
        self.cells[self.cursor..self.cursor + first].copy_from_slice(&chunk[..first]);
        let rest = &chunk[first..];
        self.cells[..rest.len()].copy_from_slice(rest);
        self.cursor = (self.cursor + chunk.len()) % w;
    }

    /// Replaces the cells with a ring of the scheduled capacity for
    /// `demand`, holding the last `demand` bytes of history then `data`.
    fn grow(&mut self, demand: usize, data: &[u8]) {
        let cap = capacity_for(self.history, self.ceiling, demand);
        let mut cells = vec![0u8; cap];
        let from_data = data.len().min(demand);
        let from_history = demand - from_data;
        if from_history > 0 {
            self.copy_back(from_history, &mut cells[..from_history]);
        }
        cells[from_history..demand].copy_from_slice(&data[data.len() - from_data..]);
        self.cells = cells;
        self.len = demand;
        self.cursor = demand % cap;
    }

    /// Makes `dict` the history, as a zlib preset dictionary.
    pub(crate) fn preset(&mut self, dict: &[u8]) {
        let keep = dict.len().min(self.ceiling);
        self.update(&dict[dict.len() - keep..]);
    }
}

/// The smallest capacity of the schedule of `policy` for `ceiling` that
/// holds `demand` bytes (`0 < demand <= ceiling`).
pub(crate) fn capacity_for(policy: HistoryPolicy, ceiling: usize, demand: usize) -> usize {
    match policy {
        HistoryPolicy::Eager => ceiling,
        HistoryPolicy::Powers => demand.next_power_of_two().min(ceiling),
        HistoryPolicy::Minimax => {
            // 0, then x -> min(v, 2(x + 1)): 2, 6, 14, 30, ...
            let mut x = 0usize;
            while x < demand {
                x = ceiling.min(x.saturating_add(1).saturating_mul(2));
            }
            x
        }
        HistoryPolicy::Terminal => {
            // From v, repeatedly floor((v - 1) / 2): the reversed positive
            // terms are 1, 3, 7, ... for a power-of-two v.
            let mut x = ceiling;
            while x > 0 {
                let below = (x - 1) / 2;
                if below < demand {
                    break;
                }
                x = below;
            }
            x
        }
    }
}

/// The whole schedule of a policy for a ceiling, in ascending order.
#[cfg(test)]
pub(crate) fn schedule(policy: HistoryPolicy, ceiling: usize) -> Vec<usize> {
    let mut plan = Vec::new();
    let mut demand = 1;
    while demand <= ceiling {
        let cap = capacity_for(policy, ceiling, demand);
        plan.push(cap);
        demand = cap + 1;
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_HISTORY: [HistoryPolicy; 4] = [
        HistoryPolicy::Eager,
        HistoryPolicy::Powers,
        HistoryPolicy::Minimax,
        HistoryPolicy::Terminal,
    ];

    #[test]
    fn schedules_match_the_lean_plans() {
        assert_eq!(schedule(HistoryPolicy::Eager, 32768), vec![32768]);
        let powers: Vec<usize> = (0..=15).map(|i| 1 << i).collect();
        assert_eq!(schedule(HistoryPolicy::Powers, 32768), powers);
        assert_eq!(
            schedule(HistoryPolicy::Powers, 100),
            vec![1, 2, 4, 8, 16, 32, 64, 100]
        );
        let minimax: Vec<usize> = (1..=14).map(|i| (1 << (i + 1)) - 2).collect();
        let mut expected = minimax.clone();
        expected.push(32768);
        assert_eq!(schedule(HistoryPolicy::Minimax, 32768), expected);
        let mut terminal: Vec<usize> = (1..=14).map(|i| (1 << i) - 1).collect();
        terminal.push(32768);
        assert_eq!(schedule(HistoryPolicy::Terminal, 32768), terminal);
        assert_eq!(schedule(HistoryPolicy::Terminal, 10), vec![1, 4, 10]);
        assert_eq!(schedule(HistoryPolicy::Minimax, 10), vec![2, 6, 10]);
        // Depth bound of the Lean strategies: floor(log2 v) + 2 entries.
        for v in 1..2000usize {
            for p in ALL_HISTORY {
                let plan = schedule(p, v);
                assert!(plan.len() <= v.ilog2() as usize + 2, "{p:?} {v}");
                assert_eq!(plan.last(), Some(&v));
            }
        }
    }

    fn ring(cap: usize, transfer: WindowTransfer) -> Window {
        let mut w = Window::new(cap, HistoryPolicy::Eager, transfer);
        w.cells = vec![0; cap];
        w
    }

    /// The Lean counterexample: a fresh two-cell ring offered 10, 11, 12.
    /// Full replay ends at cursor 1; dropping the prefix without moving
    /// the cursor would leave the cells rotated at cursor 0.
    #[test]
    fn compact_transfer_advances_the_cursor() {
        let mut full = ring(2, WindowTransfer::Every);
        full.update(&[10, 11, 12]);
        assert_eq!((full.cells.as_slice(), full.cursor), (&[12, 11][..], 1));
        for start in 0..2 {
            let mut every = ring(2, WindowTransfer::Every);
            let mut compact = ring(2, WindowTransfer::Compact);
            every.cursor = start;
            compact.cursor = start;
            every.update(&[10, 11, 12]);
            compact.update(&[10, 11, 12]);
            assert_eq!(every.cells, compact.cells);
            assert_eq!((every.cursor, every.len), (compact.cursor, compact.len));
            // A subsequent update agrees too.
            every.update(&[13]);
            compact.update(&[13]);
            assert_eq!(every.cells, compact.cells);
            assert_eq!(every.cursor, compact.cursor);
        }
    }

    fn history(w: &Window) -> Vec<u8> {
        let mut out = vec![0; w.len()];
        if w.len() > 0 {
            w.copy_back(w.len(), &mut out);
        }
        out
    }

    #[test]
    fn every_policy_and_transfer_keeps_the_same_history() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i * 7 + i / 13) as u8).collect();
        for ceiling in [1, 2, 3, 7, 64, 100, 1024] {
            for cuts in [1, 2, 3, 5, 63, 64, 65, 999, 5000] {
                let mut reference: Option<Vec<Vec<u8>>> = None;
                for p in ALL_HISTORY {
                    for t in [WindowTransfer::Compact, WindowTransfer::Every] {
                        let mut w = Window::new(ceiling, p, t);
                        let mut seen = Vec::new();
                        let mut total = 0;
                        for chunk in data.chunks(cuts) {
                            w.update(chunk);
                            total += chunk.len();
                            let h = history(&w);
                            assert_eq!(h.len(), total.min(ceiling));
                            assert_eq!(h, data[total - h.len()..total]);
                            assert!(w.capacity() <= ceiling);
                            seen.push(h);
                        }
                        match &reference {
                            None => reference = Some(seen),
                            Some(r) => assert_eq!(r, &seen),
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn growth_follows_the_schedule() {
        for p in ALL_HISTORY {
            let mut w = Window::new(32768, p, WindowTransfer::Compact);
            let mut caps = Vec::new();
            for _ in 0..40000 {
                w.update(&[1]);
                if caps.last() != Some(&w.capacity()) {
                    caps.push(w.capacity());
                }
            }
            assert_eq!(caps, schedule(p, 32768), "{p:?}");
        }
    }

    #[test]
    fn preset_keeps_the_dictionary_tail() {
        let mut w = Window::new(4, HistoryPolicy::Powers, WindowTransfer::Compact);
        w.preset(b"abcdefg");
        assert_eq!(history(&w), b"defg");
        w.clear(8);
        assert_eq!(w.len(), 0);
        w.preset(b"xy");
        assert_eq!(history(&w), b"xy");
    }
}
