use super::super::super::segment::tests::noisy;
use super::*;

/// The largest window of the levels.
const WINDOW: usize = 64 << 20;

/// Always the same random numbers for a seed.
fn random(mut state: u64) -> impl FnMut() -> u64 {
    move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32
    }
}

pub(in super::super) fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut random = random(seed);
    (0..len).map(|_| random() as u8).collect()
}

#[test]
fn a_cut_loses_the_copies_across_it() {
    let one = noise(UNIT, 1);
    let data = [&one, &noise(UNIT, 2)[..], &one, &noise(UNIT / 2, 3)].concat();
    let all = UNIT as u64;
    // The copy of the first unit is within reach, and then it is just not.
    for (window, copied) in [(WINDOW, true), (2 * UNIT, true), (2 * UNIT - 1, false)] {
        let Estimate { sizes, losses, .. } = scan(&data, window, 1);
        let third = if copied { 0 } else { all };
        for (size, len) in sizes.iter().zip([all, all, third, all / 2]) {
            let sizes = len / 10 * 7..len + all / 4;
            assert!(sizes.contains(size), "{window}: {size} {sizes:?}");
        }
        // Without it, a cut before the second or the third unit costs all
        // of that. A few short strings have copies by chance.
        assert!(losses[0] == 0 && losses[3] < 1000, "{window}: {losses:?}");
        for &loss in &losses[1..3] {
            let expected = if copied { all / 10 * 7..all } else { 0..1000 };
            assert!(expected.contains(&loss), "{window}: {loss}");
        }
    }
}

/// A cut loses once what comes again and again behind it.
#[test]
fn a_cut_loses_a_period() {
    let period = noise(20_000, 4);
    let data = period.repeat(2 * UNIT / period.len());
    let Estimate { sizes, losses, .. } = scan(&data, WINDOW, 1);
    assert!(sizes[1] < 1000, "{sizes:?}");
    assert!((15_000..20_000).contains(&losses[1]), "{losses:?}");
}

/// With four letters, 8 of them have a copy nearby by chance, but it saves
/// nothing.
#[test]
fn a_cut_loses_long_matches_among_chance_ones() {
    let letters = |seed| {
        let mut letters = noise(UNIT, seed);
        letters
            .iter_mut()
            .for_each(|byte| *byte = b"ACGT"[usize::from(*byte % 4)]);
        letters
    };
    let data = [letters(16), letters(17), letters(16)].concat();
    let losses = scan(&data, WINDOW, 1).losses;
    // Two bits for each letter of the last unit.
    let all = UNIT as u64 / 4;
    for loss in &losses[1..] {
        assert!((all / 10 * 9..all).contains(loss), "{losses:?}");
    }
}

/// A cut loses only what a match saves more than one from behind the cut.
#[test]
fn a_nearer_match_stands_in_for_a_longer_one() {
    const PIECE: usize = 64;
    let first = noise(UNIT, 18);
    let mut second = noise(UNIT, 19);
    for (piece, copy) in second.chunks_mut(PIECE).zip(first.chunks(PIECE)) {
        piece[..40].copy_from_slice(&copy[..40]);
    }
    let losses = scan(&[&first[..], &second, &first].concat(), WINDOW, 1).losses;
    // The first cut loses the matches of the second unit, and those of the
    // last one lose what is left of them. The second cut loses all of these.
    let [_, one, two] = losses[..] else {
        panic!("{losses:?}")
    };
    assert!((UNIT / 10 * 9..UNIT).contains(&(two as usize)), "{two}");
    assert!(one.abs_diff(two) < two / 10, "{one} {two}");
}

