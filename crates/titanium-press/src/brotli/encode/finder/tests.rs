use super::*;
use crate::brotli::dictionary::{self, INDEX_BITS, MAX_TRANSFORMED, TRANSFORMS};
use crate::brotli::encode::level::Level;

fn rng(seed: u32) -> impl FnMut() -> u32 {
    let mut state = seed | 1;
    move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    }
}

/// Data of several kinds, `len` bytes each.
fn samples(len: usize) -> Vec<Vec<u8>> {
    let mut next = rng(7);
    let mut text = Vec::new();
    while text.len() < len {
        let word = next() as usize % 97;
        let word = dictionary::word(4 + word % 8, word * word % 512);
        text.extend_from_slice(word);
        text.push(b" ,\n "[next() as usize % 4]);
    }
    let mut records = Vec::new();
    while records.len() < len {
        let i = records.len() as u32 / 24;
        records.extend_from_slice(&i.to_le_bytes());
        records.extend_from_slice(&(i / 7 * 1000).to_be_bytes());
        records.extend_from_slice(&(next() & 0xff00ff).to_le_bytes());
        records.extend_from_slice(b"\0\0\0\x01name\xff\xff\xff\xff");
    }
    let mut runs = Vec::new();
    while runs.len() < len {
        let run = 1 << (next() % 11);
        runs.resize(runs.len() + run as usize, next() as u8 % 3);
    }
    let mut mixed = text[..len / 3].to_vec();
    mixed.extend((0..len / 3).map(|_| next() as u8));
    mixed.extend_from_slice(&text[..len - 2 * (len / 3)]);
    let noise = (0..len).map(|_| next() as u8).collect();
    let letters = (0..len).map(|_| b"acgt"[next() as usize % 4]).collect();
    let mut all = vec![text, records, runs, mixed, noise, letters, vec![0; len]];
    all.iter_mut().for_each(|data| data.truncate(len));
    all
}

/// The settings of every level with a window of `bits`.
fn settings(bits: u32) -> impl Iterator<Item = Settings> {
    (0..=9).map(move |level| Settings {
        window_bits: bits,
        ..Level::new(level).unwrap().settings()
    })
}

/// Makes the bytes of `data[range]` from the commands and checks that they
/// refer only to what the format and the segments allow.
fn replay(data: &[u8], range: Range<usize>, window: usize, commands: &[Command]) {
    let mut recent = if range.start == 0 {
        [4, 11, 15, 16]
    } else {
        [0; 4]
    };
    let mut out = data[..range.start].to_vec();
    for (i, command) in commands.iter().enumerate() {
        let literals = out.len()..out.len() + command.insert as usize;
        out.extend_from_slice(&data[literals]);
        if command.copy == 0 {
            assert_eq!(i + 1, commands.len());
            assert_eq!((command.output, command.distance), (0, 0));
            continue;
        }
        assert!(command.copy >= 2);
        let known = |i: usize| {
            assert_ne!(recent[i], 0, "a distance from before the segment");
            recent[i]
        };
        let near = |code: u32| [-1, 1, -2, 2, -3, 3][code as usize];
        let distance = match command.distance {
            code @ 0..4 => known(code as usize),
            code @ 4..10 => known(0) + near(code - 4),
            code @ 10..16 => known(1) + near(code - 10),
            code => code as i32 - 15,
        };
        let distance = usize::try_from(distance).unwrap();
        let reach = out.len().min(window);
        if distance > reach {
            let (len, index) = (command.copy as usize, distance - reach - 1);
            let word = dictionary::word(len, index % (1 << INDEX_BITS[len]));
            let mut made = [0; MAX_TRANSFORMED];
            let len = TRANSFORMS[index >> INDEX_BITS[len]].apply(word, &mut made);
            assert_eq!(len, command.output as usize);
            out.extend_from_slice(&made[..len]);
        } else {
            assert_eq!(command.copy, command.output);
            for _ in 0..command.copy {
                out.push(out[out.len() - distance]);
            }
            if command.distance != 0 {
                recent = [distance as i32, recent[0], recent[1], recent[2]];
            }
        }
    }
    assert_eq!(out.len(), range.end);
    assert!(out == data[..range.end]);
}

/// The place at `position` in a stream of one stripe, for `finder`.
fn place(finder: &Finder, position: usize) -> Place {
    let window = window_size(finder.settings.window_bits);
    Place::new(position as u64, u64::MAX, window)
}

/// The commands of each segment of `data`, by one finder.
fn serial(finder: &mut Finder, data: &[u8], segment: usize) -> Vec<Vec<Command>> {
    let starts = (0..data.len()).step_by(segment);
    let parse = |start: usize| {
        let range = start..data.len().min(start + segment);
        let mut commands = Vec::new();
        let place = place(finder, start);
        finder.parse(&data[..range.end], range, place, &mut commands);
        commands
    };
    starts.map(parse).collect()
}

#[test]
fn commands_make_the_data() {
    for data in samples(15_000) {
        for settings in settings(12) {
            let mut finder = Finder::new(settings, Some(data.len()));
            for (i, commands) in serial(&mut finder, &data, 7000).iter().enumerate() {
                let range = i * 7000..data.len().min((i + 1) * 7000);
                replay(&data, range, window_size(12), commands);
            }
        }
    }
}

