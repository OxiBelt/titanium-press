//! `brotli_roundtrip`: the Brotli encoder over any data.

use std::num::NonZeroUsize;

use titanium_press::brotli::{
    DecodeOptions, Decoder, Encoder, Level, compress, compress_parallel, decompress,
    decompress_parallel,
};
use titanium_press::deflate::Status;

use crate::input::Input;
use crate::split;
use crate::stream::decode_split;

/// The most bytes of data a run compresses.
const MAX_DATA: usize = 1 << 17;

/// Compresses data from the input at a level, with input pieces and flushes
/// from the input, and checks that:
///
/// - the output decodes back to the data, one-shot, streaming and on several
///   threads;
/// - after each flush, the output so far decodes to all the data so far, and
///   another flush adds nothing;
/// - without flushes, the output is the same as that of the one-shot function
///   on one thread and on several.
///
/// With `--cfg fuzzing`, as `cargo fuzz` builds it, the encoder divides the
/// data into segments of 1 KiB and stripes of 16 to 64 KiB instead of 1 MiB
/// and 16 to 64 MiB.
///
/// Input: the level (byte modulo 12), a repeat count (byte modulo 32, plus
/// one), the number of threads (byte modulo 4, plus 2), the piece sizes and
/// flush bits (8-bit length-prefixed fields; bit `i` of the flush bits
/// flushes after piece `i`), then the data, repeated.
pub fn brotli_roundtrip(data: &[u8]) {
    let mut input = Input::new(data);
    let level = Level::new(input.choose(12) as u8).unwrap();
    let repeat = input.choose(32) + 1;
    let threads = NonZeroUsize::MIN.saturating_add(input.choose(4) + 1);
    let sizes = input.short_field();
    let flushes = input.short_field();
    let rest = input.rest();
    let len = (rest.len() * repeat).min(MAX_DATA);
    let data: Vec<u8> = rest.iter().copied().cycle().take(len).collect();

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
            let len = out.len();
            encoder.flush(&mut out);
            assert_eq!(out.len(), len);
            let status = feed(&mut decoder, &out[fed..], &mut decoded);
            assert_eq!(status, Status::NeedsInput);
            fed = out.len();
            assert!(decoded == data[..written], "flush after {written} bytes");
        }
    }
    assert_eq!(encoder.total_in(), data.len() as u64);
    encoder.finish(&mut out);
    assert_eq!(feed(&mut decoder, &out[fed..], &mut decoded), Status::Done);
    assert!(decoded == data, "streaming decode differs");
    let options = DecodeOptions::default();
    assert!(
        decompress(&out, &options).as_ref() == Ok(&data),
        "{level:?}"
    );
    let several = decompress_parallel(&out, &options, threads);
    assert!(several.as_ref() == Ok(&data), "{threads} threads");
    let again = decode_split(&mut Decoder::new(), &out, sizes, flushes, None);
    assert!(again.as_ref() == Ok(&data));

    if !flushed {
        let whole = compress(&data, level);
        assert!(out == whole, "output depends on the input split");
        let several = compress_parallel(&data, level, threads);
        assert!(several == whole, "output depends on the threads");
    }
}

/// Feeds `stream` to `decoder` and appends the output to `out`; returns the
/// last status.
fn feed(decoder: &mut Decoder, mut stream: &[u8], out: &mut Vec<u8>) -> Status {
    let mut buffer = [0u8; 4096];
    loop {
        let p = decoder.decompress(stream, &mut buffer).unwrap();
        out.extend_from_slice(&buffer[..p.produced]);
        stream = &stream[p.consumed..];
        if p.status != Status::NeedsOutput {
            assert!(stream.is_empty());
            return p.status;
        }
    }
}
