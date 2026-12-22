//! Predicts the shortest match worth taking in a block: from the block
//! before it or, at the start of a segment, from the input before it.
//!
//! An encoder that starts with a segment has not parsed the block before
//! it. So the stream parses the end of the input before the segment as two
//! short blocks that are not written ([`DRY_RUN`]). The first one takes
//! every match, the second one those that the first one predicts, and it
//! predicts the first block of the segment. One step is not always enough:
//! among many short matches the literals are few, and their long codes make
//! the short matches look cheap.

use core::ops::Range;

use super::super::window::WSIZE;
use super::{
    MIN_MATCH, MatchCosts, PROBE_BYTES, PROBE_INTERVAL, Refs, Ring, View, build_lengths,
    few_symbols,
};

/// Fewer literals than this say too little about a block.
const LITERAL_SAMPLE: u32 = 256;
/// About as many bytes of a block are counted beside its literals, and
/// a block of fewer bytes says too little.
const INPUT_SAMPLE: usize = 4096;
/// The bits, in sixteenths, of a short match in a block that had too
/// few matches to tell.
const MATCH_BITS: u32 = 18 * 16;

/// The bytes before a segment that are parsed. More of them hardly predict
/// better.
pub(super) const DRY_RUN: usize = 6 << 10;
/// The most links followed per search there. More of them predict no
/// better, and so few keep the start of a segment short at every level.
pub(super) const DRY_DEPTH: u32 = 2;
/// [`LITERAL_SAMPLE`] in the two blocks there: about as many per byte.
const DRY_LITERALS: u32 = 16;
/// The length of the first block of a segment. It is predicted from less
/// than the others, so it ends sooner. That also leaves more for the last
/// block of a whole segment, which is cut short.
pub(super) const FIRST_BLOCK: usize = 24 << 10;

// A probe before the dry run has a whole sample.
const _: () = assert!(DRY_RUN >= PROBE_BYTES);

/// The bits, in sixteenths, of a literal of a block with the given counts
/// of literals and its input at the stream offsets `block` in `ring`, in a
/// code of literals alone; 0 if the block is too short to tell. A `dry`
/// block is one before a segment.
pub(super) fn literal_bits(
    literals: &[u32; 256],
    ring: &Ring,
    block: Range<usize>,
    dry: bool,
) -> u32 {
    // A short block, as between two flushes, says too little. The ones
    // before a segment are short as well, but nothing else tells more.
    let len = block.len();
    if len < INPUT_SAMPLE && !dry {
        return 0;
    }
    // The bytes under the short matches are not always like the
    // literals between them, and a run of one byte is no measure of
    // the rest: the larger of the literals' bits and of the bits of
    // some bytes of the block counts. Where the block kept too few
    // literals to tell, its bytes decide alone.
    let mut sample = [0; 256];
    for p in block.step_by((len / INPUT_SAMPLE) | 1) {
        sample[usize::from(ring.u32_at(p as u16) as u8)] += 1;
    }
    let least = if dry { DRY_LITERALS } else { LITERAL_SAMPLE };
    code_bits(literals, least).max(code_bits(&sample, least))
}

/// The bits, in sixteenths, that one of the bytes counted in `counts`
/// takes on average in a code of its own, or 0 if they are fewer than
/// `least`, too few to tell.
fn code_bits(counts: &[u32; 256], least: u32) -> u32 {
    let total: u32 = counts.iter().sum();
    if total < least {
        return 0;
    }
    let mut lens = [0; 256];
    build_lengths(counts, 15, &mut lens);
    let bits: u64 = (counts.iter().zip(lens))
        .map(|(&count, len)| u64::from(count) * u64::from(len))
        .sum();
    (16 * bits / u64::from(total)) as u32
}

/// The shortest match worth taking in the block after one whose
/// literals take `literal_bits` each and whose short matches cost
/// `costs`: the shortest that costs less than its bytes as literals, up
/// to 9. Where the literals are of few byte values, as in DNA or digits,
/// their codes are short, and a short match costs more than the
/// literals it replaces.
pub(super) fn shortest_match(literal_bits: u32, costs: Option<MatchCosts>) -> usize {
    if literal_bits == 0 {
        return MIN_MATCH;
    }
    let costs = costs.unwrap_or([MATCH_BITS; 6]);
    (MIN_MATCH..)
        .zip(costs)
        .find(|&(len, cost)| cost < len as u32 * literal_bits)
        .map_or(9, |(len, _)| len)
}

