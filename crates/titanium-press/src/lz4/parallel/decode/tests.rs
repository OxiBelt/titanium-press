//! Tests of the decoder on several threads against [`decompress`].

use std::panic::{AssertUnwindSafe, catch_unwind};

use super::*;
use crate::lz4::encode::tests::mixed;
use crate::lz4::tests::{Frames, Random};
use crate::lz4::{BlockSize, EncodeOptions, Encoder, Header, Level, compress};

/// Decodes with jobs of several lengths and compares with one thread.
fn check(stream: &[u8], options: &DecodeOptions) -> Result<Vec<u8>, DecodeError> {
    let expected = decompress(stream, options);
    for (threads, job_room) in [(2, 1), (3, 100_000), (4, JOB_ROOM)] {
        let result = decode(stream, options, threads, job_room);
        assert!(result == expected, "jobs of {job_room} bytes");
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
    for content_checksum in [false, true] {
        let mut encoder = Encoder::with_options(EncodeOptions {
            block_size: BlockSize::KiB64,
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
    let mut stream = Vec::new();
    let options = EncodeOptions {
        block_size: BlockSize::KiB64,
        block_checksums: false,
        ..EncodeOptions::default()
    };
    // A large frame, small ones, and one without a content size.
    for (len, content_size) in [(500_000, true), (100, true), (0, true), (199_900, false)] {
        let (part, _) = data[data.len() - len..].split_at(len);
        stream.extend(compress(
            part,
            &EncodeOptions {
                content_size,
                ..options
            },
        ));
    }
    check(&stream, &DecodeOptions::default()).unwrap();
    for round in 0..60 {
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
fn a_panic_ends_the_call() {
    let options = EncodeOptions {
        block_size: BlockSize::KiB64,
        ..EncodeOptions::default()
    };
    let input = compress(&mixed(1_500_000, 28), &options);
    let items = scan(&input, true, 1);
    // The first block is gone when a thread gets to it. The others wait for
    // what it makes.
    let shared = Shared::new(&input[..1000], &items, &mut [], 1, true);
    let call = AssertUnwindSafe(|| on_threads(4, || shared.work()));
    assert!(catch_unwind(call).is_err());
}

#[test]
fn the_output_limit_bounds_the_jobs() {
    let mut frames = Frames::default();
    frames.begin(Header {
        block_size: BlockSize::KiB64,
        ..Header::default()
    });
    for _ in 0..4 << 20 >> 16 {
        frames.sequence(b"a", Some((1, 65_530)));
        frames.sequence(b"12345", None);
        frames.end_block();
    }
    frames.end();
    let stream = &frames.stream;
    let limit = 200_000;

    // As many jobs at a time as may be needed.
    let items = scan(stream, true, 1);
    let blocks = Shared::new(stream, &items, &mut [], limit, true);
    for made in 0..4 {
        lock(&blocks.queue).made = made << 16;
        for _ in made..4 {
            assert!(blocks.take().is_some());
        }
        let mut queue = lock(&blocks.queue);
        assert!(queue.made + queue.under_way > limit as u64);
        queue.under_way = 0;
    }
    lock(&blocks.queue).made = 4 << 16;
    assert!(blocks.take().is_none());

    // One job that is longer than the limit.
    let items = scan(stream, true, 1 << 17);
    let long = Shared::new(stream, &items, &mut [], limit, true);
    let (_, job, place) = long.take().unwrap();
    let done = long.run(job, place);
    assert_eq!((done.piece.bytes().len(), done.error), (200_001, None));
    assert_eq!(long.end().err(), Some(DecodeError::OutputLimit));
}

#[test]
fn more_threads_have_more_jobs() {
    let len = 256 << 20;
    for threads in [2, 63, 64, 128, 10_000, usize::MAX] {
        let jobs = len / job_room(len, threads);
        assert!(
            jobs >= threads.min(256),
            "{jobs} jobs for {threads} threads"
        );
    }
    assert_eq!(job_room(1 << 31, 63), JOB_ROOM);
    assert_eq!(job_room(1 << 31, 128), 3 * JOB_ROOM);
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
