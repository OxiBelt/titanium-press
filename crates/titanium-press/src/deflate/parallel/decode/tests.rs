//! Whatever the plan, the threads give the output of the serial decoder,
//! or its error.

#![allow(clippy::unwrap_used, clippy::panic)]

use super::*;
use crate::checksum::Crc32;
use crate::deflate::{Deflater, Level, WINDOW_SIZE};

struct Rng(u32);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }
}

/// Words, noise, runs, markers and copies from anywhere in the window.
fn sample(len: usize, rng: &mut Rng) -> Vec<u8> {
    let words = ["front", "run", "the", "of", "a", "marker", "part", "\n"];
    let mut out = Vec::with_capacity(len + 300);
    while out.len() < len {
        match rng.below(16) {
            0 => out.extend((0..rng.below(100)).map(|_| rng.next() as u8)),
            1 => out.extend(std::iter::repeat_n(b'-', rng.below(400))),
            2 => out.extend_from_slice(&MARKER),
            3..6 if out.len() > 300 => {
                let from = out.len() - 1 - rng.below(out.len().min(WINDOW_SIZE) - 1);
                for i in from..from + 3 + rng.below(80) {
                    out.push(out[i]);
                }
            }
            _ => {
                out.extend_from_slice(words[rng.below(words.len())].as_bytes());
                out.push(b' ');
            }
        }
    }
    out.truncate(len);
    out
}

/// Compresses `data` after `dict`, with a flush after every few bytes of
/// input: up to `every`. Some flushes come twice.
fn flushed(data: &[u8], dict: &[u8], level: u8, every: usize, rng: &mut Rng) -> Vec<u8> {
    let mut out = Vec::new();
    let mut deflater = Deflater::with_dictionary(Level::new(level).unwrap(), dict);
    let mut rest = data;
    while !rest.is_empty() {
        let (now, later) = rest.split_at((1 + rng.below(every)).min(rest.len()));
        deflater.write(now, &mut out);
        rest = later;
        for _ in 0..=rng.below(8) / 7 {
            deflater.flush(&mut out);
        }
    }
    deflater.finish(&mut out);
    out
}

/// Plans with parts from a byte to all of the output, runs from a match
/// to more than a part, and few or many of them that may wait.
fn plans(len: usize) -> Vec<Plan> {
    [
        (1, 2, 1, 1),
        (100, 3, 5000, 1000),
        (1000, 4, 300, 8),
        (3000, 2, 1 << 20, 0),
        (30_000, 4, 9000, 16),
        (len / 5, 3, len / 20, 6),
        (len / 3, 1, 10_000, 2),
        (2 * len, 2, len, 2),
    ]
    .map(|(part, threads, run, ahead)| Plan {
        threads,
        part,
        run,
        ahead,
    })
    .into()
}

type Decoded = Result<(Vec<u8>, usize, u32), DecodeError>;

fn serial(input: &[u8], limit: usize, ceiling: usize, dict: Option<&[u8]>) -> Decoded {
    let mut out = Vec::new();
    let limit = Some(limit as u64);
    let used = inflate_append(input, &mut out, limit, ceiling, dict, Expect::Nothing)?;
    let crc = Crc32::checksum(&out);
    Ok((out, used, crc))
}

/// Decodes at least `head` bytes with one thread and the rest as planned.
fn planned(
    plan: Plan,
    input: &[u8],
    limit: usize,
    ceiling: usize,
    dict: Option<&[u8]>,
    head: usize,
    room: usize,
) -> Decoded {
    let mut front = Front::new(ceiling, dict);
    let mut start = Vec::new();
    if head > 0 {
        let (done, place) = front.decode(input, limit, |_, _, len| len >= head)?;
        start = place.into_bytes();
        if done {
            let crc = Crc32::checksum(&start);
            return Ok((start, front.ip, crc));
        }
    }
    let decoder = Decoder::new(input, limit, ceiling, plan);
    let (out, used, crc): (_, _, Crc32) = decoder.decode(front, start, room)?;
    Ok((out, used, crc.value()))
}

/// Compares every plan with the serial decoder.
fn compare(input: &[u8], limit: usize, ceiling: usize, dict: Option<&[u8]>) {
    let expected = serial(input, limit, ceiling, dict);
    let size = expected.as_ref().map_or(1000, |(out, ..)| out.len());
    for (i, plan) in plans(size).into_iter().enumerate() {
        // As much room as needed, too little, too much and none at all.
        let room = [size, size / 2, 2 * size + 1, 0][i % 4].min(limit);
        let head = [0, 1, 40_000][i % 3];
        let got = planned(plan, input, limit, ceiling, dict, head, room);
        assert!(
            got == expected,
            "{plan:?} {head} {room} {limit} {ceiling}: {:?} instead of {:?}",
            got.map(|(out, used, crc)| (out.len(), used, crc)),
            expected.map(|(out, used, crc)| (out.len(), used, crc)),
        );
    }
}

