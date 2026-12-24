//! Finds the matches at every position with binary trees.
//!
//! The positions are divided into classes by a hash of their first 4
//! bytes, and each class has a tree. Its root is the latest position of the
//! class. The strings in the left subtree of a node are smaller than its
//! own and those in the right one larger, and every node is later than all
//! below it. A new position becomes the root. The search for its place
//! splits the old tree into the two new subtrees and meets the positions
//! with the longest common strings on the way, the nearest first.
//!
//! What a class does depends on its own positions only. So the classes are
//! dealt out to [`Tree`]s that can work at the same time, and their number
//! changes nothing about the matches. It is chosen such that the nodes of
//! one of them fit into the cache of the processor.
//!
//! The search never depends on how the encoder uses the matches. And a
//! tree holds nothing but the positions within the dictionary: one that
//! began only a dictionary's size before a position finds the same there.

use alloc::vec;
use alloc::vec::Vec;

use super::level::{MAX_TREE_NICE, Settings};
use super::model::MIN_MATCH;

/// Matches are found by trees from this length on.
const TREE_MATCH: usize = 4;

/// The nodes that a part should have, for the cache.
const PART_NODES: usize = 1 << 15;

/// The most parts: their numbers are bytes.
const MAX_PARTS_LOG: u32 = 8;

/// The bits of an entry in a list that hold the distance less one.
const DISTANCE_BITS: u32 = 26;

/// The hash of the first 4 bytes of a string, for a table with `1 << bits`
/// entries.
#[inline(always)]
fn hash(bytes: [u8; 4], bits: u32) -> u32 {
    u32::from_le_bytes(bytes).wrapping_mul(0x9E37_79B1) >> (32 - bits)
}

/// Reads `N` bytes from `at` on.
#[inline(always)]
pub(super) fn read<const N: usize>(data: &[u8], at: usize) -> Option<[u8; N]> {
    data.get(at..)?.first_chunk().copied()
}

/// How many bytes the strings at `older` and `newer` have in common: at
/// most `limit`, and at least `len`, which is known.
#[inline(always)]
pub(super) fn common(
    data: &[u8],
    older: usize,
    newer: usize,
    mut len: usize,
    limit: usize,
) -> usize {
    let (Some(older), Some(newer)) = (
        data.get(older..older + limit),
        data.get(newer..newer + limit),
    ) else {
        return len;
    };
    while let (Some(a), Some(b)) = (read(older, len), read(newer, len)) {
        let difference = u64::from_le_bytes(a) ^ u64::from_le_bytes(b);
        if difference != 0 {
            return len + (difference.trailing_zeros() / 8) as usize;
        }
        len += 8;
    }
    while len < limit && older[len] == newer[len] {
        len += 1;
    }
    len
}

/// The size of the hash table and how it is divided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Layout {
    /// The number of classes is 2 to this power.
    class_log: u32,
    /// The number of parts is 2 to this power.
    parts_log: u32,
}

impl Layout {
    /// For blocks whose matches reach back at most `reach` bytes. The
    /// matches depend on this through the number of classes.
    pub(super) fn new(reach: usize) -> Self {
        let log = reach.next_power_of_two().trailing_zeros();
        Self {
            class_log: log.saturating_sub(1).clamp(10, 23),
            parts_log: (reach / PART_NODES).max(1).ilog2().min(MAX_PARTS_LOG),
        }
    }

    /// With enough parts for so many threads to work at the same time.
    #[cfg(feature = "std")]
    pub(super) fn for_threads(self, threads: usize) -> Self {
        let log = threads.saturating_mul(4).ilog2().min(MAX_PARTS_LOG);
        Self {
            parts_log: self.parts_log.max(log).min(self.class_log),
            ..self
        }
    }

    pub(super) fn parts(self) -> usize {
        1 << self.parts_log
    }
}

/// The positions of a segment, sorted by the part that has them.
#[derive(Clone, Debug, Default)]
pub(super) struct Order {
    /// The first position.
    first: u32,
    /// The part of each position from the first on.
    part: Vec<u8>,
    /// The positions of the first part, then of the second and so on.
    positions: Vec<u32>,
    /// Where each part ends among them.
    ends: Vec<u32>,
}

