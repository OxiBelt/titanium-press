//! Huffman codes for literals (RFC 8878 section 4.2): their
//! construction, their description and the streams that they write.

use super::bits::Sink;
use super::fse::{DESCRIPTION_MAX, Distribution, PRICE_BITS, SYMBOLS, Table};

/// The most bits of a code.
pub(super) const BITS_MAX: u32 = 11;

/// How often each literal occurs.
pub(super) type Counts = [u32; 256];

/// The literals that occur, and the best tree over them.
pub(super) struct Tree {
    /// The literals that occur, from the rarest to the most frequent, with
    /// their counts in the bits from 8 on.
    leaves: [u32; 256],
    /// The number of leaves.
    used: usize,
    /// The number of leaves at each depth. With up to 128 Ki literals none
    /// is deeper than 24.
    depths: [u32; 32],
}

impl Tree {
    /// The tree with the fewest bits for literals that occur as often as
    /// in `counts`, where at least two do.
    pub(super) fn new(counts: &Counts) -> Self {
        let mut leaves = [0; 256];
        let mut used = 0;
        for (literal, &count) in counts.iter().enumerate() {
            leaves[used % 256] = count << 8 | literal as u32;
            used += usize::from(count != 0);
        }
        debug_assert!(used >= 2);
        leaves[..used].sort_unstable();
        Self {
            leaves,
            used,
            depths: depths(&leaves[..used]),
        }
    }

    /// The least limit of the code length that has enough codes.
    pub(super) const fn least_limit(&self) -> u32 {
        usize::BITS - (self.used - 1).leading_zeros()
    }

    /// The bits of all literals with the best code, however long its codes
    /// are.
    pub(super) fn bits(&self) -> u32 {
        let mut leaves = self.leaves[..self.used].iter();
        let mut bits = 0;
        for (depth, &number) in self.depths.iter().enumerate().rev() {
            let leaves = leaves.by_ref().take(number as usize);
            bits += depth as u32 * leaves.map(|leaf| leaf >> 8).sum::<u32>();
        }
        bits
    }

    /// For each limit from `least` to `most`, the code lengths with the
    /// fewest bits where none is longer. A limit that changes nothing is
    /// left out.
    pub(super) fn lens(&self, least: u32, most: u32) -> impl Iterator<Item = Lens> {
        debug_assert!(self.least_limit() <= least && least <= most && most <= BITS_MAX);
        let deepest = self.depths.iter().rposition(|&leaves| leaves != 0);
        let deepest = deepest.unwrap_or(0) as u32;
        let packages = (least < deepest)
            .then(|| Packages::new(&self.leaves[..self.used], most.min(deepest - 1)));
        (least..=most.min(deepest).max(least)).map(move |limit| match &packages {
            Some(packages) if limit < deepest => self.assign(&packages.lengths(limit)),
            _ => self.assign(&self.depths[..=BITS_MAX as usize]),
        })
    }

    /// Gives the literals codes of the given lengths: `numbers[len]` of
    /// them get one of `len` bits, and the rarest the longest.
    fn assign(&self, numbers: &[u32]) -> Lens {
        let mut lens = [0; 256];
        let mut leaves = self.leaves[..self.used].iter();
        for (len, &number) in numbers.iter().enumerate().rev() {
            for &leaf in leaves.by_ref().take(number as usize) {
                lens[(leaf & 0xff) as usize] = len as u8;
            }
        }
        debug_assert!(leaves.next().is_none());
        Lens(lens)
    }
}

/// The number of leaves at each depth of the best tree over `leaves`,
/// which have their counts in the bits from 8 on, in increasing order.
fn depths(leaves: &[u32]) -> [u32; 32] {
    // Each inner node joins the two lightest of the leaves and inner nodes
    // that are left. The inner nodes come in increasing order too.
    let mut weights = [u32::MAX; 257];
    for (weight, &leaf) in weights.iter_mut().zip(leaves) {
        *weight = leaf >> 8;
    }
    let mut nodes = [u32::MAX; 256];
    let mut parents = [0u8; 256];
    let mut leaf_parents = [0u8; 256];
    let (mut leaf, mut node) = (0, 0);
    let count = leaves.len() - 1;
    for next in 0..count {
        let mut sum = 0;
        for _ in 0..2 {
            let (a, b) = (weights[leaf % 257], nodes[node % 256]);
            if a <= b {
                sum += a;
                leaf_parents[leaf % 256] = next as u8;
                leaf += 1;
            } else {
                sum += b;
                parents[node % 256] = next as u8;
                node += 1;
            }
        }
        nodes[next % 256] = sum;
    }
    let mut depths = [0u8; 256];
    for node in (0..count - 1).rev() {
        depths[node] = depths[usize::from(parents[node])] + 1;
    }
    let mut numbers = [0; 32];
    for &parent in &leaf_parents[..leaves.len()] {
        numbers[usize::from(depths[usize::from(parent)] + 1) % 32] += 1;
    }
    numbers
}