#[test]
fn flushed_streams_decode_as_with_one_thread() {
    let mut rng = Rng(0x2545_f491);
    let data = sample(300_000, &mut rng);
    for (level, len, every) in [
        (0, 100_000, 20_000),
        (1, 0, 1),
        (1, 1, 1),
        (1, 3000, 10),
        (1, 200_000, 500),
        (2, data.len(), 30_000),
        (6, data.len(), 100_000),
        (9, 150_000, 40_000),
    ] {
        let data = &data[..len];
        let mut stream = flushed(data, &[], level, every, &mut rng);
        compare(&stream, usize::MAX, WINDOW_SIZE, None);
        // What follows the stream has no influence.
        stream.extend_from_slice(&MARKER);
        stream.extend_from_slice(&flushed(&data[..len / 9], &[], 1, 1000, &mut rng));
        compare(&stream, usize::MAX, WINDOW_SIZE, None);
        assert_eq!(
            serial(&stream, usize::MAX, WINDOW_SIZE, None).unwrap().0,
            data
        );
    }
}

#[test]
fn markers_that_are_none_change_nothing() {
    // Stored blocks that hold streams with flushes of their own: a thread
    // finds a marker in them and decodes something that is not there.
    let mut rng = Rng(0x9e37_79b9);
    let data = sample(60_000, &mut rng);
    let mut outer = Vec::new();
    while outer.len() < 250_000 {
        let level = 1 + rng.below(9) as u8;
        outer.extend(flushed(&data, &[], level, 5000, &mut rng));
        outer.extend_from_slice(&data[..rng.below(3000)]);
    }
    for (level, every) in [(0, 50_000), (0, 200_000), (1, 60_000), (6, 1 << 20)] {
        let stream = flushed(&outer, &[], level, every, &mut rng);
        compare(&stream, usize::MAX, WINDOW_SIZE, None);
        assert_eq!(
            serial(&stream, usize::MAX, WINDOW_SIZE, None).unwrap().0,
            outer
        );
    }
}

#[test]
fn damaged_streams_give_the_error_of_one_thread() {
    let mut rng = Rng(0x1234_5677);
    let data = sample(40_000, &mut rng);
    let mut errors = 0;
    for round in 0..250 {
        let level = rng.below(10) as u8;
        let mut stream = flushed(&data, &[], level, 4000, &mut rng);
        match round % 3 {
            0 => stream.truncate(rng.below(stream.len())),
            1 => {
                let at = rng.below(stream.len());
                stream[at] ^= 1 << rng.below(8);
            }
            // Another stream goes on after a flush: its matches may reach
            // before the start of this one.
            _ => {
                let at = rng.below(stream.len());
                let marker = stream[at..].windows(4).position(|w| w == MARKER);
                if let Some(marker) = marker {
                    stream.drain(..at + marker + 4);
                }
            }
        }
        errors += usize::from(serial(&stream, usize::MAX, WINDOW_SIZE, None).is_err());
        compare(&stream, usize::MAX, WINDOW_SIZE, None);
    }
    assert!(errors > 100, "{errors}");
}

#[test]
fn limits_dictionaries_and_small_windows_count() {
    let mut rng = Rng(0x5bd1_e995);
    let data = sample(150_000, &mut rng);
    let (dict, data) = data.split_at(40_000);
    for level in [1, 6] {
        let stream = flushed(data, dict, level, 9000, &mut rng);
        let window = &dict[dict.len() - WINDOW_SIZE..];
        assert!(
            serial(&stream, usize::MAX, WINDOW_SIZE, Some(window))
                .unwrap()
                .0
                == data
        );
        // Without all of the dictionary, some match reaches too far.
        for dict in [Some(window), Some(&window[20_000..]), Some(&[]), None] {
            compare(&stream, usize::MAX, WINDOW_SIZE, dict);
        }
        for ceiling in [256, 4096, 16_384] {
            compare(&stream, usize::MAX, ceiling, Some(window));
        }
        for limit in [0, 1, 40_000, data.len() - 1, data.len(), data.len() + 1] {
            compare(&stream, limit, WINDOW_SIZE, Some(window));
        }
    }
}

#[test]
fn a_panic_ends_the_call() {
    /// Panics on the thread that checksums the first output.
    #[derive(Clone, Copy, Default)]
    struct Broken;
    impl Check for Broken {
        fn update(&mut self, _data: &[u8]) {
            panic!("on purpose");
        }
        fn append(&mut self, _next: Self, _len: u64) {}
    }
    let mut rng = Rng(7);
    let data = sample(100_000, &mut rng);
    let stream = flushed(&data, &[], 1, 3000, &mut rng);
    for plan in plans(data.len()) {
        let result = std::panic::catch_unwind(|| {
            let front = Front::new(WINDOW_SIZE, None);
            let decoder = Decoder::new(&stream, usize::MAX, WINDOW_SIZE, plan);
            decoder.decode::<Broken>(front, Vec::new(), 1000).is_ok()
        });
        assert!(result.is_err(), "{plan:?}");
    }
}

