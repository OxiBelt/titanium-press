//! Brotli encoder tests: every level, streaming with flushes, and the
//! functions that use several threads.

#![allow(clippy::unwrap_used)]

mod common;

use common::{Stream, drive};
use titanium_press::brotli::{DecodeOptions, Decoder, Encoder, Level, compress, decompress};
use titanium_press::deflate::{DecodeError, Progress, Status};

impl Stream for Decoder {
    fn step(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        self.decompress(input, output)
    }
}

/// The length of the encoder's segments.
const SEGMENT: usize = 1 << 20;

/// Sentences with words of the dictionary, numbers, noise and runs.
fn sample(len: usize) -> Vec<u8> {
    let mut state = 0x5bd1_e995u32;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let words = [
        "government",
        "Different",
        "the",
        "of",
        "a",
        "window",
        "stripe",
        "in",
        "order",
    ];
    let mut out = Vec::with_capacity(len + 300);
    while out.len() < len {
        match next() % 64 {
            0 => out.extend((0..next() % 200).map(|i| ((i * i) >> 3) as u8)),
            1 => out.extend(std::iter::repeat_n(b' ', next() as usize % 300)),
            2..10 => out.extend_from_slice(next().to_string().as_bytes()),
            _ => {
                out.extend_from_slice(words[next() as usize % words.len()].as_bytes());
                out.push(b' ');
            }
        }
    }
    out.truncate(len);
    out
}

fn levels() -> impl Iterator<Item = Level> {
    (0..=11).map(|level| Level::new(level).unwrap())
}

#[test]
fn every_level_round_trips() {
    let options = DecodeOptions::default();
    for level in levels() {
        for data in [
            Vec::new(),
            b"a".to_vec(),
            vec![7; 100_000],
            (0..=255).cycle().take(1000).collect(),
            sample(1000),
            sample(100_000),
        ] {
            let stream = compress(&data, level);
            assert!(
                stream.len() <= data.len() + 32,
                "{level:?}: {} for {} bytes",
                stream.len(),
                data.len()
            );
            assert!(decompress(&stream, &options).unwrap() == data, "{level:?}");
            let decoded = drive(&mut Decoder::new(), &stream, &[1, 100], &[1000, 7]).unwrap();
            assert!(decoded == data, "{level:?}");
        }
    }
}

#[test]
fn a_higher_level_makes_text_smaller() {
    let data = sample(200_000);
    let sizes: Vec<usize> = levels().map(|level| compress(&data, level).len()).collect();
    assert!(sizes[0] > sizes[2] && sizes[2] > sizes[5], "{sizes:?}");
    assert!(sizes[5] > sizes[10] && sizes[10] >= sizes[11], "{sizes:?}");
}

#[test]
fn pieces_of_any_size_give_the_same_stream() {
    let data = sample(60_000);
    for level in levels() {
        let whole = compress(&data, level);
        for piece in [999, 40_000] {
            let mut encoder = Encoder::new(level);
            let mut out = Vec::new();
            for piece in data.chunks(piece) {
                encoder.write(piece, &mut out);
            }
            encoder.finish(&mut out);
            assert!(out == whole, "{level:?} {piece}");
        }
    }
}

#[test]
fn all_data_decodes_after_a_flush() {
    let data = sample(30_000);
    for level in levels() {
        let mut encoder = Encoder::new(level);
        let mut decoder = Decoder::new();
        let (mut out, mut decoded) = (Vec::new(), Vec::new());
        for piece in data.chunks(7000) {
            encoder.write(piece, &mut out);
            encoder.flush(&mut out);
            let mut buffer = vec![0; piece.len() + 1];
            let progress = decoder.decompress(&out, &mut buffer).unwrap();
            assert_eq!(progress.status, Status::NeedsInput);
            assert_eq!(progress.consumed, out.len());
            decoded.extend_from_slice(&buffer[..progress.produced]);
            assert_eq!(decoded.len() as u64, encoder.total_in());
            out.clear();
        }
        encoder.finish(&mut out);
        let progress = decoder.decompress(&out, &mut []).unwrap();
        assert_eq!(progress.status, Status::Done);
        assert!(decoded == data, "{level:?}");
    }
}

#[test]
fn data_of_several_segments_round_trips() {
    let data = sample(2 * SEGMENT + 77_777);
    for level in [0, 1, 3, 5] {
        let level = Level::new(level).unwrap();
        let stream = compress(&data, level);
        let options = DecodeOptions {
            max_output: Some(data.len() as u64),
        };
        assert!(decompress(&stream, &options).unwrap() == data, "{level:?}");
    }
}

#[cfg(feature = "std")]
mod threads {
    use std::num::NonZeroUsize;

    use titanium_press::brotli::{
        DecodeOptions, Level, compress, compress_parallel, decompress, decompress_parallel,
    };

    use super::{SEGMENT, sample};

    fn threads(n: usize) -> NonZeroUsize {
        NonZeroUsize::new(n).unwrap()
    }

    #[test]
    fn compression_gives_the_bytes_of_one_thread() {
        let data = sample(3 * SEGMENT + 77_777);
        for (level, len) in [
            (0, data.len()),
            (1, 0),
            (1, 1),
            (1, SEGMENT),
            (1, SEGMENT + 1),
            (1, 3 * SEGMENT),
            (2, data.len()),
            (6, SEGMENT + 100_000),
        ] {
            let data = &data[..len];
            let level = Level::new(level).unwrap();
            let one = compress(data, level);
            // Fewer threads than segments, as many and more.
            for n in [1, 2, 3, 5, 9] {
                let several = compress_parallel(data, level, threads(n));
                assert!(several == one, "{level:?} {len} {n}");
            }
        }
    }

    /// Checks that any number of threads gives the output of one, or its
    /// error.
    fn compare(name: &str, stream: &[u8], options: &DecodeOptions) {
        let expected = decompress(stream, options);
        for n in [1, 2, 5] {
            let got = decompress_parallel(stream, options, threads(n));
            assert!(
                got == expected,
                "{name} {n}: {:?} instead of {:?}",
                got.map(|out| out.len()),
                expected.as_ref().map(Vec::len),
            );
        }
    }

    /// A stream with a place for a second thread to start, whole, cut short,
    /// damaged, followed by more bytes, and with a limit.
    #[test]
    fn decompression_gives_the_result_of_one_thread() {
        let data = sample(100_000).repeat(190);
        let level = Level::new(1).unwrap();
        let stream = compress_parallel(&data, level, threads(4));
        let options = DecodeOptions::default();
        assert!(decompress(&stream, &options).unwrap() == data);
        compare("whole", &stream, &options);
        compare("cut", &stream[..stream.len() - 1], &options);
        compare("half", &stream[..stream.len() / 2], &options);
        compare("more", &[&stream[..], &[0]].concat(), &options);
        for back in [3, 20, 1000] {
            let mut damaged = stream.clone();
            let at = damaged.len() - back;
            damaged[at] ^= 0x10;
            compare("damaged", &damaged, &options);
        }
        for less in [0, 1] {
            let options = DecodeOptions {
                max_output: Some(data.len() as u64 - less),
            };
            compare("limit", &stream, &options);
        }
        compare("short", &compress(&data[..5000], level), &options);
        compare("empty", &[], &options);
    }
}