/// The lists of the package-merge algorithm (Larmore and Hirschberg, "A
/// fast algorithm for optimal length-limited Huffman codes", 1990), from
/// which the best code lengths up to any limit can be read.
///
/// The first list has the leaves in increasing order. Each further one
/// has the leaves and the packages of two neighbors each of the list
/// before, again in increasing order.
struct Packages {
    /// For each list, whether each entry is a leaf (1) or a package (0).
    leaves: [[u8; LIST]; BITS_MAX as usize],
    used: usize,
}

/// More than the entries of a list. It is a power of two, so that a masked
/// index needs no bounds check.
const LIST: usize = 512;

impl Packages {
    /// Makes `lists` lists for `leaves`, which have their counts in the
    /// bits from 8 on.
    fn new(leaves: &[u32], lists: u32) -> Self {
        let used = leaves.len();
        let mut found = Self {
            leaves: [[1; LIST]; BITS_MAX as usize],
            used,
        };
        // Beyond the weights there is one that never comes first, and
        // before them (at -1) one that never comes last.
        let mut weights = [u32::MAX; LIST];
        weights[LIST - 1] = 0;
        let mut packages = weights;
        for (weight, &leaf) in weights.iter_mut().zip(leaves) {
            *weight = leaf >> 8;
        }
        let mut list = weights;
        let mut len = used;
        for flags in &mut found.leaves[1..lists as usize] {
            let pairs = list[..len].as_chunks::<2>().0;
            for (package, pair) in packages.iter_mut().zip(pairs) {
                *package = pair[0] + pair[1];
            }
            // Merge from both ends at once, which takes half the time as
            // each step has to wait for the one before. Of equal weights a
            // leaf comes first.
            let (mut leaf, mut package) = (0, 0);
            let (mut last_leaf, mut last_package) = (used - 1, pairs.len().wrapping_sub(1));
            len = used + pairs.len();
            for i in 0..len.div_ceil(2) {
                let (a, b) = (weights[leaf % LIST], packages[package % LIST]);
                let is_leaf = a <= b;
                list[i % LIST] = a.min(b);
                flags[i % LIST] = u8::from(is_leaf);
                leaf += usize::from(is_leaf);
                package += usize::from(!is_leaf);

                let (a, b) = (weights[last_leaf % LIST], packages[last_package % LIST]);
                let is_leaf = a > b;
                list[(len - 1 - i) % LIST] = a.max(b);
                flags[(len - 1 - i) % LIST] = u8::from(is_leaf);
                last_leaf = last_leaf.wrapping_sub(usize::from(is_leaf));
                last_package = last_package.wrapping_sub(usize::from(!is_leaf));
            }
        }
        found
    }

    /// The number of codes of each length in the best code with lengths up
    /// to `limit`, which is at most the number of lists.
    fn lengths(&self, limit: u32) -> [u32; BITS_MAX as usize + 1] {
        // The first `2 * used - 2` entries of the last list are the
        // solution. A leaf has as many bits as there are lists with it
        // among these entries, or in their packages.
        let mut lengths = [0; BITS_MAX as usize + 1];
        let mut entries = 2 * self.used - 2;
        let mut before = self.used;
        for (len, list) in self.leaves[..limit as usize].iter().rev().enumerate() {
            let leaves = list[..entries].iter().map(|&leaf| usize::from(leaf)).sum();
            lengths[len] = (before - leaves) as u32;
            before = leaves;
            entries = 2 * (entries - leaves);
        }
        lengths[limit as usize] = before as u32;
        lengths
    }
}

/// More than the bytes of any description of a code, and [`Sink::MARGIN`].
pub(super) const TREE_MAX: usize = 256;

/// The bits of the code of each literal, 0 for those without one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Lens([u8; 256]);

