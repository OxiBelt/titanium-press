//! Tests with short inputs that are cut into very small parts.

use std::panic::{AssertUnwindSafe, catch_unwind};

use super::front::{HEADER, MOST_ENDS};
use super::state::Open;
use super::*;
use crate::bzip2::crc::Crc;
use crate::bzip2::testing::{Parts, samples, shorten, stream};
use crate::bzip2::{BLOCK_START, FormatError, GROUP};

/// Plans of every kind. The room is too small for all of the output, or
/// for a part of it. No work may be in vain, or as much as there is.
fn plans(output: usize) -> impl Iterator<Item = Plan> {
    [
        (1, 7, 1, output, u64::MAX),
        (2, 1, 1, output / 3, 0),
        (3, 100, 4000, output + 1, 1000),
        (3, 1 << 20, 20_000, 0, u64::MAX),
        (8, 64, 100_000, output / 2, u64::MAX),
    ]
    .into_iter()
    .map(|(threads, part, ahead, room, in_vain)| Plan {
        threads,
        part,
        ahead,
        room,
        in_vain,
    })
}

/// Decodes with every plan and compares with the serial decoder. Returns its
/// result.
fn check(input: &[u8], options: &DecodeOptions) -> Result<Vec<u8>, DecodeError> {
    let serial = decompress(input, options);
    let len = serial.as_ref().map_or(1000, Vec::len);
    if let Some(front) = Front::new(input) {
        for plan in plans(len) {
            let decoder = Decoder {
                input,
                options,
                plan,
            };
            assert!(decoder.decode(front) == serial, "{plan:?} {serial:?}");
        }
    }
    serial
}

/// A stream with these pieces of data as blocks.
fn blocks_of(pieces: &[&[u8]]) -> Vec<u8> {
    let blocks: Vec<Parts> = pieces.iter().map(|data| Parts::new(data)).collect();
    stream(1, &blocks)
}

/// A block that has these bytes as they are in the codes of its symbols, but
/// not a byte 255. Its data is whatever comes out.
fn block_with(inner: &[u8]) -> Parts {
    let mut parts = Parts::new(b"data");
    // 256 symbols, so that all of them have codes of eight bits.
    parts.values = (0..254).collect();
    parts.tables = vec![vec![8; 256]; 2];
    parts.origin = 0;
    parts.symbols = inner.iter().map(|&byte| byte.into()).collect();
    parts.symbols.push(255);
    parts.selectors = vec![0; parts.symbols.len().div_ceil(GROUP)];
    // The decoder says what checksum the data has.
    let input = stream(1, core::slice::from_ref(&parts));
    match decompress(&input, &DecodeOptions::default()) {
        Err(DecodeError::ChecksumMismatch { actual, .. }) => parts.checksum = actual,
        result => panic!("{result:?}"),
    }
    parts
}

#[test]
fn every_plan_gives_the_data() {
    let options = DecodeOptions::default();
    let samples = samples(3000);
    let samples: Vec<&[u8]> = samples.iter().map(Vec::as_slice).collect();
    let one = blocks_of(&samples);
    assert!(check(&one, &options) == Ok(samples.concat()));
    // Many short blocks, and streams with one of them each or none.
    let pieces: Vec<&[u8]> = samples[1].chunks(50).collect();
    assert!(check(&blocks_of(&pieces), &options) == Ok(samples[1].to_vec()));
    let empty = stream(9, &[]);
    let streams: Vec<Vec<u8>> = pieces.iter().map(|piece| blocks_of(&[piece])).collect();
    assert!(check(&streams.concat(), &options) == Ok(samples[1].to_vec()));
    let streams = streams.join(&empty[..]);
    let streams = [&streams[..], &one, &empty, &empty].concat();
    let data = [samples[1], &samples.concat()].concat();
    assert!(check(&streams, &options) == Ok(data));
}

