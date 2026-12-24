//! Zstandard encoder tests: round trips at every level, split invariance,
//! flushes, the frame header and the size of the output.

#![allow(clippy::unwrap_used)]

mod common;

use common::text;
use titanium_press::checksum::Xxh64;
use titanium_press::deflate::Status;
use titanium_press::zstd::{DecodeOptions, Decoder, Encoder, Level, compress, decompress};

fn levels() -> impl Iterator<Item = Level> {
    (1..=12).filter_map(Level::new)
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
        assert!(text < 90_000, "{level:?} {text}");
        // Raw blocks: 3 bytes each, and a header.
        assert_eq!(noise, inputs[1].len() + 2 * 3 + 9, "{level:?}");
        assert!(zeros < 40, "{level:?} {zeros}");
    }
}

#[test]
fn short_inputs() {
    let data = mixed(3_000);
    for level in [1, 3, 5, 8, 11, 12].map(|level| Level::new(level).unwrap()) {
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
    for level in [1, 4, 6].map(|level| Level::new(level).unwrap()) {
        let whole = stream(Encoder::new(level), &input, &[input.len()]);
        assert!(decode(&whole) == input);
        // The same blocks as in one call, after another header.
        assert!(blocks(&compress(&input, level)) == blocks(&whole));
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
    let mut encoder = Encoder::new(Level::DEFAULT);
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
