use alloc::vec;

use super::keys::MAX_LEN;
use super::*;

/// A deterministic generator (xorshift64*).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, end: usize) -> usize {
        (((self.next() >> 32) * end as u64) >> 32) as usize
    }

    fn text(&mut self, len: usize, values: &[u8]) -> Vec<u8> {
        (0..len).map(|_| values[self.below(values.len())]).collect()
    }
}

/// The last column by comparing whole rotations.
fn naive(text: &[u8]) -> Vec<u8> {
    let len = text.len();
    let twice = [text, text].concat();
    let mut rows: Vec<usize> = (0..len).collect();
    rows.sort_by(|&a, &b| twice[a..a + len].cmp(&twice[b..b + len]));
    rows.iter().map(|&p| twice[p + len - 1]).collect()
}

/// The text that a last column gives from the row `origin` on, and how many
/// rows it takes to come back to that row.
fn read(last: &[u8], origin: usize) -> (Vec<u8>, usize) {
    let mut starts = [0usize; 257];
    for &byte in last {
        starts[usize::from(byte) + 1] += 1;
    }
    for byte in 0..256 {
        starts[byte + 1] += starts[byte];
    }
    let mut links = vec![(0, 0); last.len()];
    for (row, &byte) in last.iter().enumerate() {
        links[starts[usize::from(byte)]] = (row, byte);
        starts[usize::from(byte)] += 1;
    }
    let mut text = Vec::new();
    let mut row = origin;
    let mut rows = 0;
    for _ in 0..last.len() {
        text.push(links[row].1);
        row = links[row].0;
        if row == origin && rows == 0 {
            rows = text.len();
        }
    }
    (text, rows)
}

/// Compares with the sort of whole rotations.
fn check(sorter: &mut Sorter, text: &[u8]) {
    let mut last = vec![1, 2, 3];
    let origin = sorter.sort(text, &mut last);
    assert!(last == naive(text), "{text:?}");
    assert!(read(&last, origin).0 == text, "{origin} {text:?}");
}

/// Checks a text of any length that is a shorter one `times` times.
///
/// If the way through the rows of a column gives the text and comes through
/// every row, then the column is right: the links from one row to the next
/// keep the order of equal bytes, so that the rows are sorted. The column of
/// a repeated text has every byte of the shorter one's as often.
fn check_long(sorter: &mut Sorter, name: &str, text: &[u8], times: usize) {
    let mut last = Vec::new();
    let origin = sorter.sort(text, &mut last);
    let (read, rows) = read(&last, origin);
    assert!(read == text, "{name}: another text");
    assert_eq!(rows * times, text.len(), "{name}: the rows of one text");
    let even = last
        .chunks(times)
        .all(|chunk| chunk.iter().all(|byte| *byte == chunk[0]));
    assert!(even, "{name}: equal rotations are apart");
}

/// The codes in the high bits, their lengths, and the sum of the lengths.
fn codes(text: &[u8]) -> Vec<(u64, u32)> {
    let counts = histogram(text);
    let code = Code::new(&counts);
    let used = (0..=255).filter(|&byte| counts[usize::from(byte)] > 0);
    let total: usize = text.iter().map(|&byte| code.get(byte).1 as usize).sum();
    assert_eq!(code.total, total);
    used.map(|byte| code.get(byte)).collect()
}

#[test]
fn codes_keep_the_order() {
    let mut rng = Rng(3);
    let bytes: Vec<u8> = (0..=255).collect();
    // Both values get one bit, then all of them eight.
    assert_eq!(codes(b"abbb"), [(0, 1), (1 << 63, 1)]);
    assert!(codes(&bytes).iter().all(|code| code.1 == 8));
    // One byte value far more often than all others, at any place.
    let mut texts = vec![rng.text(5000, &bytes), rng.text(5000, b"\0 aez\xff")];
    for often in [0, 1, 100, 254, 255] {
        texts.push([&bytes[..], &vec![often; 1 << 17]].concat());
    }
    // Counts that double need codes of 17 bits without a limit.
    let doubling = |i: u32| (i.leading_zeros() * 7) as u8;
    texts.push((1..1 << 18).map(doubling).collect());
    texts.push((1..1 << 18).map(|i| 255 - doubling(i)).collect());
    for text in texts {
        let codes = codes(&text);
        assert!(codes.iter().all(|code| (1..=MAX_LEN).contains(&code.1)));
        for pair in codes.windows(2) {
            // All texts after the first code are before the second one.
            let end = pair[0].0 + (1 << (64 - pair[0].1));
            assert!(end <= pair[1].0, "{pair:x?}");
        }
    }
}