/// Random digits have hardly any copies of 8 bytes that save something, but
/// shorter ones by chance, and longer ones with more data before them.
#[test]
fn a_cut_loses_matches_by_chance() {
    // In parts of the size of a unit.
    let losses = |data: &[u8]| {
        let Estimate { sizes, losses, .. } = scan(data, 3 * UNIT, 1);
        let parts = losses.iter().zip(&sizes);
        let parts = parts.map(|(loss, size)| (loss * 4 * 36 + size / 2) / size);
        parts.collect::<Vec<_>>()
    };
    let digits = |symbols: u8| {
        let mut data = noise(5 * UNIT, 24);
        data.iter_mut()
            .for_each(|byte| *byte = b'0' + *byte % symbols);
        data
    };
    let data = digits(10);
    assert_eq!(losses(&data), [0, 2, 4, 4, 2]);
    // As literals, 16 symbols take too much for that.
    assert_eq!(losses(&digits(16)), [0; 5]);
    // The other matches count if there are enough of them, here near ones
    // that no cut loses.
    let repeat = |part: usize| {
        let mut data = data.clone();
        for bin in data.chunks_mut(BIN) {
            let copy = bin.len() / part;
            bin.copy_within(..copy, bin.len() - copy);
        }
        losses(&data)
    };
    assert_eq!(repeat(5), [0, 2, 4, 4, 2]);
    assert_eq!(repeat(3), [0; 5]);
}

/// Among words in any order, only the whole ones have copies. Then one string
/// of 8 bytes, or a few, stand for all bytes of a word.
#[test]
fn a_cut_loses_whole_words() {
    for len in [8, 11, 16] {
        let count = 500_000 / len;
        let words = noise(len * count, 25);
        let mut random = random(26);
        let (mut data, mut latest) = (Vec::new(), vec![None; count]);
        // What the matches across the cut save.
        let mut real = 0.0;
        while data.len() < 2 * UNIT {
            let word = random() as usize % count;
            let at = data.len();
            if let Some(from) = latest[word].replace(at)
                && (from..at).contains(&(UNIT - 1))
            {
                real += len as f64 - (14.0 + ((at - from) as f64).log2()) / 8.0;
            }
            data.extend_from_slice(&words[word * len..][..len]);
        }
        let share = scan(&data, WINDOW, 1).losses[1] as f64 / real;
        assert!((0.8..0.9).contains(&share), "{len} {share}");
    }
}

/// Where other data comes again soon, there are often other matches in place
/// of those that a cut loses.
#[test]
fn matches_among_near_ones_lose_less() {
    const PIECE: usize = 4096;
    let first = noise(UNIT, 5);
    let loss = |other: &[u8]| {
        let pieces = first.chunks(PIECE).zip(other.chunks(PIECE));
        let second = pieces.step_by(2).flat_map(|(copy, other)| [copy, other]);
        let data: Vec<_> = [&first[..]].into_iter().chain(second).collect();
        scan(&data.concat(), WINDOW, 1).losses[1] as f64
    };
    let new = loss(&noise(UNIT, 6));
    let near = loss(&noise(PIECE, 6).repeat(UNIT / PIECE));
    assert!((0.4..0.5).contains(&(new / UNIT as f64)), "{new}");
    assert!((0.65..0.8).contains(&(near / new)), "{near} {new}");
}

/// Where words of 6 bytes come in any order, there are hardly any longer
/// matches. A match saves about half of a word, and each is lost once.
/// Words with the same byte before or after them count twice.
#[test]
fn a_cut_loses_short_matches() {
    let words = noise(6 * 10_000, 7);
    let mut random = random(8);
    let mut word = || &words[random() as usize % 10_000 * 6..][..6];
    let data: Vec<_> = (0..UNIT / 3).map(|_| word()).collect();
    let loss = scan(&data.concat(), WINDOW, 1).losses[1];
    assert!((30_000..60_000).contains(&loss), "{loss}");
}

#[test]
fn runs_take_nothing() {
    let runs = [vec![0; UNIT / 2], vec![7; UNIT + 5000]].concat();
    let Estimate { sizes, losses, .. } = scan(&runs, WINDOW, 1);
    assert!(sizes.iter().all(|&size| size < 100), "{sizes:?}");
    assert_eq!(losses, [0; 2]);
}

