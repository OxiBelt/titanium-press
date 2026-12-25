//! Zstandard decoding on several threads: the output or the error is that
//! of one thread.

#![cfg(feature = "std")]
#![allow(clippy::unwrap_used)]

mod common;

use std::num::{NonZeroU64, NonZeroUsize};

use common::text;
use titanium_press::deflate::DecodeError;
use titanium_press::zstd::{
    DecodeOptions, EncodeOptions, Encoder, FormatError, Level, compress, compress_with, decompress,
    decompress_parallel,
};

/// Decodes `frame` on one thread, and checks that several give the same.
fn decode(frame: &[u8], options: &DecodeOptions) -> Result<Vec<u8>, DecodeError> {
    let one = decompress(frame, options);
    for threads in [1, 2, 3, 8] {
        let threads = NonZeroUsize::new(threads).unwrap();
        let several = decompress_parallel(frame, options, threads);
        let len = |result: &Result<Vec<u8>, _>| result.as_ref().map(Vec::len).map_err(Clone::clone);
        assert!(
            several == one,
            "{threads}: {:?} {:?}",
            len(&several),
            len(&one)
        );
    }
    one
}

/// Text with other kinds of data in it: copies from far back, single bytes
/// repeated, and bytes that do not compress.
fn mixed(len: usize) -> Vec<u8> {
    let mut data = text(len / 4, 7);
    let mut state = 1_u32;
    let noise = std::iter::repeat_with(|| {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (state >> 23) as u8
    });
    data.extend(noise.take(len / 8));
    data.extend(text(len / 4, 8));
    data.extend_from_within(len / 9..len / 4);
    data.extend(std::iter::repeat_n(b'-', len / 16));
    data.extend(data[..len - data.len()].to_vec());
    data
}

/// A frame from an encoder with a checksum that is flushed after every
/// `size` bytes. It does not have the size of the content.
fn flushed(data: &[u8], level: Level, size: usize) -> Vec<u8> {
    let mut encoder = Encoder::builder().checksum(true).build(level);
    let mut frame = Vec::new();
    for part in data.chunks(size) {
        encoder.write(part, &mut frame);
        encoder.flush(&mut frame);
    }
    encoder.finish(&mut frame);
    frame
}

#[test]
fn frames_of_all_sizes() {
    let options = DecodeOptions::default();
    let data = mixed(3_300_000);
    // Enough for one thread, exactly for two, and for more.
    for len in [0, 1, 300_000, 1 << 19, (1 << 19) + 1, 2_100_000] {
        let frame = compress(&data[..len], Level::DEFAULT);
        assert!(decode(&frame, &options).unwrap() == data[..len], "{len}");
    }
    for level in [-20, -1, 1, 6, 9] {
        let frame = compress(&data, Level::new(level).unwrap());
        assert!(decode(&frame, &options).unwrap() == data, "{level}");
    }
}

#[test]
fn small_blocks_and_several_frames() {
    let options = DecodeOptions::default();
    let data = mixed(1_700_000);
    let mut frames = flushed(&data, Level::DEFAULT, 900);
    frames.extend(flushed(&data, Level::FASTEST, 70_000));
    // A skippable frame, and one that takes one thread.
    frames.extend(b"\x50\x2A\x4D\x18\x03\0\0\0abc");
    frames.extend(compress(b"the end", Level::DEFAULT));
    let expected = [&data[..], &data, b"the end"].concat();
    assert!(decode(&frames, &options).unwrap() == expected);
}

/// Frames of `size` bytes, each with its size and a checksum.
fn frames(data: &[u8], size: u64) -> Vec<u8> {
    let builder = Encoder::builder().frame_size(NonZeroU64::new(size));
    let mut encoder = builder.checksum(true).build(Level::DEFAULT);
    let mut frames = Vec::new();
    encoder.write(data, &mut frames);
    encoder.finish(&mut frames);
    frames
}

#[test]
fn frames_that_stand_alone() {
    let options = DecodeOptions::default();
    let data = mixed(3_600_000);
    // Many for each thread, some, and fewer than there are threads.
    for size in [30_000, 262_144, 600_000, 900_000, 2_500_000] {
        assert!(decode(&frames(&data, size), &options).unwrap() == data);
        let encode = EncodeOptions {
            frame_size: NonZeroU64::new(size),
            ..Level::FASTEST.into()
        };
        let frames = compress_with(&data, &encode);
        assert!(decode(&frames, &options).unwrap() == data, "{size}");
    }
}

