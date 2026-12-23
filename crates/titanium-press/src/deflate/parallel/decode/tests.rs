//! Whatever the plan, the threads give the output of the serial decoder,
//! or its error.

#![allow(clippy::unwrap_used, clippy::panic)]

use super::plan::{MIN_SHARE, PART, PART_PER_THREAD, RUN, RUN_PER_THREAD};
use super::*;
use crate::checksum::Crc32;
use crate::deflate::{Deflater, Level, WINDOW_SIZE, inflate_append};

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
/// to more than a part, few or many of them that may wait, and pieces that
/// end anywhere.
fn plans(len: usize) -> Vec<Plan> {
    [
        (1, 2, 1, 1, 1 + len / 99),
        (100, 3, 5000, 1000, 50_000),
        (1000, 4, 300, 8, usize::MAX),
        (3000, 2, 1 << 20, 0, 9999),
        (30_000, 4, 9000, 16, 30_001),
        (len / 5, 3, len / 20, 6, 1 + len / 7),
        (len / 3, 1, 10_000, 2, 1 << 16),
        (2 * len, 2, len, 2, 20_000),
    ]
    .map(|(part, threads, run, ahead, piece)| Plan {
        threads,
        part,
        run,
        ahead,
        piece,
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
        // At the end of a block or in the middle of it.
        let (done, place) = front.decode(input, limit, 2 * head, |_, _, len| len >= head)?;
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

/// A plan with room for all of a short stream in a run.
const LONG: Plan = Plan {
    threads: 1,
    part: 1000,
    run: 100_000,
    ahead: 9,
    piece: usize::MAX,
};

/// Opens a chain for `part` and looks for its start. Returns the first run
/// to decode.
fn begin<C>(state: &mut Shared<'_, C>, input: &[u8], part: Range<usize>) -> Option<Task> {
    state.open(part.start);
    state.begin(part.clone(), find_marker(input, part.start, part.end));
    state.tasks.remove(&part.start)
}

/// A decoder at the marker that ends before `at`, and where it goes on.
fn front_at(input: &[u8], at: usize) -> Front<'_> {
    let mut front = Front::new(WINDOW_SIZE, None);
    let head = front.decode(input, usize::MAX, usize::MAX, |_, ip, _| ip >= at);
    assert!(matches!(head, Ok((false, _))));
    assert_eq!(front.ip, at);
    front.next = Next::Marker;
    front
}

/// Bits of a stream.
#[derive(Default)]
struct Bits(Vec<u8>);

impl Bits {
    /// Appends a number of `n` bits.
    fn put(&mut self, value: u32, n: u32) {
        self.0.extend((0..n).map(|i| (value >> i) as u8 & 1));
    }

    /// Appends a Huffman code: its first bit is the highest.
    fn put_code(&mut self, code: u32, n: u32) {
        self.put(code.reverse_bits() >> (32 - n), n);
    }

    fn bytes(&self) -> impl Iterator<Item = u8> + '_ {
        let bytes = self.0.chunks(8);
        bytes.map(|bits| bits.iter().rev().fold(0, |byte, bit| byte << 1 | bit))
    }
}

/// Appends a block that ends with the bytes of a marker, but for the last
/// bit: this one starts the last block, one that is stored and empty so
/// far.
fn almost_a_marker(stream: &mut Vec<u8>) {
    let mut bits = Bits::default();
    // A dynamic block with codes for 257 literals and one distance.
    bits.put(0b100, 3);
    bits.put(0, 10);
    bits.put(15, 4);
    // The lengths up to 12 have codes of 4 bits, the others of 5 bits.
    let order = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    for len in order {
        bits.put(4 + u32::from(len > 12), 3);
    }
    // The 15 letters from `a` on: a zero bit after more and more ones. The
    // end of the block is 15 ones.
    for symbol in 0..258 {
        let len: u32 = match symbol {
            97..112 => symbol - 96,
            256 => 15,
            257 => 1,
            _ => 0,
        };
        let (code, n) = if len > 12 { (len + 13, 5) } else { (len, 4) };
        bits.put_code(code, n);
    }
    let odd = bits.0.len() % 8;
    bits.put(0, 24 - odd as u32);
    bits.put(0x7fff, 15);
    bits.put(1, 1);
    stream.extend(bits.bytes());
}

#[test]
fn a_marker_ends_at_a_byte() {
    // The decoder is after a block and after the bytes of a marker, but
    // the last bit of them belongs to the next block. From the next byte on
    // the input reads as another block, one that is not the last.
    let mut rng = Rng(0x0dd_b175);
    let data = sample(50_000, &mut rng);
    let mut stream = Vec::new();
    let mut deflater = Deflater::new(Level::new(0).unwrap());
    deflater.write(&data[..40_000], &mut stream);
    deflater.flush(&mut stream);
    let flushed = stream.len();
    almost_a_marker(&mut stream);
    let almost = stream.len();
    assert!(stream.ends_with(&MARKER));
    stream.push(0);
    stream.extend_from_slice(&10_000_u16.to_le_bytes());
    stream.extend_from_slice(&(!10_000_u16).to_le_bytes());
    stream.extend_from_slice(&data[40_000..]);
    let (out, used, _) = serial(&stream, usize::MAX, WINDOW_SIZE, None).unwrap();
    assert!(out.starts_with(&data[..40_000]) && out.ends_with(&data[40_000..]));
    assert_eq!(used, stream.len());
    compare(&stream, usize::MAX, WINDOW_SIZE, None);
    // Whatever the threads happen to do, the front does not stop there.
    let decoder = Decoder::new(&stream, usize::MAX, WINDOW_SIZE, LONG);
    let mut found = Vec::new();
    let mut front = Front::new(WINDOW_SIZE, None);
    let end = front.decode(&stream, usize::MAX, usize::MAX, |core, ip, _| {
        if stream[..ip].ends_with(&MARKER) {
            found.push((ip, decoder.after_marker(core, ip)));
        }
        false
    });
    assert!(matches!(end, Ok((true, _))));
    assert_eq!(found, [(flushed, true), (almost, false)]);
}

#[test]
fn the_front_waits_only_for_what_comes_next() {
    let mut rng = Rng(0x0bad_f00d);
    let data = sample(200_000, &mut rng);
    let stream = flushed(&data, &[], 1, 5000, &mut rng);
    let markers: Vec<usize> = (0..stream.len())
        .filter(|&at| stream[..at].ends_with(&MARKER))
        .collect();
    let at = markers[markers.len() / 2];
    let decoder = Decoder::new(&stream, usize::MAX, WINDOW_SIZE, LONG);
    // A part whose chain starts at the front, or before it.
    for start in [at, at - 1] {
        let part = start..at + 1;
        let mut state = Shared::<()>::new((1, 1));
        state.parts = BTreeSet::from([part.start, part.end]);
        assert!(!state.front_can_move());
        state.front = Some(front_at(&stream, at));
        // No thread has taken the part, or one looks for the marker.
        assert!(state.front_can_move());
        state.open(part.start);
        assert!(!state.front_can_move());
        // The first run waits for a thread, or one decodes it.
        state.begin(part.clone(), Some(start));
        assert!(state.front_can_move());
        let task = state.tasks.remove(&part.start).unwrap();
        assert_eq!(state.front_can_move(), start != at);
        if start != at {
            let front = state.front.take().unwrap();
            let step = decoder.next_step(&mut state, &front);
            assert!(matches!(step, Step::Decode(None)));
            // The thread finds out that nobody needs the chain.
            assert_eq!(decoder.floor.load(Ordering::Relaxed), part.end);
            assert!(state.chains.is_empty());
        } else {
            let found = decoder.decode_ahead(task, &mut Vec::new(), 0);
            state.keep(part.start, found);
            assert!(state.front_can_move());
        }
    }
    // A part without a marker.
    let part = at + 1..at + 2;
    let mut state = Shared::<()>::new((1, 1));
    state.parts = BTreeSet::from([part.start, part.end]);
    assert!(begin(&mut state, &stream, part.clone()).is_none());
    let mut front = front_at(&stream, at);
    front.ip = part.start;
    state.front = Some(front);
    assert!(state.front_can_move());
}

#[test]
fn a_run_that_fails_keeps_planes_only_for_the_front() {
    // Output for two runs and more, then a block of a type that does not
    // exist.
    let mut rng = Rng(0x0dd_ba11);
    let data = sample(120_000, &mut rng);
    let mut stream = Vec::new();
    let mut deflater = Deflater::new(Level::new(1).unwrap());
    let (before, after) = data.split_at(40_000);
    deflater.write(before, &mut stream);
    deflater.flush(&mut stream);
    let at = stream.len();
    deflater.write(after, &mut stream);
    deflater.flush(&mut stream);
    let end = stream.len();
    stream.extend([0b111; 100]);
    let plan = Plan {
        run: 30_000,
        piece: 7000,
        ..LONG
    };
    let decoder = Decoder::new(&stream, usize::MAX, WINDOW_SIZE, plan);
    let part = at..stream.len();
    let next = |state: &mut Shared<'_, Crc32>, task: Option<Task>| {
        let ahead = decoder.decode_ahead(task.unwrap(), &mut Vec::new(), 0);
        let found = ahead.run.is_some();
        state.keep(at, ahead);
        found
    };
    // The front comes before the last run fails, or after it.
    for waits in [true, false] {
        decoder.floor.store(0, Ordering::Relaxed);
        let mut state = Shared::<Crc32>::new((1, 1));
        state.parts = BTreeSet::from([part.start, part.end]);
        let task = begin(&mut state, &stream, part.clone());
        assert!(next(&mut state, task));
        let task = state.tasks.remove(&at);
        assert!(next(&mut state, task));
        let mut last = state.tasks.remove(&at);
        if !waits {
            assert!(!next(&mut state, last.take()));
            assert!(matches!(state.chains[&at].tail, Tail::Lost(None)));
            assert_eq!(state.scratches.len(), 1);
        }
        state.front = Some(front_at(&stream, at));
        let (shared, wake) = (Mutex::new(state), Condvar::new());
        for _ in 0..2 {
            assert!(lock(&shared).front_can_move());
            drop(decoder.move_front(lock(&shared), &shared, &wake, 0));
        }
        if waits {
            let mut state = lock(&shared);
            assert!(!state.front_can_move());
            assert!(!next(&mut state, last));
            assert!(matches!(state.chains[&at].tail, Tail::Lost(Some(_))));
            assert!(state.scratches.is_empty() && state.front_can_move());
        }
        // The front goes on with the right window.
        let mut state = decoder.move_front(lock(&shared), &shared, &wake, 0);
        assert!(state.chains.is_empty() && state.end.is_none());
        let mut out = Vec::new();
        while let Some((_, job)) = state.jobs.pop_first() {
            out.extend(job.run::<Crc32>().0.alone.unwrap());
        }
        assert!(out.len() > 60_000 && after.starts_with(&out), "{waits}");
    }
    // A thread that gets to the error in the first run of a part.
    decoder.floor.store(0, Ordering::Relaxed);
    let part = at + 1..stream.len();
    let start = find_marker(&stream, part.start, part.end);
    assert_eq!(start, Some(end));
    let mut state = Shared::<Crc32>::new((1, 1));
    let task = begin(&mut state, &stream, part.clone());
    let ahead = decoder.decode_ahead(task.unwrap(), &mut Vec::new(), 0);
    assert!(ahead.run.is_none());
    state.keep(part.start, ahead);
    assert!(matches!(state.chains[&part.start].tail, Tail::Lost(None)));
    assert_eq!((state.scratches.len(), state.waiting), (1, 0));
}

