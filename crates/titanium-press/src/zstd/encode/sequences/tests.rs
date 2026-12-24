use super::super::spec::{Decoder, Random};
use super::*;
use crate::zstd::codes::{LL_BASE, ML_BASE};

const EFFORTS: [Effort; 3] = [Effort::Fast, Effort::Normal, Effort::Best];

const fn sequence(literals: u32, offset_value: u32, match_len: u32) -> Sequence {
    Sequence {
        literals,
        offset_value,
        match_len,
    }
}

/// Sequences with lengths and offsets of all sizes, short ones more often.
fn random_sequences(random: &mut Random, n: usize) -> Vec<Sequence> {
    let shifts = [random.below(18), random.below(33), random.below(18)];
    let mut number = |shift: u32, most: u32| {
        let shift = random.below(shift + 1).min(31);
        random.below(u32::MAX >> (31 - shift)).min(most)
    };
    (0..n)
        .map(|_| {
            let literals = number(shifts[0], 0x1_ffff);
            let match_len = 3 + number(shifts[2], 0x1_ffff);
            sequence(literals, 1 + number(shifts[1], u32::MAX - 1), match_len)
        })
        .collect()
}

/// Writes a section that a decoder reads back, and returns its modes.
fn check(
    writer: &mut Sequences,
    decoder: &mut Decoder,
    sequences: &[Sequence],
    effort: Effort,
) -> [Mode; 3] {
    let mut out = vec![0xaa; 5];
    writer.write(&mut out, sequences, effort);
    writer.commit();
    assert_eq!(out[..5], [0xaa; 5]);
    assert_eq!(decoder.sequences(&out[5..]), sequences);
    let n = sequences.len();
    modes(out[5 + usize::from(n != 0) + usize::from(n > 0x7f) + usize::from(n >= 0x7f00)])
}

fn modes(byte: u8) -> [Mode; 3] {
    let modes = [
        Mode::Predefined,
        Mode::Single,
        Mode::Described,
        Mode::Repeat,
    ];
    [6, 4, 2].map(|shift| modes[usize::from(byte >> shift & 3)])
}

#[test]
fn codes_of_all_lengths() {
    let ll_code = |n: u32| LL_BASE.iter().rposition(|&base| base <= n).unwrap() as u8;
    let ml_code = |n: u32| ML_BASE.iter().rposition(|&base| base <= n).unwrap() as u8;
    for n in 0..1 << 17 {
        let [ll, of, ml] = codes(&sequence(n, n + 1, n + 3));
        assert_eq!((ll, ml), (ll_code(n), ml_code(n + 3)), "{n}");
        assert_eq!(u32::from(of), (n + 1).ilog2());
    }
    assert_eq!(codes(&sequence(0, u32::MAX, 3)), [0, 31, 0]);
}

#[test]
fn numbers_of_sequences() {
    let mut random = Random(1);
    for effort in EFFORTS {
        let mut writer = Sequences::new();
        let mut decoder = Decoder::default();
        for n in [
            1, 2, 3, 7, 8, 127, 128, 129, 1000, 0x7eff, 0x7f00, 0x7f01, 43_690,
        ] {
            let sequences = random_sequences(&mut random, n);
            check(&mut writer, &mut decoder, &sequences, effort);
        }
    }
}

#[test]
fn extreme_lengths_and_offsets() {
    let most = sequence(0x1_ffff, u32::MAX, 0x2_0002);
    let least = sequence(0, 1, 3);
    for effort in EFFORTS {
        for n in 1..40 {
            let mut writer = Sequences::new();
            let mut decoder = Decoder::default();
            check(&mut writer, &mut decoder, &vec![most; n], effort);
            check(&mut writer, &mut decoder, &vec![least; n], effort);
            let mixed: Vec<Sequence> = (0..n).map(|i| [most, least][i % 2]).collect();
            check(&mut writer, &mut decoder, &mixed, effort);
        }
        // Every code at both ends of its range.
        let mut all = Vec::new();
        let ends = LL_BASE[1..].iter().chain(&[0x2_0000]);
        for (i, (&base, &end)) in (0u32..).zip(LL_BASE.iter().zip(ends)) {
            let code = i % 32;
            all.push(sequence(base, 1 << code, 3));
            all.push(sequence(end - 1, u32::MAX >> (31 - code), 3));
        }
        let ends = ML_BASE[1..].iter().chain(&[0x2_0003]);
        for (i, (&base, &end)) in (0u32..).zip(ML_BASE.iter().zip(ends)) {
            all.push(sequence(i, 1, base));
            all.push(sequence(i, 5, end - 1));
        }
        check(&mut Sequences::new(), &mut Decoder::default(), &all, effort);
    }
}