#[test]
fn frames_of_all_kinds() {
    let options = DecodeOptions::default();
    let data = mixed(1_000_000);
    let known = frames(&data, 300_000);
    // Some that do not say how long they are, of any length, are in between.
    let skippable = b"\x50\x2A\x4D\x18\x03\0\0\0abc";
    let small = flushed(&data[..1000], Level::FASTEST, 90);
    let large = flushed(&data, Level::FASTEST, 200_000);
    let empty = compress(b"", Level::DEFAULT);
    let parts = [
        (&empty[..], 0),
        (&known, data.len()),
        (skippable, 0),
        (&small, 1000),
        (&known, data.len()),
        (&empty, 0),
        (&large, data.len()),
        (&known, data.len()),
        (skippable, 0),
        (&empty, 0),
    ];
    let mut input = Vec::new();
    let mut expected = Vec::new();
    for (frames, len) in parts {
        input.extend(frames);
        expected.extend(&data[..len]);
        assert!(decode(&input, &options).unwrap() == expected);
    }
    let first = DecodeOptions {
        multi_frame: false,
        ..options
    };
    assert_eq!(decode(&input, &first), Err(DecodeError::TrailingData));
}

#[test]
fn errors_and_limits_with_several_frames() {
    let options = DecodeOptions::default();
    let data = mixed(1_600_000);
    let mut input = frames(&data, 270_000);
    let len = input.len();
    for step in 1..20 {
        let at = len * step / 20 + step;
        for bits in [1, 0x80] {
            input[at] ^= bits;
            assert!(decode(&input, &options).is_err(), "{at} {bits}");
            input[at] ^= bits;
        }
        // Not at the end of a frame.
        assert_eq!(decode(&input[..at], &options), Err(DecodeError::Truncated));
    }
    let size = data.len() as u64;
    for limit in [0, 269_999, 270_000, 600_000, 1_350_000, size - 1, size] {
        let options = DecodeOptions {
            max_output: Some(limit),
            ..options
        };
        let result = decode(&input, &options);
        if limit == size {
            assert!(result.unwrap() == data);
        } else {
            assert_eq!(result, Err(DecodeError::OutputLimit));
        }
    }
    // It also counts what comes before the frames that go together.
    let more = [&flushed(&data[..1000], Level::FASTEST, 300), &input[..]].concat();
    for limit in [size + 999, size + 1000] {
        let options = DecodeOptions {
            max_output: Some(limit),
            ..options
        };
        let expected = if limit < size + 1000 {
            Err(DecodeError::OutputLimit)
        } else {
            Ok(limit as usize)
        };
        assert_eq!(decode(&more, &options).map(|output| output.len()), expected);
    }
    // The window of the last frame is too large. It is a single segment, so
    // that is the size of its content.
    let window = DecodeOptions {
        max_window: 300_000,
        ..options
    };
    input.extend(compress(&data[..300_001], Level::DEFAULT));
    let error = FormatError::WindowTooLarge;
    assert_eq!(decode(&input, &window), Err(DecodeError::Zstd(error)));
    // Not a frame, and a skippable one that is as long as it can be.
    for (rest, error) in [
        (&b"no frame"[..], DecodeError::TrailingData),
        (b"\x50\x2A\x4D\x18\xFF\xFF\xFF\xFF", DecodeError::Truncated),
    ] {
        input.truncate(len);
        input.extend(rest);
        assert_eq!(decode(&input, &options), Err(error));
    }
}

#[test]
fn the_limit_comes_before_a_wrong_size() {
    // The frame has more than the 1,000,000 bytes that it tells of.
    let mut frame = compress(&mixed(1_800_000), Level::FASTEST);
    frame[6..10].copy_from_slice(&1_000_000_u32.to_le_bytes());
    for (limit, error) in [
        (900_000, DecodeError::OutputLimit),
        (1_000_000, DecodeError::Zstd(FormatError::ContentSize)),
    ] {
        let options = DecodeOptions {
            max_output: Some(limit),
            ..DecodeOptions::default()
        };
        assert_eq!(decode(&frame, &options), Err(error));
    }
}