#[test]
fn a_run_counts_only_if_the_front_gets_to_its_start() {
    // A stream within a stored block, then a marker of the outer stream.
    let mut rng = Rng(0x0bad_cafe);
    let data = sample(60_000, &mut rng);
    let inner = flushed(&data[..9000], &[], 1, 1000, &mut rng);
    let mut stream = Vec::new();
    let mut deflater = Deflater::new(Level::new(0).unwrap());
    let mut ends = Vec::new();
    for piece in [&data[..40_000], &inner, &data[40_000..], &[]] {
        deflater.write(piece, &mut stream);
        deflater.flush(&mut stream);
        ends.push(stream.len());
    }
    deflater.finish(&mut stream);

    let decide = |part: Range<usize>, at: usize, ceiling: usize, limit: usize| {
        let decoder = Decoder::new(&stream, limit, ceiling, LONG);
        let mut state = Shared::<()>::new((1, 1));
        state.parts = BTreeSet::from([part.start, part.end]);
        let task = begin(&mut state, &stream, part.clone()).unwrap();
        let start = task.start;
        let found = decoder.decode_ahead(task, &mut Vec::new(), 0);
        assert!(found.run.is_some());
        state.keep(part.start, found);
        assert_eq!(state.waiting, 1);
        let mut front = Front::new(ceiling, None);
        let head = front.decode(&stream, limit, limit, |_, ip, _| ip >= at);
        assert!(matches!(head, Ok((false, _))));
        assert_eq!(front.ip, at);
        front.next = Next::Marker;
        let step = decoder.next_step(&mut state, &front);
        let over = matches!(step, Step::Over(run, _) if run.input.start == at);
        // Then it still waits to be filled in.
        assert_eq!(state.waiting, usize::from(over));
        assert_eq!(state.misled, start != at);
        over
    };
    let all = usize::MAX;
    // The first marker of the part is the one of the outer stream, ...
    let [first, second] = [ends[0], ends[1]];
    assert!(decide(first..first + 1, first, WINDOW_SIZE, all));
    // ... or one of the inner stream, and the front gets to a later one.
    assert!(!decide(first + 1..second + 1, second, WINDOW_SIZE, all));
    assert!(decide(second - 1..second + 1, second, WINDOW_SIZE, all));
    // With too much output, it does not count.
    let size = 40_000 + inner.len() + 20_000;
    assert!(decide(second..second + 1, second, WINDOW_SIZE, size));
    assert!(!decide(second..second + 1, second, WINDOW_SIZE, size - 1));
}

