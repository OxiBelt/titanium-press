//! `zstd_parallel`: decoding Zstandard on several threads against decoding
//! on one, over any bytes.

use std::num::{NonZeroU64, NonZeroUsize};

use titanium_press::deflate::DecodeError;
use titanium_press::zstd::{self, DecodeOptions, Level};

use crate::input::Input;
use crate::split;
use crate::zstd_roundtrip::LEVELS;

/// The most bytes of the frames, or of the data for one, in the input.
const MAX_FRAMES: usize = 1 << 16;

/// The most bytes of data that are compressed.
const MAX_DATA: usize = 1 << 18;

/// The most output of a run.
const MAX_OUTPUT: u64 = 1 << 20;

/// The most frames that a run makes with a frame size.
const MAX_COUNT: usize = 256;

/// Decodes Zstandard frames on one thread and on several, and checks that
/// the outputs or the errors are the same.
///
/// With `--cfg fuzzing`, as `cargo fuzz` builds it, the library cuts the
/// work more than thirty times finer than otherwise: then a frame of 32
/// bytes that may decode to 16 KiB takes several threads, and so do frames
/// that decode to 16 KiB together.
///
/// The frames are the input itself, or data from the input, repeated and
/// compressed to one frame with flushes, or to some with or without them.
/// They are then optionally corrupted, truncated and followed by a copy of
/// themselves.
///
/// Input: the number of threads (byte modulo 4, plus 2), an output limit
/// (byte: 0 for the most; below 128 the limit in units of 1021 bytes; from
/// 128 on the size of the output, 64 bytes fewer and up to 63 more), a mode
/// byte (bit 0: compress the data; bit 1: corrupt it; bit 2: truncate it;
/// bit 3: append a copy; bit 4: with a checksum; bit 5: with a frame size;
/// bit 6: with flushes even so), the level (byte modulo 16), a
/// repeat count (byte, plus one), the piece sizes between flushes (8-bit
/// length-prefixed field), three corruptions, each a 16-bit position and a
/// byte to XOR, a 16-bit truncation length, the frame size if there is one
/// (16-bit, plus one, but at least so large that there are at most 256
/// frames), then the frames or the data.
pub fn zstd_parallel(data: &[u8]) {
    let mut input = Input::new(data);
    let threads = NonZeroUsize::MIN.saturating_add(input.choose(4) + 1);
    let limit = input.byte();
    let mode = input.byte();
    let level = Level::new(*input.pick(&LEVELS)).unwrap();
    let repeat = usize::from(input.byte()) + 1;
    let sizes = input.short_field();
    let corruptions: [(u16, u8); 3] = std::array::from_fn(|_| (input.u16(), input.byte()));
    let truncate = usize::from(input.u16());
    let frame_size = (mode & 32 != 0).then(|| usize::from(input.u16()) + 1);
    let rest = input.rest();
    if rest.len() > MAX_FRAMES {
        return;
    }

    let mut frames = Vec::new();
    if mode & 1 == 0 {
        frames.extend_from_slice(rest);
    } else {
        let len = (rest.len() * repeat).min(MAX_DATA);
        let source: Vec<u8> = rest.iter().copied().cycle().take(len).collect();
        let size = frame_size.map(|size| size.max(len.div_ceil(MAX_COUNT)) as u64);
        let builder = zstd::Encoder::builder()
            .checksum(mode & 16 != 0)
            .frame_size(size.and_then(NonZeroU64::new));
        let mut encoder = builder.build(level);
        // After a flush, a frame does not say how long its content is.
        let flushes = mode & 96 != 32;
        for piece in split(&source, sizes) {
            encoder.write(piece, &mut frames);
            if flushes {
                encoder.flush(&mut frames);
            }
        }
        encoder.finish(&mut frames);
    }
    let len = frames.len();
    if mode & 2 != 0 && len > 0 {
        for (at, x) in corruptions {
            frames[usize::from(at) % len] ^= x;
        }
    }
    if mode & 4 != 0 {
        frames.truncate(truncate % (len + 1));
    }
    if mode & 8 != 0 {
        frames.extend_from_within(..);
    }

    let limit = match limit {
        0 => MAX_OUTPUT,
        1..128 => u64::from(limit) * 1021,
        _ => {
            let output = decode(&frames, MAX_OUTPUT, None);
            let len = output.map_or(0, |output| output.len() as u64);
            (len + u64::from(limit - 128)).saturating_sub(64)
        }
    };
    let one = decode(&frames, limit, None);
    let several = decode(&frames, limit, Some(threads));
    assert!(
        several == one,
        "{threads} threads: {:?} instead of {:?}",
        several.map(|out| out.len()),
        one.map(|out| out.len())
    );
}

/// Decodes at most `limit` bytes from `frames` on this thread or on
/// `threads`.
fn decode(
    frames: &[u8],
    limit: u64,
    threads: Option<NonZeroUsize>,
) -> Result<Vec<u8>, DecodeError> {
    let options = &DecodeOptions {
        max_output: Some(limit),
        ..DecodeOptions::default()
    };
    match threads {
        None => zstd::decompress(frames, options),
        Some(threads) => zstd::decompress_parallel(frames, options, threads),
    }
}