#[test]
fn a_match_from_before_the_window() {
    let data = mixed(1_000_000);
    let mut frame = flushed(&data, Level::FASTEST, data.len());
    // 512 KiB, and then 128 KiB, which is less than some matches need.
    assert_eq!(frame[5], 9 << 3);
    frame[5] = 7 << 3;
    let result = decode(&frame, &DecodeOptions::default());
    assert_eq!(result, Err(DecodeError::DistanceTooFarBack));
}

#[test]
fn many_frames_for_more_output_than_there_is_room() {
    // There is room for 64 MiB at first. These are 100 frames of 1 MiB.
    let zeros = compress(&vec![0; 1 << 20], Level::FASTEST);
    let options = DecodeOptions::default();
    let output = decode(&zeros.repeat(100), &options).unwrap();
    assert_eq!(output.len(), 100 << 20);
    assert!(output.iter().all(|byte| *byte == 0));
}

#[test]
fn output_that_grows() {
    // Without the size of the content, there is room for 64 MiB at first.
    // This is a block of zeros, and blocks of one byte repeated: 96 MiB.
    let mut frame = b"\x28\xB5\x2F\xFD\x00\x70\x00\x00\x10".to_vec();
    frame.resize(9 + (128 << 10), 0);
    let blocks = 767_u32;
    for block in 1..=blocks {
        let header = u32::from(block == blocks) | 1 << 1 | (128 << 10) << 3;
        frame.extend(&header.to_le_bytes()[..3]);
        frame.push(block as u8);
    }
    let output = decode(&frame, &DecodeOptions::default()).unwrap();
    assert_eq!(output.len(), 96 << 20);
    for (block, bytes) in (0_u32..).zip(output.chunks(128 << 10)) {
        assert!(bytes.iter().all(|byte| *byte == block as u8), "{block}");
    }
}

#[test]
fn an_error_before_the_output_grows() {
    // Blocks of one literal and a match of 131,071 bytes, which goes on with
    // that literal, or comes from too far back.
    let long = b"\x54\0\0\x08\x07\x01\x54\x01\x00\x34\xFC\xFF\x01";
    let far = b"\x6C\0\0\x08\x07\x01\x54\x01\x1B\x34\xFC\xFF\0\0\0\x08";
    let mut frame = b"\x28\xB5\x2F\xFD\x04\x70".to_vec();
    frame.extend(long.repeat(100));
    frame.extend(far);
    // This ends the work of a thread. The next one has 128 MiB for the
    // output, which is more than there is room for.
    frame.extend(b"\x02\x00\x10\x07");
    frame.extend(long.repeat(1023));
    frame.extend(b"\x03\x00\x10\x07\0\0\0\0");
    let error = decode(&frame, &DecodeOptions::default());
    assert_eq!(error, Err(DecodeError::DistanceTooFarBack));
}

#[test]
fn errors_and_limits() {
    let options = DecodeOptions::default();
    let data = mixed(2_500_000);
    let mut frame = flushed(&data, Level::DEFAULT, 100_000);
    let len = frame.len();
    // The checksum, and damage and ends at many places.
    let error = {
        frame[len - 1] ^= 1;
        let error = decode(&frame, &options);
        frame[len - 1] ^= 1;
        error
    };
    assert!(matches!(error, Err(DecodeError::ChecksumMismatch { .. })));
    for step in 1..24 {
        let at = len * step / 24 + step;
        for bits in [1, 0x80] {
            frame[at] ^= bits;
            assert!(decode(&frame, &options).is_err(), "{at} {bits}");
            frame[at] ^= bits;
        }
        assert_eq!(decode(&frame[..at], &options), Err(DecodeError::Truncated));
    }
    // Limits of the output.
    let size = data.len() as u64;
    for limit in [0, 1, 700_000, size - 1, size] {
        let options = DecodeOptions {
            max_output: Some(limit),
            ..options
        };
        let result = decode(&frame, &options);
        if limit == size {
            assert!(result.unwrap() == data);
        } else {
            assert_eq!(result, Err(DecodeError::OutputLimit));
        }
    }
    // The size of the content in the header, 4 bytes from the sixth on.
    let mut frame = compress(&data, Level::DEFAULT);
    assert_eq!(frame[4] >> 6, 2, "a size of 4 bytes");
    frame[6] ^= 1;
    let error = decode(&frame, &options);
    assert_eq!(error, Err(DecodeError::Zstd(FormatError::ContentSize)));
    // Data after the frame.
    let mut frame = compress(&data, Level::DEFAULT);
    frame.push(0);
    assert!(decode(&frame, &options).is_err());
}
