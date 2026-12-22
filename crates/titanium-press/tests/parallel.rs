//! The functions that use several threads give the results of the serial
//! ones.

#![cfg(feature = "std")]
#![allow(clippy::unwrap_used)]

use std::num::NonZeroUsize;

use titanium_press::deflate::{Deflater, Level, deflate, deflate_parallel};
use titanium_press::{gzip, zlib};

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
