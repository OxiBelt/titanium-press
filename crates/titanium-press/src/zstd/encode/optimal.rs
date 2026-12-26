//! The parser that takes the fewest bits at given prices.
//!
//! It goes over the positions of a block in order. When it comes to one, the
//! cheapest way to get there is known, and with it the last offsets and the
//! number of literals since the last match. From there it tries a literal,
//! a match of each length with each of the last offsets, and a match of each
//! length with the nearest offset that has one. Only the cheapest way to a
//! position is kept, although a dearer one could lead to a better offset to
//! repeat.

use alloc::vec::Vec;

use super::matches::{Offsets, Token, common, load_u32};
use super::prices::{Prices, TABLE_LENS};
use crate::zstd::codes::MIN_MATCH;

/// The matches at a position.
#[derive(Clone, Copy, Debug)]
pub(super) struct Choices<'a> {
    /// The nearest offset of a match of 3 bytes or more, or 0.
    pub(super) three: u32,
    /// The length of each match and its offset less one. Each one is longer
    /// than those before it and farther away.
    pub(super) matches: &'a [[u32; 2]],
}

/// Gives the matches of one position after the other.
pub(super) trait Finder {
    /// Those at the next position.
    fn next(&mut self) -> Choices<'_>;

    /// Goes past the next `count` positions.
    fn skip(&mut self, count: usize);
}

/// A position and the cheapest way to it.
#[derive(Clone, Copy, Debug)]
struct Node {
    price: u32,
    /// The match that ends here, or a length of 0 for a literal.
    len: u32,
    offset: u32,
    /// The literals since the last match. This and what follows is known when
    /// the parser comes here.
    run: u32,
    offsets: Offsets,
}

/// What the parser needs to know of a block.
#[derive(Clone, Copy, Debug)]
pub(super) struct Block<'a> {
    /// The data up to the end of the block.
    pub(super) data: &'a [u8],
    /// Where the block starts.
    pub(super) start: usize,
    /// Where the window starts: no offset goes behind it.
    pub(super) low: usize,
    /// A match of this length, or of 1023 bytes, is taken without looking
    /// further.
    pub(super) nice: u32,
}

#[derive(Clone, Debug)]
pub(super) struct Optimal {
    nodes: Vec<Node>,
}

impl Optimal {
    pub(super) const fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    /// Appends the tokens of the cheapest parse of `block` to `tokens`. The
    /// block starts with `offsets`, which become those after it.
    pub(super) fn parse(
        &mut self,
        block: Block<'_>,
        prices: &Prices,
        finder: &mut impl Finder,
        offsets: &mut Offsets,
        tokens: &mut Vec<Token>,
    ) {
        let Block {
            data,
            start,
            low,
            nice,
        } = block;
        let nice = nice.min(TABLE_LENS as u32 - 1);
        let size = data.len() - start;
        self.nodes.clear();
        let unknown = Node {
            price: u32::MAX,
            len: 0,
            offset: 0,
            run: 0,
            offsets: *offsets,
        };
        self.nodes.resize(size + 1, unknown);
        let nodes = &mut self.nodes[..];
        let no_run = prices.run(0);
        // The length of the run before the next match is in the price of
        // every position.
        nodes[0].price = no_run;
        let mut i = 0;
        while i < size {
            let mut node = nodes[i];
            if i > 0 {
                let before = nodes[i - node.len.max(1) as usize];
                (node.run, node.offsets) = (before.run, before.offsets);
                if node.len == 0 {
                    node.run += 1;
                } else {
                    node.offsets.take(node.offset, node.run as usize);
                    node.run = 0;
                }
                nodes[i] = node;
            }
            let at = start + i;
            let literal = node.price - prices.run(node.run)
                + prices.literals[usize::from(data[at])]
                + prices.run(node.run + 1);
            let next = &mut nodes[i + 1];
            if literal < next.price {
                (next.price, next.len) = (literal, 0);
            }

            let left = (size - i) as u32;
            let price = node.price + no_run;
            // The longest match so far, and the length from which on the
            // others have something new.
            let mut longest = Step { len: 0, offset: 0 };
            let mut known = MIN_MATCH - 1;
            if left >= 4 {
                let own = load_u32(data, at);
                for (value, offset) in (1..).zip(node.offsets.choices(node.run)) {
                    if offset.wrapping_sub(1) >= at.saturating_sub(low) as u32 {
                        continue;
                    }
                    let earlier = at - offset as usize;
                    if (load_u32(data, earlier) ^ own) << 8 != 0 {
                        continue;
                    }
                    let len = common(data, earlier, at) as u32;
                    if len > longest.len {
                        longest = Step { len, offset };
                    }
                    if len < nice {
                        let price = price + prices.offset(value);
                        relax(&mut nodes[i..], prices, price, offset, MIN_MATCH, len);
                    }
                }
                known = known.max(longest.len);
            }
            let Choices { three, matches } = finder.next();
            if three != 0 && known < 3 && left >= 3 {
                // If it is longer, it is among the others, unless their
                // search did not know the last positions.
                let near = matches.first().is_none_or(|first| three <= first[1]);
                let len = if near && left >= 4 {
                    common(data, at - three as usize, at) as u32
                } else {
                    3
                };
                if len > longest.len {
                    longest = Step { len, offset: three };
                }
                if len < nice {
                    let price = price + prices.offset(three + 3);
                    relax(&mut nodes[i..], prices, price, three, 3, len);
                }
                known = len;
            }
            for &[len, distance] in matches {
                let offset = distance + 1;
                if len > known {
                    let mut len = len.min(left);
                    if len >= nice {
                        // The search went no further.
                        len = common(data, at - offset as usize, at) as u32;
                    }
                    if len > longest.len {
                        longest = Step { len, offset };
                    }
                    if len >= nice {
                        break;
                    }
                    if len > known {
                        let price = price + prices.offset(offset + 3);
                        relax(&mut nodes[i..], prices, price, offset, known + 1, len);
                        known = len;
                    }
                }
            }
            i += 1;
            if longest.len >= nice {
                let Step { len, offset } = longest;
                let choices = node.offsets.choices(node.run);
                let value = match choices.iter().position(|&choice| choice == offset) {
                    Some(index) => index as u32 + 1,
                    None => offset + 3,
                };
                let end = i - 1 + len as usize;
                let price = price + prices.offset(value) + prices.len(len);
                (nodes[end].price, nodes[end].len, nodes[end].offset) = (price, len, offset);
                finder.skip(end - i);
                i = end;
            }
        }
        self.trace(offsets, tokens);
    }

