//! Tests of the decoder on several threads against [`decompress`].

use std::panic::{AssertUnwindSafe, catch_unwind};

use super::*;
use crate::lz4::encode::tests::mixed;
use crate::lz4::tests::{Frames, Random};
use crate::lz4::{BlockSize, EncodeOptions, Encoder, Header, Level, compress};

/// The most output that `options` allow.
fn limit(options: &DecodeOptions) -> usize {
    options
        .max_output
        .map_or(usize::MAX, |limit| limit as usize)
}

/// A plan for the jobs in `items` without places in the output.
fn plan(items: &[Item], most_maps: usize, limit: usize) -> Plan<'_> {
    let jobs = items.iter().filter_map(Item::job);
    Plan::new(jobs, &mut [], most_maps, limit)
}

/// Goes ahead over all jobs that a scout may go over at the moment. Returns
/// how many that are, and the jobs that are ready to be decoded.
fn scout<'a>(shared: &Shared<'a>) -> (usize, Vec<Work<'a>>) {
    let mut scout = Scout::default();
    let mut scouted = 0;
    let mut ready = Vec::new();
    loop {
        let task = lock(&shared.plan).take();
        match task {
            Some(Task::Scout(number, job)) => {
                shared.scout(&mut scout, number, job);
                scouted += 1;
            }
            Some(Task::Decode(work)) => ready.push(work),
            None => return (scouted, ready),
        }
    }
}

/// Decodes on this thread alone, in an order that many threads could come to:
/// the scouts are as far ahead as they can be, and of the jobs that are ready
/// the last one is decoded first.
fn decode_last_first(
    stream: &[u8],
    options: &DecodeOptions,
    job_room: usize,
) -> Result<Vec<u8>, DecodeError> {
    let limit = limit(options);
    let items = scan(stream, options.multi_frame, job_room);
    let plan = plan(&items, usize::MAX, limit);
    let shared = Shared::new(stream, &items, limit, options.multi_frame, plan);
    let mut ready = Vec::new();
    while !shared.stop.load(Ordering::Relaxed) {
        ready.append(&mut scout(&shared).1);
        let Some(work) = ready.pop() else { break };
        shared.decode(work);
    }
    let (pieces, total) = shared.end()?;
    Ok(join(Vec::new(), pieces, total, 1).unwrap())
}

/// Decodes with jobs of several lengths and compares with one thread.
fn check(stream: &[u8], options: &DecodeOptions) -> Result<Vec<u8>, DecodeError> {
    let expected = decompress(stream, options);
    for (threads, job_room) in [(2, 1), (3, 100_000), (4, JOB_ROOM)] {
        let result = decode(stream, options, threads, job_room);
        assert!(result == expected, "jobs of {job_room} bytes");
        let result = decode_last_first(stream, options, job_room);
        assert!(result == expected, "jobs of {job_room} bytes, last first");
    }
    expected
}

#[test]
fn frames_of_the_encoder_decode_to_their_data() {
    let data = mixed(5_000_000, 21);
    for (i, block_size) in [
        BlockSize::KiB64,
        BlockSize::KiB256,
        BlockSize::MiB1,
        BlockSize::MiB4,
    ]
    .into_iter()
    .enumerate()
    {
        for linked_blocks in [false, true] {
            let options = EncodeOptions {
                block_size,
                linked_blocks,
                block_checksums: i % 2 == 0,
                content_checksum: i % 3 == 0,
                content_size: i != 1,
                level: Level::DEFAULT,
            };
            let stream = compress(&data, &options);
            let decoded = check(&stream, &DecodeOptions::default());
            assert!(decoded.is_ok_and(|decoded| decoded == data));
        }
    }
}

#[test]
fn short_blocks_move_what_follows() {
    let data = mixed(1_500_000, 22);
    let mut random = Random(23);
    for (linked_blocks, content_checksum) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let mut encoder = Encoder::with_options(EncodeOptions {
            block_size: BlockSize::KiB64,
            linked_blocks,
            content_checksum,
            ..EncodeOptions::default()
        });
        let mut stream = Vec::new();
        let mut rest = &data[..];
        while !rest.is_empty() {
            let (part, later) = rest.split_at(rest.len().min(1 + random.below(150_000)));
            encoder.write(part, &mut stream);
            encoder.flush(&mut stream);
            rest = later;
        }
        encoder.finish(&mut stream);
        let decoded = check(&stream, &DecodeOptions::default());
        assert!(decoded.is_ok_and(|decoded| decoded == data));
    }
}

