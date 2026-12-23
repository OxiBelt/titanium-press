use super::super::super::dictionary::{INDEX_BITS, MAX_TRANSFORMED, TRANSFORMS, word};
use super::super::command::SHORT_CODES;
use super::*;

const LEVELS: [Level; 2] = [Level::new(10).unwrap(), Level::new(11).unwrap()];

fn rng(seed: u32) -> impl FnMut() -> u32 {
    let mut state = seed | 1;
    move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    }
}

/// Words of the static dictionary in several spellings, some again and
/// again.
fn text(seed: u32, len: usize) -> Vec<u8> {
    let mut next = rng(seed);
    let mut data = Vec::new();
    while data.len() < len {
        let word = word(
            4 + next() as usize % 7,
            (next() % (1 << (next() % 11))) as usize,
        );
        match next() % 16 {
            0 => data.extend(word.iter().map(u8::to_ascii_uppercase)),
            1 => data.extend_from_slice(&word[..word.len() - 1]),
            _ => data.extend_from_slice(word),
        }
        data.extend_from_slice(
            [" ", " ", " of the ", ", ", "ing ", ". The "][next() as usize % 6].as_bytes(),
        );
    }
    data.truncate(len);
    data
}

fn noise(seed: u32, len: usize) -> Vec<u8> {
    let mut next = rng(seed);
    (0..len).map(|_| (next() >> 11) as u8).collect()
}

/// Records of the same length with fields that change slowly.
fn records(seed: u32, len: usize) -> Vec<u8> {
    let mut next = rng(seed);
    let mut record = [7_u8; 28];
    let mut data = Vec::new();
    while data.len() < len {
        record[0] = record[0].wrapping_add(1);
        record[(next() % 28) as usize] = next() as u8;
        data.extend_from_slice(&record);
    }
    data.truncate(len);
    data
}

/// Long and short runs, and long repeats.
fn runs(seed: u32, len: usize) -> Vec<u8> {
    let mut next = rng(seed);
    let mut data = Vec::new();
    while data.len() < len {
        let n = 1 << (next() % 12);
        if next().is_multiple_of(4) && data.len() > n {
            let from = next() as usize % (data.len() - n);
            data.extend_from_within(from..from + n);
        } else {
            data.resize(data.len() + n, next() as u8 & 3);
        }
    }
    data.truncate(len);
    data
}

/// All kinds, in pieces.
fn mixed(seed: u32, len: usize) -> Vec<u8> {
    let mut data = Vec::new();
    let mut i = 0;
    while data.len() < len {
        let kinds = [text, noise, records, runs];
        data.extend(kinds[i % 4](seed + i as u32, 700 + 900 * (i % 3)));
        i += 1;
    }
    data.truncate(len);
    data
}