#[test]
fn limits_and_options_are_those_of_one_thread() {
    let samples = samples(400);
    let pieces: Vec<&[u8]> = samples.iter().map(Vec::as_slice).collect();
    let input = blocks_of(&pieces).repeat(2);
    let options = DecodeOptions::default();
    let len = check(&input, &options).unwrap().len() as u64;
    for max in (0..=len + 1).step_by(97).chain([len - 1, len, len + 1]) {
        let options = DecodeOptions {
            max_output: Some(max),
            ..options
        };
        let is_enough = max >= len;
        assert_eq!(check(&input, &options).is_ok(), is_enough, "{max}");
    }
    let options = DecodeOptions {
        multi_stream: false,
        ..options
    };
    assert_eq!(check(&input, &options), Err(DecodeError::TrailingData));
    assert!(check(&input[..input.len() / 2], &options).is_ok());
}

#[test]
fn damaged_streams_give_the_error_of_one_thread() {
    let options = DecodeOptions::default();
    let pieces = samples(120);
    let pieces: Vec<&[u8]> = pieces.iter().map(Vec::as_slice).collect();
    let first = blocks_of(&pieces[1..4]);
    let input = [&first[..], &blocks_of(&pieces[4..6])].concat();
    let lens = (0..input.len()).step_by(5);
    for len in lens.chain([first.len() - 1, first.len(), input.len() - 1, input.len()]) {
        let is_whole = len == first.len() || len == input.len();
        assert_eq!(check(&input[..len], &options).is_ok(), is_whole);
    }
    let mut errors = 0;
    for bit in (0..8 * input.len()).step_by(29) {
        let mut damaged = input.clone();
        damaged[bit / 8] ^= 0x80 >> (bit % 8);
        errors += usize::from(check(&damaged, &options).is_err());
    }
    assert!(errors > 6 * input.len() / 29, "{errors}");
    for rest in [&b"x"[..], b"BZh", b"BZh0", b"BZh1", b"BZh11AY&SY"] {
        let input = [&input[..], rest].concat();
        assert!(check(&input, &options).is_err());
    }
}

/// A block may be fine but for the stream that it is in.
#[test]
fn a_block_may_be_too_long_for_its_stream() {
    let data: Vec<u8> = (0..100_001u32)
        .map(|i| (i % 2 * (1 + i / 2 % 200)) as u8)
        .collect();
    let blocks = [Parts::new(b"one"), Parts::new(&data), Parts::new(b"two")];
    let options = DecodeOptions::default();
    assert!(check(&stream(2, &blocks), &options).is_ok());
    let error = Err(DecodeError::Bzip2(FormatError::BlockTooLong));
    assert_eq!(check(&stream(1, &blocks), &options), error);
    // The length is that of the stream which the block is in.
    let short = stream(1, &blocks[..1]);
    assert!(check(&[&short[..], &stream(2, &blocks)].concat(), &options).is_ok());
    let short = stream(9, &blocks[..1]);
    assert_eq!(
        check(&[&short[..], &stream(1, &blocks)].concat(), &options),
        error
    );
}

#[test]
fn a_text_may_end_where_a_count_has_to_be() {
    let options = DecodeOptions::default();
    let cut = Parts::of_text(b"zzzz", Crc::checksum(b"zzzz"));
    let blocks = [Parts::new(b"one"), cut, Parts::new(b"two")];
    let error = Err(DecodeError::Bzip2(FormatError::MissingRunLength));
    assert_eq!(check(&stream(1, &blocks), &options), error);
}

/// More of them than a block needs, and more than a decoder has to keep.
#[test]
fn a_block_may_have_too_many_selectors() {
    let options = DecodeOptions::default();
    let mut long = Parts::new(b"selectors");
    long.selectors.resize(20_000, 1);
    let blocks = [Parts::new(b"one"), long, Parts::new(b"two")];
    let data = Ok(b"oneselectorstwo".to_vec());
    assert_eq!(check(&stream(1, &blocks), &options), data);
}

