//! `inflate_parallel`: decoding on several threads against decoding on
//! one, over any bytes.

use std::num::NonZeroUsize;

use titanium_press::deflate::{self, DecodeError, InflateOptions};
use titanium_press::{gzip, zlib};

use crate::input::Input;
use crate::stream::{Encoder, level};

/// The most bytes of a stream to decode.
const MAX_STREAM: usize = 1 << 16;

/// The most bytes of data compressed into a stream to decode, and the most
/// flushes in between.
const MAX_SOURCE: usize = 1 << 17;
const MAX_FLUSHES: usize = 1 << 12;

/// The most output of a run.
const MAX_OUTPUT: u64 = 1 << 20;

/// Decodes a raw DEFLATE, zlib or gzip stream on one thread and on
/// several, and checks that the outputs or the errors are the same.
///
/// With `--cfg fuzzing`, as `cargo fuzz` builds it, the library cuts the
/// work hundreds of times finer than otherwise: then streams of about
/// 1 KiB are decoded on several threads.
///
/// The stream is the input itself, or data from the input, repeated,
/// compressed with flushes and then optionally corrupted, truncated and
/// followed by a copy of itself. Of the zlib streams made here, some claim
/// a smaller window than they need.
///
/// Input: the container (byte modulo 3: raw, zlib, gzip), the number of
/// threads (byte modulo 4, plus 2), an output limit (byte: 0 for the most,
/// otherwise a 24-bit limit follows, modulo the most), a mode byte (bit 0:
/// compress the data; bit 1: corrupt it; bit 2: truncate it; bit 3: append
/// a copy), the level byte, the window byte (modulo 16: 0 to 7 for the
/// zlib window size field, otherwise unchanged), a repeat count (byte,
/// plus one), the number of bytes between flushes (8-bit length-prefixed
/// field of 16-bit big-endian sizes, cycled; none without any), three
/// corruptions, each a 24-bit position and a byte to XOR, a 24-bit
/// truncation length, then the stream or the data.
pub fn inflate_parallel(data: &[u8]) {
    let mut input = Input::new(data);
    let container = input.choose(3);
    let threads = NonZeroUsize::MIN.saturating_add(input.choose(4) + 1);
    let limit = match input.byte() {
        0 => MAX_OUTPUT,
        _ => u64::from(u24(&mut input)) % MAX_OUTPUT,
    };
    let options = InflateOptions {
        max_output: Some(limit),
        ..InflateOptions::default()
    };
    let mode = input.byte();
    let level = level(&mut input);
    let window = input.byte() % 16;
    let repeat = usize::from(input.byte()) + 1;
    let sizes = input.short_field();
    let corruptions: [(u32, u8); 3] = std::array::from_fn(|_| (u24(&mut input), input.byte()));
    let truncate = u24(&mut input) as usize;
    let rest = input.rest();
    if rest.len() > MAX_STREAM {
        return;
    }

    let mut stream = Vec::new();
    if mode & 1 == 0 {
        stream.extend_from_slice(rest);
    } else {
        let mut encoder = match container {
            0 => Encoder::Raw(deflate::Deflater::new(level)),
            1 => Encoder::Zlib(zlib::Encoder::new(level)),
            _ => Encoder::Gzip(gzip::Encoder::new(level)),
        };
        let len = (rest.len() * repeat).min(MAX_SOURCE);
        let source: Vec<u8> = rest.iter().copied().cycle().take(len).collect();
        let mut source = &source[..];
        let (sizes, _) = sizes.as_chunks();
        for &size in sizes.iter().cycle().take(MAX_FLUSHES) {
            let size = usize::from(u16::from_be_bytes(size)) + 1;
            if size >= source.len() {
                break;
            }
            let (now, later) = source.split_at(size);
            encoder.write(now, &mut stream);
            encoder.flush(&mut stream);
            source = later;
        }
        encoder.write(source, &mut stream);
        encoder.finish(&mut stream);
        if container == 1 && window < 8 {
            let header = u16::from(window << 4 | 8) << 8 | u16::from(stream[1] & 0xe0);
            let check = (31 - header % 31) % 31;
            stream[..2].copy_from_slice(&(header + check).to_be_bytes());
        }
    }
    let len = stream.len();
    if mode & 2 != 0 && len > 0 {
        for (at, x) in corruptions {
            stream[at as usize % len] ^= x;
        }
    }
    if mode & 4 != 0 {
        stream.truncate(truncate % (len + 1));
    }
    if mode & 8 != 0 {
        stream.extend_from_within(..);
    }

    let one = decode(container, &stream, &options, None);
    let several = decode(container, &stream, &options, Some(threads));
    assert!(
        several == one,
        "{threads} threads: {:?} instead of {:?}",
        several.map(|out| out.len()),
        one.map(|out| out.len())
    );
}

/// The next three bytes, big-endian, or zero-padded.
fn u24(input: &mut Input<'_>) -> u32 {
    u32::from(input.u16()) << 8 | u32::from(input.byte())
}

/// Decodes `stream` on this thread or on `threads`.
fn decode(
    container: usize,
    stream: &[u8],
    options: &InflateOptions,
    threads: Option<NonZeroUsize>,
) -> Result<Vec<u8>, DecodeError> {
    match (container, threads) {
        (0, None) => deflate::inflate(stream, options),
        (0, Some(threads)) => deflate::inflate_parallel(stream, options, threads),
        (1, None) => zlib::decompress(stream, options),
        (1, Some(threads)) => zlib::decompress_parallel(stream, options, threads),
        (_, None) => gzip::decompress(stream, options),
        (_, Some(threads)) => gzip::decompress_parallel(stream, options, threads),
    }
}
