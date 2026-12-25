//! `zstd_roundtrip`: the Zstandard encoders over any data.

use std::num::{NonZeroU64, NonZeroUsize};

use titanium_press::deflate::Status;
use titanium_press::zstd::{self, DecodeOptions, EncodeOptions, Level};

use crate::input::Input;
use crate::split;

/// The most bytes of data a run compresses. In a fuzz build the encoder
/// starts over after every 16 KiB.
const MAX_DATA: usize = 1 << 16;

/// The levels, of which a byte of the input chooses one.
pub(crate) const LEVELS: [i32; 16] = [1, 2, 3, 5, 6, 9, 11, 12, 13, 15, 16, 18, 22, -1, -9, -200];

/// The most frames that a run makes with a frame size.
const MAX_FRAMES: usize = 64;

/// Compresses data from the input with a [`zstd::Encoder`], at a level,
/// with or without a checksum, as one frame or several, and with input
/// pieces and flushes from the input, and checks that:
///
/// - the output decodes back to the data;
/// - after a flush, the output so far decodes to all data so far;
/// - without flushes, the output is the same as after one write of the
///   whole data, and if each frame fits in one block as that of
///   [`zstd::compress_with`], which decodes back to the data as well;
/// - each frame of [`zstd::compress_with`] is that of [`zstd::compress`] for
///   its part of the data;
/// - several threads give the output of [`zstd::compress_with`].
///
/// Input: the level (byte modulo 16, one of `LEVELS`), a byte with the flags
/// for a checksum and for a flush after every third piece and, in two bits,
/// the number of threads less one, then a flag for a frame size; a repeat count
/// (byte modulo 8, plus one), the piece sizes (8-bit length-prefixed field),
/// the frame size if there is one (16-bit, plus one, but at least so large
/// that there are at most 64 frames), then the data.
pub fn zstd_roundtrip(data: &[u8]) {
    let mut input = Input::new(data);
    let level = Level::new(*input.pick(&LEVELS)).unwrap();
    let flags = input.byte();
    let (checksum, flushes) = (flags & 1 != 0, flags & 2 != 0);
    let repeat = input.choose(8) + 1;
    let sizes = input.short_field();
    let frame_size = (flags & 16 != 0).then(|| usize::from(input.u16()) + 1);
    let mut data = input.rest().repeat(repeat);
    data.truncate(MAX_DATA);
    let frame_size = frame_size.map(|size| size.max(data.len().div_ceil(MAX_FRAMES)));

    let options = DecodeOptions::default();
    let encode_options = EncodeOptions {
        frame_size: frame_size.and_then(|size| NonZeroU64::new(size as u64)),
        ..level.into()
    };
    let builder = zstd::Encoder::builder()
        .checksum(checksum)
        .frame_size(encode_options.frame_size);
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
            // The flush may come right after the end of a frame.
            let ended = frame_size.is_some_and(|size| written > 0 && written % size == 0);
            let status = [Status::NeedsInput, Status::Done][usize::from(ended)];
            assert_eq!(progress.status, status);
            assert!(output[..progress.produced] == data[..written]);
        }
    }
    encoder.finish(&mut frame);
    assert!(zstd::decompress(&frame, &options).unwrap() == data);

    let one_shot = zstd::compress_with(&data, &encode_options);
    assert!(zstd::decompress(&one_shot, &options).unwrap() == data);
    let longest = frame_size.unwrap_or(MAX_DATA);
    let mut rest = one_shot.as_slice();
    for part in data.chunks(longest) {
        let frame = zstd::compress(part, level);
        rest = rest.strip_prefix(frame.as_slice()).unwrap();
    }
    assert!(rest.is_empty() || data.is_empty());
    let threads = NonZeroUsize::MIN.saturating_add(usize::from(flags >> 2 & 3));
    let several = zstd::compress_parallel_with(&data, &encode_options, threads);
    assert!(several == one_shot);
    if !flushes {
        let mut whole = Vec::new();
        let mut encoder = builder.build(level);
        encoder.write(&data, &mut whole);
        encoder.finish(&mut whole);
        assert!(frame == whole);
        if !checksum && data.len().min(longest) <= 1 << 14 {
            assert!(frame == one_shot);
        }
    }
}
