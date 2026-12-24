//! Compresses a block segment by segment.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use super::chains::{Chains, Index};
use super::level::{Search, Settings};
use super::matches::Source;
use super::parse::{Finder, Parsed, Parser, Run, WARM_UP};
use super::range::{Carry, code_tokens, store};
use super::trees::{Input, Layout, Lists, Order, Tree};

/// A block is divided into segments of this size, which are parsed on their
/// own.
///
/// With `--cfg fuzzing`, as `cargo fuzz` builds it, the segments are so
/// small that the short inputs of a fuzzer have several. For the same
/// reason, the other sizes are smaller then: chunks, the dry run before a
/// segment, dictionaries, and blocks for which the options give no size.
pub(super) const SEGMENT: usize = if cfg!(fuzzing) { 1 << 11 } else { 1 << 20 };

/// How many bytes behind a segment must be there before it is compressed,
/// unless the input ends: those that the trees read.
pub(super) const LOOKAHEAD: usize = super::trees::TEXT;

/// The data around a segment.
#[derive(Clone, Copy)]
pub(super) struct Data<'a> {
    /// From the start of the block, or from [`Settings::reach`] bytes before
    /// the segment and a multiple of 4 bytes after the start of the block.
    pub(super) bytes: &'a [u8],
    /// The position of the first byte in the block.
    pub(super) base: u32,
    /// Whether the input ends with these bytes.
    pub(super) last: bool,
}

impl Settings {
    /// How many bytes before a segment the encoder looks at.
    pub(super) const fn reach(self) -> usize {
        self.dictionary as usize + WARM_UP
    }

    /// The size of the hash table of a segment for chains: a longer search
    /// is worth more misses of the cache to meet fewer other strings.
    pub(super) fn chain_log(self) -> u32 {
        let log = self.dictionary.ilog2();
        (log - 2).clamp(18, 20).min(log)
    }
}

/// Appends the chunks for what the parser made of the segment at `at`.
pub(super) fn code(carry: &mut Carry, block: &[u8], at: usize, parsed: &Parsed, out: &mut Vec<u8>) {
    for (at, run, tokens) in parsed.runs_from(at) {
        match run {
            Run::Stored(len) => store(carry, &block[at..at + len], out),
            Run::Tokens(_) => code_tokens(carry, block, at, tokens, out),
        }
    }
}

/// Compresses the segments of a block one after the other.
pub(super) struct Serial {
    settings: Settings,
    layout: Layout,
    trees: Vec<Tree>,
    /// The positions that the trees have.
    found: u32,
    lists: Lists,
    before: Lists,
    indexes: VecDeque<Index>,
    parser: Parser,
    parsed: Parsed,
    carry: Carry,
}

impl Serial {
    pub(super) fn new() -> Self {
        let settings = super::Level::DEFAULT.settings();
        Self {
            settings,
            layout: Layout::new(1),
            trees: Vec::new(),
            found: 0,
            lists: Lists::default(),
            before: Lists::default(),
            indexes: VecDeque::new(),
            parser: Parser::new(),
            parsed: Parsed::default(),
            carry: Carry::new(),
        }
    }

    /// Starts a block.
    pub(super) fn start_block(&mut self, settings: Settings) {
        self.settings = settings;
        self.layout = Layout::new(settings.dictionary as usize);
        self.carry.start_block();
        self.found = 0;
        match settings.search {
            Search::Chain => self.indexes.clear(),
            Search::Tree => {
                self.trees.resize_with(self.layout.parts(), Tree::default);
                for tree in &mut self.trees {
                    tree.reset(self.layout);
                }
            }
        }
    }