/// The lengths of its codes go up and down for longer than the threads read
/// ahead.
#[test]
fn a_block_may_have_an_endless_header() {
    let options = DecodeOptions::default();
    let mut long = Parts::new(b"detours");
    long.detours = 2 * LONGEST + 100;
    let input = stream(1, &[Parts::new(b"one"), long, Parts::new(b"two")]);
    let front = Front::new(&input).unwrap();
    let plan = plans(100).last().unwrap();
    let decoder = Decoder {
        input: &input,
        options: &options,
        plan,
    };
    let start = starts(&input, HEADER + 1..input.len()).next().unwrap();
    let result = decoder.read(start, &mut Block::new(), &mut Vec::new());
    assert_eq!(result.err(), Some((WORK + LONGEST) as u64));
    let data = decompress(&input, &options);
    assert_eq!(data, Ok(b"onedetourstwo".to_vec()));
    assert_eq!(decoder.decode(front), data);
}

/// Long blocks after so many short ones that a thread takes several places
/// at a time, and gives most of them back.
#[test]
fn long_blocks_may_follow_short_ones() {
    let options = DecodeOptions::default();
    let long = samples(40_000);
    let long: Vec<&[u8]> = long[1..].iter().map(Vec::as_slice).collect();
    let short: Vec<&[u8]> = long[0][..500].chunks(5).collect();
    let pieces = [&short[..], &long, &short, &long].concat();
    assert!(check(&blocks_of(&pieces), &options) == Ok(pieces.concat()));
}

/// A short block and the end of its stream, as [`block_with`] takes it.
fn whole_block() -> Vec<u8> {
    (0..100u8)
        .map(|i| stream(1, &[Parts::new(&[b'a', b'b', i, b'c', i])])[HEADER..].to_vec())
        .find(|block| !block.contains(&0xff))
        .unwrap()
}

/// The 48 bits in the data of a block, with a whole block after them or
/// something that is none.
#[test]
fn starts_that_are_none_do_no_harm() {
    let options = DecodeOptions::default();
    let start = &BLOCK_START.to_be_bytes()[2..];
    let whole = whole_block();
    let inner = [
        start.to_vec(),
        start.repeat(30),
        [start, &[7; 90]].concat(),
        whole.clone(),
        whole.repeat(20),
    ];
    let mut blocks = Vec::new();
    for inner in &inner {
        let block = block_with(inner);
        assert!(check(&stream(1, core::slice::from_ref(&block)), &options).is_ok());
        blocks.push(block);
        blocks.push(Parts::new(b"others"));
    }
    let input = stream(1, &blocks);
    let places = starts(&input, 0..input.len()).count();
    assert!(places >= blocks.len() + 1 + 30 + 1 + 1 + 20, "{places}");
    let data = check(&input, &options).unwrap();
    // Nor in what follows the stream.
    let input = [&input[..], &input[HEADER..]].concat();
    assert_eq!(check(&input, &options), Err(DecodeError::TrailingData));
    let options = DecodeOptions {
        max_output: Some(data.len() as u64 - 1),
        ..options
    };
    assert_eq!(check(&input, &options), Err(DecodeError::OutputLimit));
}

/// The other threads must not wait for the one that panics. Those that may
/// not start a block already wait then, as the first block takes a while.
#[test]
fn a_panic_ends_the_call() {
    let data = &samples(50_000)[1];
    let input = blocks_of(&[data, data, data]);
    let options = DecodeOptions::default();
    let front = Front::new(&input).unwrap();
    for (threads, ahead) in [(1, 0), (2, 0), (5, 0), (2, AHEAD), (5, AHEAD)] {
        // There is a division by the length of a part.
        let plan = Plan {
            threads,
            part: 0,
            ahead,
            room: 0,
            in_vain: 0,
        };
        let decoder = Decoder {
            input: &input,
            options: &options,
            plan,
        };
        let call = AssertUnwindSafe(|| decoder.decode(front));
        assert!(catch_unwind(call).is_err());
    }
}