#[test]
fn a_run_counts_only_after_a_whole_window() {
    let mut rng = Rng(0x0fee_d0e5);
    let data = sample(WINDOW_SIZE, &mut rng);
    for (bits, dict) in [(15, 0), (15, 20_000), (15, 32_767), (12, 0), (8, 99)] {
        let (ceiling, dict) = (1 << bits, &data[..dict]);
        // A last block with the fixed codes: a match of 3 bytes that is as
        // far back as the window can reach.
        let mut block = Bits::default();
        block.put(0b011, 3);
        block.put_code(1, 7);
        block.put_code(2 * bits - 1, 5);
        block.put(u32::MAX, bits - 2);
        block.put(0, 7);
        // It comes after a marker. The dictionary and the output before it
        // are one byte too short for the match, or just long enough.
        let enough = ceiling - dict.len();
        for len in [enough - 1, enough] {
            let mut stream = Vec::new();
            let mut deflater = Deflater::new(Level::new(0).unwrap());
            deflater.write(&data[..len], &mut stream);
            deflater.flush(&mut stream);
            let at = stream.len();
            stream.extend(block.bytes().chain([0; 100]));
            let expected = serial(&stream, usize::MAX, ceiling, Some(dict));
            let expected = expected.map(|(out, used, _)| (out, used));
            assert_eq!(expected.is_ok(), len == enough);
            // A thread that decodes ahead cannot tell which it is, ...
            let decoder = Decoder::new(&stream, usize::MAX, ceiling, LONG);
            let mut state = Shared::<Crc32>::new((1, 1));
            state.parts = BTreeSet::from([at, stream.len()]);
            let task = begin(&mut state, &stream, at..stream.len());
            let ahead = decoder.decode_ahead(task.unwrap(), &mut Vec::new(), 0);
            assert_eq!(ahead.run.as_ref().unwrap().scratch.planes.len(), 3);
            state.keep(at, ahead);
            // ... but the front can.
            let mut front = Front::new(ceiling, Some(dict));
            let head = front.decode(&stream, usize::MAX, usize::MAX, |_, ip, _| ip >= at);
            let mut out = head.unwrap().1.into_bytes();
            front.next = Next::Marker;
            state.front = Some(front);
            let (shared, wake) = (Mutex::new(state), Condvar::new());
            let mut state = decoder.move_front(lock(&shared), &shared, &wake, 0);
            // If the run counts, it still waits to be filled in.
            assert_eq!(state.waiting, usize::from(len == enough), "{ceiling} {len}");
            while state.end.is_none() {
                state = decoder.move_front(state, &shared, &wake, 0);
            }
            while let Some((_, job)) = state.jobs.pop_first() {
                out.extend(job.run::<Crc32>().0.alone.unwrap_or_default());
            }
            let got = state.end.take().unwrap().map(|used| (out, used));
            assert!(got == expected, "{ceiling} {len}");
        }
    }
}