#[test]
fn no_text() {
    let mut last = vec![1, 2, 3];
    assert_eq!(Sorter::new().sort(&[], &mut last), 0);
    assert!(last.is_empty());
}

#[test]
fn all_short_texts() {
    let mut sorter = Sorter::new();
    for (values, longest) in [(2u32, 13), (3, 8), (4, 6), (5, 5)] {
        for len in 1..=longest {
            for number in 0..values.pow(len) {
                let digit = |i| (number / values.pow(i) % values) as u8 * 51;
                check(&mut sorter, &(0..len).map(digit).collect::<Vec<u8>>());
            }
        }
    }
}

/// The last star in sight of one member of a group need not be a star of
/// the others.
#[test]
fn a_star_in_sight_of_one_member_only() {
    let run = "c".repeat(20);
    let text = format!("abad{run}dccabad{run}cabad{run}bd");
    check(&mut Sorter::new(), text.as_bytes());
}

#[test]
fn random_texts_of_all_kinds() {
    let mut rng = Rng(1);
    let mut sorter = Sorter::new();
    for round in 0..600 {
        let len = 1 + rng.below(if round % 10 == 0 { 3000 } else { 300 });
        let values = 1 + rng.below([2, 4, 16, 256][round % 4]);
        let values: Vec<u8> = (0..values).map(|_| rng.next() as u8).collect();
        let mut text = Vec::new();
        while text.len() < len {
            // New bytes, or a piece of the text again, perhaps over its end.
            let from = rng.below(text.len() + 1);
            if text.is_empty() || rng.below(4) < round % 5 {
                text.push(values[rng.below(values.len())]);
            } else {
                for i in from..from + rng.below(len) {
                    text.push(*text.get(i).unwrap_or(&values[0]));
                }
            }
        }
        text.truncate(len);
        check(&mut sorter, &text);
    }
}