/// Takes the steps of the threads one after the other, without threads.
struct Steps<'i, 'o> {
    decoder: Decoder<'i>,
    state: Shared<'o>,
}

impl Steps<'_, '_> {
    /// The places that a thread decodes next, after all that is to be done
    /// before; none if there is nothing to do for now.
    fn take(&mut self) -> Vec<u64> {
        let state = &mut self.state;
        loop {
            match self.decoder.next_work(state, usize::MAX) {
                Work::Write(job) => {
                    let written = job.run(&mut Vec::new());
                    state.written(written);
                }
                Work::Decode(places) => return places,
                Work::Search(range) => {
                    let places = starts(self.decoder.input, range).collect();
                    state.open.add(places);
                }
                Work::Nothing => return Vec::new(),
            }
        }
    }

    /// Decodes what starts at the first of these places, as far as a thread
    /// goes. Returns whether they are blocks.
    fn read(&self, places: &[u64]) -> Vec<bool> {
        let (mut block, mut spare) = (Block::new(), Vec::new());
        let found = self.decoder.read_some(places, &mut block, &mut spare);
        found.iter().map(Result::is_ok).collect()
    }

    /// Decodes what starts at these places.
    fn finish(&mut self, places: Vec<u64>) {
        let (state, decoder) = (&mut self.state, &self.decoder);
        let found = decoder.read_some(&places, &mut Block::new(), &mut Vec::new());
        state.note(places, found);
        state.advance(decoder.input, decoder.options, decoder.plan.part);
    }
}

/// Gives `test` the steps for `input` with this plan, and the places where
/// blocks may start.
fn with_steps(input: &[u8], (ahead, in_vain): (usize, u64), test: impl Fn(Steps<'_, '_>, &[u64])) {
    let options = DecodeOptions::default();
    let data = decompress(input, &options).unwrap();
    let plan = Plan {
        threads: 1,
        part: input.len(),
        ahead,
        room: data.len(),
        in_vain,
    };
    let decoder = Decoder {
        input,
        options: &options,
        plan,
    };
    let places: Vec<u64> = starts(input, 0..input.len()).collect();
    let mut output = vec![0; data.len()];
    let state = Shared::new(Front::new(input).unwrap(), &mut output, BATCH);
    test(Steps { decoder, state }, &places);
}

#[test]
fn the_threads_work_ahead_as_long_as_there_is_room() {
    let data = &samples(3000)[1][..];
    let len = shorten(data).len();
    let input = blocks_of(&[data; 8]);
    // Room for two texts and four places.
    with_steps(&input, (2 * len + 5000, 0), |mut steps, p| {
        let taken = [(); 4].map(|()| steps.take());
        assert_eq!(taken, [vec![p[0]], vec![p[1]], vec![p[2]], vec![p[3]]]);
        let [first, second, third, fourth] = taken;
        steps.finish(third);
        steps.finish(second);
        assert_eq!(steps.take(), []);
        steps.finish(first);
        assert_eq!(steps.state.front.bit, p[3]);
        // The texts were written.
        assert_eq!([(); 2].map(|()| steps.take()), [vec![p[4]], vec![p[5]]]);
        steps.finish(fourth);
        assert_eq!(steps.state.front.bit, p[4]);
    });
    // No room: only the front goes on.
    with_steps(&input, (0, 0), |mut steps, p| {
        for (i, &place) in p.iter().enumerate() {
            assert_eq!(steps.take(), [place]);
            assert_eq!(steps.take(), []);
            steps.finish(vec![place]);
            let end = (i + 1 == p.len()).then_some(Next::End);
            assert_eq!(steps.state.end, end);
        }
        assert_eq!(steps.take(), []);
        assert_eq!(steps.state.front.len, 8 * data.len() as u64);
    });
}

