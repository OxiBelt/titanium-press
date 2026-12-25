use core::num::NonZeroU64;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::super::Level;
use super::super::container::header_len;
use super::super::segment::Data;
use super::super::segment::tests::noisy;
use super::*;
use crate::xz::{DecodeOptions, decompress};

const SMALL: usize = 20_000;

fn options(level: u8, block_size: u64, check: Check) -> EncodeOptions {
    EncodeOptions {
        level: Level::new(level).unwrap(),
        block_size: NonZeroU64::new(block_size),
        block_budget: None,
        check,
    }
}

/// Runs the tasks in an order that `seed` decides, as if up to `threads`
/// threads took any time for them.
fn in_order(state: State<'_>, threads: usize, mut seed: u64) -> State<'_> {
    let mut below = |end: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 20) as usize % end
    };
    let mut state = state;
    let mut local = Local::default();
    let mut running: Vec<Task<'_>> = Vec::new();
    while !state.is_done() || !running.is_empty() {
        if running.len() < threads
            && (running.is_empty() || below(3) > 0)
            && let Some(task) = state.take()
        {
            running.push(task);
        } else {
            assert!(!running.is_empty(), "no thread finds a task");
            let task = running.swap_remove(below(running.len()));
            let commit = task(&mut local);
            commit(&mut state);
        }
    }
    assert!(state.failed || state.take().is_none(), "done too early");
    state
}

/// The chunks that the serial encoder makes of one block, with segments of
/// this size too.
fn serial(data: &[u8], options: &EncodeOptions) -> Vec<u8> {
    let mut serial = Serial::new();
    serial.start_block(options.settings(None).0);
    let source = Data {
        bytes: data,
        base: 0,
        last: true,
    };
    let mut chunks = Vec::new();
    for start in (0..data.len()).step_by(SMALL) {
        let end = data.len().min(start + SMALL);
        serial.segment(source, start as u32, end as u32, &mut chunks);
    }
    chunks
}

/// Blocks of these lengths, and one with the rest.
fn blocks<'a>(mut data: &'a [u8], lens: &[usize]) -> Vec<&'a [u8]> {
    let mut blocks = Vec::new();
    for &len in lens {
        let (block, rest) = data.split_at(len);
        blocks.push(block);
        data = rest;
    }
    blocks.push(data);
    blocks
}

#[test]
fn any_order_of_the_tasks_gives_the_same_output() {
    let data = noisy(130_000);
    for (options, lens) in [
        (options(1, 0, Check::Crc64), &[][..]),
        (options(4, 0, Check::Crc32), &[]),
        (options(5, 70_000, Check::Sha256), &[]),
        (options(0, 40_000, Check::Sha256), &[]),
        (options(4, 7000, Check::Sha256), &[]),
        (options(4, SMALL as u64, Check::None), &[]),
        (options(1, 0, Check::Sha256), &[60_000, 20_000]),
        (options(4, 0, Check::Crc64), &[20_000, 1, 91_000]),
    ] {
        let plan = || match lens {
            [] => Plan::new(&data, &options, SMALL),
            _ => Plan::with_blocks(&data, blocks(&data, lens), SMALL),
        };
        let one = compress_with(plan(), &options, 1, |state| in_order(state, 1, 1));
        let output = decompress(&one, &DecodeOptions::default()).unwrap();
        assert!(output == data);
        if options.block_size.is_none() && lens.is_empty() {
            let start = 12 + header_len(None);
            assert!(one[start..].starts_with(&serial(&data, &options)));
        }
        for (seed, threads) in (1..).zip([2, 3, 5, 9]) {
            let some = compress_with(plan(), &options, threads, |state| {
                in_order(state, threads, seed)
            });
            assert!(some == one, "{options:?} {lens:?} {seed}");
        }
    }
}

/// With segments this small, the SHA-256 is often the last thing to do.
#[test]
fn no_task_is_left_at_the_end() {
    let data = noisy(5000);
    let options = options(0, 0, Check::Sha256);
    let plan = || Plan::new(&data, &options, 700);
    let one = compress_with(plan(), &options, 1, |state| in_order(state, 1, 1));
    for seed in 1..100 {
        let some = compress_with(plan(), &options, 6, |state| in_order(state, 6, seed));
        assert!(some == one, "{seed}");
    }
}

