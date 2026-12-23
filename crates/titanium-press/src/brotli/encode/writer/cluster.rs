//! Groups of similar histograms, which share prefix codes.

use alloc::vec::Vec;

use super::cost::{Stats, weigh};

/// Histograms of items. An item has some rows, each with the counts for a
/// prefix code of its own.
#[derive(Clone, Debug, Default)]
pub(super) struct Table {
    /// The number of symbols of each row.
    pub(super) width: usize,
    /// The rows of each item.
    pub(super) rows: usize,
    pub(super) counts: Vec<u32>,
    pub(super) stats: Vec<Stats>,
}

impl Table {
    /// Removes all items, and sets the size of the next ones.
    pub(super) fn reset(&mut self, width: usize, rows: usize) {
        (self.width, self.rows) = (width, rows);
        self.counts.clear();
        self.stats.clear();
    }

    /// The number of items.
    pub(super) const fn len(&self) -> usize {
        self.stats.len() / self.rows
    }

    /// The number of counts of an item.
    pub(super) const fn size(&self) -> usize {
        self.width * self.rows
    }

    /// Appends items without any counts.
    pub(super) fn push_empty(&mut self, items: usize) {
        self.counts
            .resize(self.counts.len() + items * self.size(), 0);
        self.stats
            .resize(self.stats.len() + items * self.rows, Stats::default());
    }

    pub(super) fn counts_of(&self, item: usize) -> &[u32] {
        &self.counts[item * self.size()..][..self.size()]
    }

    pub(super) fn stats_of(&self, item: usize) -> &[Stats] {
        &self.stats[item * self.rows..][..self.rows]
    }

    /// Counts again what the counts say.
    pub(super) fn update_stats(&mut self) {
        for (stats, counts) in self
            .stats
            .iter_mut()
            .zip(self.counts.chunks_exact(self.width))
        {
            *stats = Stats::of(counts.iter().copied());
        }
    }

    /// The bits of an item.
    fn cost(&self, item: usize) -> u64 {
        self.stats_of(item).iter().map(Stats::cost).sum()
    }

    /// The bits of two items that share their prefix codes.
    fn joined_cost(&self, a: usize, b: usize) -> u64 {
        let rows = |item| self.counts_of(item).chunks_exact(self.width);
        let mut cost = 0;
        for (row, (counts_a, counts_b)) in rows(a).zip(rows(b)).enumerate() {
            let (stats_a, stats_b) = (self.stats_of(a)[row], self.stats_of(b)[row]);
            if stats_a.total == 0 || stats_b.total == 0 {
                cost += stats_a.cost() + stats_b.cost();
                continue;
            }
            let mut joined = Stats {
                total: stats_a.total + stats_b.total,
                ..Stats::default()
            };
            for (&a, &b) in counts_a.iter().zip(counts_b) {
                let count = a + b;
                joined.most = joined.most.max(count);
                joined.used += u32::from(count != 0);
                joined.weights += weigh(count);
            }
            cost += joined.cost();
        }
        cost
    }

    /// Adds the counts of item `from` to those of item `to`.
    fn join(&mut self, to: usize, from: usize) {
        let size = self.size();
        for i in 0..size {
            self.counts[to * size + i] += self.counts[from * size + i];
        }
        for row in 0..self.rows {
            let counts = &self.counts[to * size + row * self.width..][..self.width];
            self.stats[to * self.rows + row] = Stats::of(counts.iter().copied());
        }
    }
}

/// Finds groups of items.
#[derive(Clone, Debug, Default)]
pub(super) struct Clusters {
    /// The cluster of each item: the number of one of its items, which has
    /// the counts of all of them.
    pub(super) names: Vec<u8>,
    /// The bits that joining two clusters saves, by the numbers of both.
    gains: Vec<i64>,
    /// The clusters that are left.
    pub(super) left: Vec<u8>,
}

impl Clusters {
    /// Leaves every item in a cluster of its own.
    pub(super) fn set_apart(&mut self, items: usize) {
        self.names.clear();
        self.names.extend((0..items).map(|item| item as u8));
        self.left.clone_from(&self.names);
    }

    /// Joins the items of `table`, at most 256, as long as that saves bits,
    /// or longer if there are more than `most` clusters. Each join saves
    /// `bonus` bits on top of what the prefix codes save.
    pub(super) fn run(&mut self, table: &mut Table, bonus: u64, most: usize) {
        let items = table.len();
        self.set_apart(items);
        self.gains.clear();
        self.gains.resize(items * items, i64::MIN);
        for a in 0..items {
            for b in a + 1..items {
                self.gains[a * items + b] = gain(table, a, b, bonus);
            }
        }
        while self.left.len() > 1 {
            let Some((best, a, b)) = self.best_pair(items) else {
                break;
            };
            if best <= 0 && self.left.len() <= most {
                break;
            }
            table.join(a, b);
            self.left.retain(|&cluster| usize::from(cluster) != b);
            for name in &mut self.names {
                if usize::from(*name) == b {
                    *name = a as u8;
                }
            }
            for &other in &self.left {
                let (low, high) = (a.min(other.into()), a.max(other.into()));
                if low != high {
                    self.gains[low * items + high] = gain(table, low, high, bonus);
                }
            }
        }
    }

    /// The two clusters that save most, the lower one first.
    fn best_pair(&self, items: usize) -> Option<(i64, usize, usize)> {
        let mut best = None;
        for (i, &a) in self.left.iter().enumerate() {
            let gains = &self.gains[usize::from(a) * items..][..items];
            for &b in &self.left[i + 1..] {
                let gain = gains[usize::from(b)];
                if best.is_none_or(|(most, _, _)| gain > most) {
                    best = Some((gain, usize::from(a), usize::from(b)));
                }
            }
        }
        best
    }
}

/// The bits that joining two items saves.
fn gain(table: &Table, a: usize, b: usize, bonus: u64) -> i64 {
    let apart = table.cost(a) + table.cost(b) + bonus;
    apart as i64 - table.joined_cost(a, b) as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brotli::encode::writer::cost::BIT;

    #[test]
    fn similar_items_get_the_same_name() {
        let mut table = Table::default();
        table.reset(4, 2);
        table.push_empty(5);
        let rows = [
            [900, 90, 9, 1],
            [9, 90, 900, 1],
            [890, 100, 9, 1],
            [9, 90, 890, 1],
            [0; 4],
        ];
        for (item, row) in rows.iter().enumerate() {
            for (symbol, &count) in row.iter().enumerate() {
                table.counts[item * 8 + symbol] = count;
                table.counts[item * 8 + 4 + symbol] = count / 2;
            }
        }
        table.update_stats();
        let mut clusters = Clusters::default();
        clusters.run(&mut table, BIT, 256);
        assert_eq!(
            clusters.names[..4],
            [clusters.names[0], 1, clusters.names[0], 1]
        );
        assert_eq!(clusters.left.len(), 2);
        assert_eq!(table.counts_of(1), [18, 180, 1790, 2, 8, 90, 895, 0]);
        clusters.run(&mut table, BIT, 1);
        assert_eq!(clusters.left.len(), 1);
    }
}