#[test]
fn work_in_vain_ends_the_work_ahead() {
    // The third place is in the data of the second block.
    let start = &BLOCK_START.to_be_bytes()[2..];
    let blocks = [Parts::new(b"one"), block_with(start), Parts::new(b"three")];
    let input = stream(1, &[&blocks[..], &blocks].concat());
    with_steps(&input, (1 << 20, 0), |mut steps, p| {
        assert_eq!(p.len(), 8);
        let taken = [(); 4].map(|()| steps.take());
        assert_eq!(taken, [vec![p[0]], vec![p[1]], vec![p[2]], vec![p[3]]]);
        let [first, second, third, fourth] = taken;
        steps.finish(third);
        // The front goes over what was taken before, but not on.
        assert_eq!(steps.take(), []);
        steps.finish(fourth);
        steps.finish(second);
        assert_eq!(steps.take(), []);
        assert_eq!(steps.state.end, None);
        steps.finish(first);
        assert_eq!(steps.state.front.bit, p[4]);
        assert_eq!(steps.take(), []);
        assert_eq!(steps.state.end, Some(Next::Unknown));
    });
}

#[test]
fn a_little_work_may_be_in_vain() {
    // The third of four places is in the data of the second block.
    let start = &BLOCK_START.to_be_bytes()[2..];
    let blocks = [Parts::new(b"one"), block_with(start), Parts::new(b"three")];
    let input = stream(1, &[&blocks[..], &blocks, &blocks].concat());
    let work = WORK as u64;
    for (limit, rounds) in [(work, 1), (2 * work, 2), (4 * work, 3)] {
        with_steps(&input, (1 << 20, limit), |mut steps, p| {
            for places in p.chunks(4).take(rounds) {
                assert_eq!(steps.state.end, None);
                let taken = [(); 4].map(|()| steps.take());
                assert_eq!(taken.concat(), places);
                // The front goes over them once the first one is done.
                taken
                    .into_iter()
                    .rev()
                    .for_each(|places| steps.finish(places));
            }
            assert_eq!(steps.take(), []);
            let next = p.get(4 * rounds);
            assert_eq!(steps.state.end == Some(Next::End), next.is_none());
            assert!(next.is_none_or(|&next| steps.state.front.bit == next));
        });
    }
}

#[test]
fn a_block_that_the_front_does_not_come_to_was_in_vain() {
    let block = block_with(&whole_block());
    let input = stream(1, &[Parts::new(b"one"), block, Parts::new(b"three")]);
    with_steps(&input, (1 << 20, 0), |mut steps, p| {
        assert_eq!(p.len(), 4);
        let taken = [(); 3].map(|()| steps.take());
        assert_eq!(taken, [vec![p[0]], vec![p[1]], vec![p[2]]]);
        let [first, second, third] = taken;
        // It is a block, so nothing seems to be wrong.
        steps.finish(third);
        assert_eq!(steps.take(), [p[3]]);
        steps.finish(first);
        assert_eq!(steps.state.end, None);
        steps.finish(second);
        assert_eq!(steps.state.front.bit, p[3]);
        steps.finish(vec![p[3]]);
        assert_eq!(steps.state.end, Some(Next::End));
        assert!(steps.state.is_in_vain(WORK as u64));
        assert!(steps.state.waiting() == 0);
    });
}

#[test]
fn a_thread_goes_on_only_to_blocks_that_follow() {
    let start = &BLOCK_START.to_be_bytes()[2..];
    let blocks = [Parts::new(b"one"), block_with(start), Parts::new(b"three")];
    // The last one is in a stream of its own.
    let input = [stream(1, &blocks), stream(9, &blocks[..1])].concat();
    with_steps(&input, (1 << 20, 0), |mut steps, p| {
        steps.state.average = 1000;
        steps.state.open.add(p.to_vec());
        let places = steps.take();
        assert_eq!(places, p);
        steps.finish(places);
        // The third place is in the data of the second block.
        assert_eq!(steps.state.front.bit, p[3]);
        let places = steps.take();
        assert_eq!(places, p[3..]);
        steps.finish(places);
        assert_eq!(steps.state.end, Some(Next::End));
        assert!(!steps.state.is_in_vain(0));
        // It does not go on from what is no block, either.
        assert_eq!(steps.read(&p[2..]), [false]);
    });
}

