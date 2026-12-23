//! Groups of similar histograms, which share prefix codes.

use alloc::vec::Vec;

use super::cost::{Stats, weigh};
use super::greedy::Input;
use super::split::Split;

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

    /// Counts the symbols of each type of blocks as an item.
    pub(super) fn count(&mut self, input: Input<'_>, split: &Split) {
        self.reset(input.width, input.rows);
        self.push_empty(split.type_count);
        let size = self.size();
        let mut rest = input.symbols;
        for (&kind, &length) in split.types.iter().zip(&split.lengths) {
            let (block, behind) = rest.split_at(length as usize);
            rest = behind;
            let counts = &mut self.counts[usize::from(kind) * size..][..size];
            for &symbol in block {
                counts[usize::from(symbol)] += 1;
            }
        }
        self.update_stats();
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

    /// Removes the symbols that do not occur in any item, so that all rows
    /// get shorter.
    pub(super) fn remove_unused(&mut self) {
        let width = self.width;
        let mut occurs = alloc::vec![0; width];
        for row in self.counts.chunks_exact(width) {
            for (occurs, &count) in occurs.iter_mut().zip(row) {
                *occurs |= count;
            }
        }
        let used: Vec<usize> = (0..width).filter(|&symbol| occurs[symbol] != 0).collect();
        // A row moves to the front, in place.
        let mut kept = 0;
        for row in 0..self.stats.len() {
            for &symbol in &used {
                self.counts[kept] = self.counts[row * width + symbol];
                kept += 1;
            }
        }
        self.counts.truncate(kept);
        self.width = used.len();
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

/// Items are first joined among so many that follow each other.
const BATCH: usize = 64;
/// The most items that are all compared with each other.
const MOST_COMPARED: usize = 256;

/// Finds groups of items.
#[derive(Clone, Debug, Default)]
pub(super) struct Clusters {
    /// The cluster of each item: the number of one of its items, which has
    /// the counts of all of them.
    pub(super) names: Vec<u16>,
    /// The clusters that are left.
    pub(super) left: Vec<u16>,
    /// The bits that joining two clusters saves, by their places.
    gains: Vec<i64>,
}

impl Clusters {
    /// Leaves every item in a cluster of its own.
    pub(super) fn set_apart(&mut self, items: usize) {
        self.names.clear();
        self.names.extend((0..items).map(|item| item as u16));
        self.left.clone_from(&self.names);
    }

    /// Joins the items of `table` as long as that saves bits, or longer if
    /// there are more than `most` clusters, at most 256. Each join saves
    /// `bonus` bits on top of what the prefix codes save.
    ///
    /// Items without any counts have no cluster in `left`.
    pub(super) fn run(&mut self, table: &mut Table, bonus: u64, most: usize) {
        self.set_apart(table.len());
        self.left.retain(|&item| table.cost(item.into()) != 0);
        while self.left.len() > MOST_COMPARED {
            // Each batch may keep its share of what can be compared.
            let share = (BATCH * MOST_COMPARED / self.left.len()).max(1);
            let mut left = core::mem::take(&mut self.left);
            let mut kept = 0;
            for start in (0..left.len()).step_by(BATCH) {
                let mut batch = left[start..].iter().copied().take(BATCH).collect();
                self.join(table, &mut batch, bonus, share);
                left[kept..kept + batch.len()].copy_from_slice(&batch);
                kept += batch.len();
            }
            left.truncate(kept);
            self.left = left;
        }
        let mut left = core::mem::take(&mut self.left);
        self.join(table, &mut left, bonus, most);
        self.left = left;
        self.shorten_names();
    }

    /// Joins the clusters in `left`, and removes those that became a part of
    /// others.
    fn join(&mut self, table: &mut Table, left: &mut Vec<u16>, bonus: u64, most: usize) {
        let size = left.len();
        self.gains.clear();
        self.gains.resize(size * size, i64::MIN);
        for a in 0..size {
            for b in a + 1..size {
                self.gains[a * size + b] = gain(table, left[a].into(), left[b].into(), bonus);
            }
        }
        // The places of the clusters that are left.
        let mut places: Vec<usize> = (0..size).collect();
        while let Some((best, a, b)) = self.best_pair(&places, size) {
            if best <= 0 && places.len() <= most {
                break;
            }
            table.join(left[a].into(), left[b].into());
            self.names[usize::from(left[b])] = left[a];
            places.retain(|&place| place != b);
            for &other in &places {
                let (low, high) = (a.min(other), a.max(other));
                if low != high {
                    let gain = gain(table, left[low].into(), left[high].into(), bonus);
                    self.gains[low * size + high] = gain;
                }
            }
        }
        let mut place = 0;
        left.retain(|_| {
            place += 1;
            places.contains(&(place - 1))
        });
    }

    /// The two clusters that save most, the lower one first.
    fn best_pair(&self, places: &[usize], size: usize) -> Option<(i64, usize, usize)> {
        let mut best: Option<(i64, usize, usize)> = None;
        for (i, &a) in places.iter().enumerate() {
            let gains = &self.gains[a * size..][..size];
            for &b in &places[i + 1..] {
                if best.is_none_or(|(most, _, _)| gains[b] > most) {
                    best = Some((gains[b], a, b));
                }
            }
        }
        best
    }

    /// Follows the names of clusters that became a part of others.
    fn shorten_names(&mut self) {
        for item in 0..self.names.len() {
            let mut name = self.names[item];
            while self.names[usize::from(name)] != name {
                name = self.names[usize::from(name)];
            }
            self.names[item] = name;
        }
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