#[test]
fn what_is_ahead_counts_until_a_start_was_none() {
    let mut rng = Rng(0x0ace_0fba);
    let mut stream = Vec::new();
    let mut deflater = Deflater::new(Level::new(1).unwrap());
    let ends = [40_000, 9000, 9000].map(|len| {
        deflater.write(&sample(len, &mut rng), &mut stream);
        deflater.flush(&mut stream);
        stream.len()
    });
    let at = ends[0];
    let part = at..at + 1;
    for misled in [false, true] {
        let decoder = Decoder::new(&stream, usize::MAX, WINDOW_SIZE, LONG);
        let mut state = Shared::<()>::new((1, 1));
        state.misled = misled;
        state.parts = BTreeSet::from([part.start, part.end]);
        let task = begin(&mut state, &stream, part.clone());
        let ahead = decoder.decode_ahead(task.unwrap(), &mut Vec::new(), 0);
        decoder.keep(&mut state, part.start, ahead);
        assert_eq!(state.sample != (1, 1), !misled);
        state.sample = (1, 1);
        state.front = Some(front_at(&stream, at));
        let (shared, wake) = (Mutex::new(state), Condvar::new());
        let state = decoder.move_front(lock(&shared), &shared, &wake, 0);
        assert_eq!(state.front.as_ref().unwrap().ip, ends[1]);
        assert_eq!(state.sample != (1, 1), misled);
    }
}