#[test]
fn damage_and_limits_give_the_result_of_one_thread() {
    let data = mixed(700_000, 24);
    let mut random = Random(25);
    // A large frame, small ones, and one without a content size.
    let parts = [(500_000, true), (100, true), (0, true), (199_900, false)];
    let streams = [false, true].map(|linked_blocks| {
        let frames = parts.map(|(len, content_size)| {
            let options = EncodeOptions {
                block_size: BlockSize::KiB64,
                block_checksums: false,
                linked_blocks,
                content_size,
                ..EncodeOptions::default()
            };
            compress(&data[data.len() - len..], &options)
        });
        frames.concat()
    });
    for stream in &streams {
        check(stream, &DecodeOptions::default()).unwrap();
    }
    for round in 0..120 {
        let stream = &streams[round / 3 % 2];
        let mut damaged = stream.clone();
        for _ in 0..round % 3 {
            let at = random.below(damaged.len());
            damaged[at] = random.below(256) as u8;
        }
        if round % 5 == 0 {
            damaged.truncate(random.below(damaged.len()));
        }
        let max_output = (round % 2 == 0).then(|| random.below(data.len() + 10) as u64);
        let options = DecodeOptions {
            max_output,
            multi_frame: round % 7 != 0,
        };
        let _ = check(&damaged, &options);
    }
}

#[test]
fn linked_blocks_stay_in_their_frame() {
    let header = Header {
        linked_blocks: true,
        ..Header::default()
    };
    // The second block refers to the first one, whose length matters.
    for (len, distance) in [(10, 14), (10, 15), (70_000, MAX_DISTANCE)] {
        let mut frames = Frames::default();
        frames.begin(header);
        frames.stored(&vec![1; 100_000]);
        frames.end();
        frames.begin(header);
        frames.stored(&mixed(len, 27));
        frames.sequence(b"abcd", Some((distance, 100)));
        frames.sequence(b"12345", None);
        frames.end_block();
        frames.stored(&[2; 100_000]);
        frames.end();
        let result = check(&frames.stream, &DecodeOptions::default());
        if distance <= len + 4 {
            assert!(result.is_ok_and(|output| output == frames.data));
        } else {
            assert_eq!(result, Err(DecodeError::DistanceTooFarBack));
        }
    }
}

#[test]
fn damage_after_a_known_window_is_found() {
    let mut frames = Frames::default();
    frames.begin(Header {
        block_size: BlockSize::KiB64,
        linked_blocks: true,
        block_checksums: true,
        ..Header::default()
    });
    // After the first block of a job, a scout knows the window.
    for i in 0..8 {
        frames.stored(&mixed(1 << 16, 32 + i));
    }
    frames.end();
    let block = 4 + (1 << 16) + 4;
    for i in 0..8 {
        let mut damaged = frames.stream.clone();
        damaged[7 + i * block + 1000] ^= 1;
        assert!(check(&damaged, &DecodeOptions::default()).is_err());
    }
    assert!(check(&frames.stream, &DecodeOptions::default()).is_ok());
}

#[test]
fn a_checksum_of_the_content_keeps_few_threads_busy() {
    let data = mixed(1_000_000, 29);
    let threads = |linked_blocks, content_checksum| {
        let options = EncodeOptions {
            block_size: BlockSize::KiB64,
            linked_blocks,
            content_checksum,
            ..EncodeOptions::default()
        };
        let stream = compress(&data, &options);
        // The jobs are blocks, or whole frames.
        [1, 1 << 30].map(|job_room| {
            let items = scan(&stream.repeat(3), true, job_room);
            of_use(items.iter().filter_map(Item::job))
        })
    };
    for linked_blocks in [false, true] {
        assert_eq!(threads(linked_blocks, false), [usize::MAX; 2]);
    }
    assert_eq!(threads(false, true), [8, usize::MAX]);
    // The first job of each frame needs no scout.
    assert_eq!(threads(true, true), [15, usize::MAX]);
}

#[test]
fn a_panic_ends_the_call() {
    let options = EncodeOptions {
        block_size: BlockSize::KiB64,
        linked_blocks: true,
        level: Level::new(9).unwrap(),
        ..EncodeOptions::default()
    };
    let input = compress(&mixed(1_500_000, 28), &options);
    let items = scan(&input, true, 1);
    // All blocks but the first few are gone when a thread gets to them.
    let plan = plan(&items, 100, usize::MAX);
    let shared = Shared::new(&input[..100_000], &items, usize::MAX, true, plan);
    let call = AssertUnwindSafe(|| on_threads(4, || shared.work()));
    assert!(catch_unwind(call).is_err());
}

