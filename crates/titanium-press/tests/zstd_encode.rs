//! Zstandard encoder tests: round trips at every level, split invariance,
//! flushes, several frames, the frame header and the size of the output.

#![allow(clippy::unwrap_used)]

mod common;

use std::num::NonZeroU64;

use common::text;
use titanium_press::checksum::Xxh64;
use titanium_press::deflate::{DecodeError, Status};
use titanium_press::zstd::{
    DecodeOptions, Decoder, EncodeOptions, Encoder, Level, compress, compress_with, decompress,
};

fn levels() -> impl Iterator<Item = Level> {
    let fast = [-131_072, -1000, -50, -7, -2, -1];
    fast.into_iter().chain(1..=22).filter_map(Level::new)
}

fn decode(frame: &[u8]) -> Vec<u8> {
    decompress(frame, &DecodeOptions::default()).unwrap()
}

/// Bytes that do not compress.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    let next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 32) as u8
    };
    std::iter::repeat_with(next).take(len).collect()
}

/// Text with noise and long repeats in it.
fn mixed(len: usize) -> Vec<u8> {
    let mut data = text(len / 3, 5);
    data.extend(noise(len / 9));
    data.extend_from_within(..);
    data.extend(vec![b'z'; len / 9]);
    data.extend(data[..len - data.len()].to_vec());
    data
}

/// The frame of an encoder that gets the input in parts of these lengths,
/// over and over.
fn stream(mut encoder: Encoder, input: &[u8], lens: &[usize]) -> Vec<u8> {
    let (mut out, mut at) = (Vec::new(), 0);
    for len in lens.iter().cycle() {
        let end = input.len().min(at + len);
        encoder.write(&input[at..end], &mut out);
        assert_eq!(encoder.total_in(), end as u64);
        at = end;
        if at == input.len() {
            break;
        }
    }
    encoder.finish(&mut out);
    out
}

/// The blocks of a frame of more than 64 KiB.
fn blocks(frame: &[u8]) -> &[u8] {
    // The magic number, the descriptor, the window unless the frame is a
    // single segment, and the size of the content if it is given.
    let window = usize::from(frame[4] & 0x20 == 0);
    let size = if frame[4] >> 6 == 0 { 0 } else { 4 };
    &frame[5 + window + size..]
}

#[test]
fn every_level_round_trips() {
    let inputs = [mixed(400_000), noise(150_000), vec![0; 300_000]];
    for level in levels() {
        let mut sizes = Vec::new();
        for input in &inputs {
            let frame = compress(input, level);
            assert!(decode(&frame) == *input, "{level:?}");
            sizes.push(frame.len());
        }
        let [text, noise, zeros] = sizes[..] else {
            unreachable!()
        };
        let most = match level.get() {
            1.. => 90_000,
            -7..=-1 => 130_000,
            // Only the two blocks that repeat a single byte are smaller.
            i32::MIN..-1000 => inputs[0].len() + 60,
            _ => 330_000,
        };
        assert!(text < most, "{level:?} {text}");
        // Raw blocks: 3 bytes each, and a header.
        assert_eq!(noise, inputs[1].len() + 2 * 3 + 9, "{level:?}");
        assert!(zeros < 40, "{level:?} {zeros}");
    }
}

#[test]
fn numbers_of_levels() {
    for number in [-131_072, -131_071, -1, 1, 22] {
        assert_eq!(Level::new(number).map(Level::get), Some(number));
    }
    for number in [i32::MIN, -131_073, 0, 23, i32::MAX] {
        assert_eq!(Level::new(number), None);
    }
    assert_eq!(Level::MIN.get(), -131_072);
    assert!(Level::MIN < Level::FASTEST && Level::FASTEST < Level::DEFAULT);
    assert_eq!(Level::BEST.get(), 22);
}

#[test]
fn lower_levels_make_larger_frames() {
    let input = text(1_000_000, 5);
    let sizes = [-100, -30, -10, -5, -3, -1, 1]
        .map(|level| compress(&input, Level::new(level).unwrap()).len());
    assert!(sizes.is_sorted_by(|a, b| a > b), "{sizes:?}");
}