#[test]
fn few_strings_of_many_are_taken() {
    // By the length of the strings.
    let taken = |unit: &Unit| {
        let kinds = unit.strings.chunks(PARTS);
        let counts = kinds.map(|parts| parts.iter().map(Vec::len).sum::<usize>());
        counts.collect::<Vec<_>>()
    };
    let data = noise(UNIT, 9);
    let unit = Unit::new(&data, 0);
    let usual = taken(&unit);
    assert!((UNIT / 70..UNIT / 58).contains(&usual[0]), "{usual:?}");
    assert!((UNIT / 290..UNIT / 230).contains(&usual[1]), "{usual:?}");
    let places = unit.strings[..PARTS].iter().flatten();
    let strings: Vec<_> = places
        .map(|taken| &data[taken.at as usize..][..8])
        .collect();
    // The same one at every eighth place, and then always another one.
    let again = strings[0].repeat(UNIT / 8);
    assert_eq!(taken(&Unit::new(&again, 0))[0], UNIT / 256);
    let many = strings.concat();
    assert_eq!(taken(&Unit::new(&many[..4 * BIN], 0))[0], 4 * 1024);
}

#[test]
fn runs_are_not_taken() {
    let bytes = noise(UNIT / 8, 27);
    let taken = |unit: &Unit, parts, data: &[u8], len| {
        let taken: &[Vec<Taken>] = &unit.strings[parts];
        let mut places = taken.iter().flatten().map(|taken| taken.at as usize);
        let run = |at: usize| data[at..][..len].iter().all(|&byte| byte == data[at]);
        assert!(!places.clone().any(run) && places.next().is_some());
    };
    // Between runs of 4 zeros there are other strings.
    let data: Vec<_> = bytes
        .iter()
        .flat_map(|&byte| [0, 0, 0, 0, byte, 1, 2, 3])
        .collect();
    taken(&Unit::new(&data, 0), PARTS..2 * PARTS, &data, 4);
    // Bytes that come 8 times each are runs, and those between two are not.
    let data: Vec<_> = bytes.iter().flat_map(|&byte| [byte; 8]).collect();
    let unit = Unit::new(&data, 0);
    taken(&unit, 0..PARTS, &data, 8);
    // No byte takes more than one, even if hardly any counts.
    assert!(
        unit.bins
            .iter()
            .all(|bin| bin.len == 1 && bin.literal == ONE)
    );
}

/// Data that cannot be compressed is stored, unless it has copies. If it has
/// only 231 different bytes, it takes a little less when it is coded.
#[test]
fn stored_data_is_not_coded() {
    let first = noise(UNIT, 20);
    let copy = &first[..UNIT / 2];
    let fewer: Vec<_> = noise(UNIT, 21).iter().map(|byte| byte % 231).collect();
    let data = [&first[..], copy, &noise(UNIT / 2, 22), &fewer].concat();
    let Estimate { sizes, coded, .. } = scan(&data, WINDOW, 1);
    assert_eq!(coded[0], sizes[0] / 8);
    let half = coded[0] / 2;
    assert!((half..half + 1000).contains(&coded[1]), "{coded:?}");
    assert_eq!(coded[2], sizes[2]);
}

/// All weights count here, and the numbers are the same on every machine.
#[test]
fn the_estimate_is_the_same_everywhere() {
    let mut random = random(22);
    let words: Vec<_> = (0..3000)
        .map(|n| noise(3 + n % 9, 100 + n as u64))
        .collect();
    let mut data = Vec::new();
    while data.len() < UNIT {
        data.extend(&words[random() as usize % words.len()]);
    }
    while data.len() < 2 * UNIT {
        data.extend((random() % 1_000_000).to_string().bytes());
        data.push(b',');
        if random().is_multiple_of(64) {
            data.resize(data.len() + 100, random() as u8);
        }
    }
    data.extend_from_within(UNIT / 2..UNIT / 2 * 3);
    data.extend(noise(UNIT / 4 + 5, 23));
    let expected = Estimate {
        sizes: vec![640_981, 401_642, 764, 237_447],
        coded: vec![640_981, 401_642, 764, 29_681],
        losses: vec![0, 447_365, 659_033, 0],
    };
    assert_eq!(scan(&data, WINDOW, 2), expected);
}

