//! `zstd_roundtrip`: the Zstandard encoders over any data.

use std::num::NonZeroUsize;

use titanium_press::deflate::Status;
use titanium_press::zstd::{self, DecodeOptions, Level};

use crate::input::Input;
use crate::split;

/// The most bytes of data a run compresses. In a fuzz build the encoder
/// starts over after every 16 KiB.
const MAX_DATA: usize = 1 << 16;

/// Compresses data from the input with a [`zstd::Encoder`], at a level,
/// with or without a checksum and with input pieces and flushes from the
/// input, and checks that:
///
/// - the frame decodes back to the data;
/// - after a flush, the output so far decodes to all data so far;
/// - without flushes, the output is the same as after one write of the
///   whole data, and for data that fits in one block as that of
///   [`zstd::compress`], which decodes back to the data as well;
/// - several threads give the frame of [`zstd::compress`].
///
/// Input: the level (byte modulo 12, plus one), a byte with the flags for a
/// checksum and for a flush after every third piece and, in two bits, the
/// number of threads less one, a repeat count (byte modulo 8, plus one), the
/// piece sizes (8-bit length-prefixed field), then the data.
pub fn zstd_roundtrip(data: &[u8]) {
    let mut input = Input::new(data);
    let level = Level::new(input.choose(12) as u8 + 1).unwrap();
    let flags = input.byte();
    let (checksum, flushes) = (flags & 1 != 0, flags & 2 != 0);
    let repeat = input.choose(8) + 1;
    let sizes = input.short_field();
    let mut data = input.rest().repeat(repeat);
    data.truncate(MAX_DATA);

    let options = DecodeOptions::default();
    let builder = zstd::Encoder::builder().checksum(checksum);
    let mut encoder = builder.build(level);
    let (mut frame, mut written) = (Vec::new(), 0);
    for (i, piece) in split(&data, sizes).into_iter().enumerate() {
        encoder.write(piece, &mut frame);
        written += piece.len();
        assert_eq!(encoder.total_in(), written as u64);
        if flushes && i % 3 == 0 {
            encoder.flush(&mut frame);
            let mut output = vec![0; written + 1];
            let mut decoder = zstd::Decoder::new();
            let progress = decoder.decompress(&frame, &mut output).unwrap();
            assert_eq!(progress.status, Status::NeedsInput);
            assert!(output[..progress.produced] == data[..written]);
        }
    }
    encoder.finish(&mut frame);
    assert!(zstd::decompress(&frame, &options).unwrap() == data);

    let one_shot = zstd::compress(&data, level);
    assert!(zstd::decompress(&one_shot, &options).unwrap() == data);
    let threads = NonZeroUsize::MIN.saturating_add(usize::from(flags >> 2 & 3));
    assert!(zstd::compress_parallel(&data, level, threads) == one_shot);
    if !flushes {
        let mut whole = Vec::new();
        let mut encoder = builder.build(level);
        encoder.write(&data, &mut whole);
        encoder.finish(&mut whole);
        assert!(frame == whole);
        if !checksum && data.len() <= 1 << 14 {
            assert!(frame == one_shot);
        }
    }
}