#[test]
fn a_wrong_content_size_only_changes_the_place() {
    let data = mixed(300_000, 26);
    let options = EncodeOptions {
        block_size: BlockSize::KiB64,
        ..EncodeOptions::default()
    };
    let stream = compress(&data, &options);
    for size in [0, 1, 70_000, 299_999, 300_001, 1 << 40, u64::MAX] {
        let mut stream = stream.clone();
        stream[6..14].copy_from_slice(&size.to_le_bytes());
        stream[14] = (crate::checksum::Xxh32::checksum(&stream[4..14]) >> 8) as u8;
        let result = check(&stream, &DecodeOptions::default());
        let error = crate::lz4::FormatError::ContentSizeMismatch {
            expected: size,
            actual: 300_000,
        };
        assert_eq!(result, Err(error.into()));
    }
}

#[test]
fn linked_jobs_are_ready_once_the_first_one_is_decoded() {
    let options = EncodeOptions {
        block_size: BlockSize::KiB64,
        linked_blocks: true,
        level: Level::new(9).unwrap(),
        ..EncodeOptions::default()
    };
    let stream = compress(&mixed(2_000_000, 30), &options);
    let items = scan(&stream, true, 100_000);
    let jobs = items.iter().filter_map(Item::job).count();
    let shared = |most_maps| {
        let plan = plan(&items, most_maps, usize::MAX);
        Shared::new(&stream, &items, usize::MAX, true, plan)
    };
    let far = shared(usize::MAX);
    let (scouted, mut ready) = scout(&far);
    assert!(scouted > jobs / 2);
    assert!(ready.len() < jobs / 2);
    assert!(lock(&far.plan).goes_on());
    far.decode(ready.swap_remove(0));
    let (more, rest) = scout(&far);
    assert_eq!((more, 1 + ready.len() + rest.len()), (0, jobs));
    // The scouts wait if the decoders cannot keep up.
    let (scouted, _) = scout(&shared(2));
    assert!((2..jobs / 2).contains(&scouted));
}

#[test]
fn an_error_stops_the_other_threads() {
    let mut frames = Frames::default();
    frames.begin(Header {
        block_size: BlockSize::KiB64,
        block_checksums: true,
        ..Header::default()
    });
    for _ in 0..4 {
        frames.stored(&[8; 1 << 16]);
    }
    frames.end();
    let mut stream = frames.stream;
    stream[200_000] ^= 1;
    let items = scan(&stream, true, 1);
    let plan = plan(&items, 0, usize::MAX);
    let shared = Shared::new(&stream, &items, usize::MAX, true, plan);
    let (_, mut ready) = scout(&shared);
    assert_eq!(ready.len(), 4);
    // It is in the last block. The front has not come to the first one yet.
    shared.decode(ready.remove(3));
    assert!(shared.take().is_none());
    assert_eq!(
        shared.end().err(),
        decompress(&stream, &DecodeOptions::default()).err()
    );
}

#[test]
fn a_known_window_makes_the_next_job_ready() {
    let mut frames = Frames::default();
    frames.begin(Header {
        block_size: BlockSize::KiB64,
        linked_blocks: true,
        ..Header::default()
    });
    for _ in 0..8 {
        frames.stored(&[7; 1 << 16]);
    }
    frames.end();
    let items = scan(&frames.stream, true, 1);
    let plan = plan(&items, 1, usize::MAX);
    let shared = Shared::new(&frames.stream, &items, usize::MAX, true, plan);
    // A scout finds the window after every other block, without a map. The
    // last block needs none.
    let (scouted, ready) = scout(&shared);
    let ready: Vec<_> = ready.iter().map(|work| work.number).collect();
    assert_eq!((scouted, ready), (3, vec![0, 2, 4, 6]));
}