impl Order {
    /// Sorts the positions from `first` to `end`. The first byte of `data`
    /// has the position `base`. Positions whose string is shorter than a
    /// match are left out.
    pub(super) fn sort(&mut self, layout: Layout, data: &[u8], base: u32, first: u32, end: u32) {
        let last = (base as usize + data.len()).saturating_sub(TREE_MATCH - 1);
        let end = (end as usize).min(last).max(first as usize) as u32;
        self.first = first;
        let len = (end - first) as usize;
        let shift = 32 - layout.parts_log;
        let mut counts = [0_u32; 1 << MAX_PARTS_LOG];
        self.part.clear();
        if layout.parts_log == 0 {
            self.part.resize(len, 0);
            counts[0] = len as u32;
        } else {
            let start = (first - base) as usize;
            self.part
                .extend(data[start..].array_windows().take(len).map(|&bytes| {
                    let part = (u32::from_le_bytes(bytes).wrapping_mul(0x9E37_79B1) >> shift) as u8;
                    counts[usize::from(part)] += 1;
                    part
                }));
        }
        self.ends.clear();
        let mut starts = [0_u32; 1 << MAX_PARTS_LOG];
        let mut sum = 0;
        for (count, start) in counts[..layout.parts()].iter().zip(&mut starts) {
            *start = sum;
            sum += count;
            self.ends.push(sum);
        }
        self.positions.clear();
        self.positions.resize(len, 0);
        for (&part, position) in self.part.iter().zip(first..) {
            let next = &mut starts[usize::from(part)];
            self.positions[*next as usize] = position;
            *next += 1;
        }
    }

    /// The position after the last one.
    pub(super) fn end(&self) -> u32 {
        self.first + self.part.len() as u32
    }

    /// The positions of a part.
    pub(super) fn positions(&self, part: usize) -> &[u32] {
        let start = if part == 0 { 0 } else { self.ends[part - 1] };
        &self.positions[start as usize..self.ends[part] as usize]
    }
}

/// The words of a position in a tree: the first 8 bytes of its string, the
/// first one the highest, its position, and the numbers of the nodes below
/// with smaller and with larger strings. The first bytes decide most
/// comparisons without a look at the data.
type Node = [u32; 5];

/// Where the links are in a node.
const LINKS: usize = 3;

/// The number of the first node of a tree. The number 0 of a link that goes
/// nowhere is as far away from all nodes as nodes that are gone.
const FIRST_NODE: u32 = 1 << 31;

/// The trees of the classes of one part.
#[derive(Debug, Default)]
pub(super) struct Tree {
    /// The root of each class.
    roots: Vec<u32>,
    /// A ring of the nodes, in the order of their positions.
    nodes: Vec<Node>,
    /// The number of the next node, and its place in the ring.
    next: u32,
    place: usize,
    /// The number of a node such that all within the dictionary are later.
    oldest: u32,
}

/// What [`Tree::insert`] needs to know of the data.
#[derive(Clone, Copy)]
pub(super) struct Input<'a> {
    pub(super) data: &'a [u8],
    /// The position of the first byte of the data.
    pub(super) base: u32,
    pub(super) settings: Settings,
    pub(super) layout: Layout,
    /// Lists are made from this position on.
    pub(super) report: u32,
    /// The position whose list the next segment needs first.
    pub(super) tail: u32,
}

/// The place in a ring of `len` nodes that is `age` before `place`.
#[inline(always)]
fn before(place: usize, age: usize, len: usize) -> usize {
    if age > place {
        place + len - age
    } else {
        place - age
    }
}

/// How many bytes of a string a tree may read: a word from every byte on
/// that it compares.
pub(super) const TEXT: usize = MAX_TREE_NICE + 8;

/// The bytes that a tree may read at a position.
type Text = [u8; TEXT];

#[inline(always)]
fn text(data: &[u8], at: usize) -> Option<&Text> {
    data.get(at..)?.first_chunk()
}

/// The bytes at `at`, with zeros after the end of the data.
#[cold]
fn padded_text(data: &[u8], at: usize) -> Text {
    let mut text = [0; TEXT];
    for (to, from) in text.iter_mut().zip(&data[at..]) {
        *to = *from;
    }
    text
}

/// The 8 bytes of a string from `at` on, the first one the highest. There
/// must be so many.
#[inline(always)]
fn word(text: &Text, at: usize) -> u64 {
    read(text, at).map_or(0, u64::from_be_bytes)
}