#[test]
fn higher_levels_make_smaller_frames() {
    let mut input = text(300_000, 5);
    input.extend(noise(100_000));
    input.extend(text(700_000, 6));
    let sizes = [3, 9, 12, 13, 15].map(|level| compress(&input, Level::new(level).unwrap()).len());
    assert!(sizes.is_sorted_by(|a, b| a > b), "{sizes:?}");
    // The parse for the fewest bits makes the difference.
    assert!(sizes[3] < sizes[2] - sizes[2] / 100, "{sizes:?}");
}

#[test]
fn short_inputs() {
    let data = mixed(3_000);
    for level in [-300, -4, -1, 1, 3, 5, 8, 11, 12, 13, 15, 16, 19, 22]
        .map(|level| Level::new(level).unwrap())
    {
        for len in (0..70).chain([100, 255, 256, 257, 1000, 3000]) {
            for input in [&data[..len], &data[data.len() - len..], &[7; 3000][..len]] {
                let frame = compress(input, level);
                assert!(decode(&frame) == input, "{level:?} {len}");
                assert!(frame.len() <= input.len() + 3 + 9);
                // One block, so the stream knows the size as well.
                assert!(stream(Encoder::new(level), input, &[7, 90]) == frame);
            }
        }
    }
}

#[test]
fn splits_do_not_change_the_output() {
    let input = mixed(600_000);
    for level in [-3, 1, 4, 6, 14, 16, 20].map(|level| Level::new(level).unwrap()) {
        let whole = stream(Encoder::new(level), &input, &[input.len()]);
        assert!(decode(&whole) == input);
        if level.get() <= 9 {
            // The same blocks as in one call, after another header. At the
            // levels above, a call makes smaller tables for this input.
            assert!(blocks(&compress(&input, level)) == blocks(&whole));
        }
        for lens in [
            &[1, 5_000][..],
            &[131_072],
            &[131_073, 131_071],
            &[0, 300_000],
        ] {
            assert!(stream(Encoder::new(level), &input, lens) == whole);
        }
    }
}

#[test]
fn segments_go_on_with_their_history() {
    // More than two segments of 2 MiB, with a period of 700,000 bytes.
    let unit = mixed(700_000);
    let input = unit.repeat(7);
    let level = Level::new(6).unwrap();
    let frame = compress(&input, level);
    assert!(decode(&frame) == input);
    // The repeats cost next to nothing, at the start of a segment too.
    assert!(frame.len() < compress(&unit, level).len() + 1000);
    let lens = [100_000, 1, 1_000_000];
    assert!(blocks(&stream(Encoder::new(level), &input, &lens)) == blocks(&frame));
}

#[test]
fn a_flush_gives_all_input_so_far() {
    let input = mixed(300_000);
    for level in [3, 15, 17, 22] {
        flushes(&input, Level::new(level).unwrap());
    }
}

fn flushes(input: &[u8], level: Level) {
    let mut encoder = Encoder::new(level);
    let (mut frame, mut at) = (Vec::new(), 0);
    encoder.flush(&mut frame);
    assert!(frame.is_empty());
    for len in [1, 2, 7, 10_000, 131_072, 40_000, 5] {
        encoder.write(&input[at..at + len], &mut frame);
        at += len;
        encoder.flush(&mut frame);
        let flushed = frame.len();
        encoder.flush(&mut frame);
        assert_eq!(frame.len(), flushed);
        let mut decoder = Decoder::new();
        let mut output = vec![0; input.len()];
        let progress = decoder.decompress(&frame, &mut output).unwrap();
        assert_eq!(progress.status, Status::NeedsInput);
        assert!(output[..progress.produced] == input[..at]);
    }
    encoder.finish(&mut frame);
    assert!(decode(&frame) == input[..at]);
}

#[test]
fn short_messages_with_a_flush_each() {
    let input = text(200_000, 9);
    let size = |level: i32| {
        let mut encoder = Encoder::new(Level::new(level).unwrap());
        let mut frame = Vec::new();
        for message in input.chunks(300) {
            encoder.write(message, &mut frame);
            encoder.flush(&mut frame);
        }
        encoder.finish(&mut frame);
        assert!(decode(&frame) == input);
        frame.len()
    };
    // A message says little about the prices of the next one.
    let sizes = [12, 13, 16, 19].map(size);
    assert!(sizes.is_sorted_by(|a, b| a > b), "{sizes:?}");
}

