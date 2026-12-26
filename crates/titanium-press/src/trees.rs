//! Finds the matches at every position with binary trees, for the encoders
//! of xz and Zstandard.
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
//! tree holds nothing but the positions within the window: one that began
//! only a window's size before a position finds the same there.

use alloc::vec;
use alloc::vec::Vec;

/// Matches are found by trees from this length on.
const TREE_MATCH: usize = 4;

/// The nodes that a part should have, for the cache.
const PART_NODES: usize = 1 << 15;

/// The most parts: their numbers are bytes.
const MAX_PARTS_LOG: u32 = 8;

/// The bits that hold the distance less one of a match in a single word.
const DISTANCE_BITS: u32 = 26;

/// The length that a match in a single word has if its other bits are 0.
const WORD_MATCH: usize = 2;

/// How far a search goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
    /// The largest distance of a match, at most `1 << DISTANCE_BITS` if a
    /// match takes a single word.
    pub(crate) window: u32,
    /// The most earlier positions that a search looks at.
    pub(crate) depth: u32,
    /// A search ends with a match of this length, and no match is longer. It
    /// is at least 8 less than what a tree may read of a string, and at most
    /// 65 if a match takes a single word.
    pub(crate) nice: usize,
}

/// The hash of the first 4 bytes of a string, for a table with `1 << bits`
/// entries.
#[inline(always)]
fn hash(bytes: [u8; 4], bits: u32) -> u32 {
    u32::from_le_bytes(bytes).wrapping_mul(0x9E37_79B1) >> (32 - bits)
}

/// Reads `N` bytes from `at` on.
#[inline(always)]
pub(crate) fn read<const N: usize>(data: &[u8], at: usize) -> Option<[u8; N]> {
    data.get(at..)?.first_chunk().copied()
}