/// The matches at a position: their number, and a word for each.
struct Found {
    count: usize,
    words: [u32; MAX_TREE_NICE],
}

impl Tree {
    /// Forgets everything, for a table with this layout.
    pub(super) fn reset(&mut self, layout: Layout) {
        self.roots.clear();
        self.roots
            .resize(1 << (layout.class_log - layout.parts_log), 0);
        (self.next, self.place, self.oldest) = (FIRST_NODE, 0, FIRST_NODE);
    }

    /// The node with this number.
    fn node(&self, number: u32) -> Node {
        let age = (self.next - number) as usize;
        self.nodes[before(self.place, age, self.nodes.len())]
    }

    /// Makes room for `more` nodes besides those that are at most the
    /// size of the dictionary before `position`.
    fn make_room(&mut self, position: u32, dictionary: u32, more: usize) {
        while self.oldest < self.next && position - self.node(self.oldest)[2] > dictionary {
            self.oldest += 1;
        }
        let live = (self.next - self.oldest) as usize;
        if live + more < self.nodes.len() {
            return;
        }
        let mut nodes = Vec::with_capacity(live + more + (live + more) / 8 + 1);
        nodes.extend((self.oldest..self.next).map(|number| self.node(number)));
        nodes.resize(nodes.capacity(), Node::default());
        self.nodes = nodes;
        self.place = live;
    }

    /// Adds the positions of this part, in order, and appends a list of
    /// the matches at each of them to `lists`: their number, and then a
    /// word for each, which [`unpack`] reads. Returns where the list of
    /// the tail starts.
    pub(super) fn insert(
        &mut self,
        input: Input<'_>,
        positions: &[u32],
        lists: &mut Vec<u32>,
    ) -> usize {
        let Some(&first) = positions.first() else {
            return lists.len();
        };
        self.make_room(first, input.settings.dictionary, positions.len());
        let mut tail = None;
        let mut found = Found {
            count: 0,
            words: [0; MAX_TREE_NICE],
        };
        for &position in positions {
            if position >= input.tail && tail.is_none() {
                tail = Some(lists.len());
            }
            let at = (position - input.base) as usize;
            if let Some(own) = text(input.data, at) {
                self.insert_one::<false>(input, position, own, &mut found);
            } else {
                let own = padded_text(input.data, at);
                self.insert_one::<true>(input, position, &own, &mut found);
            }
            if position >= input.report {
                lists.push(found.count as u32);
                lists.extend_from_slice(&found.words[..found.count]);
            }
        }
        tail.unwrap_or(lists.len())
    }

    /// Adds a position with the string `own` and finds the matches that
    /// are longer than all nearer ones. `TAIL` says that the data may end
    /// within the strings.
    #[inline(always)]
    fn insert_one<const TAIL: bool>(
        &mut self,
        input: Input<'_>,
        position: u32,
        own: &Text,
        found: &mut Found,
    ) {
        let Input {
            data,
            base,
            settings,
            layout,
            ..
        } = input;
        let limit = if TAIL {
            settings.nice.min(data.len() - (position - base) as usize)
        } else {
            settings.nice
        };
        let key = word(own, 0);
        let class = hash(((key >> 32) as u32).to_be_bytes(), layout.class_log);
        let class = class as usize & (self.roots.len() - 1);

        let number = self.next;
        self.next += 1;
        let place = self.place;
        let size = self.nodes.len();
        self.place = if place + 1 == size { 0 } else { place + 1 };
        let nodes = self.nodes.as_flattened_mut();
        let mut node = core::mem::replace(&mut self.roots[class], number);
        // The link that waits for the next smaller node, and that for the
        // next larger one, and what their strings have in common with the
        // new one: so has every string between them.
        let mut open = [place * 5 + LINKS, place * 5 + LINKS + 1];
        let mut lens = [0; 2];
        if let Some(new) = nodes.get_mut(place * 5..place * 5 + 3) {
            new.copy_from_slice(&[(key >> 32) as u32, key as u32, position]);
        }
        found.count = 0;
        let mut best = TREE_MATCH - 1;
        let mut depth = settings.depth;
        let mut last = [0; 2];
        loop {
            let age = number.wrapping_sub(node) as usize;
            if age >= size || depth == 0 {
                break;
            }
            depth -= 1;
            let start = before(place, age, size) * 5;
            let Some(&[high, low, older, smaller, larger]) =
                nodes.get(start..).and_then(|rest| rest.first_chunk())
            else {
                break;
            };
            let distance = position - older;
            if distance > settings.dictionary {
                break;
            }
            let (mut a, mut b) = (key, u64::from(high) << 32 | u64::from(low));
            let mut at = lens[0].min(lens[1]);
            if at < 8 && a != b {
                at = 0;
            } else {
                let padded;
                let other = match text(data, (older - base) as usize) {
                    Some(other) => other,
                    None if TAIL => {
                        padded = padded_text(data, (older - base) as usize);
                        &padded
                    }
                    None => break,
                };
                at = at.max(8);
                loop {
                    (a, b) = (word(own, at), word(other, at));
                    if a != b || at + 8 >= limit {
                        break;
                    }
                    at += 8;
                }
            }
            let len = (at + ((a ^ b).leading_zeros() / 8) as usize).min(limit);
            if len > best {
                best = len;
                if let Some(word) = found.words.get_mut(found.count) {
                    *word = (len - MIN_MATCH) as u32 * (1 << DISTANCE_BITS) + (distance - 1);
                    found.count += 1;
                }
                if len == limit {
                    // The new node takes the place of this one.
                    last = [smaller, larger];
                    break;
                }
            }
            if b > a {
                nodes[open[1]] = node;
                open[1] = start + LINKS;
                lens[1] = len;
                node = smaller;
            } else {
                nodes[open[0]] = node;
                open[0] = start + LINKS + 1;
                lens[0] = len;
                node = larger;
            }
        }
        nodes[open[0]] = last[0];
        nodes[open[1]] = last[1];
    }
}