/// The options for frames of `size` bytes.
fn frames_of(size: usize, level: Level) -> EncodeOptions {
    EncodeOptions {
        frame_size: NonZeroU64::new(size as u64),
        ..level.into()
    }
}

/// The content of each frame.
fn contents(mut frames: &[u8]) -> Vec<Vec<u8>> {
    let options = DecodeOptions {
        multi_frame: false,
        ..DecodeOptions::default()
    };
    let mut contents = Vec::new();
    let mut output = vec![0; 1 << 20];
    while !frames.is_empty() {
        let mut decoder = Decoder::with_options(options);
        let progress = decoder.decompress(frames, &mut output).unwrap();
        assert_eq!(progress.status, Status::Done);
        frames = &frames[progress.consumed..];
        contents.push(output[..progress.produced].to_vec());
    }
    contents
}

#[test]
fn every_frame_is_that_of_its_part() {
    let input = mixed(700_000);
    for (level, size) in [
        (1, 5_000),
        (2, 131_072),
        (3, 131_073),
        (4, 200_000),
        // The last frame is as long as the others.
        (1, 350_000),
        (2, 700_000),
        (3, 1 << 27),
    ] {
        let level = Level::new(level).unwrap();
        let options = frames_of(size, level);
        let frames = compress_with(&input, &options);
        let parts = input.chunks(size).map(|part| compress(part, level));
        assert!(frames == parts.collect::<Vec<_>>().concat(), "{options:?}");
        assert!(decode(&frames) == input);
        // The stream holds a frame back, and so knows its size as well.
        let builder = Encoder::builder().frame_size(options.frame_size);
        for lens in [&[1, 5_000][..], &[131_072], &[700_000], &[0, 199_999, 2]] {
            let output = stream(builder.build(level), &input, lens);
            assert!(output == frames, "{options:?} {lens:?}");
        }
    }
    // The settings depend on the size of a frame. The stream does not know
    // that of the last one in time, unless it is a single block.
    for level in levels() {
        let frames = compress_with(&input[..104_000], &frames_of(50_000, level));
        let parts = input[..104_000].chunks(50_000);
        let parts = parts.map(|part| compress(part, level)).collect::<Vec<_>>();
        assert!(frames == parts.concat(), "{level:?}");
        let builder = Encoder::builder().frame_size(NonZeroU64::new(50_000));
        let output = stream(builder.build(level), &input[..104_000], &[70_000]);
        assert!(output == frames, "{level:?}");
    }
    let options = frames_of(300_000, Level::BEST);
    let builder = Encoder::builder().frame_size(options.frame_size);
    let output = stream(builder.build(Level::BEST), &input, &[70_000]);
    assert!(contents(&output).iter().eq(input.chunks(300_000)));
    assert!(output.starts_with(&compress_with(&input[..600_000], &options)));
}

#[test]
fn frames_of_several_segments() {
    let input = mixed(5_000_000);
    let options = frames_of(2_300_000, Level::FASTEST);
    let frames = compress_with(&input, &options);
    assert!(decode(&frames) == input);
    let builder = Encoder::builder().frame_size(options.frame_size);
    let output = stream(builder.build(Level::FASTEST), &input, &[1_000_000]);
    assert!(output == frames);
}

#[test]
fn unfinished_output_is_truncated() {
    let input = mixed(500_000);
    let builder = Encoder::builder().frame_size(NonZeroU64::new(100_000));
    let mut encoder = builder.build(Level::FASTEST);
    let mut frames = Vec::new();
    for (i, part) in input.chunks(50_000).enumerate() {
        encoder.write(part, &mut frames);
        // Also after some flushes, but not at the end of a frame.
        if i % 4 == 0 {
            encoder.flush(&mut frames);
        }
        let result = decompress(&frames, &DecodeOptions::default());
        assert_eq!(result, Err(DecodeError::Truncated), "{i}");
    }
    encoder.finish(&mut frames);
    assert!(decode(&frames) == input);
}