#[test]
fn a_guess_follows_the_sample_and_the_claim() {
    let len = 10_000_000;
    let claim = Expect::Claimed(30_000_000);
    // The claim stands if the sample is not too far off.
    for got in [80, 200, 300, 1100] {
        assert_eq!(guess_size(len, claim, (100, got)), (30_000_000, 30_000_000));
    }
    let both = |size| (size, size * 4);
    assert_eq!(guess_size(len, claim, (100, 70)), both(7_000_000));
    assert_eq!(guess_size(len, claim, (100, 1300)).0, 130_000_000);
    assert_eq!(guess_size(len, Expect::Input, (100, 400)), both(40_000_000));
    assert_eq!(guess_size(len, Expect::Nothing, (3, 6)), both(20_000_000));
    // The length of the input bounds every guess.
    let most = (len * 32, len * 32);
    assert_eq!(guess_size(len, Expect::Input, (1, 1000)), most);
    assert_eq!(guess_size(1000, Expect::Input, (1, 1000)), both(1_000_000));
    assert!(guess_size(usize::MAX, claim, (1, usize::MAX)).1 > 1 << 30);
    // More than 2^32 bytes: the claim is what is left of them.
    if let Ok(size) = usize::try_from((1_u64 << 32) + 1000) {
        let claim = Expect::Claimed(1000);
        assert_eq!(guess_size(1 << 28, claim, (1000, 16_100)), (size, size));
    }
}

#[test]
fn a_plan_fits_the_output_and_the_threads() {
    assert_eq!(Plan::new(0, 8).threads, 1);
    assert_eq!(Plan::new(3 * MIN_SHARE, 8).threads, 3);
    for threads in [1, 2, 4, 30, 1000] {
        let plan = Plan::new(usize::MAX, threads);
        assert_eq!(plan.threads, threads);
        // Longer ones for very many threads.
        assert_eq!(plan.run, RUN.max(threads * RUN_PER_THREAD));
        assert_eq!(plan.part, PART.max(threads * PART_PER_THREAD));
        // As many parts may wait as threads work on, and more.
        assert!(plan.ahead * plan.run >= 2 * threads * plan.part);
    }
}

#[test]
fn parts_follow_the_ratio_and_the_markers() {
    let input = vec![0; 40_000_000];
    let plan = Plan::new(usize::MAX, 4);
    let decoder = Decoder::new(&input, usize::MAX, WINDOW_SIZE, plan);
    let mut state = Shared::<()> {
        front: None,
        parts: BTreeSet::from([0]),
        empty: 0,
        sample: (1000, 3000),
        chains: BTreeMap::new(),
        waiting: 0,
        tasks: BTreeMap::new(),
        jobs: Vec::new(),
        pieces: Vec::new(),
        end: None,
        scratches: Vec::new(),
        histories: Vec::new(),
        idle: 0,
        moved: false,
    };
    let mut at = 0;
    let mut next = |state: &mut Shared<'_, ()>| {
        let part = decoder.take_part(state).unwrap();
        assert_eq!(part.start, at);
        at = part.end;
        part.len()
    };
    assert_eq!(next(&mut state), PART / 3);
    // The parts get shorter where the data compresses better, ...
    for _ in 0..10 {
        decoder.add_sample(&mut state, 100_000, 1_000_000);
    }
    let len = next(&mut state);
    assert!((PART / 11..PART / 9).contains(&len), "{len}");
    // ... longer where many of them have no marker, ...
    for _ in 0..12 {
        let empty = Ahead {
            run: None,
            tail: Tail::Lost(None),
            task: None,
        };
        decoder.keep(&mut state, 0, empty);
    }
    assert_eq!(next(&mut state), 8 * len);
    // ... and shorter again at the end of the input.
    state.empty = 0;
    let mut last = len;
    while decoder.input.len() - state.parts.last().unwrap() > len / 4 {
        let len = next(&mut state);
        assert!(len <= last);
        last = len;
    }
    assert!(last < len / 4, "{last}");
    state.parts = BTreeSet::from([decoder.input.len()]);
    assert_eq!(decoder.take_part(&mut state), None);
}

#[test]
fn the_first_marker_is_found_anywhere() {
    let mut rng = Rng(99);
    for len in [0, 3, 4, 5, 63, 64, 65, 200, 1000] {
        for _ in 0..200 {
            // Often parts of markers, seldom whole ones.
            let bytes: Vec<u8> = (0..len)
                .map(|_| [0, 0xff, 1, 0xfe][rng.below(if len > 200 { 4 } else { 2 })])
                .collect();
            let from = rng.below(len + 1);
            let to = from + rng.below(len - from + 1);
            let expected = (from.max(4)..to).find(|&at| bytes[at - 4..at] == MARKER);
            assert_eq!(find_marker(&bytes, from, to), expected, "{len} {from} {to}");
        }
    }
}