/// The lists that the trees made for a segment.
#[derive(Debug, Default)]
pub(super) struct Lists {
    /// Which part has each position.
    pub(super) order: Order,
    /// The first position with a list, and the first without one.
    pub(super) first: u32,
    pub(super) end: u32,
    /// The position whose lists start at `tails`.
    pub(super) tail: u32,
    /// For each part: its lists, and where they are from the tail on.
    pub(super) parts: Vec<Vec<u32>>,
    pub(super) tails: Vec<usize>,
}

/// Reads the lists position by position.
pub(super) struct Reader<'a> {
    lists: &'a Lists,
    /// Where the next list of each part starts.
    next: Vec<usize>,
    position: u32,
}

impl<'a> Reader<'a> {
    /// From the first position with a list on, or from the tail on.
    pub(super) fn new(lists: &'a Lists, tail: bool) -> Self {
        let (next, position) = if tail {
            (lists.tails.clone(), lists.tail)
        } else {
            (vec![0; lists.parts.len()], lists.first)
        };
        Self {
            lists,
            next,
            position,
        }
    }

    /// The matches at the next position, which must be `position`: the
    /// shortest and nearest first.
    #[inline(always)]
    pub(super) fn matches(&mut self, position: u32) -> &'a [u32] {
        debug_assert_eq!(position, self.position);
        self.position = position + 1;
        if position >= self.lists.end {
            return &[];
        }
        let part = self.lists.order.part[(position - self.lists.order.first) as usize];
        let part = usize::from(part);
        let next = &mut self.next[part];
        let list = &self.lists.parts[part][*next..];
        let Some((&count, list)) = list.split_first() else {
            return &[];
        };
        *next += 1 + count as usize;
        &list[..count as usize]
    }
}

/// The length and the distance less one that a word of a list stands for.
#[inline(always)]
pub(super) fn unpack(word: u32) -> (usize, u32) {
    (
        (word >> DISTANCE_BITS) as usize + MIN_MATCH,
        word & ((1 << DISTANCE_BITS) - 1),
    )
}

#[cfg(test)]
mod tests {
    use super::super::level::Search;
    use super::super::matches::tests::{naive, sample};
    use super::*;