    /// Appends the chunks of the segment from position `start` to `end` of
    /// the block.
    pub(super) fn segment(&mut self, data: Data<'_>, start: u32, end: u32, out: &mut Vec<u8>) {
        let source = Source {
            block: data.bytes,
            end: (end - data.base) as usize,
            nice: self.settings.nice,
            base: data.base,
        };
        let at = (start - data.base) as usize;
        let fresh = start == 0;
        match self.settings.search {
            Search::Chain => {
                self.index(data, start, end);
                let chains = Chains {
                    indexes: self.indexes.iter().collect(),
                    dictionary: self.settings.dictionary,
                    depth: self.settings.depth,
                };
                let finder = Finder::Chains(chains);
                self.parser
                    .parse(source, &finder, at, fresh, &mut self.parsed);
            }
            Search::Tree => {
                self.find(data, start, end);
                let finder = Finder::Lists(&self.lists, Some(&self.before));
                self.parser
                    .parse(source, &finder, at, fresh, &mut self.parsed);
            }
        }
        code(&mut self.carry, data.bytes, at, &self.parsed, out);
    }

    /// Makes the index of a segment and lets go of those out of reach.
    /// Short segments, as after a flush, share one: with an index for each,
    /// their tables would need far more memory than the data.
    fn index(&mut self, data: Data<'_>, start: u32, end: u32) {
        if let Some(last) = self.indexes.back_mut()
            && (end - last.first()) as usize <= SEGMENT
        {
            last.extend(data.bytes, data.base, end);
            return;
        }
        let mut index = match self.indexes.front() {
            Some(first) if start - first.end() >= self.settings.dictionary => {
                self.indexes.pop_front().unwrap_or_default()
            }
            _ => Index::default(),
        };
        index.make(data.bytes, data.base, start, end, self.settings.chain_log());
        self.indexes.push_back(index);
    }

    /// Finds the matches of a segment.
    fn find(&mut self, data: Data<'_>, start: u32, end: u32) {
        core::mem::swap(&mut self.lists, &mut self.before);
        let input = Input {
            data: data.bytes,
            base: data.base,
            settings: self.settings,
            layout: self.layout,
            report: start,
            tail: end.saturating_sub(WARM_UP as u32).max(start),
        };
        let to = insert_end(data, end);
        self.lists.start(self.layout, input, self.found, to);
        self.found = to.max(self.found);
        for (part, tree) in self.trees.iter_mut().enumerate() {
            let positions = self.lists.order.positions(part);
            let list = &mut self.lists.parts[part];
            self.lists.tails[part] = tree.insert(input, positions, list);
        }
    }
}

/// Up to where the trees can take the positions of a segment that ends at
/// `end`. A string of a position near the end of the data can only be
/// compared in full when more of the input is there, unless there is none.
pub(super) fn insert_end(data: Data<'_>, end: u32) -> u32 {
    if data.last {
        end
    } else {
        let whole = data.bytes.len().saturating_sub(LOOKAHEAD - 1) as u32;
        end.min(data.base + whole)
    }
}