impl Lens {
    /// The bits of the literals counted in `counts`.
    pub(super) fn bits(&self, counts: &Counts) -> u32 {
        (counts.iter().zip(&self.0))
            .map(|(&count, &len)| count * u32::from(len))
            .sum()
    }

    /// Whether every literal counted in `counts` has a code.
    pub(super) fn has(&self, counts: &Counts) -> bool {
        (counts.iter().zip(&self.0))
            .fold(true, |all, (&count, &len)| all & (count == 0 || len != 0))
    }

    /// Writes the description of the code (section 4.2.1) and returns its
    /// length in bytes, or `None` if the format has none.
    pub(super) fn describe(&self, out: &mut [u8; TREE_MAX]) -> Option<usize> {
        let longest = self.0.iter().fold(0, |longest, &len| longest.max(len));
        let last = self.0.iter().rposition(|&len| len != 0)?;
        // The weight of the last literal follows from the others.
        let mut weights = [0u8; 256];
        let mut counts = [0u32; SYMBOLS];
        for (weight, &len) in weights.iter_mut().zip(&self.0[..last]) {
            *weight = if len == 0 { 0 } else { longest + 1 - len };
            counts[usize::from(*weight) % SYMBOLS] += 1;
        }
        let weights = &weights[..last];
        // Up to 128 weights may have 4 bits each. A coded description is
        // always longer for up to 3 of them.
        let direct = (last <= 128).then(|| last.div_ceil(2));
        let coded = (last > 3).then(|| code_weights(weights, counts, &mut out[1..]));
        if let Some(coded) = coded.filter(|&coded| coded < direct.unwrap_or(128)) {
            out[0] = coded as u8;
            return Some(1 + coded);
        }
        let direct = direct?;
        out[0] = 127 + last as u8;
        for (byte, pair) in out[1..].iter_mut().zip(weights.chunks(2)) {
            *byte = pair[0] << 4 | pair.get(1).copied().unwrap_or(0);
        }
        Some(1 + direct)
    }
}

/// Writes `weights`, at least two, as a distribution and a stream with two
/// states that take turns (section 4.2.1.2), and returns the length.
/// `counts` tells how often each weight occurs.
fn code_weights(weights: &[u8], mut counts: [u32; SYMBOLS], out: &mut [u8]) -> usize {
    let mut total = weights.len() as u32;
    if counts.contains(&total) {
        // All are the same, but a distribution has two symbols at least.
        counts[usize::from(weights[0] == 0)] += 1;
        total += 1;
    }
    // The format allows accuracy logs up to 6.
    let [five, six] = [5, 6].map(|log| {
        let distribution = Distribution::new(&counts, total, log);
        let mut description = [0; DESCRIPTION_MAX];
        let len = distribution.describe(&mut description);
        let bits = distribution.price(&counts) + ((8 * len as u32 + 2 * log) << PRICE_BITS);
        (bits, distribution, description, len)
    });
    let (_, distribution, description, len) = if six.0 < five.0 { six } else { five };
    let table = Table::new(&distribution);
    out[..len].copy_from_slice(&description[..len]);
    let mut sink = Sink::new(len);
    // The first state belongs to the first weight. The decoder ends when
    // there are not enough bits left to leave a state, so the states of the
    // last two weights must take some.
    let mut states = [0; 2];
    let (first, last) = weights.split_at(weights.len() - 2);
    for (i, &weight) in last.iter().enumerate() {
        states[(first.len() + i) % 2] = table.start(usize::from(weight));
    }
    for (i, &weight) in first.iter().enumerate().rev() {
        states[i % 2] = table.encode(&mut sink, states[i % 2], usize::from(weight));
        sink.flush(out);
    }
    table.end(&mut sink, states[1]);
    table.end(&mut sink, states[0]);
    sink.close(out)
}

/// A code for literals.
#[derive(Clone, Debug)]
pub(super) struct Code {
    lens: Lens,
    /// The code of each literal in the highest bits, and its length in the
    /// lowest byte. The entry of a literal without a code means nothing.
    entries: [u64; 256],
}

/// The literals between two flushes.
const GROUP: usize = 5;
const _: () = assert!(GROUP as u32 * BITS_MAX <= Sink::ROOM);

impl Code {
    /// A code without literals.
    pub(super) const EMPTY: Self = Self {
        lens: Lens([0; 256]),
        entries: [0; 256],
    };