#[test]
fn the_work_ahead_is_limited() {
    let input = [0; 1000];
    let plan = Plan { part: 1, ..LONG };
    let decoder = Decoder::new(&input, usize::MAX, WINDOW_SIZE, plan);
    let mut state = Shared::<()>::new((1, 1));
    // By the runs that wait for the front, ...
    for waiting in [plan.ahead, plan.ahead - 1] {
        state.waiting = waiting;
        let work = decoder.next_ahead(&mut state);
        assert_eq!(work.is_some(), waiting < plan.ahead);
    }
    // ... by the parts that it has not passed, ...
    for _ in 1..CHAINS {
        assert!(matches!(
            decoder.next_ahead(&mut state),
            Some(Work::Find(_))
        ));
    }
    assert!(decoder.next_ahead(&mut state).is_none());
    // ... and by the end of the stream.
    let mut state = Shared::<()>::new((1, 1));
    state.end = Some(Ok(0));
    assert!(decoder.next_ahead(&mut state).is_none());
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
        // Also one of the thread that has the front, for which all others
        // wait: here the front is in a chain that does not exist.
        let result = std::panic::catch_unwind(|| {
            let mut front = Front::new(WINDOW_SIZE, None);
            front.next = Next::Chain(0);
            let decoder = Decoder::new(&stream, usize::MAX, WINDOW_SIZE, plan);
            decoder.decode::<Crc32>(front, Vec::new(), 1000).is_ok()
        });
        assert!(result.is_err(), "{plan:?}");
    }
}