#[test]
fn the_output_limit_bounds_the_jobs() {
    let mut frames = Frames::default();
    frames.begin(Header {
        block_size: BlockSize::KiB64,
        ..Header::default()
    });
    for _ in 0..30 {
        frames.sequence(b"a", Some((1, 65_530)));
        frames.sequence(b"12345", None);
        frames.end_block();
    }
    frames.end();
    let stream = &frames.stream;
    let shared = |items, limit| Shared::new(stream, items, limit, true, plan(items, 0, limit));

    // As many jobs at a time as may be needed.
    let items = scan(stream, true, 1);
    let blocks = shared(&items, 200_000);
    let (_, mut ready) = scout(&blocks);
    assert_eq!(ready.len(), 4);
    for made in 1..=4 {
        assert!(lock(&blocks.plan).goes_on());
        blocks.decode(ready.remove(0));
        ready.append(&mut scout(&blocks).1);
        assert_eq!(ready.len(), 4 - made);
    }
    assert!(!lock(&blocks.plan).goes_on());
    assert_eq!(blocks.end().err(), Some(DecodeError::OutputLimit));

    // One job that is longer than the limit.
    let items = scan(stream, true, 1 << 20);
    let long = shared(&items, 200_000);
    let (_, ready) = scout(&long);
    assert_eq!(ready.len(), 1);
    let (job, window) = (
        ready[0].job,
        Window::new(0, HistoryPolicy::Eager, WindowTransfer::Compact),
    );
    let done = long.run(job.range.clone(), start(job, 0), &window, None, job.room);
    assert_eq!((done.len(), done.error), (200_001, None));
}

#[test]
fn more_threads_have_more_jobs() {
    let len = 256 << 20;
    for threads in [2, 31, 32, 64, 128, 10_000, usize::MAX] {
        let jobs = len / job_room(len, threads);
        assert!(
            jobs >= threads.min(256),
            "{jobs} jobs for {threads} threads"
        );
    }
    assert_eq!(job_room(1 << 31, 31), JOB_ROOM);
    assert_eq!(job_room(1 << 31, 64), 3 * JOB_ROOM);
}

#[test]
fn a_tight_output_limit_takes_few_threads() {
    let mut frames = Frames::default();
    frames.begin(Header {
        block_size: BlockSize::KiB64,
        ..Header::default()
    });
    for _ in 0..100 {
        frames.sequence(&[1; 200], None);
        frames.end_block();
    }
    frames.end();
    let items = scan(&frames.stream, true, 1);
    let jobs = || items.iter().filter_map(Item::job);
    assert_eq!(jobs().count(), 100);
    // The token, one more byte for the length, and the literals.
    let most = 202 * 255;
    assert!(jobs().all(|job| job.most == most));
    let threads = |limit| at_a_time(jobs(), limit);
    assert_eq!([0, 20_000, most].map(threads), [0, 0, 1]);
    assert_eq!([2 * most - 1, 2 * most].map(threads), [1, 2]);
    assert_eq!([98 * most, 99 * most].map(threads), [98, usize::MAX]);

    // A limit that is no longer than full blocks keeps no thread back.
    let data = mixed(1_000_000, 31);
    let options = EncodeOptions {
        block_size: BlockSize::KiB64,
        ..EncodeOptions::default()
    };
    let items = scan(&compress(&data, &options), true, 1);
    let jobs = || items.iter().filter_map(Item::job);
    assert_eq!(jobs().count(), 16);
    assert_eq!(at_a_time(jobs(), data.len()), usize::MAX);
}

#[test]
fn all_jobs_have_places_or_none_has() {
    let job = |room, placed| Job {
        range: 0..0,
        frame: None,
        most: room,
        room,
        placed,
        linked: false,
    };
    let len = |jobs: &[Job], most, limit| places(jobs.iter(), most, limit, 0).len();
    let jobs = [job(10, true), job(20, true)];
    assert_eq!(len(&jobs, 30, usize::MAX), 30);
    assert_eq!(len(&jobs, 30, 25), 25);
    assert_eq!(len(&jobs, 29, usize::MAX), 0);
    let last = [job(10, true), job(20, false)];
    assert_eq!(len(&last, 30, usize::MAX), 0);
    // No system has that much memory.
    let long = [job(usize::MAX, true)];
    assert_eq!(len(&long, usize::MAX, usize::MAX), 0);
    let longer = [job(usize::MAX, true), job(1, true)];
    assert_eq!(len(&longer, usize::MAX, usize::MAX), 0);
}

#[test]
fn a_copy_without_memory_gives_nothing() {
    let pieces = || vec![Kept::Own(vec![1, 2]), Kept::Own(vec![3])];
    assert_eq!(join(Vec::new(), pieces(), 3, 2), Some(vec![1, 2, 3]));
    assert_eq!(join(Vec::new(), pieces(), usize::MAX, 2), None);
}
