//! The functions that use several threads give the results of the serial
//! ones.

#![cfg(feature = "std")]
#![allow(clippy::unwrap_used)]

use std::num::NonZeroUsize;

use titanium_press::deflate::{
    DecodeError, Deflater, InflateOptions, Level, deflate, deflate_parallel, inflate,
    inflate_parallel,
};
use titanium_press::{bzip2, gzip, zlib};

const SEGMENT_LEN: usize = Deflater::SEGMENT_LEN;

fn threads(n: usize) -> NonZeroUsize {
    NonZeroUsize::new(n).unwrap()
}

struct Rng(u32);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}

/// Sentences, numbers, noise and runs.
fn sample(len: usize) -> Vec<u8> {
    let mut rng = Rng(0x5bd1_e995);
    let words = [
        "thread", "place", "the", "of", "a", "window", "segment", "in", "order",
    ];
    let mut out = Vec::with_capacity(len + 300);
    while out.len() < len {
        match rng.next() % 64 {
            0 => out.extend((0..rng.next() % 200).map(|i| ((i * i) >> 3) as u8)),
            1 => out.extend(std::iter::repeat_n(b' ', rng.next() as usize % 300)),
            2..10 => out.extend_from_slice(rng.next().to_string().as_bytes()),
            _ => {
                out.extend_from_slice(words[rng.next() as usize % words.len()].as_bytes());
                out.push(b' ');
            }
        }
    }
    out.truncate(len);
    out
}

#[test]
fn compression_gives_the_bytes_of_one_thread() {
    let input = sample(4 * SEGMENT_LEN + 77_777);
    for (level, len) in [
        (0, 2 * SEGMENT_LEN),
        (1, 0),
        (1, 1),
        (1, SEGMENT_LEN),
        (1, SEGMENT_LEN + 1),
        (1, 3 * SEGMENT_LEN),
        (1, input.len()),
        (2, input.len()),
        (6, SEGMENT_LEN + 100_000),
        (9, SEGMENT_LEN + 100_000),
    ] {
        let input = &input[..len];
        let level = Level::new(level).unwrap();
        let one = deflate(input, level);
        // Fewer threads than segments, as many and more.
        for n in [1, 2, 3, 5, 9] {
            let several = deflate_parallel(input, level, threads(n));
            assert!(several == one, "{level:?} {len} {n}");
        }
    }
}

#[test]
fn containers_frame_the_bytes_of_one_thread() {
    let input = sample(2 * SEGMENT_LEN + 33_333);
    for (level, len) in [(0, 70_000), (1, 100), (1, input.len()), (3, input.len())] {
        let input = &input[..len];
        let level = Level::new(level).unwrap();
        for n in [1, 4] {
            let n = threads(n);
            assert!(
                gzip::compress_parallel(input, level, n) == gzip::compress(input, level),
                "{level:?} {len} {n}"
            );
            assert!(
                zlib::compress_parallel(input, level, n) == zlib::compress(input, level),
                "{level:?} {len} {n}"
            );
        }
    }
}

#[test]
fn bzip2_blocks_are_those_of_one_thread() {
    let mut input = sample(300_000);
    // A run over several parts of the input.
    input.splice(130_000..130_000, vec![b' '; 900_000]);
    for (level, len) in [
        (1, 0),
        (1, 1),
        (1, 100_000),
        (1, 130_000),
        (1, 1_000_000),
        (1, input.len()),
        (2, input.len()),
    ] {
        let input = &input[..len];
        let level = bzip2::Level::new(level).unwrap();
        let one = bzip2::compress(input, level);
        for n in [1, 2, 3, 5, 9] {
            let several = bzip2::compress_parallel(input, level, threads(n));
            assert!(several == one, "{level:?} {len} {n}");
        }
    }
}

/// Decodes a stream on one thread, or on several.
type OneThread = fn(&[u8], &InflateOptions) -> Result<Vec<u8>, DecodeError>;
type Threads = fn(&[u8], &InflateOptions, NonZeroUsize) -> Result<Vec<u8>, DecodeError>;

