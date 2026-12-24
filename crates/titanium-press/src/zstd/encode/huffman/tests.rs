use super::super::spec::{self, Random};
use super::*;

/// Counts of different kinds: equal ones, any numbers, and Fibonacci
/// numbers, which have the deepest trees.
fn all_counts() -> Vec<Counts> {
    let mut random = Random(1);
    let mut all = Vec::new();
    for used in [
        2usize, 3, 4, 5, 17, 24, 64, 127, 128, 129, 130, 200, 255, 256,
    ] {
        for skew in 0..12 {
            let mut counts = [0; 256];
            let (mut a, mut b) = (1, 1);
            // Leave gaps between the literals.
            let step = 1 + random.below(256 / used as u32) as usize;
            let first = random.below((256 - (used - 1) * step) as u32) as usize;
            for i in 0..used {
                let count = match skew {
                    0 => 5,
                    1 if i < 24 => a,
                    1 => 1,
                    _ => 1 + (random.below(2000) >> random.below(skew)),
                };
                (a, b) = (b, a.wrapping_add(b));
                counts[first + (used - 1 - i) * step] = count;
            }
            all.push(counts);
        }
    }
    all
}

/// The fewest bits for literals with codes up to `limit` that take at most
/// `room` codes of that length, found by trying everything.
fn fewest_bits(counts: &[u32], room: u32, limit: u32) -> Option<u32> {
    let Some((&count, rest)) = counts.split_first() else {
        return Some(0);
    };
    (1..=limit)
        .filter_map(|len| {
            let room = room.checked_sub(1 << (limit - len))?;
            Some(count * len + fewest_bits(rest, room, limit)?)
        })
        .min()
}

#[test]
fn limited_codes_are_optimal() {
    let mut random = Random(2);
    for round in 0..60 {
        let used = 2 + round % 6;
        let mut counts = [0; 256];
        for count in &mut counts[..used] {
            *count = 1 + (random.below(1000) >> random.below(10));
        }
        let tree = Tree::new(&counts);
        let mut limits = 0;
        for limit in tree.least_limit()..=6 {
            let best = fewest_bits(&counts[..used], 1 << limit, limit).unwrap();
            let lens = tree.lens(limit, limit).next().unwrap();
            assert_eq!(lens.bits(&counts), best, "{limit} {:?}", &counts[..used]);
            limits += 1;
        }
        assert!(limits > 0);
        // Without a limit that matters.
        assert_eq!(tree.lens(6, 6).next().unwrap().bits(&counts), tree.bits());
    }
}

#[test]
fn codes_are_complete_and_described() {
    for counts in all_counts() {
        let tree = Tree::new(&counts);
        let least = tree.least_limit();
        let mut bits = u32::MAX;
        for (i, lens) in tree.lens(least, BITS_MAX).enumerate() {
            assert!(lens.has(&counts));
            // A higher limit is never worse.
            assert!(lens.bits(&counts) <= bits && lens.bits(&counts) >= tree.bits());
            bits = lens.bits(&counts);
            let room: u32 = (lens.0.iter())
                .filter(|&&len| len != 0)
                .map(|&len| 1 << (BITS_MAX - u32::from(len)))
                .sum();
            assert_eq!(room, 1 << BITS_MAX);
            let longest = u32::from(*lens.0.iter().max().unwrap());
            assert!(longest <= least + i as u32);

            let mut text = [0; TREE_MAX];
            let len = lens.describe(&mut text).unwrap();
            let (tree, used) = spec::huffman_tree(&text[..len]);
            assert_eq!(used, len);
            let mut code = Code::EMPTY;
            code.build(lens.clone());
            assert_eq!(code.lens(), &lens);
            for (literal, (&entry, &len)) in code.entries.iter().zip(&lens.0).enumerate() {
                if len != 0 {
                    assert_eq!(entry & 0xff, u64::from(len));
                    let index = 1 << len | (entry >> (64 - len)) as usize;
                    assert_eq!(tree[index], Some(literal as u8));
                }
            }
            let codes = tree.iter().flatten().count();
            assert_eq!(codes, counts.iter().filter(|&&count| count != 0).count());
        }
        let deepest = tree.depths.iter().rposition(|&leaves| leaves != 0);
        assert!(deepest > Some(BITS_MAX as usize) || bits == tree.bits());
    }
}

#[test]
fn both_descriptions_occur() {
    let text = |counts: &Counts| {
        let mut text = [0; TREE_MAX];
        let lens = Tree::new(counts).lens(8, 8).next().unwrap();
        (lens.describe(&mut text).unwrap(), text[0])
    };
    // Two literals next to each other: one weight.
    let mut counts = [0; 256];
    counts[..2].fill(1);
    assert_eq!(text(&counts), (2, 128));
    // All weights are the same, which a distribution cannot say.
    let (len, header) = text(&[1; 256]);
    assert_eq!(len, 1 + usize::from(header));
    assert!(len < 40);
}

/// Literals that occur about as often as `counts` says.
fn sample(random: &mut Random, counts: &Counts, n: usize) -> Vec<u8> {
    let total = counts.iter().sum();
    let mut one = || {
        let mut at = random.below(total);
        let found = counts
            .iter()
            .position(|&count| match at.checked_sub(count) {
                Some(rest) => {
                    at = rest;
                    false
                }
                None => true,
            });
        found.unwrap() as u8
    };
    (0..n).map(|_| one()).collect()
}

fn count(literals: &[u8]) -> Counts {
    let mut counts = [0; 256];
    for &literal in literals {
        counts[usize::from(literal)] += 1;
    }
    counts
}

#[test]
fn streams_round_trip() {
    let mut random = Random(3);
    for counts in all_counts() {
        let tree = Tree::new(&counts);
        let mut code = Code::EMPTY;
        code.build(tree.lens(BITS_MAX, BITS_MAX).next().unwrap());
        let mut text = [0; TREE_MAX];
        let len = code.lens().describe(&mut text).unwrap();
        let (tree, _) = spec::huffman_tree(&text[..len]);
        for n in [0, 1, 4, 5, 6, 99] {
            let literals = sample(&mut random, &counts, n);
            let mut out = [0xaa; 200 + Sink::MARGIN];
            let end = code.encode(&literals, &mut out, 3);
            assert_eq!(
                end,
                3 + code.lens().bits(&count(&literals)) as usize / 8 + 1
            );
            assert_eq!(out[..3], [0xaa; 3]);
            assert_eq!(spec::huffman_stream(&tree, &out[3..end], n), literals);
        }
    }
}

#[test]
fn two_streams_are_the_same_as_one_after_the_other() {
    let mut random = Random(4);
    // Codes from 1 bit to 11.
    let mut counts = [0; 256];
    for (i, count) in counts[..12].iter_mut().enumerate() {
        *count = 1 << i;
    }
    let mut code = Code::EMPTY;
    code.build(Tree::new(&counts).lens(BITS_MAX, BITS_MAX).next().unwrap());
    for n in (0..12).chain(150..180).chain([1000]) {
        for shorter in 0..=n.min(7) {
            let mut literals = sample(&mut random, &counts, 2 * n - shorter);
            if n % 2 == 0 {
                // Only codes of 1 bit in the first one.
                literals[..n].fill(11);
            }
            let (first, second) = literals.split_at(n);
            let mut expected = vec![0; 4000];
            let next = code.encode(first, &mut expected, 1);
            let end = code.encode(second, &mut expected, next);
            let mut out = vec![0; 4000];
            assert_eq!(code.encode_two([first, second], &mut out, 1, next), end);
            assert_eq!(out[..end], expected[..end], "{n} {shorter}");
        }
    }
}