#[test]
fn output_that_does_not_wait() {
    let input = vec![0; 131_073];
    for (size, waits) in [(None, false), (Some(1 << 27), true), (Some(1 << 28), false)] {
        let size = size.and_then(NonZeroU64::new);
        let mut encoder = Encoder::builder().frame_size(size).build(Level::FASTEST);
        let mut frame = Vec::new();
        encoder.write(&input, &mut frame);
        assert_eq!(frame.is_empty(), waits, "{size:?}");
        encoder.finish(&mut frame);
        assert!(decode(&frame) == input);
        // The size of the content is the longer field.
        assert_eq!(frame[4] >> 6, if waits { 2 } else { 0 });
    }
}

#[test]
fn small_frames() {
    let level = Level::DEFAULT;
    let builder = Encoder::builder().frame_size(NonZeroU64::new(3));
    for len in 0..10 {
        let input = &b"abcabcabcabc"[..len];
        let frames = compress_with(input, &frames_of(3, level));
        // An empty input has one frame, and any other none that is empty.
        assert_eq!(contents(&frames).len(), len.div_ceil(3).max(1));
        assert_eq!(decode(&frames), input);
        assert_eq!(stream(builder.build(level), input, &[2, 1, 4]), frames);
    }
}

#[test]
fn a_flush_does_not_end_a_frame() {
    let input = mixed(500_000);
    let size = 150_000;
    let builder = Encoder::builder().frame_size(NonZeroU64::new(size as u64));
    let mut encoder = builder.checksum(true).build(Level::DEFAULT);
    let (mut frames, mut at) = (Vec::new(), 0);
    // One of the flushes comes right at the end of a frame.
    for len in [1, 10_000, 139_999, 140_000, 5, 131_072] {
        encoder.write(&input[at..at + len], &mut frames);
        at += len;
        encoder.flush(&mut frames);
        let flushed = frames.len();
        encoder.flush(&mut frames);
        assert_eq!(frames.len(), flushed);
        let mut output = vec![0; input.len()];
        let progress = Decoder::new().decompress(&frames, &mut output).unwrap();
        assert!(output[..progress.produced] == input[..at], "{at}");
        // All of the frame is there if it is done.
        assert_eq!(progress.status == Status::Done, at % size == 0);
    }
    encoder.write(&input[at..], &mut frames);
    encoder.finish(&mut frames);
    assert!(contents(&frames).iter().eq(input.chunks(size)));
}

#[test]
fn checksums() {
    let builder = Encoder::builder().checksum(true);
    for input in [Vec::new(), mixed(200_000)] {
        let frame = stream(builder.build(Level::DEFAULT), &input, &[1_000]);
        assert!(decode(&frame) == input);
        let plain = stream(Encoder::new(Level::DEFAULT), &input, &[1_000]);
        assert_eq!(frame.len(), plain.len() + 4);
        let sum = Xxh64::checksum(&input) as u32;
        assert_eq!(frame[plain.len()..], sum.to_le_bytes());
        assert_eq!(frame[4], plain[4] | 4);
    }
    // One for each frame.
    let input = mixed(200_000);
    let builder = builder.frame_size(NonZeroU64::new(60_000));
    let frames = stream(builder.build(Level::DEFAULT), &input, &[1_000]);
    assert!(decode(&frames) == input);
    let options = frames_of(60_000, Level::DEFAULT);
    assert_eq!(frames.len(), compress_with(&input, &options).len() + 4 * 4);
}

#[test]
fn frame_headers() {
    let level = Level::FASTEST;
    // A single segment of up to 512 KiB, then a window of that size.
    for (len, header) in [
        (0, &[0x20, 0][..]),
        (255, &[0x20, 255]),
        (256, &[0x60, 0, 0]),
        (1 << 19, &[0xA0, 0, 0, 8, 0]),
        ((1 << 19) + 1, &[0x80, 9 << 3, 1, 0, 8, 0]),
    ] {
        let frame = compress(&vec![0; len], level);
        assert_eq!(frame[..4], [0x28, 0xB5, 0x2F, 0xFD]);
        assert_eq!(frame[4..4 + header.len()], *header, "{len}");
    }
    let frame = stream(Encoder::new(level), &vec![0; 131_073], &[1 << 20]);
    assert_eq!(frame[4..6], [0, 9 << 3]);
}