/// Checks that any number of threads gives the output of one, or its error.
fn compare(name: &str, stream: &[u8], options: &InflateOptions, one: OneThread, several: Threads) {
    let expected = one(stream, options);
    for n in [1, 2, 3, 8] {
        let got = several(stream, options, threads(n));
        assert!(
            got == expected,
            "{name} {n}: {:?} instead of {:?}",
            got.map(|out| out.len()),
            expected.map(|out| out.len()),
        );
    }
}

/// Checks the same with output limits, and for `stream` cut short, with a
/// byte after it and with damage.
fn compare_variants(name: &str, mut stream: Vec<u8>, one: OneThread, several: Threads) {
    let compare = |stream: &[u8], max_output| {
        let options = InflateOptions {
            max_output,
            ..InflateOptions::default()
        };
        compare(name, stream, &options, one, several);
    };
    let len = one(&stream, &InflateOptions::default()).unwrap().len();
    for max in [len, len - 1, 2 * SEGMENT_LEN, 100_000, 0] {
        compare(&stream, Some(max as u64));
    }
    let len = stream.len();
    for len in [len, len - 1, len - 9, len / 2, 1000, 0] {
        compare(&stream[..len], None);
    }
    stream.push(0);
    compare(&stream, None);
    // Damage in the second half and at the end.
    for at in [stream.len() / 3 * 2, stream.len() - 6] {
        stream[at] ^= 0x10;
        compare(&stream, None);
    }
}

#[test]
fn a_stream_decodes_as_on_one_thread() {
    let input = sample(3 * SEGMENT_LEN + 77_777);
    let stream = deflate(&input, Level::new(3).unwrap());
    assert!(inflate(&stream, &InflateOptions::default()) == Ok(input));
    compare_variants("raw", stream, inflate, inflate_parallel);
}

#[test]
fn containers_decode_as_on_one_thread() {
    let input = sample(2 * SEGMENT_LEN + 77_777);
    let level = Level::new(3).unwrap();
    let options = InflateOptions::default();
    let stream = zlib::compress(&input, level);
    assert!(zlib::decompress(&stream, &options).as_ref() == Ok(&input));
    compare_variants("zlib", stream, zlib::decompress, zlib::decompress_parallel);
    // With another member, the size at the end is not that of the first.
    let one = gzip::compress(&input, level);
    let two = [&one[..], &gzip::compress(b"another", level)].concat();
    assert!(gzip::decompress(&one, &options) == Ok(input));
    for stream in [one, two] {
        compare_variants("gzip", stream, gzip::decompress, gzip::decompress_parallel);
    }
}

#[test]
fn streams_flushed_often_decode_on_several_threads() {
    let input = sample(3 << 20);
    for every in [100, 10_000, 131_072] {
        let mut stream = Vec::new();
        let mut deflater = Deflater::new(Level::FASTEST);
        for piece in input.chunks(every) {
            deflater.write(piece, &mut stream);
            deflater.flush(&mut stream);
        }
        deflater.finish(&mut stream);
        let options = InflateOptions::default();
        compare("flushed", &stream, &options, inflate, inflate_parallel);
        assert!(inflate(&stream, &options).as_ref() == Ok(&input));
    }
}

/// Data that hardly compresses, or very well, which the threads have to
/// share out in other lengths of input than usual.
#[test]
fn unusual_ratios_decode_on_several_threads() {
    let mut rng = Rng(0x9e37_79b9);
    let noise: Vec<u8> = (0..3 << 20).map(|_| (rng.next() >> 9) as u8).collect();
    let mut mixed = vec![0; 20 << 20];
    mixed.extend_from_slice(&noise);
    mixed.extend(b"a line of a log\n".repeat(1 << 20));
    for (name, input) in [("noise", noise), ("mixed", mixed)] {
        let options = InflateOptions::default();
        let stream = deflate(&input, Level::FASTEST);
        compare(name, &stream, &options, inflate, inflate_parallel);
        assert!(inflate(&stream, &options) == Ok(input), "{name}");
    }
}
