//! `inflate_parallel`: decoding on several threads against decoding on
//! one, over any bytes.

use std::num::NonZeroUsize;

use titanium_press::deflate::{self, DecodeError, Deflater, InflateOptions, Level};
use titanium_press::{gzip, zlib};

use crate::input::Input;
use crate::stream::{Encoder, level};

/// The most bytes of a stream, or of the data for one, in the input.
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
/// followed by a copy of itself. The data may be such a stream already:
/// then it has the places where a thread can start inside stored blocks,
/// where the decoder never gets to. Of the zlib streams made here, some
/// claim a smaller window than they need.
///
/// Input: the container (byte modulo 3: raw, zlib, gzip), the number of
/// threads (byte modulo 4, plus 2), an output limit (byte: 0 for the most;
/// below 128 a 24-bit limit follows, modulo the most; from 128 on the size
/// of the output, 64 bytes fewer and up to 63 more), a mode byte (bit 0:
/// compress the data; bit 1: corrupt it; bit 2: truncate it; bit 3: append
/// a copy; bit 4: compress the data first and then store what comes out),
/// the level byte, the window byte (modulo 16: 0 to 7 for the
/// zlib window size field, otherwise unchanged), a repeat count (byte,
/// plus one), the number of bytes between flushes (8-bit length-prefixed
/// field of 16-bit big-endian sizes, cycled; none without any), three
/// corruptions, each a 24-bit position and a byte to XOR, a 24-bit
/// truncation length, then the stream or the data.
pub fn inflate_parallel(data: &[u8]) {
    let mut input = Input::new(data);
    let container = input.choose(3);
    let threads = NonZeroUsize::MIN.saturating_add(input.choose(4) + 1);
    let limit = input.byte();
    let given = match limit {
        1..128 => u64::from(u24(&mut input)) % MAX_OUTPUT,
        _ => MAX_OUTPUT,
    };
    let mode = input.byte();
    let mut level = level(&mut input);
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
        let len = (rest.len() * repeat).min(MAX_SOURCE);
        let mut source: Vec<u8> = rest.iter().copied().cycle().take(len).collect();
        if mode & 16 != 0 {
            source = compress(Encoder::Raw(Deflater::new(level)), &source, sizes);
            level = Level::NONE;
        }
        let encoder = match container {
            0 => Encoder::Raw(Deflater::new(level)),
            1 => Encoder::Zlib(zlib::Encoder::new(level)),
            _ => Encoder::Gzip(gzip::Encoder::new(level)),
        };
        stream = compress(encoder, &source, sizes);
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

    let given = match limit {
        0..128 => given,
        _ => {
            let output = decode(container, &stream, given, None);
            let len = output.map_or(0, |output| output.len() as u64);
            (len + u64::from(limit - 128)).saturating_sub(64)
        }
    };
    let one = decode(container, &stream, given, None);
    let several = decode(container, &stream, given, Some(threads));
    assert!(
        several == one,
        "{threads} threads: {:?} instead of {:?}",
        several.map(|out| out.len()),
        one.map(|out| out.len())
    );
}

/// Compresses `source` with flushes. The pairs of bytes in `sizes` say how
/// much comes before each.
fn compress(mut encoder: Encoder, mut source: &[u8], sizes: &[u8]) -> Vec<u8> {
    let mut stream = Vec::new();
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
    stream
}

/// The next three bytes, big-endian, or zero-padded.
fn u24(input: &mut Input<'_>) -> u32 {
    u32::from(input.u16()) << 8 | u32::from(input.byte())
}

/// Decodes at most `limit` bytes from `stream` on this thread or on
/// `threads`.
fn decode(
    container: usize,
    stream: &[u8],
    limit: u64,
    threads: Option<NonZeroUsize>,
) -> Result<Vec<u8>, DecodeError> {
    let options = &InflateOptions {
        max_output: Some(limit),
        ..InflateOptions::default()
    };
    match (container, threads) {
        (0, None) => deflate::inflate(stream, options),
        (0, Some(threads)) => deflate::inflate_parallel(stream, options, threads),
        (1, None) => zlib::decompress(stream, options),
        (1, Some(threads)) => zlib::decompress_parallel(stream, options, threads),
        (_, None) => gzip::decompress(stream, options),
        (_, Some(threads)) => gzip::decompress_parallel(stream, options, threads),
    }
}