    /// Appends the tokens on the way to the last position.
    fn trace(&self, offsets: &mut Offsets, tokens: &mut Vec<Token>) {
        let first = tokens.len();
        let mut at = self.nodes.len() - 1;
        let mut token = Token::NONE;
        while at > 0 {
            let node = self.nodes[at];
            if node.len == 0 {
                token.literals += 1;
                at -= 1;
                continue;
            }
            if token.literals > 0 || token.len > 0 {
                tokens.push(token);
            }
            token = Token {
                literals: 0,
                offset: node.offset,
                offset_value: 0,
                len: node.len,
            };
            at -= node.len as usize;
        }
        if token.literals > 0 || token.len > 0 {
            tokens.push(token);
        }
        tokens[first..].reverse();
        for token in &mut tokens[first..] {
            if token.len > 0 {
                token.offset_value = offsets.take(token.offset, token.literals as usize);
            }
        }
    }
}

/// A match.
#[derive(Clone, Copy)]
struct Step {
    len: u32,
    offset: u32,
}

/// Takes a match from the first of `nodes` to those from `from` to `to`
/// further on, where that is cheaper. `price` is without its length.
#[inline(always)]
fn relax(nodes: &mut [Node], prices: &Prices, price: u32, offset: u32, from: u32, to: u32) {
    let range = from as usize..to as usize + 1;
    let ends = nodes[range.clone()].iter_mut();
    for (len, (node, more)) in (from..).zip(ends.zip(&prices.lens[range])) {
        let price = price + more;
        if price < node.price {
            (node.price, node.len, node.offset) = (price, len, offset);
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::prices::Stats;
    use super::super::segment::tests::sample;
    use super::*;

    /// The nearest match of each length, found without any table.
    #[derive(Clone)]
    pub(in super::super) struct Naive<'a> {
        data: &'a [u8],
        at: usize,
        reach: usize,
        matches: Vec<[u32; 2]>,
    }

    impl<'a> Naive<'a> {
        pub(in super::super) fn new(data: &'a [u8], at: usize, reach: usize) -> Self {
            Self {
                data,
                at,
                reach,
                matches: Vec::new(),
            }
        }
    }

    impl Finder for Naive<'_> {
        fn next(&mut self) -> Choices<'_> {
            let (at, mut three, mut longest) = (self.at, 0, 3);
            self.matches.clear();
            for earlier in (at.saturating_sub(self.reach)..at).rev() {
                let len = common(self.data, earlier, at);
                if len == 3 && three == 0 && longest == 3 {
                    three = (at - earlier) as u32;
                }
                if len > longest {
                    longest = len;
                    let distance = (at - earlier - 1) as u32;
                    self.matches.push([len as u32, distance]);
                }
            }
            self.at += 1;
            Choices {
                three,
                matches: &self.matches,
            }
        }

        fn skip(&mut self, count: usize) {
            self.at += count;
        }
    }

    /// Checks that `tokens` stand for `data[start..]`, and returns their
    /// price.
    fn price(data: &[u8], start: usize, tokens: &[Token], prices: &Prices) -> u32 {
        let (mut at, mut offsets, mut sum) = (start, Offsets::FIRST, 0);
        for (index, token) in tokens.iter().enumerate() {
            let next = at + token.literals as usize;
            let literals = &data[at..next];
            sum += (literals.iter())
                .map(|&byte| prices.literals[usize::from(byte)])
                .sum::<u32>();
            sum += prices.run(token.literals);
            at += token.size();
            if token.len == 0 {
                assert_eq!(index + 1, tokens.len());
                continue;
            }
            assert!(token.len >= MIN_MATCH);
            let from = next - token.offset as usize;
            assert!((next..at).all(|to| data[to] == data[from + to - next]));
            let value = offsets.take(token.offset, token.literals as usize);
            assert_eq!(value, token.offset_value);
            sum += prices.offset(value) + prices.len(token.len);
        }
        assert_eq!(at, data.len());
        sum
    }

    fn parse(data: &[u8], start: usize, nice: u32, prices: &Prices) -> Vec<Token> {
        let block = Block {
            data,
            start,
            low: 0,
            nice,
        };
        let mut finder = Naive::new(data, start, 5000);
        let mut offsets = Offsets::FIRST;
        let mut tokens = Vec::new();
        Optimal::new().parse(block, prices, &mut finder, &mut offsets, &mut tokens);
        assert_eq!(finder.at, data.len());
        tokens
    }

    #[test]
    fn a_parse_takes_the_fewest_bits() {
        let data = sample(12_000);
        let mut prices = Prices::EMPTY;
        prices.set(&Stats::guess(&data));
        for start in [0, 4000] {
            let mut last = u32::MAX;
            for nice in [4, 8, 20, 5000] {
                let tokens = parse(&data, start, nice, &prices);
                // To look further makes it better, at least here.
                let price = price(&data, start, &tokens, &prices);
                assert!(price < last, "{start} {nice}: {price} {last}");
                last = price;
            }
            // It is better than to take the longest match at every place.
            let (mut greedy, mut offsets) = (Vec::new(), Offsets::FIRST);
            let mut finder = Naive::new(&data, start, 5000);
            let mut token = Token::NONE;
            while finder.at < data.len() {
                match finder.next().matches.last() {
                    Some(&[len, distance]) => {
                        (token.offset, token.len) = (distance + 1, len);
                        token.offset_value = offsets.take(token.offset, token.literals as usize);
                        greedy.push(token);
                        token = Token::NONE;
                        finder.skip(len as usize - 1);
                    }
                    None => token.literals += 1,
                }
            }
            greedy.extend((token.literals > 0).then_some(token));
            let greedy = price(&data, start, &greedy, &prices);
            assert!(last < greedy, "{start}: {last} {greedy}");
        }
    }

    #[test]
    fn short_and_trivial_blocks() {
        let mut prices = Prices::EMPTY;
        prices.set(&Stats::guess(b"abcdefgh"));
        let data = b"abcabcabcabcabcabcabcabd";
        for len in 0..data.len() {
            for start in 0..=len {
                let tokens = parse(&data[..len], start, 999, &prices);
                price(&data[..len], start, &tokens, &prices);
            }
        }
        let zeros = [0; 70_000];
        for nice in [30, 100_000] {
            let block = Block {
                data: &zeros,
                start: 0,
                low: 0,
                nice,
            };
            let (mut offsets, mut tokens) = (Offsets::UNKNOWN, Vec::new());
            let mut finder = Naive::new(&zeros, 0, 1);
            Optimal::new().parse(block, &prices, &mut finder, &mut offsets, &mut tokens);
            assert_eq!(tokens.len(), 1);
            assert_eq!([tokens[0].literals, tokens[0].len], [1, 69_999]);
        }
    }

    #[test]
    fn no_offset_goes_behind_the_window() {
        let data: Vec<u8> = sample(3000).repeat(2);
        let mut prices = Prices::EMPTY;
        prices.set(&Stats::guess(&data));
        for low in [0, 2000, 3500] {
            let block = Block {
                data: &data,
                start: 4000,
                low,
                nice: 50,
            };
            // The last offset at the start leads behind it.
            let mut offsets = Offsets::FIRST;
            offsets.take(3000, 1);
            let mut finder = Naive::new(&data, 4000, 4000 - low);
            let mut tokens = Vec::new();
            Optimal::new().parse(block, &prices, &mut finder, &mut offsets, &mut tokens);
            let mut at = 4000;
            let mut far = 0;
            for token in tokens {
                at += token.literals as usize;
                assert!(token.offset as usize <= at - low);
                far = far.max(token.offset);
                at += token.len as usize;
            }
            assert_eq!(far == 3000, low == 0);
        }
    }
}