/// Texts that make simple ways to sort slow, with how often each repeats.
fn hostile(len: usize) -> Vec<(String, Vec<u8>, usize)> {
    let mut rng = Rng(2);
    let mut texts = Vec::new();
    let mut add = |name: &str, text: Vec<u8>, times: usize| {
        texts.push((format!("{name}, {} bytes", text.len()), text, times));
    };
    let letters = |text: &str| text.as_bytes().to_vec();

    // Words that are built from themselves.
    let (mut a, mut b) = (letters("a"), letters("ab"));
    while b.len() < len {
        (a, b) = (b.clone(), [b, a].concat());
    }
    add("Fibonacci", a.clone(), 1);
    b.truncate(len);
    add("cut Fibonacci", b, 1);
    let thue_morse = |i: usize| b'a' + (i.count_ones() & 1) as u8;
    add(
        "Thue-Morse",
        (0..len.next_power_of_two() / 2).map(thue_morse).collect(),
        1,
    );
    add("cut Thue-Morse", (0..len).map(thue_morse).collect(), 1);
    let ruler = |i: usize| (i + 1).trailing_zeros() as u8;
    add("ruler", (0..len).map(ruler).collect(), 1);
    add(
        "falling ruler",
        (0..len).map(|i| 99 - ruler(i)).collect(),
        1,
    );
    add(
        "folded paper",
        (0..len).map(|i| ((i + 1) >> ruler(i)) as u8 & 2).collect(),
        1,
    );

    // Runs.
    for [run, other] in [*b"ab", *b"ba"] {
        let runs = |lens: &[usize]| {
            let one = |&len: &usize| [vec![run; len], vec![other]].concat();
            lens.iter().flat_map(one).collect::<Vec<u8>>()
        };
        add("a run", runs(&[len]), 1);
        add("two runs", runs(&[len / 2, len / 2 - 1]), 1);
        add("two equal runs", runs(&[len / 2; 2]), 2);
        let root = len.isqrt();
        add("equal runs", runs(&vec![root; root]), root);
        add("rising runs", runs(&(0..root).collect::<Vec<_>>()), 1);
        add(
            "falling runs",
            runs(&(0..root).rev().collect::<Vec<_>>()),
            1,
        );
        let random: Vec<usize> = (0..root).map(|_| rng.below(root)).collect();
        add("random runs", runs(&random), 1);
    }
    // What the run-length step makes of long runs.
    let run = [97, 97, 97, 97, 251];
    add("coded run", run.repeat(len / 5), len / 5);
    add(
        "coded run with an end",
        [run.repeat(len / 5), letters("aab")].concat(),
        1,
    );
    add(
        "coded run of zeros",
        [[0, 0, 0, 0, 251].repeat(len / 5), vec![1]].concat(),
        1,
    );

    // Pieces again and again.
    for piece in [2, 3, 5, 8, 30, 64, 100, 257, len / 7, len / 3, len / 2] {
        let mut text = rng.text(piece - 1, b"abcd");
        text.push(b'e');
        let times = len / piece;
        let text = text.repeat(times);
        add(&format!("pieces of {piece}"), text.clone(), times);
        add(
            &format!("pieces of {piece} and a small byte"),
            [&text[..], b"a"].concat(),
            1,
        );
        add(
            &format!("pieces of {piece} and a large byte"),
            [&text[..], b"f"].concat(),
            1,
        );
        let mut text = [&text[..], &text[..]].concat();
        text[len / 2] = b'f';
        text.truncate(len);
        add(&format!("pieces of {piece} and a change"), text, 1);
    }
    let bytes: Vec<u8> = (0..=255).collect();
    let falling: Vec<u8> = (0..=255).rev().collect();
    let noise = rng.text(len / 2, &bytes);
    add("noise twice", noise.repeat(2), 2);
    add(
        "noise twice and a byte",
        [&noise[..], &noise[..], &[7]].concat(),
        1,
    );
    add("rising bytes", bytes.repeat(len / 256), len / 256);
    add("falling bytes", falling.repeat(len / 256), len / 256);
    add(
        "bytes up and down",
        [&bytes[..], &falling[..]].concat().repeat(len / 512),
        len / 512,
    );

    // Every word of some length once: the smallest rotations of all words
    // in order (Fredricksen, Kessler and Maiorana).
    for values in [2, 4] {
        let long = len.ilog(values);
        let mut text = Vec::new();
        let mut word = vec![0u8];
        while !word.is_empty() {
            if (long as usize).is_multiple_of(word.len()) {
                text.extend_from_slice(&word);
            }
            word = word.iter().copied().cycle().take(long as usize).collect();
            while word
                .last()
                .is_some_and(|&digit| usize::from(digit) == values - 1)
            {
                word.pop();
            }
            if let Some(digit) = word.last_mut() {
                *digit += 1;
            }
        }
        add("de Bruijn", text, 1);
    }

    // Counts that would need codes of any length.
    let mut text = Vec::new();
    for value in 0..len.ilog2() {
        text.resize(1 << value, value as u8 * 9);
    }
    for i in 1..text.len() {
        text.swap(i, rng.below(i + 1));
    }
    add("doubling counts", text.clone(), 1);
    text.sort_unstable();
    add("sorted doubling counts", text, 1);
    texts
}

#[test]
fn hostile_texts() {
    let mut sorter = Sorter::new();
    for len in [600, 5000, 20_000] {
        for (name, text, times) in hostile(len) {
            check_long(&mut sorter, &name, &text, times);
            let most = text.len() * text.len().ilog2() as usize / 2;
            assert!(
                sorter.work <= most,
                "{name}: {} stars sorted again",
                sorter.work
            );
        }
    }
}
