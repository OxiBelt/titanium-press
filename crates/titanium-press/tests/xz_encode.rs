//! xz encoder tests: round trips through the decoder of this crate with
//! all options, sizes around the limits of segments and chunks, split
//! invariance, flushes, and what the blocks look like.

#![allow(clippy::unwrap_used)]

mod common;

use std::num::{NonZeroU16, NonZeroU64};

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

fn budget(level: u8, budget: u16) -> EncodeOptions {
    EncodeOptions {
        block_budget: NonZeroU16::new(budget),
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
        let stream = round_trip(&vec![b'z'; 3 * SEGMENT + 7], &options(level));
        assert!(stream.len() < 1500, "{}", stream.len());
        let pattern: Vec<u8> = random(1000, 7).repeat(1100);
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

/// Where matches overlap all the time, the parser looks far ahead before it
/// goes on. Data that is stored still has to fit into a chunk.
#[test]
fn a_long_step_fits_into_a_stored_chunk() {
    let last = random(600, 18);
    // All four bytes at an even place of `last` have been there before.
    let pieces = [&last[..], &last[2..598]].map(|part| part.chunks(4).rev().flatten());
    let mut data = random(60_000, 19);
    data.extend(pieces.into_iter().flatten());
    data.extend(random(65_100 - data.len(), 20));
    data.extend(last);
    data.extend(random(1000, 21));
    for level in [4, 6] {
        round_trip(&data, &options(level));
    }
}

/// Stored data makes the decoder forget the latest distances, so what is
/// after it cannot use them.
#[test]
fn no_distance_outlives_stored_data() {
    let table = |seed: u64| {
        let (names, values) = (random(9, seed), random(9000, seed + 1));
        let rows = values.chunks(3).flat_map(|value| [&names, value].concat());
        rows.collect::<Vec<u8>>()
    };
    let mut data = table(22);
    // Noise without matches, which would take the place of the latest
    // distances.
    let mut pairs = vec![0; 1 << 16];
    let mut strings = vec![false; 1 << 24];
    for byte in random(140_000, 24) {
        let at = data.len();
        let pair = usize::from(data[at - 1]) << 8 | usize::from(byte);
        let string = usize::from(data[at - 2]) << 16 | pair;
        if pairs[pair] + 3000 < at && !strings[string] {
            (pairs[pair], strings[string]) = (at, true);
            data.push(byte);
        }
    }
    data.extend(table(25));
    for level in [0, 3, 4, 6] {
        let stream = round_trip(&data, &options(level));
        assert!(stream.len() < 165_000, "{}", stream.len());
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
    for size in [1000, 65_536, 153_500, data.len() - 1, data.len(), 1 << 30] {
        let input = if size < 10_000 { &data[..9500] } else { &data };
        for level in [1, 4] {
            let stream = round_trip(input, &blocks(level, size as u64));
            let sizes = block_sizes(&stream, 8);
            assert_eq!(sizes.len(), input.len().div_ceil(size));
            assert_eq!(sizes.iter().sum::<usize>(), input.len());
            assert!(sizes.iter().rev().skip(1).all(|&block| block == size));
            #[cfg(feature = "std")]
            for threads in [2, 3, 8] {
                let threads = std::num::NonZeroUsize::new(threads).unwrap();
                let options = DecodeOptions::default();
                let output = titanium_press::xz::decompress_parallel(&stream, &options, threads);
                assert!(output.as_deref() == Ok(input), "{size} on {threads}");
            }
        }
    }
    // Every block can be decoded alone, so none has data of another.
    let twice = data[..5000].repeat(2);
    let one = round_trip(&twice, &blocks(6, 10_000)).len();
    let two = round_trip(&twice, &blocks(6, 5000)).len();
    assert!(two > one + 1000, "{two} {one}");
}

/// Without a size in the options, a block ends where that costs little.
#[test]
fn a_long_input_gets_several_blocks() {
    let block = 24 << 20;
    let mut data = vec![0; block + 3 * SEGMENT / 2];
    let part = random(10_000, 18);
    for at in [block - 20_000, block - 5000, block + 20_000] {
        data[at..at + part.len()].copy_from_slice(&part);
    }
    let options = options(0);
    let stream = round_trip(&data, &options);
    let (index, footer) = stream.split_at(stream.len() - 12);
    let size = u32::from_le_bytes(footer[4..8].try_into().unwrap());
    let index = &index[index.len() - (size as usize + 1) * 4..];
    // Its second byte is the number of blocks.
    assert_eq!(index[..2], [0, 2]);
    // Each block has the part once.
    assert!((20_000..29_000).contains(&stream.len()), "{}", stream.len());
    assert!(in_pieces(&data, &[5_000_000], &options) == stream);
    #[cfg(feature = "std")]
    {
        let threads = std::num::NonZeroUsize::new(3).unwrap();
        let output = titanium_press::xz::compress_parallel(&data, Level::FASTEST, threads);
        assert!(output == stream);
    }
}

/// Data that repeats an eighth of a MiB, so that a cut inside it costs that.
fn repeating(units: usize, seed: u64) -> Vec<u8> {
    random(SEGMENT / 8, seed).repeat(8 * units)
}

#[test]
fn a_budget_puts_new_blocks_where_the_data_changes() {
    let parts = [repeating(3, 30), repeating(1, 31), repeating(2, 32)];
    let mut data = parts.concat();
    data.extend(&parts[2][..5000]);
    for level in [0, 4] {
        let plain = round_trip(&data, &options(level));
        let options = EncodeOptions {
            check: Check::Sha256,
            ..budget(level, 200)
        };
        let stream = round_trip(&data, &options);
        let lens = [3 * SEGMENT, SEGMENT, 2 * SEGMENT + 5000];
        assert_eq!(block_sizes(&stream, 32), lens);
        assert!(stream.len() < plain.len() + plain.len() / 100);
        #[cfg(feature = "std")]
        for threads in [2, 5, 16] {
            use titanium_press::xz::{compress_parallel_with, decompress_parallel};
            let threads = std::num::NonZeroUsize::new(threads).unwrap();
            let output = compress_parallel_with(&data, &options, threads);
            assert!(output == stream, "level {level} on {threads}");
            let output = decompress_parallel(&stream, &DecodeOptions::default(), threads);
            assert!(output.as_deref() == Ok(&data), "level {level} on {threads}");
        }
    }
}

/// Where nothing can be cut for it, a budget changes nothing. Nor does it if
/// the options give a size, or if the encoder does not have all the data.
#[test]
fn a_budget_may_change_nothing() {
    let data = [repeating(2, 33), random(1000, 34)].concat();
    let plain = compress(&data, Level::FASTEST);
    for len in [0, 1, SEGMENT, data.len()] {
        let stream = round_trip(&data[..len], &budget(0, 50));
        assert!(stream == compress(&data[..len], Level::FASTEST), "{len}");
    }
    let blocks = blocks(0, 1_500_000);
    let both = EncodeOptions {
        block_budget: NonZeroU16::new(50),
        ..blocks
    };
    assert!(compress_with(&data, &both) == compress_with(&data, &blocks));
    let budget = budget(0, u16::MAX);
    assert!(compress_with(&data, &budget) != plain);
    assert!(in_pieces(&data, &[700_000], &budget) == plain);
}

/// A long input gets several blocks even if the budget is too small for
/// them, but where they cost the least.
#[test]
fn a_budget_makes_no_block_longer() {
    let part = |len: usize, seed| {
        let mut data = vec![0; len];
        let part = random(20_000, seed);
        for place in data.chunks_mut(200_000) {
            let len = place.len().min(part.len());
            place[..len].copy_from_slice(&part[..len]);
        }
        data
    };
    let lens = [9 << 20, 19 << 20];
    let data = [part(lens[0], 35), part(lens[1], 36)].concat();
    let stream = round_trip(&data, &budget(0, 1));
    assert_eq!(block_sizes(&stream, 8), lens);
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
    // With matches where a segment or a block ends.
    let text = text(SEGMENT + 60_000, 26);
    for (input, options) in [
        (&small[..], options(0)),
        (&small, options(6)),
        (&small, blocks(4, 70_000)),
        (&large, options(1)),
        (&large, blocks(0, 1_300_000)),
        (&small[..0], options(6)),
        (&small[..1], options(6)),
        (&text[..SEGMENT], options(2)),
        (&text[..30_000], blocks(1, 7001)),
        (&text[..30_000], blocks(4, 7001)),
        (&text, blocks(4, 50_001)),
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

/// Every way that the threads can share the work, with every number of
/// threads up to 8.
#[cfg(feature = "std")]
#[test]
fn threads_do_not_change_the_output() {
    use std::num::NonZeroUsize;
    use titanium_press::xz::{compress_parallel, compress_parallel_with};

    let part = mixed(17);
    let large = part.repeat(2 * SEGMENT / part.len() + 1);
    let sha = EncodeOptions {
        check: Check::Sha256,
        ..blocks(0, 1_200_000)
    };
    let cases = [
        (options(0), 1..=8, large.len()),
        (options(3), 2..=2, SEGMENT + 5000),
        (options(5), 3..=4, SEGMENT + (1 << 17)),
        (blocks(4, 1_200_000), 5..=5, 1_300_000),
        (blocks(1, 300_000), 2..=3, large.len()),
        (sha, 6..=7, large.len()),
        (options(6), 8..=8, SEGMENT),
        (options(6), 8..=8, 0),
    ];
    for (options, threads, len) in cases {
        let input = &large[..len];
        let stream = round_trip(input, &options);
        for threads in threads {
            let threads = NonZeroUsize::new(threads).unwrap();
            let output = compress_parallel_with(input, &options, threads);
            assert!(output == stream, "{options:?} {threads}");
        }
    }
    let threads = NonZeroUsize::new(2).unwrap();
    let output = compress_parallel(&large, Level::FASTEST, threads);
    assert!(output == compress(&large, Level::FASTEST));
}

/// A string that is not there in full is not compared with others yet.
#[test]
fn a_flush_may_cut_a_repeat() {
    for same in [20, 52] {
        // Five places with the same bytes and then two runs, which decide
        // how the places are sorted.
        let runs = [*b"bm", *b"aa", *b"ca", *b"cz", *b"cm"];
        let (noise, repeat) = (random(700, 27), random(same, 28));
        let (mut data, mut cut) = (Vec::new(), 0);
        for (k, (run, noise)) in runs.iter().zip(noise.chunks(100)).enumerate() {
            data.extend([noise, &repeat].concat());
            if k == 2 {
                cut = data.len();
            }
            data.resize(data.len() + (64 - same) * 2 / 3, run[0]);
            data.resize(data.len() + 24, run[1]);
        }
        data.extend(&noise[500..]);
        for level in [4, 6] {
            flushed(&data, cut, &options(level));
        }
    }
}

/// The window moves on by any number of bytes after a flush.
#[test]
fn a_flush_may_be_anywhere() {
    flushed(&text(330_000, 29), 100_001, &options(0));
}

/// Checks a stream with a flush after every `piece` bytes.
fn flushed(data: &[u8], piece: usize, options: &EncodeOptions) {
    let mut encoder = Encoder::with_options(*options);
    let mut stream = Vec::new();
    for piece in data.chunks(piece) {
        encoder.write(piece, &mut stream);
        encoder.flush(&mut stream);
    }
    encoder.finish(&mut stream);
    let output = decompress(&stream, &DecodeOptions::default()).unwrap();
    assert!(output == data, "{options:?} {piece}");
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