#[test]
fn threads_do_not_change_the_estimate() {
    let mut data = noisy(2 * UNIT + 70_000);
    data.extend_from_within(300_000..900_000);
    let estimate = scan_in_rounds(&data, UNIT + 5000, 1, 100);
    assert_eq!((estimate.sizes.len(), estimate.losses.len()), (3, 3));
    assert!(estimate.losses[1..].iter().all(|&loss| loss > 0));
    for (threads, round) in [(1, 1), (1, 2), (2, 3), (3, 1), (9, 2), (100, 100)] {
        let other = scan_in_rounds(&data, UNIT + 5000, threads, round);
        assert!(other == estimate, "{threads} {round}");
    }
}

#[test]
fn a_logarithm_is_a_little_too_small_at_most() {
    for n in (1..3000).chain([65_535, 65_536, 1 << 31, u32::MAX]) {
        let error = f64::from(n).log2() - log2(n) as f64 / ONE as f64;
        assert!((0.0..0.006).contains(&error), "{n}: {error}");
    }
}

#[test]
fn literals_take_their_entropy() {
    let mut counts = [[0; 256]; 8];
    let mut bits = |data: &[u8]| literal_bits(data, &mut counts) as f64 / data.len() as f64;
    let one = ONE as f64;
    assert!(bits(&[5; 1000]) < one / 50.0);
    assert!((7.8..8.0).contains(&(bits(&noise(BIN, 10)) / one)));
    let two: Vec<u8> = noise(BIN, 11).iter().map(|byte| byte & 0x81).collect();
    assert!((1.99..2.01).contains(&(bits(&two) / one)));
    // The high bit of every second byte follows from the byte before it.
    let pairs: Vec<u8> = two.iter().flat_map(|&byte| [byte, !byte]).collect();
    assert!((1.49..1.51).contains(&(bits(&pairs) / one)));
}

#[test]
fn a_match_has_the_equal_bytes_on_both_sides() {
    let part = noise(600, 12);
    for (before, after) in [(0, 8), (0, 9), (3, 15), (8, 16), (17, 100), (128, 136)] {
        let (at, from) = (900, 200);
        let mut data = noise(1200, 13);
        for start in [at, from] {
            data[start - before..start + after].copy_from_slice(&part[..before + after]);
        }
        data[at - before - 1] = !data[from - before - 1];
        data[at + after] = !data[from + after];
        assert_eq!(match_len(&data, at, from), before + after);
        // A few bytes less count where the data starts or ends with it.
        let start = from - before;
        let len = match_len(&data[start..], at - start, before);
        assert_eq!(len, after + before / 8 * 8);
        let len = match_len(&data[..at + after], at, from);
        assert_eq!(len, before + after / 8 * 8);
    }
    let data = part.repeat(3);
    assert_eq!(match_len(&data, 900, 300), 2 * SIDE + 8);
    assert_eq!(match_len(&data, 900, 301), 0);
    // A copy can overlap with the string.
    assert_eq!(match_len(&[1; 500], 200, 199), 2 * SIDE + 8);
}

#[test]
fn a_short_match_has_4_to_7_equal_bytes() {
    let part = noise(8, 14);
    for (before, after) in [(0, 3), (0, 4), (0, 7), (2, 5), (3, 4), (1, 7), (4, 4)] {
        let (at, from) = (50, 20);
        let mut data = noise(100, 15);
        for start in [at, from] {
            data[start - before..start + after].copy_from_slice(&part[..before + after]);
        }
        data[at - before - 1] = !data[from - before - 1];
        data[at + after] = !data[from + after];
        let len = Some((before + after) as u64);
        let expected = len.filter(|len| after >= 4 && *len < 8);
        assert_eq!(short_match_len(&data, at, from), expected);
    }
}
