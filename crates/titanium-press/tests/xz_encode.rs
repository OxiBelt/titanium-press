//! xz encoder tests: round trips through the decoder of this crate with
//! all options, sizes around the limits of segments and chunks, split
//! invariance, flushes, and what the blocks look like.

#![allow(clippy::unwrap_used)]

mod common;

use std::num::NonZeroU64;

use common::xz::random::Rng;
use common::{drive, text};
use titanium_press::xz::{
    Check, DecodeOptions, Decoder, EncodeOptions, Encoder, Level, compress, compress_with,
    decompress,
};

/// The size of the segments of the encoder.
const SEGMENT: usize = 1 << 20;

fn options(level: u8) -> EncodeOptions {
    EncodeOptions {
        level: Level::new(level).unwrap(),
        ..EncodeOptions::default()
    }
}

fn blocks(level: u8, size: u64) -> EncodeOptions {
    EncodeOptions {
        block_size: NonZeroU64::new(size),
        ..options(level)
    }
}

fn random(len: usize, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed);
    (0..len).map(|_| rng.below(256) as u8).collect()
}

/// Text, noise, runs, counters and copies from far back.
fn mixed(seed: u64) -> Vec<u8> {
    let mut data = text(30_000, seed);
    data.extend(random(70_000, seed));
    data.extend_from_slice(&[0; 3000]);
    data.extend((0..4000_u32).flat_map(u32::to_le_bytes));
    data.extend_from_within(10_000..40_000);
    data.extend(random(500, seed + 1));
    data.extend(text(20_000, seed + 2));
    data
}

fn round_trip(input: &[u8], options: &EncodeOptions) -> Vec<u8> {
    let stream = compress_with(input, options);
    let output = decompress(&stream, &DecodeOptions::default()).unwrap();
    assert!(output == input, "{} bytes with {options:?}", input.len());
    stream
}

#[test]
fn every_level_round_trips() {
    let data = mixed(1);
    let mut last = data.len();
    for level in 0..=9 {
        let len = round_trip(&data, &options(level)).len();
        // A higher level may lose a little by chance.
        assert!(len < last + last / 100, "level {level}: {len} after {last}");
        last = len;
    }
    assert!(last < 97_000, "{last}");
}

#[test]
fn small_inputs_round_trip() {
    let data = text(300, 3);
    for level in [0, 3, 4, 6, 9] {
        for len in (0..24).chain([63, 64, 65, 71, 72, 73, 300]) {
            for input in [&data[..len], &vec![b'x'; len], &random(len, 4)] {
                let stream = round_trip(input, &options(level));
                assert!(stream.len() <= len + 68, "{len}: {}", stream.len());
            }
        }
    }
    let empty = compress(b"", Level::DEFAULT);
    assert_eq!(empty.len(), 32);
}

#[test]
fn sizes_around_the_limits_of_segments_round_trip() {
    let mut data = text(200_000, 5).repeat(6);
    data.extend(text(2 * SEGMENT - data.len() + 100, 6));
    for len in [SEGMENT - 1, SEGMENT, SEGMENT + 1, SEGMENT + 72] {
        round_trip(&data[..len], &options(1));
    }
    round_trip(&data, &options(0));
    round_trip(&data[..SEGMENT + 1], &options(6));
}

#[test]
fn long_runs_take_little_space() {
    for level in [0, 3, 4, 9] {
        let stream = round_trip(&vec![b'z'; 5 * SEGMENT + 7], &options(level));
        assert!(stream.len() < 1500, "{}", stream.len());
        let pattern: Vec<u8> = random(1000, 7).repeat(1500);
        let stream = round_trip(&pattern, &options(level));
        assert!(stream.len() < 2200, "{}", stream.len());
    }
}

#[test]
fn random_data_is_stored() {
    for level in [0, 5] {
        for len in [1000, 65_535, 65_536, 65_537, 300_000] {
            let stream = round_trip(&random(len, 8), &options(level));
            let limit = len + 68 + len / 60_000 * 3;
            assert!(stream.len() <= limit, "{len}: {}", stream.len());
        }
        // It does not make other data around it much larger.
        let parts = [text(50_000, 9), random(200_000, 9), text(50_000, 10)];
        let alone = parts
            .iter()
            .map(|part| compress(part, options(level).level));
        let alone: usize = alone.map(|stream| stream.len()).sum();
        let stream = round_trip(&parts.concat(), &options(level));
        assert!(stream.len() < alone + 2500, "{} {alone}", stream.len());
    }
}

#[test]
fn every_check_round_trips() {
    let data = mixed(11);
    for (check, id) in [
        (Check::None, 0),
        (Check::Crc32, 1),
        (Check::Crc64, 4),
        (Check::Sha256, 10),
    ] {
        for block_size in [None, NonZeroU64::new(50_000)] {
            let options = EncodeOptions {
                check,
                block_size,
                ..options(1)
            };
            assert_eq!(round_trip(&data, &options)[7], id);
        }
    }
}