impl<const N: usize> Refs<'_, N> {
    /// Enters the input before a segment, the first [`WSIZE`] bytes of
    /// `ring`, up to the dry run, which enters the rest: each position with
    /// the key that a parse would use there.
    pub(super) fn enter_before_segment(&mut self, ring: View<'_>) {
        let end = WSIZE - DRY_RUN;
        let mut at = 0;
        while at < end {
            let next;
            if few_symbols(ring.span(at as u16)) {
                next = end.min(at + PROBE_BYTES);
                for p in at..next {
                    self.enter::<true>(p as u16, ring);
                }
            } else {
                next = end.min(at + PROBE_INTERVAL);
                for p in at..next {
                    self.enter::<false>(p as u16, ring);
                }
            }
            at = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deflate::Level;
    use crate::deflate::encode::chain::Chain;
    use crate::deflate::encode::window::Stream;

    #[test]
    fn a_code_of_few_values_is_short() {
        let counts = |values: usize, each: u32| {
            let mut counts = [0; 256];
            counts[..values].fill(each);
            counts
        };
        // Too few to tell.
        assert_eq!(code_bits(&[0; 256], 256), 0);
        assert_eq!(code_bits(&counts(4, 63), 256), 0);
        assert_eq!(code_bits(&counts(4, 64), 256), 2 * 16);
        assert_eq!(code_bits(&counts(16, 100), 256), 4 * 16);
        assert_eq!(code_bits(&[9; 256], 256), 8 * 16);
        // Half of the bytes take one bit, the others three.
        let mut skewed = counts(5, 100);
        skewed[0] = 400;
        assert_eq!(code_bits(&skewed, 256), 2 * 16);
    }

    #[test]
    fn a_match_must_cost_less_than_its_bytes() {
        // Nothing known about the literals: every match is taken.
        assert_eq!(shortest_match(0, None), 3);
        assert_eq!(shortest_match(0, Some([1000; 6])), 3);
        // Matches of 18 bits against literals of 8, 5, 4 and 2 bits.
        assert_eq!(shortest_match(8 * 16, None), 3);
        assert_eq!(shortest_match(5 * 16, None), 4);
        assert_eq!(shortest_match(4 * 16, None), 5);
        assert_eq!(shortest_match(2 * 16, None), 9);
        // The cost of each length counts: here 3 bytes cost 14 bits,
        // and 4 to 8 bytes 20.
        let costs = Some([14 * 16, 20 * 16, 20 * 16, 20 * 16, 20 * 16, 20 * 16]);
        assert_eq!(shortest_match(5 * 16, costs), 3);
        assert_eq!(shortest_match(14 * 16 / 3, costs), 5);
        assert_eq!(shortest_match(3 * 16, costs), 7);
        assert_eq!(shortest_match(5 * 8, costs), 9);
    }

    #[test]
    fn the_input_before_a_segment_predicts_its_first_block() {
        let mut state = 21u32;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state >> 7
        };
        let noise: Vec<u8> = (0..WSIZE).map(|_| next() as u8).collect();
        let letters: Vec<u8> = (0..WSIZE).map(|_| b"ACGT"[next() as usize % 4]).collect();
        let end_in_letters = [&noise[DRY_RUN..], &letters[..DRY_RUN]].concat();
        for level in (2..=9).filter_map(Level::new) {
            let shortest = |before: &[u8]| {
                let mut stream = Stream::new(Chain::new(level.config()));
                stream.set_segment(before);
                stream.parser_mut().min_len
            };
            assert!(shortest(&letters) >= 8, "{level:?}");
            assert!(shortest(&end_in_letters) >= 8, "{level:?}");
            assert_eq!(shortest(&noise), MIN_MATCH, "{level:?}");
            // Less than a window before it: only a dictionary.
            assert_eq!(shortest(&letters[1..]), MIN_MATCH, "{level:?}");
        }
    }

    #[test]
    fn a_segment_finds_all_input_before_it() {
        // Few enough words for matches of any length, and more than five
        // letters, for the usual key.
        let text: Vec<u8> = (0..WSIZE)
            .map(|i| b"the cat sat on a mat, "[i * i / 97 % 22])
            .collect();
        for level in (2..=9).filter_map(Level::new) {
            let mut stream = Stream::new(Chain::new(level.config()));
            stream.set_segment(&text);
            let mut expected = Stream::new(Chain::new(level.config()));
            expected.set_dictionary(&text);
            let (found, expected) = (stream.parser_mut(), expected.parser_mut());
            assert!(found.tables == expected.tables, "{level:?}");
        }
    }
}