fn kinds(len: usize) -> [(&'static str, Vec<u8>); 5] {
    [
        ("text", text(1, len)),
        ("noise", noise(2, len)),
        ("records", records(3, len)),
        ("runs", runs(4, len)),
        ("mixed", mixed(5, len)),
    ]
}

/// Follows the commands for `data[range]`, which starts at `position`, as a
/// decoder that knows only the last window, and checks each of them.
fn replay(data: &[u8], range: Range<usize>, position: u64, window: usize, commands: &[Command]) {
    let mut ring = if position == 0 { FIRST_RING } else { [0; 4] };
    let mut at = range.start;
    for (i, command) in commands.iter().enumerate() {
        at += command.insert as usize;
        assert!(at <= range.end);
        if command.copy == 0 {
            assert_eq!(i + 1, commands.len());
            assert_eq!((command.output, command.distance), (0, 0));
            assert!(command.insert > 0);
            continue;
        }
        assert!(command.copy >= 2 && command.output > 0);
        let end = at + command.output as usize;
        assert!(end <= range.end);
        let distance = if command.distance < SHORT_CODES {
            let entry = match command.distance {
                0..4 => command.distance,
                4..10 => 0,
                _ => 1,
            };
            let known = ring[entry as usize];
            assert_ne!(known, 0, "a distance that is not known");
            let offsets = [0, 0, 0, 0, -1, 1, -2, 2, -3, 3, -1, 1, -2, 2, -3, 3];
            known as i32 + offsets[command.distance as usize]
        } else {
            (command.distance - 15) as i32
        };
        let distance = usize::try_from(distance).unwrap();
        assert!(distance > 0);
        let before = position as usize + (at - range.start);
        let reach = before.min(window);
        if distance <= reach {
            assert_eq!(command.copy, command.output);
            for i in at..end {
                assert_eq!(data[i - distance], data[i]);
            }
            if command.distance != 0 {
                ring = [distance as u32, ring[0], ring[1], ring[2]];
            }
        } else {
            assert!(command.distance >= SHORT_CODES);
            let id = distance - reach - 1;
            let bits = INDEX_BITS[command.copy as usize];
            assert_ne!(bits, 0);
            let word = word(command.copy as usize, id & ((1 << bits) - 1));
            let mut out = [0; MAX_TRANSFORMED];
            let len = TRANSFORMS[id >> bits].apply(word, &mut out);
            assert_eq!(&out[..len], &data[at..end]);
        }
        at = end;
    }
    assert_eq!(at, range.end);
}

fn parse(optimal: &mut Optimal, data: &[u8], range: Range<usize>, position: u64) -> Vec<Command> {
    let mut commands = Vec::new();
    optimal.parse(data, range, position, &mut commands);
    commands
}

#[test]
fn commands_make_the_data_of_each_segment() {
    for level in LEVELS {
        for (kind, data) in kinds(9000) {
            for (window_bits, segment) in [(10, 700), (12, 4096), (16, 9000)] {
                let mut optimal = Optimal::new(level, window_bits, Some(data.len()));
                let mut literals = 0;
                for start in (0..data.len()).step_by(segment) {
                    let range = start..data.len().min(start + segment);
                    let commands = parse(&mut optimal, &data, range.clone(), start as u64);
                    literals += commands.iter().map(|c| c.insert as usize).sum::<usize>();
                    replay(
                        &data,
                        range,
                        start as u64,
                        window_size(window_bits),
                        &commands,
                    );
                }
                if kind != "noise" {
                    assert!(literals < data.len() * 2 / 3, "{kind} {literals}");
                }
            }
        }
    }
}

#[test]
fn segments_of_a_few_bytes_have_commands() {
    let data = b"aaaaaaaaaaaabcabcabcabc";
    for level in LEVELS {
        for start in 0..data.len() {
            for end in start + 1..=data.len() {
                let mut optimal = Optimal::new(level, 10, None);
                let commands = parse(&mut optimal, data, start..end, start as u64);
                replay(data, start..end, start as u64, window_size(10), &commands);
            }
        }
        let mut optimal = Optimal::new(level, 10, None);
        assert_eq!(parse(&mut optimal, data, 5..5, 5), []);
    }
}

#[test]
fn commands_depend_on_the_last_window_only() {
    let segment = 1000;
    for level in LEVELS {
        for (kind, data) in kinds(6 * segment) {
            for window_bits in [10, 12] {
                let window = window_size(window_bits);
                let new = || Optimal::new(level, window_bits, Some(data.len()));
                let mut serial = new();
                let mut moving = new();
                let mut again = new();
                let mut dropped = 0;
                for start in (0..data.len()).step_by(segment) {
                    let position = start as u64;
                    let range = start..data.len().min(start + segment);
                    let expected = parse(&mut serial, &data, range.clone(), position);
                    let check = |commands: Vec<Command>, how: &str| {
                        assert!(commands == expected, "{kind} {window_bits} {start} {how}");
                    };
                    // One that never saw what is before the window, which
                    // the data does not even have.
                    let before = start.saturating_sub(window);
                    let mut primed = new();
                    let front = &data[before..range.end];
                    primed.prime(front, start - before);
                    check(
                        parse(&mut primed, front, start - before..front.len(), position),
                        "primed",
                    );
                    // One whose data moves.
                    if start.is_multiple_of(2000) && before > dropped {
                        moving.rebase(before - dropped);
                        dropped = before;
                    }
                    check(
                        parse(
                            &mut moving,
                            &data[dropped..],
                            start - dropped..range.end - dropped,
                            position,
                        ),
                        "moved",
                    );
                    // One that parsed something else before.
                    again.reset();
                    parse(&mut again, &data, range.clone(), position);
                    again.reset();
                    again.prime(&data, start);
                    check(parse(&mut again, &data, range, position), "reset");
                }
            }
        }
    }
}