#[test]
fn a_thread_goes_on_over_empty_streams() {
    let one = stream(1, &[Parts::new(b"one")]);
    let empty = stream(9, &[]);
    for count in [0, 1, 2, MOST_ENDS - 1, MOST_ENDS] {
        let input = [&one[..], &empty.repeat(count), &one, &empty].concat();
        with_steps(&input, (1 << 20, 0), |steps, p| {
            let is_far = count == MOST_ENDS;
            assert_eq!(steps.read(p), vec![true; 2 - usize::from(is_far)]);
        });
    }
}

#[test]
fn only_ends_of_streams_may_be_between_two_blocks() {
    let one = stream(1, &[Parts::new(b"one")]);
    let len = one.len();
    let input = [&one[..], &stream(9, &[]), &one].concat();
    with_steps(&input, (1 << 20, 0), |steps, p| {
        let first = steps.decoder.read(p[0], &mut Block::new(), &mut Vec::new());
        let end = first.ok().unwrap().end;
        assert!(follows(&input, end, p[1]));
        // The end of the first stream, then the header and the end of the
        // second one.
        for byte in [len - 8, len, len + 3, len + 4] {
            let mut damaged = input.clone();
            damaged[byte] ^= 0x80;
            assert!(!follows(&damaged, end, p[1]), "{byte}");
            assert!(!follows(&input[..byte], end, p[1]), "{byte}");
        }
        assert!(!follows(&input, end, p[1] - 1));
        assert!(!follows(&input, p[1] + 1, p[1]));
    });
}

/// Each block has a start in its data. So a thread goes on to no other one,
/// and gives back what else it has taken.
#[test]
fn a_thread_takes_few_places_if_it_does_not_come_to_them() {
    const BLOCKS: usize = 300;
    let start = &BLOCK_START.to_be_bytes()[2..];
    let input = stream(1, &vec![block_with(start); BLOCKS]);
    with_steps(&input, (1 << 20, 0), |Steps { decoder, mut state }, p| {
        assert_eq!(p.len(), 2 * BLOCKS);
        state.open.add(p.to_vec());
        let shared = Mutex::new(state);
        decoder.work(&shared, &Condvar::new());
        let state = shared.into_inner().unwrap();
        assert_eq!(state.end, Some(Next::End));
        assert!(!state.is_in_vain(0));
        assert!(state.taken <= 2 * BLOCKS, "{}", state.taken);
    });
}

#[test]
fn places_come_in_order_and_none_is_lost() {
    let mut open = Open::default();
    let take =
        |open: &mut Open, count| -> Vec<u64> { (0..count).map_while(|_| open.next()).collect() };
    open.add(vec![10, 20, 30, 40]);
    open.add(Vec::new());
    open.add(vec![50, 60]);
    assert_eq!(take(&mut open, 2), [10, 20]);
    // They are given back, also with a gap among them.
    open.add(vec![10, 20]);
    assert_eq!(open.count, 6);
    assert_eq!(take(&mut open, 3), [10, 20, 30]);
    assert_eq!(take(&mut open, 1), [40]);
    open.add(vec![20, 30]);
    assert_eq!(take(&mut open, 3), [20, 30, 50]);
    open.add(vec![30, 50]);
    open.add(vec![40]);
    assert_eq!(take(&mut open, 9), [30, 40, 50, 60]);
    assert_eq!(open.count, 0);
}

/// Each of them has less data than what a piece of the output takes to be
/// kept apart.
#[test]
fn short_data_without_room_is_kept_together() {
    let samples = samples(3000);
    let short: Vec<&[u8]> = samples[1][..500].chunks(5).collect();
    let pieces = [&short[..], &[&samples[1]], &short].concat();
    let input = blocks_of(&pieces);
    with_steps(&input, (1 << 20, 0), |mut steps, _| {
        steps.state.rest = &mut [];
        while let places @ [_, ..] = &steps.take()[..] {
            steps.finish(places.to_vec());
        }
        assert_eq!(steps.state.end, Some(Next::End));
        let lens: Vec<usize> = steps.state.alone.iter().map(Vec::len).collect();
        assert_eq!(lens, [500, 3000, 500]);
        assert!(steps.state.alone.concat() == pieces.concat());
    });
}