#[test]
fn a_plan_divides_the_input() {
    let data = [0; 1000];
    for (block_size, small, spots) in [
        (
            0,
            false,
            &[
                (1000, 0, 300),
                (1000, 300, 600),
                (1000, 600, 900),
                (1000, 900, 1000),
            ][..],
        ),
        (
            450,
            false,
            &[
                (450, 0, 300),
                (450, 300, 450),
                (450, 0, 300),
                (450, 300, 450),
                (100, 0, 100),
            ],
        ),
        (
            500,
            false,
            &[
                (500, 0, 300),
                (500, 300, 500),
                (500, 0, 300),
                (500, 300, 500),
            ],
        ),
        (
            110,
            true,
            &[
                (220, 0, 220),
                (220, 0, 220),
                (220, 0, 220),
                (220, 0, 220),
                (120, 0, 120),
            ],
        ),
    ] {
        let plan = Plan::new(&data, &options(0, block_size, Check::None), 300);
        assert_eq!((plan.count, plan.small), (spots.len(), small));
        for (number, &spot) in spots.iter().enumerate() {
            let found = plan.spot(number).unwrap();
            assert_eq!((found.data.len(), found.start, found.end), spot);
            assert_eq!(found.number, number);
        }
        assert!(plan.spot(spots.len()).is_none());
    }
    let plan = Plan::with_blocks(&data, blocks(&data, &[100, 400]), 300);
    assert_eq!((plan.count, plan.longest), (5, Some(500)));
    let spots = (0..5).filter_map(|number| plan.spot(number));
    let spots = spots.map(|spot| (spot.data.len(), spot.start, spot.end));
    assert_eq!(
        spots.collect::<Vec<_>>(),
        [
            (100, 0, 100),
            (400, 0, 300),
            (400, 300, 400),
            (500, 0, 300),
            (500, 300, 500),
        ]
    );
    assert!(plan.spot(5).is_none());
}

#[test]
fn output_without_room_is_added_at_the_end() {
    let data = noisy(100_000);
    for (block_size, check) in [
        (0, Check::Crc64),
        (30_000, Check::Sha256),
        (5000, Check::Crc32),
    ] {
        let options = options(1, block_size, check);
        let (settings, dictionary) = options.settings(None);
        let whole = compress_with(Plan::new(&data, &options, SMALL), &options, 3, |state| {
            in_order(state, 3, 9)
        });
        for room in [0, 10, 20_000, 50_000] {
            let mut out = Vec::new();
            stream_header(check, &mut out);
            out.resize(12 + room, 0);
            let plan = Plan::new(&data, &options, SMALL);
            let output = Output::new(check, plan.sizes, dictionary, 12, &mut out[12..]);
            let state = in_order(State::new(plan, &options, settings, output, 3), 3, 5);
            let (closed, hashes) = (state.output.close(), state.hashes);
            closed.finish(&hashes, &mut out);
            assert!(out == whole, "{room} {block_size}");
        }
    }
}

#[test]
fn a_panic_of_a_thread_ends_the_call() {
    fn run(state: State<'_>) -> State<'_> {
        let shared = Shared {
            state: Mutex::new(state),
            wake: Condvar::new(),
        };
        on_threads(3, || {
            // Only the calling thread has a name.
            if thread::current().name().is_none() {
                let _alarm = Alarm(&shared);
                let _task = lock(&shared.state).take();
                panic!("one of the threads");
            }
            shared.work();
        });
        let state = shared.state.into_inner();
        state.unwrap_or_else(PoisonError::into_inner)
    }
    let data = noisy(100_000);
    let options = options(0, 0, Check::None);
    let plan = Plan::new(&data, &options, SMALL);
    let call = AssertUnwindSafe(|| compress_with(plan, &options, 3, run));
    assert!(catch_unwind(call).is_err());
}