    /// The code lengths.
    pub(super) const fn lens(&self) -> &Lens {
        &self.lens
    }

    /// Turns this into the code with the given lengths (section 4.2.1.3).
    pub(super) fn build(&mut self, lens: Lens) {
        // The longest codes come first, from 0 on, and the codes of each
        // length in the order of their literals. In the highest bits of a
        // word a code is followed by all the words that start with it.
        let mut numbers = [0u64; 16];
        for &len in &lens.0 {
            numbers[usize::from(len) % 16] += 1;
        }
        let mut next = [0u64; 16];
        let mut at = 0;
        for len in (1..=BITS_MAX as usize).rev() {
            next[len] = at;
            at = at.wrapping_add(numbers[len] << ((64 - len) % 64));
        }
        for (entry, &len) in self.entries.iter_mut().zip(&lens.0) {
            let len = usize::from(len) % 16;
            *entry = next[len] | len as u64;
            next[len] = next[len].wrapping_add(1 << ((64 - len) % 64));
        }
        self.lens = lens;
    }

    /// Adds `literals` to a stream, from the last one to the first one.
    fn add(&self, sink: &mut Sink, out: &mut [u8], literals: &[u8]) {
        for group in literals.rchunks(GROUP) {
            for &literal in group.iter().rev() {
                sink.add_last_code(self.entries[usize::from(literal)]);
            }
            sink.flush(out);
        }
    }

    /// Like [`Code::add`] with one group.
    #[inline(always)]
    fn add_group(&self, sink: &mut Sink, out: &mut [u8], &[a, b, c, d, e]: &[u8; GROUP]) {
        let entry = |literal: u8| self.entries[usize::from(literal)];
        sink.add_code(entry(e));
        sink.add_code(entry(d));
        sink.add_code(entry(c));
        sink.add_code(entry(b));
        sink.add_last_code(entry(a));
        sink.flush(out);
    }

    /// Writes one stream of `literals` to `out` from `pos` on, and returns
    /// its end. It starts with the last literal, as the decoder reads it
    /// backwards. Up to 8 bytes after the end are overwritten.
    pub(super) fn encode(&self, literals: &[u8], out: &mut [u8], pos: usize) -> usize {
        let mut sink = Sink::new(pos);
        let (groups, rest) = literals.as_chunks::<GROUP>();
        self.add(&mut sink, out, rest);
        for group in groups.iter().rev() {
            self.add_group(&mut sink, out, group);
        }
        sink.close(out)
    }

    /// Like [`Code::encode`] with two streams, of which the second one
    /// starts at `next`, where the first one ends. For long ones this is
    /// faster than one after the other, as a processor can work on both at
    /// the same time.
    pub(super) fn encode_two(
        &self,
        [first, second]: [&[u8]; 2],
        out: &mut [u8],
        pos: usize,
        next: usize,
    ) -> usize {
        /// After this many groups a stream has 8 bytes at least.
        const START: usize = 16;
        const { assert!(START * GROUP >= 64) };
        let groups = first.len().min(second.len()) / GROUP;
        if groups < 2 * START {
            let end = self.encode(first, out, pos);
            debug_assert_eq!(end, next);
            return self.encode(second, out, next);
        }
        let (first, first_rest) = first.split_at(groups * GROUP);
        let (second, second_rest) = second.split_at(groups * GROUP);
        let mut one = Sink::new(pos);
        let mut two = Sink::new(next);
        self.add(&mut one, out, first_rest);
        self.add(&mut two, out, second_rest);
        let first = first.as_chunks().0.iter();
        let mut groups = first.zip(second.as_chunks().0).rev();
        for (first, second) in groups.by_ref().take(START) {
            self.add_group(&mut one, out, first);
            self.add_group(&mut two, out, second);
        }
        // The first stream will overwrite the start of the second one.
        let mut start = [0; Sink::MARGIN];
        start.copy_from_slice(&out[next..next + Sink::MARGIN]);
        for (first, second) in groups {
            self.add_group(&mut one, out, first);
            self.add_group(&mut two, out, second);
        }
        let end = one.close(out);
        debug_assert_eq!(end, next);
        out[next..next + Sink::MARGIN].copy_from_slice(&start);
        two.close(out)
    }
}

#[cfg(test)]
mod tests;