/// The sizes of the input of the blocks of a stream whose headers have the
/// sizes, as another decoder would find them.
fn block_sizes(stream: &[u8], check: usize) -> Vec<usize> {
    let mut sizes = Vec::new();
    let mut at = 12;
    while stream[at] != 0 {
        let header = (usize::from(stream[at]) + 1) * 4;
        assert_eq!(stream[at + 1], 0xc0);
        let mut fields = stream[at + 2..].iter();
        let mut number = || {
            let mut value = 0;
            for (byte, shift) in fields.by_ref().zip((0..).step_by(7)) {
                value |= usize::from(byte & 0x7f) << shift;
                if byte & 0x80 == 0 {
                    break;
                }
            }
            value
        };
        let packed = number();
        sizes.push(number());
        at += header + packed.next_multiple_of(4) + check;
    }
    sizes
}

#[test]
fn blocks_have_the_size_that_is_asked_for() {
    let data = mixed(12);
    for size in [1000, 65_536, 153_500, data.len() - 1, data.len(), 1 << 40] {
        let input = if size < 10_000 { &data[..9500] } else { &data };
        for level in [1, 4] {
            let stream = round_trip(input, &blocks(level, size as u64));
            let sizes = block_sizes(&stream, 8);
            assert_eq!(sizes.len(), input.len().div_ceil(size));
            assert_eq!(sizes.iter().sum::<usize>(), input.len());
            assert!(sizes.iter().rev().skip(1).all(|&block| block == size));
        }
    }
    // Every block can be decoded alone, so none has data of another.
    let twice = data[..5000].repeat(2);
    let one = round_trip(&twice, &blocks(6, 10_000)).len();
    let two = round_trip(&twice, &blocks(6, 5000)).len();
    assert!(two > one + 1000, "{two} {one}");
}

#[test]
fn a_small_input_needs_a_small_dictionary() {
    let data = text(5000, 13);
    let fits = |len: usize, size| {
        let options = DecodeOptions {
            max_dictionary: Some(size),
            ..DecodeOptions::default()
        };
        decompress(&compress(&data[..len], Level::BEST), &options).is_ok()
    };
    assert!(fits(10, 4096) && fits(4096, 4096));
    assert!(!fits(4097, 4096) && fits(4097, 6144) && fits(5000, 6144));
}

/// Compresses `input` in pieces of the sizes `cuts` cycles through.
fn in_pieces(input: &[u8], cuts: &[usize], options: &EncodeOptions) -> Vec<u8> {
    let mut encoder = Encoder::with_options(*options);
    let mut stream = Vec::new();
    let mut rest = input;
    for &cut in cuts.iter().cycle() {
        let (piece, after) = rest.split_at(cut.min(rest.len()));
        encoder.write(piece, &mut stream);
        rest = after;
        if rest.is_empty() {
            break;
        }
    }
    assert_eq!(encoder.total_in(), input.len() as u64);
    encoder.finish(&mut stream);
    stream
}

#[test]
fn splits_do_not_change_the_output() {
    let small = mixed(14);
    let large = small.repeat(14);
    for (input, options) in [
        (&small[..], options(0)),
        (&small, options(6)),
        (&small, blocks(4, 70_000)),
        (&large, options(1)),
        (&large, blocks(0, 1_300_000)),
        (&small[..0], options(6)),
        (&small[..1], options(6)),
    ] {
        let stream = round_trip(input, &options);
        for cuts in [&[1, 5, 60_000][..], &[SEGMENT + 71, 1], &[SEGMENT + 72]] {
            assert!(in_pieces(input, cuts, &options) == stream, "{options:?}");
        }
    }
}

/// The dictionary reaches past the window that the encoder drops.
#[test]
fn a_long_stream_does_not_change_with_the_window() {
    let part = random(150_000, 15);
    let mut data = Vec::new();
    for k in 0..50 {
        data.extend_from_slice(&part[k * 700..]);
    }
    let options = options(0);
    let stream = round_trip(&data, &options);
    assert!(stream.len() < 400_000, "{}", stream.len());
    assert!(in_pieces(&data, &[300_000], &options) == stream);
}

#[test]
fn a_flush_makes_all_input_decodable() {
    let data = mixed(16);
    for options in [options(1), options(6), blocks(6, 40_000)] {
        let mut encoder = Encoder::with_options(options);
        let mut stream = Vec::new();
        encoder.flush(&mut stream);
        let mut start = 0;
        for end in [0, 1, 3, 100, 101, 5000, 90_000, data.len()] {
            encoder.write(&data[start..end], &mut stream);
            encoder.flush(&mut stream);
            encoder.flush(&mut stream);
            start = end;
            let mut output = vec![0; data.len() + 1];
            let mut decoder = Decoder::new();
            let progress = decoder.decompress(&stream, &mut output).unwrap();
            assert!(output[..progress.produced] == data[..end]);
        }
        encoder.finish(&mut stream);
        let mut decoder = Decoder::new();
        assert!(drive(&mut decoder, &stream, &[1000], &[7000]).unwrap() == data);
    }
}