#[test]
fn a_call_works_while_its_thread_panics() {
    /// Decodes when it is dropped.
    struct Late<'a>(&'a mut dyn FnMut());
    impl Drop for Late<'_> {
        fn drop(&mut self) {
            (self.0)();
        }
    }
    let mut rng = Rng(8);
    let data = sample(100_000, &mut rng);
    let stream = flushed(&data, &[], 1, 3000, &mut rng);
    let mut right = 0;
    let mut decode = || {
        for plan in plans(data.len()) {
            let got = planned(plan, &stream, usize::MAX, WINDOW_SIZE, None, 0, 0);
            right += usize::from(got.is_ok_and(|(out, ..)| out == data));
        }
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _late = Late(&mut decode);
        panic!("on purpose");
    }));
    assert!(result.is_err());
    assert_eq!(right, plans(0).len());
}

#[test]
fn a_stream_without_markers_goes_on_after_its_head() {
    let mut rng = Rng(0x0fee_1bad);
    let threads = NonZeroUsize::new(3).unwrap();
    // Without the bytes of a marker, also at the start of a stored block.
    let mut noise = |len| {
        (0..len)
            .map(|_| rng.next() as u8 & 0x7f | 1)
            .collect::<Vec<_>>()
    };
    let dict = noise(WINDOW_SIZE);
    let mut data = dict.clone();
    while data.len() < PIECE + 100_000 {
        let from = data.len() % 9999;
        data.extend_from_within(from..from + 3 + from % 9);
        data.extend(noise(4));
    }
    // The head ends after a block or with the stream.
    let mut streams = Vec::new();
    for (level, end) in [(6, 900_000), (0, data.len()), (1, 9000)] {
        let mut stream = Vec::new();
        let mut deflater = Deflater::with_dictionary(Level::new(level).unwrap(), &dict);
        deflater.write(&data[..end], &mut stream);
        deflater.finish(&mut stream);
        streams.push((stream, end));
    }
    // Or within a block: a byte and copies of it, with the fixed codes.
    let mut bits = Bits::default();
    bits.put(0b011, 3);
    bits.put_code(0x30 + u32::from(b'a'), 8);
    for _ in 0..PIECE / 258 + 99 {
        bits.put_code(0b1100_0101, 8);
        bits.put(0, 5);
    }
    bits.put(0, 7);
    streams.push((bits.bytes().collect(), 1 + (PIECE / 258 + 99) * 258));
    for (mut stream, end) in streams {
        // What follows it makes the input long enough for threads.
        stream.resize(stream.len().max(MIN_INPUT), 1);
        assert_eq!(find_marker(&stream, 0, stream.len()), None);
        for limit in [None, Some(end - 1), Some(end), Some(PIECE), Some(10)] {
            let limit = limit.map(|limit| limit as u64);
            for dict in [Some(&dict[..]), None] {
                let expect = Expect::Input;
                let mut out = Vec::new();
                let used = inflate_append(&stream, &mut out, limit, WINDOW_SIZE, dict, expect);
                let expected = used.map(|used| (used, Crc32::checksum(&out), out));
                let got = inflate::<Crc32>(&stream, limit, WINDOW_SIZE, dict, expect, threads);
                let got = got.map(|(out, used, crc)| (used, crc.value(), out));
                assert!(got == expected, "{end} {limit:?} {}", dict.is_some());
                if let (Ok((_, _, out)), None, Some(_)) = (got, limit, dict) {
                    assert_eq!(out.len(), end);
                }
            }
        }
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
    // Otherwise there is room for both.
    assert_eq!(guess_size(len, claim, (100, 70)), (7_000_000, 30_000_000));
    let both = |size| (size, size * 4);
    assert_eq!(guess_size(len, claim, (100, 1)), (100_000, 30_000_000));
    let low = Expect::Claimed(1000);
    assert_eq!(guess_size(len, low, (100, 70)), both(7_000_000));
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
        assert_eq!(guess_size(1 << 30, Expect::Input, (1, 4)), both(1 << 32));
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
    let mut state = Shared::<()>::new((1000, 3000));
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
        state.begin(0..1, None);
    }
    assert_eq!(next(&mut state), 8 * len);
    // ... and shorter again at the end of the input.
    state.begin(0..1, Some(0));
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
