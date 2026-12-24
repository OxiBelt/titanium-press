//! `bzip2_roundtrip`: the bzip2 encoders over any data.

use std::iter::repeat_n;
use std::num::NonZeroUsize;

use titanium_press::bzip2::{self, DecodeOptions, Decoder, Encoder, Level};
use titanium_press::deflate::Status;

use crate::deflate_roundtrip::feed;
use crate::input::Input;
use crate::split;

/// The most bytes of data a run compresses.
const MAX_DATA: usize = 1 << 16;

/// Compresses data from the input at a level, with input pieces and flushes
/// from the input, and checks that:
///
/// - the output decodes back to the data, one-shot and streaming;
/// - after each flush, the output so far decodes to all the data so far;
/// - without flushes, the output is that of the one-shot function, on one
///   thread and on several.
///
/// With `--cfg fuzzing`, as `cargo fuzz` builds it, the library makes the
/// blocks a hundred times shorter than otherwise: then data of 1 KiB can have
/// several, which several threads compress.
///
/// Input: the level (byte modulo 9, plus one), the number of threads (byte
/// modulo 4, plus 2), a byte whose bit 0 selects the form of the data, a
/// repeat count (byte, plus one), the piece sizes and flush bits (8-bit
/// length-prefixed fields; bit `i` of the flush bits flushes after piece
/// `i`), then the data, repeated: as it is, or as runs, each of them a byte
/// and its length.
pub fn bzip2_roundtrip(data: &[u8]) {
    let mut input = Input::new(data);
    let level = Level::new(input.byte() % 9 + 1).unwrap();
    let threads = NonZeroUsize::MIN.saturating_add(input.choose(4) + 1);
    let runs = input.bool();
    let repeat = usize::from(input.byte()) + 1;
    let sizes = input.short_field();
    let flushes = input.short_field();
    let rest = input.rest();
    let data: Vec<u8> = if runs {
        let runs = rest.as_chunks().0;
        let runs = runs
            .iter()
            .flat_map(|&[byte, len]| repeat_n(byte, len.into()));
        repeat_n(runs, repeat).flatten().take(MAX_DATA).collect()
    } else {
        repeat_n(rest, repeat)
            .flatten()
            .take(MAX_DATA)
            .copied()
            .collect()
    };

    let mut encoder = Encoder::new(level);
    let mut decoder = Decoder::new();
    let (mut out, mut decoded, mut fed, mut written) = (Vec::new(), Vec::new(), 0, 0);
    let mut flushed = false;
    for (i, piece) in split(&data, sizes).into_iter().enumerate() {
        encoder.write(piece, &mut out);
        written += piece.len();
        if flushes.get(i / 8).is_some_and(|f| f >> (i % 8) & 1 != 0) {
            encoder.flush(&mut out);
            flushed = true;
            // A flush ends the stream.
            assert_eq!(feed(&mut decoder, &out[fed..], &mut decoded), Status::Done);
            fed = out.len();
            assert!(decoded == data[..written], "flush after {written} bytes");
        }
    }
    assert_eq!(encoder.total_in(), data.len() as u64);
    encoder.finish(&mut out);
    if fed < out.len() {
        assert_eq!(feed(&mut decoder, &out[fed..], &mut decoded), Status::Done);
    }
    assert!(decoded == data, "streaming decode differs");
    let one_shot = bzip2::decompress(&out, &DecodeOptions::default());
    assert!(one_shot.as_deref() == Ok(&data[..]), "{level:?}");

    if !flushed {
        assert!(
            out == bzip2::compress(&data, level),
            "streaming and one-shot output differ"
        );
        assert!(
            out == bzip2::compress_parallel(&data, level, threads),
            "the output of {threads} threads differs"
        );
    }
}