#[test]
fn random_chains() {
    let mut random = Random(2);
    let mut seen = [[0; 4]; 3];
    for round in 0..300 {
        let effort = EFFORTS[round % 3];
        let mut writer = Sequences::new();
        let mut decoder = Decoder::default();
        let mut sequences = Vec::new();
        for _ in 0..8 {
            if random.below(3) != 0 {
                let shift = random.below(12);
                let n = random.below(1 << shift) as usize;
                sequences = random_sequences(&mut random, n);
            }
            if random.below(4) == 0 {
                // A section that is not used changes nothing.
                let other = random_sequences(&mut random, 100);
                writer.write(&mut Vec::new(), &other, effort);
            }
            let found = check(&mut writer, &mut decoder, &sequences, effort);
            if !sequences.is_empty() {
                for (seen, mode) in seen.iter_mut().zip(found) {
                    seen[mode as usize] += 1;
                }
            }
        }
    }
    assert!(seen.iter().flatten().all(|&n| n > 20), "{seen:?}");
}

#[test]
fn modes_fit_the_sequences() {
    use Mode::{Described, Predefined, Repeat, Single};
    let mut writer = Sequences::new();
    let mut decoder = Decoder::default();
    let mut check =
        |sequences: &[Sequence]| check(&mut writer, &mut decoder, sequences, Effort::Normal);
    // Usual codes and few of them, for which nothing else pays.
    let usual = [sequence(1, 300, 4), sequence(0, 70, 6), sequence(3, 900, 5)];
    assert_eq!(check(&usual), [Predefined; 3]);
    // One code each, with extra bits.
    let same = [sequence(17, 1000, 40); 100];
    assert_eq!(check(&same), [Single; 3]);
    assert_eq!(check(&same), [Repeat; 3]);
    // Two codes that are not equally frequent.
    let skewed: Vec<Sequence> = (0..1000)
        .map(|i| if i % 9 == 0 { usual[0] } else { same[0] })
        .collect();
    assert_eq!(check(&skewed), [Described; 3]);
    assert_eq!(check(&skewed[..500]), [Repeat; 3]);
    // Without sequences the tables stay.
    check(&[]);
    assert_eq!(check(&skewed), [Repeat; 3]);
    writer.reset();
    let mut out = Vec::new();
    writer.write(&mut out, &skewed, Effort::Normal);
    assert_eq!(modes(out[2]), [Described; 3]);
}

#[test]
fn short_sections() {
    // Few codes without extra bits, one after the other with the same
    // tables, take the fewest bytes. The decoder checks that they are
    // enough for old ones.
    let mut random = Random(3);
    let codes = [sequence(0, 1, 3), sequence(1, 1, 3), sequence(0, 1, 4)];
    let mut shortest = usize::MAX;
    for round in 0..3000 {
        let mut writer = Sequences::new();
        let mut decoder = Decoder::default();
        let used = 1 + round % 3;
        for _ in 0..4 {
            let n = 1 + random.below(20);
            let sequences: Vec<Sequence> = (0..n)
                .map(|_| codes[random.below(used).min(random.below(used)) as usize])
                .collect();
            let mut out = Vec::new();
            writer.write(&mut out, &sequences, Effort::Best);
            writer.commit();
            assert_eq!(decoder.sequences(&out), sequences);
            shortest = shortest.min(out.len());
        }
    }
    assert_eq!(shortest, 5);
}
