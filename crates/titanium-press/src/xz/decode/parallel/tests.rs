//! Whatever the jobs are, the threads give the output of the serial decoder,
//! or nothing where that finds an error.

#![allow(clippy::unwrap_used)]

use core::num::NonZeroU64;

use super::*;
use crate::checksum::{Crc32, Crc64, Sha256};
use crate::xz::filter::{Bcj, Filter};
use crate::xz::{EncodeOptions, Level, compress_with, decompress};

struct Rng(u32);

impl Rng {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as usize % end
    }
}

/// Chunks from one dictionary reset to the next, and their output.
type Chunks<'a> = (&'a [u8], &'a [u8]);

/// An LZMA chunk and one that goes on with its state.
const TEXT: Chunks<'_> = (
    &[
        0xe0, 0, 8, 0, 8, 0x5d, 0, 0x34, 0x1a, 0x40, 0x10, 0xff, 0x7f, 0, 0, 0x80, 0, 9, 0, 7, 0,
        0xd3, 0x10, 0xc0, 0x2e, 0xf4, 0, 0,
    ],
    b"hi hi hi hi hi!hi h",
);

/// A stored chunk and an LZMA chunk that repeats it.
const MIXED: Chunks<'_> = (
    &[
        1, 0, 1, b'a', b'b', 0xc0, 0, 5, 0, 6, 0x12, 0, 0x8c, 0x11, 0x6c, 0, 0, 0,
    ],
    b"abababa.",
);

/// Two stored chunks.
const STORED: Chunks<'_> = (&[1, 0, 2, b'o', b'n', b'e', 2, 0, 0, b'!'], b"one!");

/// Machine code: five calls, for the x86 filter.
const CALLS: Chunks<'_> = (
    &[
        0xe0, 0, 0x18, 0, 0x0a, 0x5d, 0, 0x74, 0, 0x1d, 2, 0xc2, 0x7f, 0xe0, 0, 0, 0,
    ],
    b"\xe8\0\0\0\0\xe8\0\0\0\0\xe8\0\0\0\0\xe8\0\0\0\0\xe8\0\0\0\0",
);