/// It does not wait in the memory of a long one that was used before.
#[test]
fn a_short_text_takes_little_memory() {
    let input = blocks_of(&[b"one", b"two"]);
    let options = DecodeOptions::default();
    let decoder = Decoder {
        input: &input,
        options: &options,
        plan: plans(0).next().unwrap(),
    };
    let (mut block, mut spare) = (Block::new(), Vec::with_capacity(1 << 20));
    for place in starts(&input, 0..input.len()) {
        let ahead = decoder.read(place, &mut block, &mut spare).ok().unwrap();
        assert!(ahead.text.capacity() < 100, "{}", ahead.text.capacity());
    }
}

#[test]
fn a_thread_takes_several_short_blocks_at_a_time() {
    let long = &samples(90_000)[1][..];
    let short: Vec<&[u8]> = long[..500].chunks(5).collect();
    let input = blocks_of(&[&short[..], &[long, long]].concat());
    with_steps(&input, (1 << 20, 0), |mut steps, p| {
        // The first blocks may be long.
        assert_eq!(steps.take(), p[..1]);
        assert_eq!(steps.take(), p[1..2]);
        steps.finish(p[..1].to_vec());
        steps.finish(p[1..2].to_vec());
        let (mut next, mut most) = (2, 0);
        while next < short.len() {
            let places = steps.take();
            assert_eq!(places, p[next..next + places.len()]);
            most = most.max(places.len());
            next += places.len();
            steps.finish(places);
        }
        assert!(most > 10, "{most}");
        // It took the long ones as well, and gave the last one back.
        assert_eq!(next, p.len());
        assert_eq!(steps.state.front.bit, p[next - 1]);
        assert_eq!(steps.take(), p[next - 1..]);
        assert_eq!(steps.take(), []);
        steps.finish(p[next - 1..].to_vec());
        assert_eq!(steps.state.end, Some(Next::End));
    });
}

#[test]
fn a_plan_needs_two_blocks() {
    let data = &samples(100)[1];
    let options = DecodeOptions::default();
    let front = |input: &[u8]| Front::new(input).unwrap();
    let plan = |input: &[u8], threads| Plan::new(input, &options, &front(input), threads);
    assert!(plan(&blocks_of(&[data]), 8).is_none());
    let two = plan(&blocks_of(&[data, data]), 100).unwrap();
    assert!((2..=20).contains(&two.threads), "{two:?}");
    assert_eq!(two.ahead, two.threads * AHEAD);
    assert!(two.room >= 4 * BLOCK_UNIT, "{two:?}");
    let many = blocks_of(&[data, data]).repeat(1000);
    let plan = plan(&many, 4).unwrap();
    assert_eq!((plan.threads, plan.ahead), (4, 4 * AHEAD));
    // The text of two of the longest blocks for each thread, and a little
    // work in vain however long the input is.
    assert_eq!(
        (AHEAD, two.in_vain, plan.in_vain),
        (1_800_000, 1 << 14, 1 << 14)
    );
    // A short input could be anything, a long one is no short output.
    assert_eq!(plan.room as u64, MIN_ROOM.max(32 * many.len() as u64));
    let options = DecodeOptions {
        max_output: Some(1000),
        ..options
    };
    let plan = Plan::new(&many, &options, &front(&many), 4).unwrap();
    assert_eq!(plan.room, 1000);
    // Nothing but a block at the start.
    for input in [&b""[..], b"BZh", b"BZh1", b"BZh0", &stream(1, &[])] {
        assert!(Front::new(input).is_none());
    }
}