#[test]
fn short_data_has_commands() {
    let text = b"abcabcabcabcabc, time time time";
    for settings in settings(10) {
        for len in 0..text.len() {
            for hint in [None, Some(len)] {
                let mut finder = Finder::new(settings, hint);
                let mut commands = Vec::new();
                let place = place(&finder, 0);
                finder.parse(text, 0..len, place, &mut commands);
                replay(text, 0..len, window_size(10), &commands);
            }
        }
    }
}

#[test]
fn a_run_is_a_single_copy() {
    let data = [7; 30_000];
    for settings in settings(12) {
        let mut finder = Finder::new(settings, Some(data.len()));
        for commands in serial(&mut finder, &data, 10_000) {
            assert_eq!(commands.len(), 1, "{settings:?}");
        }
    }
}

#[test]
fn a_finder_needs_only_the_window() {
    // Segments may start at any place of a grid.
    const SEGMENT: usize = 2501;
    for data in samples(10_000) {
        let hint = Some(data.len());
        // Windows shorter and longer than a segment.
        for settings in settings(10).chain(settings(12)) {
            let window = window_size(settings.window_bits);
            let expected = serial(&mut Finder::new(settings, hint), &data, SEGMENT);
            // One finder takes the segments from the last to the first.
            let mut reused = Finder::new(settings, hint);
            for (i, expected) in expected.iter().enumerate().rev() {
                let start = i * SEGMENT;
                let range = start..data.len().min(start + SEGMENT);
                let mut commands = Vec::new();
                reused.reset(hint);
                let place = place(&reused, start);
                reused.parse(&data, range.clone(), place, &mut commands);
                assert!(commands == *expected, "{settings:?} {i}");
                // Another one has only the window.
                let from = start.saturating_sub(window);
                let mut finder = Finder::new(settings, hint);
                commands.clear();
                let range = start - from..range.end - from;
                finder.parse(&data[from..], range, place, &mut commands);
                assert!(commands == *expected, "{settings:?} {i}");
            }
        }
    }
}

#[test]
fn moving_the_data_changes_nothing() {
    const SEGMENT: usize = 2003;
    for data in samples(10_000) {
        let hint = Some(data.len());
        for settings in settings(10) {
            let window = window_size(settings.window_bits);
            let expected = serial(&mut Finder::new(settings, hint), &data, SEGMENT);
            let mut finder = Finder::new(settings, hint);
            let mut gone = 0;
            for (i, expected) in expected.iter().enumerate() {
                let start = i * SEGMENT;
                let end = data.len().min(start + SEGMENT);
                let keep = start.saturating_sub(window + i * 100);
                finder.rebase(keep - gone);
                gone = keep;
                let mut commands = Vec::new();
                let range = start - gone..end - gone;
                let place = place(&finder, start);
                finder.parse(&data[gone..end], range, place, &mut commands);
                assert!(commands == *expected, "{settings:?} {i}");
            }
        }
    }
}

#[test]
fn segments_of_a_few_bytes_find_what_is_in_front_of_them() {
    let data = &samples(300)[0];
    let hint = Some(data.len());
    for settings in settings(10) {
        for segment in [1, 3, 7, 8, 9, 20] {
            let expected = serial(&mut Finder::new(settings, hint), data, segment);
            for (i, expected) in expected.iter().enumerate() {
                let range = i * segment..data.len().min((i + 1) * segment);
                replay(data, range.clone(), window_size(10), expected);
                let mut finder = Finder::new(settings, hint);
                let mut commands = Vec::new();
                let place = place(&finder, range.start);
                finder.parse(data, range, place, &mut commands);
                assert!(commands == *expected, "{settings:?} {segment} {i}");
            }
        }
    }
}

#[test]
fn a_reset_finder_is_as_good_as_a_new_one() {
    for data in samples(6000) {
        for settings in settings(11) {
            let mut reused = Finder::new(settings, Some(1000));
            // The tables get larger and smaller.
            for len in [3000, 6000, 500, 4000, 0, 6000] {
                reused.reset(Some(len));
                let mut new = Finder::new(settings, Some(len));
                let data = &data[..len];
                let commands = serial(&mut reused, data, 2500);
                assert!(commands == serial(&mut new, data, 2500), "{settings:?}");
            }
        }
    }
}

#[test]
fn the_numbers_of_positions_may_wrap() {
    for data in samples(6000).into_iter().take(4) {
        let hint = Some(data.len());
        for settings in settings(11) {
            let window = window_size(settings.window_bits) as u32;
            let expected = serial(&mut Finder::new(settings, hint), &data, 2500);
            for first in [PERIOD - 3000, 5 * PERIOD - 10, u32::MAX - 4000] {
                let mut finder = Finder::new(settings, hint);
                (finder.base, finder.swept) = (first, first);
                with!(&mut finder.tables, table => table.sweep(first, window));
                assert!(serial(&mut finder, &data, 2500) == expected, "{settings:?}");
            }
        }
    }
}

#[test]
fn old_positions_do_not_come_back() {
    for data in samples(6000).into_iter().take(4) {
        let hint = Some(data.len());
        for settings in settings(12) {
            let expected = serial(&mut Finder::new(settings, hint), &data, 2500);
            let mut finder = Finder::new(settings, hint);
            serial(&mut finder, &data, 2500);
            for back in [0, 5000, 1000, 9000, 4000, 4100, 100] {
                finder.reset(hint);
                // As if the stream had gone on without these hashes until
                // the old positions look new.
                finder.base += PERIOD - back;
                assert!(serial(&mut finder, &data, 2500) == expected, "{settings:?}");
            }
        }
    }
}