    /// The lists of all positions when `data` is added in the given pieces
    /// with `1 << parts_log` parts.
    fn find(
        data: &[u8],
        ends: &[usize],
        settings: Settings,
        class_log: u32,
        parts_log: u32,
    ) -> Vec<Vec<(usize, u32)>> {
        let layout = Layout {
            class_log,
            parts_log,
        };
        let mut trees = Vec::new();
        trees.resize_with(layout.parts(), Tree::default);
        trees.iter_mut().for_each(|tree| tree.reset(layout));
        let mut all = Vec::new();
        let mut start = 0;
        for &end in ends {
            let input = Input {
                data,
                base: 0,
                settings,
                layout,
                report: start,
                tail: start + (end as u32 - start) / 2,
            };
            let mut lists = Lists::default();
            lists.start(layout, input, start, end as u32);
            for (part, tree) in trees.iter_mut().enumerate() {
                let positions = lists.order.positions(part);
                lists.tails[part] = tree.insert(input, positions, &mut lists.parts[part]);
            }
            let read = |reader: &mut Reader<'_>, from| {
                let lists = (from..end as u32).map(|at| reader.matches(at));
                let lists = lists.map(|list| list.iter().map(|&word| unpack(word)).collect());
                lists.collect::<Vec<Vec<_>>>()
            };
            let whole = read(&mut Reader::new(&lists, false), start);
            let half = read(&mut Reader::new(&lists, true), input.tail);
            assert_eq!(whole[(input.tail - start) as usize..], half);
            all.extend(whole);
            start = end as u32;
        }
        all
    }

    fn settings(dictionary: u32, depth: u32, nice: usize) -> Settings {
        Settings {
            dictionary,
            search: Search::Tree,
            depth,
            nice,
        }
    }

    #[test]
    fn a_search_without_a_limit_finds_the_nearest_matches() {
        for (seed, dictionary, nice) in [(1, 4000, 64), (2, 700, 64), (3, 900, 16), (4, 50, 32)] {
            let data = sample(2000, seed);
            let ends = [1, 2, 900, 901, 1990, 2000];
            let settings = settings(dictionary, u32::MAX, nice);
            let found = find(&data, &ends, settings, 10, 2);
            for (at, matches) in found.iter().enumerate() {
                let exact = naive(&data, at, dictionary as usize, TREE_MATCH, nice);
                assert_eq!(*matches, exact, "{at} of {dictionary} {nice}");
            }
        }
    }

    /// With many short segments, the nodes that are gone make room for new
    /// ones at every position of the ring.
    #[test]
    fn no_search_reads_a_node_that_is_gone() {
        let ends: Vec<_> = (1..=60).map(|k| k * 100).collect();
        for seed in 1..=8 {
            let data = sample(6000, seed);
            let found = find(&data, &ends, settings(900, u32::MAX, 64), 10, 0);
            for (at, matches) in found.iter().enumerate() {
                assert_eq!(*matches, naive(&data, at, 900, TREE_MATCH, 64), "{at}");
            }
        }
    }

    #[test]
    fn a_limited_search_finds_real_matches_that_the_parts_do_not_change() {
        let mut data = sample(4000, 7);
        data[2000..2600].fill(b'x');
        let ends = [1500, 4000];
        let settings = settings(3000, 5, 64);
        let found = find(&data, &ends, settings, 10, 0);
        for parts_log in [1, 3, 8] {
            assert_eq!(find(&data, &ends, settings, 10, parts_log), found);
        }
        let mut count = 0;
        for (at, matches) in found.iter().enumerate() {
            let mut last = (TREE_MATCH - 1, 0);
            for &(len, distance) in matches {
                assert!(len > last.0 && distance >= last.1 && distance < 3000);
                let exact = common(
                    &data,
                    at - distance as usize - 1,
                    at,
                    0,
                    64.min(data.len() - at),
                );
                assert_eq!(len, exact);
                last = (len, distance);
                count += 1;
            }
        }
        assert!(count > 3000, "{count}");
    }

    /// The trees forget what the dictionary has lost: one that starts later
    /// finds the same from then on.
    #[test]
    fn a_dictionary_of_data_is_enough_to_start() {
        let data = sample(6000, 9);
        let settings = settings(1000, 8, 64);
        let all = find(&data, &[2000, 4000, 6000], settings, 10, 1);
        let late = find(&data[3000..], &[1000, 3000], settings, 10, 1);
        assert_eq!(all[4000..], late[1000..]);
    }

    #[test]
    fn a_layout_has_parts_for_the_cache_and_classes_for_the_data() {
        let layout = Layout::new(1);
        assert_eq!((layout.class_log, layout.parts()), (10, 1));
        let layout = Layout::new(8 << 20);
        assert_eq!((layout.class_log, layout.parts()), (22, 256));
        assert_eq!(Layout::new(64 << 20).parts(), 256);
    }
}
