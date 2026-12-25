//! Where one block should end and the next one start.
//!
//! All literals of a block share a code, and so do its lengths and offsets.
//! Where the data changes, a new block with codes of its own can save more
//! than their description takes. The places between the tokens of a parse
//! that are about [`Splitter::STEP`] bytes apart are the choices, and the
//! ones that make the sum of all blocks the smallest win.

use alloc::vec::Vec;

use super::fse::SYMBOLS;
use super::matches::Token;
use super::prices::{Stats, UNIT, entropy};
use crate::zstd::frame::BLOCK_MAX;

/// The bits of a block apart from its symbols and codes: the headers of the
/// block and of its sections, and the bits to fill up the last bytes.
const BLOCK: u64 = 96 * UNIT as u64;

/// A place where a block could end.
#[derive(Clone, Debug)]
struct Place {
    /// The number of bytes and of tokens before it, and what these have.
    at: usize,
    tokens: usize,
    stats: Stats,
    /// The least price of all before it, and where the last block of that
    /// starts.
    price: u64,
    last: usize,
}

#[derive(Clone, Debug)]
pub(super) struct Splitter {
    places: Vec<Place>,
    /// The ends of the blocks: the bytes and the tokens before each.
    pub(super) ends: Vec<(usize, usize)>,
}

/// About the bits of the symbols between two places and of their codes. The
/// extra bits are the same wherever the blocks end.
fn price(from: &Stats, to: &Stats) -> u64 {
    fn part<const N: usize>(from: &[u32; N], to: &[u32; N]) -> u64 {
        let mut counts = *to;
        for (count, before) in counts.iter_mut().zip(from) {
            *count -= before;
        }
        entropy(&counts)
    }
    let codes = from.codes.iter().zip(&to.codes);
    let codes = codes.map(|(from, to): (&[u32; SYMBOLS], _)| part(from, to));
    part(&from.literals, &to.literals) + codes.sum::<u64>()
}

impl Splitter {
    /// About how far the places are apart.
    const STEP: usize = 4 << 10;

    pub(super) const fn new() -> Self {
        Self {
            places: Vec::new(),
            ends: Vec::new(),
        }
    }

    /// Finds the best blocks for `tokens`, which stand for the data from
    /// `start` on: a single empty one if there are none.
    pub(super) fn split(&mut self, data: &[u8], start: usize, tokens: &[Token]) {
        self.places.clear();
        self.ends.clear();
        let mut place = Place {
            at: 0,
            tokens: 0,
            stats: Stats::EMPTY,
            price: 0,
            last: 0,
        };
        self.places.push(place.clone());
        let mut before = 0;
        for (index, token) in tokens.iter().enumerate() {
            // A token that is too long for the step has a place on both
            // sides, so that a block with it alone has at most 128 KiB.
            let next = place.at + token.size();
            if next - before > Self::STEP && place.at > before {
                before = place.at;
                self.places.push(place.clone());
            }
            place.stats.count(data, start + place.at, token);
            (place.at, place.tokens) = (next, index + 1);
        }
        if place.at > before {
            self.places.push(place);
        }
        for index in 1..self.places.len() {
            let (earlier, rest) = self.places.split_at_mut(index);
            let Some(place) = rest.first_mut() else {
                break;
            };
            place.price = u64::MAX;
            for (last, from) in earlier.iter().enumerate().rev() {
                if place.at - from.at > BLOCK_MAX {
                    break;
                }
                let price = from.price + BLOCK + price(&from.stats, &place.stats);
                if price < place.price {
                    (place.price, place.last) = (price, last);
                }
            }
        }
        let mut index = self.places.len() - 1;
        while index > 0 {
            let place = &self.places[index];
            self.ends.push((place.at, place.tokens));
            index = place.last;
        }
        self.ends.reverse();
        if self.ends.is_empty() {
            self.ends.push((0, 0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tokens with this number of literals and match length for all of a
    /// block.
    fn tokens(len: usize, literals: u32, match_len: u32) -> Vec<Token> {
        let token = Token {
            literals,
            offset: 7,
            offset_value: 10,
            len: match_len,
        };
        alloc::vec![token; len.div_ceil(token.size())]
    }

    fn split(data: &[u8], tokens: &[Token]) -> Vec<(usize, usize)> {
        let mut splitter = Splitter::new();
        splitter.split(data, 0, tokens);
        let ends = &splitter.ends;
        // Every end is that of a token.
        let (mut before, mut at, mut sum) = (0, 0, 0);
        for &(end, last) in ends {
            sum += tokens[at..last].iter().map(Token::size).sum::<usize>();
            assert_eq!(end, sum);
            assert!((1..=BLOCK_MAX).contains(&(end - before)));
            (before, at) = (end, last);
        }
        assert_eq!(at, tokens.len());
        splitter.ends
    }

    #[test]
    fn blocks_end_where_the_data_changes() {
        let mut data = alloc::vec![b'a'; 1 << 20];
        let same = tokens(100_000, 5, 5);
        assert_eq!(split(&data, &same), [(100_000, same.len())]);
        // Other literals and other lengths.
        data[50_000..].fill(b'b');
        let mut two = tokens(50_000, 4, 6);
        two.extend(tokens(50_000, 30, 20));
        let ends = split(&data, &two);
        assert!((2..=3).contains(&ends.len()), "{ends:?}");
        let near = |end: usize| end.abs_diff(50_000) <= Splitter::STEP;
        assert!(ends.iter().any(|&(end, _)| near(end)), "{ends:?}");
    }

    #[test]
    fn blocks_are_not_too_long() {
        let data = alloc::vec![b'a'; 1 << 20];
        assert_eq!(split(&data, &tokens(400_000, 5, 5)).len(), 4);
        let max = BLOCK_MAX as u32;
        for lens in [
            &[max][..],
            &[max, 5, max],
            &[5, max],
            &[max - 9, 6, 6, 6],
            &[6, 6, max - 9],
            &[5],
        ] {
            let of_len = |&len: &u32| tokens(1, 0, len)[0];
            let tokens: Vec<Token> = lens.iter().map(of_len).collect();
            split(&data, &tokens);
        }
        let mut splitter = Splitter::new();
        splitter.split(&data, 9, &[]);
        assert_eq!(splitter.ends, [(0, 0)]);
    }
}