/// How many bytes the strings at `older` and `newer` have in common: at
/// most `limit`, and at least `len`, which is known.
#[inline(always)]
pub(crate) fn common(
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
pub(crate) struct Layout {
    /// The number of classes is 2 to this power.
    class_log: u32,
    /// The number of parts is 2 to this power.
    parts_log: u32,
}

impl Layout {
    /// For blocks whose matches reach back at most `reach` bytes. The
    /// matches depend on this through the number of classes.
    pub(crate) fn new(reach: usize) -> Self {
        let log = reach.next_power_of_two().trailing_zeros();
        Self {
            class_log: log.saturating_sub(1).clamp(10, 23),
            parts_log: (reach / PART_NODES).max(1).ilog2().min(MAX_PARTS_LOG),
        }
    }

    /// With enough parts for so many threads to work at the same time.
    #[cfg(feature = "std")]
    pub(crate) fn for_threads(self, threads: usize) -> Self {
        let log = threads.saturating_mul(4).ilog2().min(MAX_PARTS_LOG);
        Self {
            parts_log: self.parts_log.max(log).min(self.class_log),
            ..self
        }
    }

    /// With as many parts as `other`.
    #[cfg(feature = "std")]
    pub(crate) fn with_parts_of(self, other: Self) -> Self {
        Self {
            parts_log: other.parts_log,
            ..self
        }
    }

    pub(crate) fn parts(self) -> usize {
        1 << self.parts_log
    }
}

/// The positions of a segment, sorted by the part that has them.
#[derive(Clone, Debug, Default)]
pub(crate) struct Order {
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
    pub(crate) fn sort(&mut self, layout: Layout, data: &[u8], base: u32, first: u32, end: u32) {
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
    pub(crate) fn end(&self) -> u32 {
        self.first + self.part.len() as u32
    }

    /// The positions of a part.
    pub(crate) fn positions(&self, part: usize) -> &[u32] {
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

/// How many nodes, or words of a list, a part may keep without need.
const KEPT: usize = 1 << 10;

/// The trees of the classes of one part.
#[derive(Clone, Debug, Default)]
pub(crate) struct Tree {
    /// The root of each class.
    roots: Vec<u32>,
    /// A ring of the nodes, in the order of their positions.
    nodes: Vec<Node>,
    /// The number of the next node, and its place in the ring.
    next: u32,
    place: usize,
    /// The number of a node such that all within the window are later.
    oldest: u32,
}

/// What [`Tree::insert`] needs to know of the data.
#[derive(Clone, Copy)]
pub(crate) struct Input<'a> {
    pub(crate) data: &'a [u8],
    /// The position of the first byte of the data.
    pub(crate) base: u32,
    pub(crate) limits: Limits,
    pub(crate) layout: Layout,
    /// Lists are made from this position on.
    pub(crate) report: u32,
    /// From this position on, the strings go on behind the data. These
    /// positions get lists, but the trees do not keep them.
    pub(crate) unfinished: u32,
    /// The position whose list the next segment needs first.
    pub(crate) tail: u32,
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

/// The `N` bytes at `at`.
#[inline(always)]
fn text<const N: usize>(data: &[u8], at: usize) -> Option<&[u8; N]> {
    data.get(at..)?.first_chunk()
}

/// The bytes at `at`, with zeros after the end of the data.
#[cold]
fn padded_text<const N: usize>(data: &[u8], at: usize) -> [u8; N] {
    let mut text = [0; N];
    for (to, from) in text.iter_mut().zip(&data[at..]) {
        *to = *from;
    }
    text
}

/// The 8 bytes of a string from `at` on, the first one the highest. There
/// must be so many.
#[inline(always)]
fn word(text: &[u8], at: usize) -> u64 {
    read(text, at).map_or(0, u64::from_be_bytes)
}

/// The matches at a position.
struct Found<const TEXT: usize, const WORDS: usize> {
    count: usize,
    matches: [[u32; WORDS]; TEXT],
}

impl Tree {
    /// Forgets everything, for a table with this layout.
    pub(crate) fn reset(&mut self, layout: Layout) {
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

    /// Finds the oldest node that is at most the size of the window before
    /// `position`.
    fn forget(&mut self, position: u32, window: u32) {
        while self.oldest < self.next && position - self.node(self.oldest)[2] > window {
            self.oldest += 1;
        }
    }

    /// Takes `by` from all positions, before the one at `position` comes as
    /// the next. The window before that starts at `by` or later.
    pub(crate) fn rebase(&mut self, position: u32, window: u32, by: u32) {
        self.forget(position, window);
        let (oldest, gone) = (self.oldest, self.oldest - FIRST_NODE);
        let renumber = |link: &mut u32| *link = if *link < oldest { 0 } else { *link - gone };
        self.roots.iter_mut().for_each(renumber);
        for number in oldest..self.next {
            let age = (self.next - number) as usize;
            let node = before(self.place, age, self.nodes.len());
            let [_, _, position, links @ ..] = &mut self.nodes[node];
            *position -= by;
            links.iter_mut().for_each(renumber);
        }
        (self.oldest, self.next) = (FIRST_NODE, self.next - gone);
    }

    /// Makes room for `more` nodes besides those that are at most the size
    /// of the window before `position`.
    fn make_room(&mut self, position: u32, window: u32, more: usize) {
        self.forget(position, window);
        let live = (self.next - self.oldest) as usize;
        let needed = live + more;
        let (len, new) = (self.nodes.len(), needed + needed / 8 + 1);
        if len <= needed {
            // The oldest nodes, from the next place on, go to the new end.
            // Links to those that are gone must not lead to others.
            self.nodes.reserve_exact(new - len);
            self.nodes.resize(new, Node::default());
            self.nodes
                .copy_within(self.place..len, self.place + new - len);
            self.nodes[self.place..self.place + new - len].fill(Node::default());
        } else if len > needed + needed / 2 + KEPT {
            // Other data give this part far fewer strings than before. Less
            // memory than that is not worth the time to move the nodes.
            let mut nodes = Vec::with_capacity(new);
            nodes.extend((self.oldest..self.next).map(|number| self.node(number)));
            nodes.resize(new, Node::default());
            self.nodes = nodes;
            self.place = live;
        }
    }

    /// Adds the positions of `part`, in order, and appends a list of the
    /// matches at each of them to `lists`: the number of words in it,
    /// and then `WORDS` for each match, one that [`unpack`] reads or two,
    /// the length and the distance less one. Returns where the list of the
    /// tail starts.
    ///
    /// Reads up to `TEXT` bytes of a string: a word from every byte on that
    /// it compares.
    pub(crate) fn insert<const TEXT: usize, const WORDS: usize>(
        &mut self,
        input: Input<'_>,
        order: &Order,
        part: usize,
        lists: &mut Vec<u32>,
    ) -> usize {
        let positions = order.positions(part);
        // Without new positions, too: the other parts may need the memory.
        self.make_room(order.first, input.limits.window, positions.len());
        let mut tail = None;
        let mut found = Found::<TEXT, WORDS> {
            count: 0,
            matches: [[0; WORDS]; TEXT],
        };
        for &position in positions {
            if position >= input.tail && tail.is_none() {
                tail = Some(lists.len());
            }
            let at = (position - input.base) as usize;
            if let Some(own) = text(input.data, at) {
                self.insert_one::<true, false, TEXT, WORDS>(input, position, own, &mut found);
            } else {
                let own = padded_text(input.data, at);
                let found = &mut found;
                if position < input.unfinished {
                    self.insert_one::<true, true, TEXT, WORDS>(input, position, &own, found);
                } else {
                    self.insert_one::<false, true, TEXT, WORDS>(input, position, &own, found);
                }
            }
            if position >= input.report {
                lists.push((WORDS * found.count) as u32);
                lists.extend_from_slice(found.matches[..found.count].as_flattened());
            }
        }
        tail.unwrap_or(lists.len())
    }

    /// Adds a position with the string `own` and finds the matches that
    /// are longer than all nearer ones. Without `ADD` it only finds these.
    /// `TAIL` says that the data may end within the strings.
    #[inline(always)]
    fn insert_one<const ADD: bool, const TAIL: bool, const TEXT: usize, const WORDS: usize>(
        &mut self,
        input: Input<'_>,
        position: u32,
        own: &[u8; TEXT],
        found: &mut Found<TEXT, WORDS>,
    ) {
        let Input {
            data,
            base,
            limits,
            layout,
            ..
        } = input;
        let limit = if TAIL {
            limits.nice.min(data.len() - (position - base) as usize)
        } else {
            limits.nice
        };
        // After a flush, a position may come so late that the data do not go
        // back a whole window from it anymore.
        let window = limits.window.min(position - base);
        let key = word(own, 0);
        let class = hash(((key >> 32) as u32).to_be_bytes(), layout.class_log);
        let class = class as usize & (self.roots.len() - 1);

        let number = self.next;
        let place = self.place;
        let size = self.nodes.len();
        let mut node = self.roots[class];
        if ADD {
            self.next += 1;
            self.place = if place + 1 == size { 0 } else { place + 1 };
            self.roots[class] = number;
        }
        let nodes = self.nodes.as_flattened_mut();
        // The link that waits for the next smaller node, and that for the
        // next larger one, and what their strings have in common with the
        // new one: so has every string between them.
        let mut open = [place * 5 + LINKS, place * 5 + LINKS + 1];
        let mut lens = [0; 2];
        if ADD && let Some(new) = nodes.get_mut(place * 5..place * 5 + 3) {
            new.copy_from_slice(&[(key >> 32) as u32, key as u32, position]);
        }
        found.count = 0;
        let mut best = TREE_MATCH - 1;
        let mut depth = limits.depth;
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
            if distance > window {
                break;
            }
            let (mut a, mut b) = (key, u64::from(high) << 32 | u64::from(low));
            let mut at = lens[0].min(lens[1]);
            if at < 8 && a != b {
                at = 0;
            } else {
                let padded: [u8; TEXT];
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
                if let Some(words) = found.matches.get_mut(found.count) {
                    *words = pack(len, distance - 1);
                    found.count += 1;
                }
                if len == limit {
                    // The new node takes the place of this one.
                    last = [smaller, larger];
                    break;
                }
            }
            if b > a {
                if ADD {
                    nodes[open[1]] = node;
                    open[1] = start + LINKS;
                }
                lens[1] = len;
                node = smaller;
            } else {
                if ADD {
                    nodes[open[0]] = node;
                    open[0] = start + LINKS + 1;
                }
                lens[0] = len;
                node = larger;
            }
        }
        if ADD {
            nodes[open[0]] = last[0];
            nodes[open[1]] = last[1];
        }
    }
}

/// The lists that the trees made for a segment.
#[derive(Clone, Debug, Default)]
pub(crate) struct Lists {
    /// Which part has each position.
    pub(crate) order: Order,
    /// The first position with a list, and the first without one.
    pub(crate) first: u32,
    pub(crate) end: u32,
    /// The position whose lists start at `tails`.
    pub(crate) tail: u32,
    /// For each part: its lists, and where they are from the tail on.
    pub(crate) parts: Vec<Vec<u32>>,
    pub(crate) tails: Vec<usize>,
}

impl Lists {
    /// Sorts the positions from `found` to `to`, and makes room for the
    /// lists of those from [`Input::report`] on.
    pub(crate) fn start(&mut self, layout: Layout, input: Input<'_>, found: u32, to: u32) {
        let mut order = core::mem::take(&mut self.order);
        Order::sort(&mut order, layout, input.data, input.base, found, to);
        self.first = input.report;
        self.end = order.end().max(input.report);
        self.tail = input.tail;
        self.order = order;
        self.parts.resize_with(layout.parts(), Vec::new);
        for list in &mut self.parts {
            // An earlier one may have been far longer than the last.
            list.shrink_to(2 * list.len() + KEPT);
            list.clear();
        }
        self.tails.clear();
        self.tails.resize(layout.parts(), 0);
    }
}

/// Reads the lists position by position.
#[derive(Clone)]
pub(crate) struct Reader<'a> {
    lists: &'a Lists,
    /// Where the next list of each part starts.
    next: Vec<usize>,
    position: u32,
}

impl<'a> Reader<'a> {
    /// From the first position with a list on, or from the tail on.
    pub(crate) fn new(lists: &'a Lists, tail: bool) -> Self {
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
    pub(crate) fn matches(&mut self, position: u32) -> &'a [u32] {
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

/// The words for a length and a distance less one.
#[inline(always)]
fn pack<const WORDS: usize>(len: usize, distance: u32) -> [u32; WORDS] {
    let mut words = [distance; WORDS];
    words[0] = match WORDS {
        1 => (len - WORD_MATCH) as u32 * (1 << DISTANCE_BITS) + distance,
        _ => len as u32,
    };
    words
}

/// The length and the distance less one that a word of a list stands for.
#[inline(always)]
pub(crate) fn unpack(word: u32) -> (usize, u32) {
    (
        (word >> DISTANCE_BITS) as usize + WORD_MATCH,
        word & ((1 << DISTANCE_BITS) - 1),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Deterministic data of a few letters with many repeats.
    pub(crate) fn sample(len: usize, mut seed: u64) -> Vec<u8> {
        let mut next = |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 20) as usize % bound
        };
        let mut data = Vec::with_capacity(len + 200);
        while data.len() < len {
            if next(6) == 0 && !data.is_empty() {
                let from = next(data.len());
                for at in from..from + 2 + next(90) {
                    data.push(data[at]);
                }
            } else {
                data.push(b'a' + next(5) as u8);
            }
        }
        data.truncate(len);
        data
    }

    /// The matches at `at` that are longer than all nearer ones, from
    /// `shortest` to `limit` bytes and at most `reach` back.
    pub(crate) fn naive(
        data: &[u8],
        at: usize,
        reach: usize,
        shortest: usize,
        limit: usize,
    ) -> Vec<(usize, u32)> {
        let limit = limit.min(data.len() - at);
        let mut matches = Vec::new();
        let mut best = shortest - 1;
        for distance in 0..reach.min(at) {
            let older = &data[at - distance - 1..];
            let pairs = older.iter().zip(&data[at..]).take(limit);
            let len = pairs.take_while(|(a, b)| a == b).count();
            if len > best {
                best = len;
                matches.push((len, distance as u32));
                if len == limit {
                    break;
                }
            }
        }
        matches
    }

    #[test]
    fn common_counts_equal_bytes() {
        let mut data = vec![7; 200];
        for limit in 1..80 {
            for known in 0..=limit {
                assert_eq!(common(&data, 0, 100, known, limit), limit);
            }
            for different in 0..limit {
                data[100 + different] = 8;
                assert_eq!(common(&data, 0, 100, 0, limit), different);
                assert_eq!(common(&data, 0, 100, different, limit), different);
                data[100 + different] = 7;
            }
        }
    }

    /// The lists of all positions when `data` is added in the given pieces
    /// with `1 << parts_log` parts. Matches of one word and of two are the
    /// same.
    fn find(
        data: &[u8],
        ends: &[usize],
        limits: Limits,
        class_log: u32,
        parts_log: u32,
    ) -> Vec<Vec<(usize, u32)>> {
        let found = find_words::<72, 1>(data, ends, limits, class_log, parts_log);
        let words = find_words::<100, 2>(data, ends, limits, class_log, parts_log);
        assert!(found == words);
        found
    }

    fn find_words<const TEXT: usize, const WORDS: usize>(
        data: &[u8],
        ends: &[usize],
        limits: Limits,
        class_log: u32,
        parts_log: u32,
    ) -> Vec<Vec<(usize, u32)>> {
        let unpack = |words: &[u32; WORDS]| match words[..] {
            [len, distance] => (len as usize, distance),
            _ => unpack(words[0]),
        };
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
                limits,
                layout,
                report: start,
                unfinished: u32::MAX,
                tail: start + (end as u32 - start) / 2,
            };
            let mut lists = Lists::default();
            lists.start(layout, input, start, end as u32);
            for (part, tree) in trees.iter_mut().enumerate() {
                let list = &mut lists.parts[part];
                lists.tails[part] = tree.insert::<TEXT, WORDS>(input, &lists.order, part, list);
            }
            let read = |reader: &mut Reader<'_>, from| {
                let lists = (from..end as u32).map(|at| reader.matches(at));
                let lists = lists.map(|list| list.as_chunks().0.iter().map(unpack).collect());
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

    fn limits(window: u32, depth: u32, nice: usize) -> Limits {
        Limits {
            window,
            depth,
            nice,
        }
    }

    #[test]
    fn a_search_without_a_limit_finds_the_nearest_matches() {
        for (seed, window, nice) in [(1, 4000, 64), (2, 700, 64), (3, 900, 16), (4, 50, 32)] {
            let data = sample(2000, seed);
            let ends = [1, 2, 900, 901, 1990, 2000];
            let limits = limits(window, u32::MAX, nice);
            let found = find(&data, &ends, limits, 10, 2);
            for (at, matches) in found.iter().enumerate() {
                let exact = naive(&data, at, window as usize, TREE_MATCH, nice);
                assert_eq!(*matches, exact, "{at} of {window} {nice}");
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
            let found = find(&data, &ends, limits(900, u32::MAX, 64), 10, 0);
            for (at, matches) in found.iter().enumerate() {
                assert_eq!(*matches, naive(&data, at, 900, TREE_MATCH, 64), "{at}");
            }
        }
    }

    /// The same as with one numbering for all positions, also with a limit
    /// and if some positions wait for more data at the end of a segment.
    #[test]
    fn a_new_start_of_the_positions_changes_nothing() {
        const SEGMENT: usize = 500;
        let data = sample(8000, 11);
        let limits = limits(900, 9, 64);
        let layout = Layout {
            class_log: 10,
            parts_log: 1,
        };
        for waiting in [0, 70] {
            let ends: Vec<_> = (1..=16).map(|k| k * SEGMENT - waiting).collect();
            let expected = find_words::<100, 2>(&data[..8000 - waiting], &ends, limits, 10, 1);
            let mut trees = [Tree::default(), Tree::default()];
            trees.iter_mut().for_each(|tree| tree.reset(layout));
            let mut first = 0;
            let mut found = 0;
            for (k, &end) in ends.iter().enumerate() {
                let start = k * SEGMENT;
                // As late as the window allows, but not for all segments.
                let next = start.saturating_sub(900) / 1000 * 1000;
                if next > first {
                    for tree in &mut trees {
                        let position = (start - first) as u32;
                        tree.rebase(position, limits.window, (next - first) as u32);
                    }
                    first = next;
                }
                let input = Input {
                    data: &data[first..8000 - waiting],
                    base: 0,
                    limits,
                    layout,
                    report: (found - first) as u32,
                    unfinished: u32::MAX,
                    tail: 0,
                };
                let to = (end - first) as u32;
                let mut lists = Lists::default();
                lists.start(layout, input, input.report, to);
                for (part, tree) in trees.iter_mut().enumerate() {
                    let list = &mut lists.parts[part];
                    tree.insert::<100, 2>(input, &lists.order, part, list);
                }
                let mut reader = Reader::new(&lists, false);
                for (at, expected) in (found..end).zip(&expected[found..]) {
                    let list = reader.matches((at - first) as u32).as_chunks().0;
                    let list = list.iter().map(|&[len, distance]| (len as usize, distance));
                    // Those behind the window of the segment are gone.
                    let near = |&(_, distance): &(usize, u32)| distance as usize + start < at + 900;
                    let expected = expected.iter().copied().take_while(near);
                    assert!(list.take_while(near).eq(expected), "{at} {waiting}");
                }
                found = end;
            }
            assert_eq!(first, 6000);
        }
    }

    #[test]
    fn a_limited_search_finds_real_matches_that_the_parts_do_not_change() {
        let mut data = sample(4000, 7);
        data[2000..2600].fill(b'x');
        let ends = [1500, 4000];
        let limits = limits(3000, 5, 64);
        let found = find(&data, &ends, limits, 10, 0);
        for parts_log in [1, 3, 8] {
            assert_eq!(find(&data, &ends, limits, 10, parts_log), found);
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

    /// A part that once had many strings does not keep the memory.
    #[test]
    fn memory_follows_the_data() {
        let data = sample(100_000, 3);
        let layout = Layout {
            class_log: 10,
            parts_log: 0,
        };
        let mut tree = Tree::default();
        tree.reset(layout);
        let mut lists = Lists::default();
        let ends = [60_000, 62_000, 64_000, 90_000, 90_000];
        let mut start = 0;
        let memory = ends.map(|end| {
            let input = Input {
                data: &data,
                base: 0,
                limits: limits(1000, 8, 64),
                layout,
                report: start,
                unfinished: u32::MAX,
                tail: start,
            };
            lists.start(layout, input, start, end);
            tree.insert::<72, 1>(input, &lists.order, 0, &mut lists.parts[0]);
            start = end;
            (tree.nodes.len(), lists.parts[0].capacity())
        });
        assert!(memory[0].0 > 60_000 && memory[0].1 > 100_000, "{memory:?}");
        // The list shrinks when the next one starts.
        assert!(memory[1].0 < 5000 && memory[2].0 < 5000, "{memory:?}");
        assert!(memory[2].1 < memory[0].1 / 10, "{memory:?}");
        assert!(memory[3].0 > 26_000, "{memory:?}");
        // So it is without a new position.
        assert!(memory[4].0 < 5000, "{memory:?}");
    }

    /// A ring grows and shrinks with its oldest node at any place, and links
    /// to nodes that are gone lead nowhere in the new one.
    #[test]
    fn a_ring_of_another_length_has_the_same_nodes() {
        let data = sample(60_000, 3);
        let limits = limits(4000, u32::MAX, 64);
        let one = find(&data, &[60_000], limits, 10, 0);
        for short in [100, 130, 170] {
            // Long pieces come after 40 short ones.
            let mut ends = vec![short];
            while let Some(end) = ends.last().filter(|&&end| end < 60_000) {
                let len = if ends.len() % 41 == 0 { 3000 } else { short };
                ends.push((end + len).min(60_000));
            }
            assert!(find(&data, &ends, limits, 10, 0) == one, "{short}");
        }
    }

    /// A part that gets few strings keeps the nodes that the first of them
    /// can reach, also if they are too far away for the last ones.
    #[test]
    fn a_part_with_few_strings_keeps_the_window() {
        let mut data = sample(11_000, 3);
        data.resize(data.len() + 5000, 7);
        let start = data.len();
        data.extend_from_within(2000..2500);
        data.resize(data.len() + 10_000, 7);
        let limits = limits(16_000, 64, 64);
        let one = find(&data, &[data.len()], limits, 10, 1);
        assert!(matches!(one[start].last(), Some((64, 5000..))));
        let two = find(&data, &[start, data.len()], limits, 10, 1);
        assert!(two == one);
    }

    /// The trees forget what the window has lost: one that starts later
    /// finds the same from then on.
    #[test]
    fn a_window_of_data_is_enough_to_start() {
        let data = sample(6000, 9);
        let limits = limits(1000, 8, 64);
        let all = find(&data, &[2000, 4000, 6000], limits, 10, 1);
        let late = find(&data[3000..], &[1000, 3000], limits, 10, 1);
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