impl Lists {
    /// Sorts the positions from `found` to `to`, and makes room for the
    /// lists of those from [`Input::report`] on.
    pub(super) fn start(&mut self, layout: Layout, input: Input<'_>, found: u32, to: u32) {
        let mut order = core::mem::take(&mut self.order);
        Order::sort(&mut order, layout, input.data, input.base, found, to);
        self.first = input.report;
        self.end = order.end().max(input.report);
        self.tail = input.tail;
        self.order = order;
        self.parts.resize_with(layout.parts(), Vec::new);
        self.parts.iter_mut().for_each(Vec::clear);
        self.tails.clear();
        self.tails.resize(layout.parts(), 0);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::Level;
    use super::super::maps::{HIGHEST, LOWEST, Map};
    use super::super::matches::REACH;
    use super::super::matches::tests::sample;
    use super::super::model::{Model, Place, Token};
    use super::super::range::Reset;
    use super::*;

    /// Data with stretches that cannot be compressed.
    pub(in super::super) fn noisy(len: usize) -> Vec<u8> {
        let mut data = sample(len, 21);
        for (k, byte) in data.iter_mut().enumerate() {
            if k / 9000 % 2 == 1 {
                let hash = (k as u32).wrapping_mul(0x9E37_79B1);
                *byte = (hash ^ hash >> 15).wrapping_mul(0x85EB_CA77).to_be_bytes()[0];
            }
        }
        data
    }

    /// Always the same random numbers.
    fn random() -> impl FnMut() -> u32 {
        let mut state = 1_u64;
        move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 20) as u32
        }
    }

    /// Lines with hashes.
    fn hashes(len: usize) -> Vec<u8> {
        let mut random = random();
        let mut data = Vec::new();
        while data.len() < len {
            data.extend(b"sha256: ");
            data.extend((0..64).map(|_| b"0123456789abcdef"[random() as usize % 16]));
            data.push(b'\n');
        }
        data.truncate(len);
        data
    }

    /// Rows with a time and one of a few numbers.
    fn rows(len: usize) -> Vec<u8> {
        let mut random = random();
        let numbers: Vec<_> = (0..300).map(|_| random()).collect();
        let mut data = Vec::new();
        while data.len() < len {
            let time = 1_700_000_000 + data.len() as u32 / 32;
            data.extend(time.to_le_bytes());
            data.extend(numbers[random() as usize % 300].to_le_bytes());
        }
        data.truncate(len);
        data
    }

    /// Follows the tokens of a segment with what its parser can know, and
    /// checks that they stand for the data.
    fn check(data: &[u8], start: usize, end: usize, parsed: &Parsed) {
        let mut place = if start == 0 {
            Place::START
        } else {
            Place::UNKNOWN
        };
        let mut at = start;
        let mut tokens = parsed.tokens.iter();
        for &run in &parsed.runs {
            let Run::Tokens(count) = run else {
                if let Run::Stored(len) = run {
                    at += len;
                    place = Place::START;
                }
                continue;
            };
            for &token in tokens.by_ref().take(count) {
                let len = token.len as usize;
                if !token.is_literal() {
                    let distance = match token.back {
                        back @ 0..4 => place.reps[back as usize],
                        back => back - 4,
                    };
                    let older = at.checked_sub(distance as usize + 1).unwrap();
                    for k in 0..len {
                        assert_eq!(data[older + k], data[at + k], "{at} {token:?}");
                    }
                }
                place.advance(token);
                at += len;
            }
        }
        assert_eq!(at, end);
        assert_eq!(tokens.next(), None);
    }

    /// Lets a state learn from what the parser made of a segment.
    fn replay(carry: &mut Carry, data: &[u8], at: usize, parsed: &Parsed) {
        for (mut at, run, tokens) in parsed.runs_from(at) {
            if matches!(run, Run::Stored(_)) {
                carry.pass_stored();
            }
            for &token in tokens {
                carry.place.code(&mut carry.model, data, at, token);
                at += token.len as usize;
            }
        }
    }

    /// The maps give what coding a segment leaves, whatever was before it.
    /// Short segments may have too few tokens to forget all of that, and the
    /// last one has several runs of stored data.
    #[test]
    fn maps_hold_for_every_state_before() {
        let mut seed = 1_u32;
        let mut below = |end: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 8) as usize % end
        };
        let mut data = sample(30_000, 21);
        for text in [40_000, 5000] {
            data.extend((0..150_000).map(|_| below(256) as u8));
            data.extend(sample(text, 21));
        }
        let mut ends = vec![1];
        for most in [3, 30, 3000].into_iter().cycle() {
            match ends[ends.len() - 1] {
                last if last < 30_000 => ends.push(last + 1 + below(most)),
                _ => break,
            }
        }
        ends.push(data.len());
        for level in [1, 4] {
            let mut serial = Serial::new();
            serial.start_block(Level::new(level).unwrap().settings());
            let source = Data {
                bytes: &data,
                base: 0,
                last: true,
            };
            serial.segment(source, 0, 1, &mut Vec::new());
            let mut few = 0;
            for (start, end) in ends.iter().copied().zip(ends[1..].iter().copied()) {
                serial.segment(source, start as u32, end as u32, &mut Vec::new());
                let parsed = &serial.parsed;
                few += usize::from(parsed.tokens.len() < 3);
                let map = Map::new(&data, start, parsed);
                for kind in 0..4 {
                    let mut coded = Carry::new();
                    if kind != 0 {
                        coded.reset = Reset::Nothing;
                        coded.place.state = below(12) as u8;
                        coded.place.reps = [9, 7, 5, 3].map(|most| below(start.min(most)) as u32);
                        coded.model.table.fill_with(|| match kind {
                            1 => LOWEST,
                            2 => HIGHEST,
                            _ => LOWEST + below(usize::from(HIGHEST - LOWEST) + 1) as u16,
                        });
                    }
                    let mut mapped = coded.clone();
                    code(&mut coded, &data, start, parsed, &mut Vec::new());
                    map.apply(&mut mapped, &data, start, parsed);
                    assert!(mapped == coded, "{level} {start} {end}");
                }
            }
            let runs = serial.parsed.runs.iter();
            let stored = runs.filter(|run| matches!(run, Run::Stored(_))).count();
            assert!(few > 5 && stored > 1, "{few} {stored}");
        }
    }

    #[test]
    fn segments_are_parsed_alone_and_coded_with_the_whole_state() {
        let data = noisy(60_000);
        for level in [0, 3, 4, 6] {
            let mut settings = Level::new(level).unwrap().settings();
            settings.dictionary = 20_000;
            let mut serial = Serial::new();
            serial.start_block(settings);
            let (mut carry, mut mapped) = (Carry::new(), Carry::new());
            let mut stored = 0;
            let ends = [1, 2, 3000, 3001, 9000, 18_000, 40_000, 60_000];
            for (start, end) in core::iter::once(0).chain(ends).zip(ends) {
                let source = Data {
                    bytes: &data[..end],
                    base: 0,
                    last: end == data.len(),
                };
                serial.segment(source, start as u32, end as u32, &mut Vec::new());
                check(&data, start, end, &serial.parsed);
                let map = Map::new(&data, start, &serial.parsed);
                map.apply(&mut mapped, &data, start, &serial.parsed);
                assert!(serial.carry == mapped, "{level} {start}");
                replay(&mut carry, &data, start, &serial.parsed);
                assert!(mapped.model == carry.model && mapped.place == carry.place);
                let runs = serial.parsed.runs.iter();
                stored += runs.filter(|run| matches!(run, Run::Stored(_))).count();
            }
            assert!(stored > 0, "{level}");
        }
    }

    /// A thread parses any segments one after the other, so what a parser
    /// makes of one must not depend on what it has seen in another.
    #[test]
    fn a_used_parser_is_as_good_as_a_new_one() {
        let mut noisy = noisy(18_000).split_off(9000).repeat(34);
        for (at, byte) in noisy.iter_mut().enumerate() {
            let twist = (at / 9000 * 77) as u8;
            *byte = (*byte ^ twist) & !24 | if at < 34_000 { 0 } else { 24 };
        }
        let short = [34_000, 36_000];
        let long = [34_000, 170_000, 306_000];
        for (level, data, ends) in [
            (0, &noisy, &short[..]),
            (4, &noisy, &short),
            (4, &noisy, &long),
            (4, &hashes(306_000), &long),
        ] {
            let source = Data {
                bytes: data,
                base: 0,
                last: true,
            };
            let [used, new] = [false, true].map(|new| {
                let mut serial = Serial::new();
                serial.start_block(Level::new(level).unwrap().settings());
                let mut start = 0;
                for (k, &end) in ends.iter().enumerate() {
                    if new && k == ends.len() - 1 {
                        serial.parser = Parser::new();
                    }
                    serial.segment(source, start, end, &mut Vec::new());
                    start = end;
                }
                serial.parsed
            });
            assert!(used.runs == new.runs && used.tokens == new.tokens);
            assert!(matches!(new.runs[..], [Run::Tokens(_)]));
        }
    }

    /// What a parser finds does not depend on the data out of its reach.
    #[test]
    fn the_reach_is_all_that_a_segment_needs() {
        let noisy = noisy(240_000);
        for (level, data, size) in [
            (1, &noisy, 40_000),
            (5, &noisy, 40_000),
            (5, &rows(396_000), 132_000),
        ] {
            let mut settings = Level::new(level).unwrap().settings();
            settings.dictionary = REACH;
            let mut whole = Serial::new();
            whole.start_block(settings);
            let mut sliding = Serial::new();
            sliding.start_block(settings);
            for start in (0..data.len()).step_by(size) {
                let end = start + size;
                let base = start.saturating_sub(settings.reach()) & !3;
                let mut chunks = [Vec::new(), Vec::new()];
                let [first, second] = &mut chunks;
                for (serial, base, out) in [(&mut whole, 0, first), (&mut sliding, base, second)] {
                    let source = Data {
                        bytes: &data[base..],
                        base: base as u32,
                        last: true,
                    };
                    serial.segment(source, start as u32, end as u32, out);
                }
                assert!(chunks[0] == chunks[1], "{level} {start}");
            }
        }
    }

    #[test]
    fn short_segments_share_an_index() {
        let data = noisy(20_000);
        let mut serial = Serial::new();
        serial.start_block(Level::FASTEST.settings());
        let mut start = 0;
        for len in [1, 2, 3, 4, 100].into_iter().cycle() {
            let end = data.len().min(start + len);
            let source = Data {
                bytes: &data[..end],
                base: 0,
                last: false,
            };
            serial.segment(source, start as u32, end as u32, &mut Vec::new());
            check(&data, start, end, &serial.parsed);
            start = end;
            if end == data.len() {
                break;
            }
        }
        assert_eq!(serial.indexes.len(), 1);
    }

    /// The kind of the first token is all that the state before a segment
    /// can change, and only until there have been three tokens.
    #[test]
    fn states_agree_after_three_tokens() {
        let kinds = [
            Token::LITERAL,
            Token { back: 9, len: 5 },
            Token { back: 0, len: 5 },
            Token { back: 0, len: 1 },
        ];
        for tokens in (0..32).map(|k| [kinds[k % 2], kinds[k / 2 % 4], kinds[k / 8]]) {
            let states = (0..12).map(|state| {
                let mut place = Place {
                    state,
                    reps: [9; 4],
                };
                tokens.iter().for_each(|&token| place.advance(token));
                place.state
            });
            let states: Vec<_> = states.collect();
            assert!(states.iter().all(|&state| state == states[0]), "{tokens:?}");
        }
    }

    #[test]
    fn a_new_model_has_not_learned() {
        let mut model = Model::new();
        let new = model.clone();
        let mut place = Place::START;
        place.code(&mut model, b"a", 0, Token::LITERAL);
        assert!(model != new);
        model.reset();
        assert!(model == new);
    }

    /// What a parser learns before a segment is no worse than what it would
    /// learn in the first one, where nothing is known yet. Both kinds of
    /// data have a short match far back nearly everywhere. The digits of
    /// hashes cost less as literals, but not in a new model. The second half
    /// of the rows costs less as such a match.
    #[test]
    fn a_later_segment_costs_no_more_than_the_first() {
        const SIZE: usize = 132_000;
        for data in [hashes(2 * SIZE), rows(2 * SIZE)] {
            let source = Data {
                bytes: &data,
                base: 0,
                last: true,
            };
            let mut serial = Serial::new();
            serial.start_block(Level::new(4).unwrap().settings());
            let [first, second] = [0, SIZE as u32].map(|start| {
                let mut out = Vec::new();
                serial.segment(source, start, start + SIZE as u32, &mut out);
                out.len()
            });
            assert!(second <= first, "{first} {second}");
        }
    }
}