/// The filters of a block, as they are in its header, and its chunks.
type Block<'a> = (&'a [&'a [u8]], &'a [Chunks<'a>]);

const X86: &[u8] = &[4, 0];
const DELTA: &[u8] = &[3, 1, 2];

const OPTIONS: DecodeOptions = DecodeOptions {
    max_output: None,
    max_dictionary: None,
    multi_stream: true,
};

fn number(out: &mut Vec<u8>, mut value: usize) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn pad(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}

fn push_crc(out: &mut Vec<u8>, from: usize) {
    let crc = Crc32::checksum(&out[from..]);
    out.extend_from_slice(&crc.to_le_bytes());
}

/// A stream of these blocks, and its data. Every second block has its sizes
/// in the header.
fn stream(check: Check, blocks: &[Block<'_>]) -> (Vec<u8>, Vec<u8>) {
    let id = (0..16).find(|&id| Check::from_id(id) == Some(check));
    let flags = [0, id.unwrap()];
    let mut out = b"\xfd7zXZ\0".to_vec();
    out.extend_from_slice(&flags);
    push_crc(&mut out, 6);
    let mut data = Vec::new();
    let mut index = vec![0];
    number(&mut index, blocks.len());
    for (i, (filters, chunks)) in blocks.iter().enumerate() {
        let (mut packed, mut output) = (Vec::new(), Vec::new());
        for chunks in *chunks {
            packed.extend_from_slice(chunks.0);
            output.extend_from_slice(chunks.1);
        }
        packed.push(0);
        let start = out.len();
        out.extend_from_slice(&[0, filters.len() as u8]);
        if i % 2 == 1 {
            out[start + 1] |= 0xc0;
            number(&mut out, packed.len());
            number(&mut out, output.len());
        }
        out.extend_from_slice(&filters.concat());
        out.extend_from_slice(&[0x21, 1, 0]);
        pad(&mut out);
        out[start] = ((out.len() - start) / 4) as u8;
        push_crc(&mut out, start);
        let mut header = BlockHeader::parse(&out[start..], check).unwrap();
        header.filters.undo(&mut output);
        let sum = match check {
            Check::None => Vec::new(),
            Check::Crc32 => Crc32::checksum(&output).to_le_bytes().to_vec(),
            Check::Crc64 => Crc64::checksum(&output).to_le_bytes().to_vec(),
            Check::Sha256 => Sha256::checksum(&output).to_vec(),
        };
        number(&mut index, out.len() - start + packed.len() + sum.len());
        number(&mut index, output.len());
        out.extend_from_slice(&packed);
        pad(&mut out);
        out.extend_from_slice(&sum);
        data.extend_from_slice(&output);
    }
    pad(&mut index);
    let start = out.len();
    out.extend_from_slice(&index);
    push_crc(&mut out, start);
    let mut end = ((index.len() / 4) as u32).to_le_bytes().to_vec();
    end.extend_from_slice(&flags);
    out.extend_from_slice(&Crc32::checksum(&end).to_le_bytes());
    out.extend_from_slice(&end);
    out.extend_from_slice(b"YZ");
    (out, data)
}

/// Files with several blocks, divided blocks, filters, streams and padding.
fn files() -> Vec<(Vec<u8>, Vec<u8>)> {
    let blocks: [Block<'_>; 5] = [
        (&[], &[TEXT, STORED, MIXED]),
        (&[], &[]),
        (&[X86], &[STORED, CALLS, CALLS, TEXT]),
        (&[], &[MIXED]),
        (&[DELTA, X86, DELTA], &[CALLS, MIXED]),
    ];
    let checks = [Check::None, Check::Crc32, Check::Crc64, Check::Sha256];
    let mut files: Vec<_> = checks.map(|check| stream(check, &blocks)).into();
    let zeros = |len| (vec![0; len], Vec::new());
    let several = [
        stream(Check::Sha256, &[]),
        stream(Check::Crc64, &blocks[3..4]),
        zeros(4),
        stream(Check::None, &blocks[2..3]),
        stream(Check::Crc32, &blocks[1..2]),
        zeros(12),
    ];
    let (bytes, data): (Vec<_>, Vec<_>) = several.into_iter().unzip();
    files.push((bytes.concat(), data.concat()));
    files
}

#[test]
fn a_job_starts_wherever_the_dictionary_does() {
    let (one, _) = stream(
        Check::Crc32,
        &[
            (&[], &[TEXT, STORED, MIXED]),
            (&[X86], &[CALLS]),
            (&[], &[]),
            (&[], &[TEXT, MIXED]),
        ],
    );
    let (two, _) = stream(Check::Crc64, &[(&[X86], &[CALLS])]);
    let input = [&one[..], &[0; 8], &two].concat();
    // The first byte of each job, how long its input and its output are, and
    // of which divided block it is a part.
    let jobs = |least| {
        let plan = scan(&input, &OPTIONS, least).unwrap();
        let mut jobs = Vec::new();
        let mut parts = vec![0; plan.blocks.len()];
        let mut at = 0;
        for job in &plan.jobs {
            assert_eq!(job.start.output, at);
            at = job.end.output;
            let bytes = &input[job.start.input..job.end.input];
            let part = match job.kind {
                Kind::Blocks(_) => None,
                Kind::Part(block) => Some(block),
            };
            if let Some(block) = part {
                parts[block] += 1;
            }
            jobs.push((bytes[0], bytes.len(), at - job.start.output, part));
        }
        assert_eq!((at, input.len()), (plan.end.output, plan.end.input));
        assert!(plan.blocks.iter().map(|block| block.parts).eq(parts));
        jobs
    };
    // Whole blocks have a header, the data with the end marker, padding and
    // the check.
    let last = (2, 12 + 20 + 8, 25, None);
    assert_eq!(
        jobs(1),
        [
            (0xe0, 28, 19, Some(0)),
            (0x01, 10, 4, Some(0)),
            (0x01, 18, 8, Some(0)),
            (3, 16 + 20 + 4, 25, None),
            (2, 12 + 4 + 4, 0, None),
            (0xe0, 28, 19, Some(1)),
            (0x01, 18, 8, Some(1)),
            last,
        ]
    );
    // Shorter parts and blocks are put together, but not those of different
    // streams.
    assert_eq!(
        jobs(30),
        [
            (0xe0, 28 + 10, 19 + 4, Some(0)),
            (0x01, 18, 8, Some(0)),
            (3, 16 + 20 + 4, 25, None),
            (2, 12 + 4 + 4 + 12 + 48 + 4, 19 + 8, None),
            last,
        ]
    );
    assert_eq!(jobs(1000), [(2, 76 + 40 + 20 + 64, 83, None), last]);
}

#[test]
fn valid_files_decode_on_any_number_of_threads() {
    for (file, data) in files() {
        assert!(decompress(&file, &OPTIONS).as_ref() == Ok(&data));
        for threads in 2..=8 {
            for least in [1, 20, 40] {
                assert!(decode(&file, &OPTIONS, threads, least).as_ref() == Some(&data));
            }
        }
        assert_eq!(decode(&file, &OPTIONS, 1, 1), None);
        assert_eq!(decode(&file, &OPTIONS, 2, 1 << 20), None);
    }
}

#[test]
fn the_blocks_of_the_encoder_are_jobs() {
    let data = b"a text for several blocks; ".repeat(2000);
    let options = EncodeOptions {
        level: Level::FASTEST,
        block_size: NonZeroU64::new(10_000),
        ..EncodeOptions::default()
    };
    let file = compress_with(&data, &options);
    assert_eq!(scan(&file, &OPTIONS, 1).unwrap().jobs.len(), 6);
    for threads in 2..=7 {
        assert!(decode(&file, &OPTIONS, threads, 1).as_ref() == Some(&data));
    }
}

/// Checks that the threads decode `file` if there are several jobs and the
/// serial decoder finds no error. Returns whether they do.
fn compare(file: &[u8], options: &DecodeOptions, threads: usize) -> bool {
    let several = scan(file, options, 1).is_some_and(|plan| plan.jobs.len() > 1);
    let expected = decompress(file, options).ok().filter(|_| several);
    let got = decode(file, options, threads, 1);
    assert!(got == expected, "{:?} {threads}", expected.map(|v| v.len()));
    got.is_some()
}

#[test]
fn damage_is_found_as_on_one_thread() {
    for (file, _) in files() {
        for at in 0..file.len() {
            compare(&file[..at], &OPTIONS, 2);
            let mut other = file.clone();
            other[at] ^= 1 << (at % 8);
            compare(&other, &OPTIONS, 2 + at % 3);
        }
    }
}

#[test]
fn limits_are_as_on_one_thread() {
    for (file, data) in files() {
        for max in 0..data.len() + 2 {
            let max_output = Some(max as u64);
            let options = DecodeOptions {
                max_output,
                ..OPTIONS
            };
            assert_eq!(compare(&file, &options, 3), max >= data.len());
        }
        for (max, valid) in [(4095, false), (4096, true)] {
            let max_dictionary = Some(max);
            let options = DecodeOptions {
                max_dictionary,
                ..OPTIONS
            };
            assert_eq!(compare(&file, &options, 3), valid);
        }
        let one_stream = DecodeOptions {
            multi_stream: false,
            ..OPTIONS
        };
        compare(&file, &one_stream, 3);
    }
}

#[test]
fn false_claims_are_no_problem() {
    static ZEROS: [u8; 1 << 21] = [0; 1 << 21];
    // Chunks of 2 MiB according to their headers. So much is possible with
    // 300 bytes of data, but here it is not true. With 200 it is impossible.
    for (len, possible) in [(300_u16, true), (200, false)] {
        let [high, low] = (len - 1).to_be_bytes();
        let mut chunk = vec![0xff, 0xff, 0xff, high, low, 0x5d];
        chunk.resize(6 + usize::from(len), 1);
        let chunks = [(&chunk[..], &ZEROS[..]); 3];
        let (file, _) = stream(Check::None, &[(&[], &chunks)]);
        let plan = scan(&file, &OPTIONS, 1);
        let sizes = plan.map(|plan| (plan.jobs.len(), plan.end.output));
        assert_eq!(sizes, possible.then_some((3, 3 << 21)));
        assert!(!compare(&file, &OPTIONS, 2));
    }
    // More memory than there is.
    assert_eq!(zeroed(usize::MAX, 2), None);
    assert_eq!(zeroed(isize::MAX as usize, 2), None);
    assert_eq!(zeroed(100, 2), Some(vec![0; 100]));
}

#[test]
fn there_are_never_too_many_jobs() {
    for (count, possible) in [(MAX_JOBS, true), (MAX_JOBS + 1, false)] {
        let chunks = [1, 0, 0, b'a'].repeat(count);
        let data = vec![b'a'; count];
        let (file, _) = stream(Check::None, &[(&[], &[(&chunks, &data)])]);
        let jobs = scan(&file, &OPTIONS, 1).map(|plan| plan.jobs.len());
        assert_eq!(jobs, possible.then_some(count));
        // A block without data in each of as many streams.
        let file = stream(Check::None, &[(&[], &[])]).0.repeat(count);
        let jobs = scan(&file, &OPTIONS, 1).map(|plan| plan.jobs.len());
        assert_eq!(jobs, possible.then_some(count));
    }
}

/// The jobs of a long file get longer instead.
#[test]
fn many_short_parts_make_few_jobs() {
    let chunks = [1, 0, 0, b'a'].repeat(MAX_JOBS + 1);
    let data = vec![b'a'; MAX_JOBS + 1];
    let (file, data) = stream(Check::Crc32, &[(&[], &[(&chunks, &data)])]);
    assert!(decode(&file, &OPTIONS, 2, 1) == Some(data));
}

/// After an error, a thread takes no job, stops between two chunks, and
/// leaves the filters of a block alone.
#[test]
fn every_thread_stops_after_an_error() {
    let (file, data) = stream(Check::Crc32, &[(&[DELTA], &[TEXT, STORED])]);
    for failed in [false, true] {
        let plan = scan(&file, &OPTIONS, 1).unwrap();
        let (jobs, mut blocks) = (plan.jobs, plan.blocks);
        // An empty part, for which there is nothing else to do, comes last.
        blocks[0].parts += 1;
        let (mut again, mut output) = (data.clone(), vec![0; data.len()]);
        let (first, second) = output.split_at_mut(jobs[0].end.output);
        let shared = Shared {
            input: &file,
            options: &OPTIONS,
            jobs: Vec::new(),
            next: AtomicUsize::new(0),
            blocks,
            failed: AtomicBool::new(false),
        };
        let mut machine = Machine::new(OPTIONS);
        assert!(shared.run(&jobs[0], first, &mut machine));
        assert!(shared.run(&jobs[1], second, &mut machine));
        shared.failed.store(failed, Ordering::Relaxed);
        let (end, kind) = (jobs[1].end, jobs[1].kind);
        let last = Job {
            start: end,
            end,
            kind,
        };
        assert_eq!(shared.run(&last, &mut [], &mut machine), !failed);
        if failed {
            let place = &mut again[..jobs[0].end.output];
            assert!(!shared.run(&jobs[0], place, &mut machine));
            shared.work();
            assert_eq!(shared.next.into_inner(), 0);
        } else {
            assert!(output == data);
        }
    }
}

/// Where a thread goes over a whole block, it has to look out for errors of
/// the others.
#[test]
fn a_long_block_with_filters_counts_as_divided() {
    let data = vec![7; PIECE];
    let chunk = [&[1, 0xff, 0xff], &data[..]].concat();
    let chunks = [(&chunk[..], &data[..]); 17];
    for (count, divided) in [(16, 0), (17, 1)] {
        let chunks = &chunks[..count];
        let (file, data) = stream(Check::Sha256, &[(&[DELTA], chunks), (&[], chunks)]);
        let plan = scan(&file, &OPTIONS, 1 << 30).unwrap();
        assert_eq!(plan.blocks.len(), divided);
        assert!(decode(&file, &OPTIONS, 2, 1) == Some(data));
    }
    let mut data = data;
    let mut parts = [Part {
        start: 0,
        data: &mut data,
        sum: Sum::default(),
    }];
    let mut undo = |failed| {
        let sum = &mut Sum::default();
        undo(Chain::default(), &mut parts, sum, &AtomicBool::new(failed))
    };
    assert!(undo(false) && !undo(true));
}

#[test]
fn long_jobs_start_in_time() {
    let order = |costs: &[u64], threads| {
        let mut end = Place::default();
        let mut jobs = Vec::new();
        for (number, cost) in costs.iter().enumerate() {
            let start = end;
            end.cost += cost;
            let kind = Kind::Part(number);
            jobs.push(Job { start, end, kind });
        }
        jobs.sort_by_key(|job| job.start_by(end, threads));
        let number = |job: &Job| match job.kind {
            Kind::Part(number) => number,
            Kind::Blocks(_) => usize::MAX,
        };
        jobs.iter().map(number).collect::<Vec<_>>()
    };
    assert_eq!(order(&[4, 4, 4, 1], 3), [0, 1, 2, 3]);
    assert_eq!(order(&[1, 1, 1, 1, 4], 2), [0, 4, 1, 2, 3]);
    assert_eq!(order(&[2, 2, 2, 2, 2, 2, 4], 2), [0, 1, 2, 3, 4, 6, 5]);
    // At least one thread always goes on in the order of the stream.
    let mut rng = Rng(7);
    for _ in 0..500 {
        let threads = 1 + rng.below(9);
        let mut costs = Vec::new();
        for _ in 0..rng.below(60) {
            let most = [10, 1000][rng.below(2)];
            costs.push(rng.below(most) as u64);
        }
        let order = order(&costs, threads);
        for (at, job) in order.iter().enumerate() {
            let ahead = order[..at].iter().filter(|&other| other > job).count();
            assert!(ahead < threads, "{threads} {costs:?}");
        }
    }
}

#[test]
fn filters_go_on_from_part_to_part() {
    let mut rng = Rng(3);
    let mut data: Vec<u8> = (0..3 * PIECE).map(|_| rng.below(256) as u8).collect();
    for call in data.as_chunks_mut::<7>().0 {
        (call[0], call[4]) = (0xe8, 0);
    }
    let filters = [
        Filter::bcj(Bcj::X86, 0),
        Filter::bcj(Bcj::ArmThumb, 4),
        Filter::bcj(Bcj::RiscV, 0),
        Filter::bcj(Bcj::Ia64, 16),
        Filter::delta(255),
    ];
    for count in 0..=3 {
        for first in 0..filters.len() {
            let mut chain = Chain::default();
            for filter in filters.iter().cycle().skip(first).take(count) {
                chain.push(filter.clone());
            }
            let mut whole = data[rng.below(1000)..].to_vec();
            let mut divided = whole.clone();
            chain.clone().undo(&mut whole);
            // Some parts are shorter than what a filter looks ahead.
            let mut parts = Vec::new();
            let mut rest = &mut divided[..];
            while !rest.is_empty() {
                let most = [5, 2 * PIECE][rng.below(2)];
                let size = rest.len().min(1 + rng.below(most));
                let (data, later) = mem::take(&mut rest).split_at_mut(size);
                rest = later;
                let sum = Sum::default();
                parts.push(Part {
                    start: 0,
                    data,
                    sum,
                });
            }
            let mut sum = Sum::new(Check::Crc32);
            assert!(undo(chain, &mut parts, &mut sum, &AtomicBool::new(false)));
            assert!(sum.matches(&Crc32::checksum(&whole).to_le_bytes()));
            assert!(divided == whole, "{count} from {first}");
        }
    }
}
