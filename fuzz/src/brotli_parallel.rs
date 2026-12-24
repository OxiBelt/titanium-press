//! `brotli_parallel`: decoding Brotli on several threads against decoding on
//! one, over any bytes.

use std::num::NonZeroUsize;

use titanium_press::brotli::{DecodeOptions, Level, compress, decompress, decompress_parallel};

use crate::input::Input;
use crate::stream::{MAX_OUTPUT, MAX_STREAM};

/// The most bytes of data compressed into a stream to decode.
const MAX_SOURCE: usize = 1 << 17;

/// Decodes a Brotli stream on one thread and on several, and checks that the
/// outputs or the errors are the same.
///
/// The stream is the input itself, or data from the input, repeated,
/// compressed and then optionally corrupted, truncated and followed by a
/// copy of itself. With `--cfg fuzzing`, as `cargo fuzz` builds it, the
/// encoder makes a new stripe after 16 to 64 KiB instead of as many MiB, so
/// that several threads decode such a stream.
///
/// Input: the number of threads (byte modulo 4, plus 2), an output limit
/// (byte: 0 for the most; below 128 a 24-bit limit follows, modulo the most;
/// from 128 on the size of the output, 64 bytes fewer and up to 63 more), a
/// mode byte (bit 0: compress the data; bit 1: corrupt it; bit 2: truncate
/// it; bit 3: append a copy; bit 4: count the corrupted bytes from the end
/// of a stripe; bit 5: let the stream end at one; bit 6: leave its end
/// open), the level (byte modulo 12), a repeat count (byte, plus one), three
/// corruptions, each a 24-bit position from the end and a byte to XOR, a
/// 24-bit truncation length, then the stream or the data. The highest 8 bits
/// of a position choose the stripe for bit 4, the truncation length the one
/// for bit 5.
pub fn brotli_parallel(data: &[u8]) {
    let mut input = Input::new(data);
    let threads = NonZeroUsize::MIN.saturating_add(input.choose(4) + 1);
    let limit = input.byte();
    let given = match limit {
        1..128 => u64::from(u24(&mut input)) % MAX_OUTPUT,
        _ => MAX_OUTPUT,
    };
    let mode = input.byte();
    let level = Level::new(input.choose(12) as u8).unwrap();
    let repeat = usize::from(input.byte()) + 1;
    let corruptions: [(u32, u8); 3] = std::array::from_fn(|_| (u24(&mut input), input.byte()));
    let truncate = u24(&mut input) as usize;
    let rest = input.rest();
    if rest.len() > MAX_STREAM {
        return;
    }

    let mut stream = if mode & 1 == 0 {
        rest.to_vec()
    } else {
        let len = (rest.len() * repeat).min(MAX_SOURCE);
        let source: Vec<u8> = rest.iter().copied().cycle().take(len).collect();
        compress(&source, level)
    };
    let len = stream.len();
    let ends = ends_of_stripes(&stream);
    if mode & 32 != 0 {
        let end = ends[truncate % ends.len()];
        end_at(&mut stream[..end]);
    }
    if mode & 64 != 0
        && let Some(last) = stream.last_mut()
    {
        // An empty meta-block of metadata.
        *last = 0b0110;
    }
    if mode & 2 != 0 && len > 0 {
        for (back, x) in corruptions {
            let mut end = len;
            let mut back = back as usize;
            if mode & 16 != 0 {
                end = ends[(back >> 16) % ends.len()];
                back &= 0x3f;
            }
            stream[end - 1 - back % end] ^= x;
        }
    }
    if mode & 4 != 0 {
        stream.truncate(truncate % (len + 1));
    }
    if mode & 8 != 0 {
        stream.extend_from_within(..);
    }

    let options = |max_output| DecodeOptions {
        max_output: Some(max_output),
    };
    let given = match limit {
        0..128 => given,
        _ => {
            let output = decompress(&stream, &options(given));
            let len = output.map_or(0, |output| output.len() as u64);
            (len + u64::from(limit - 128)).saturating_sub(64)
        }
    };
    let one = decompress(&stream, &options(given));
    let several = decompress_parallel(&stream, &options(given), threads);
    assert!(
        several == one,
        "{threads} threads: {:?} instead of {:?}",
        several.map(|out| out.len()),
        one.map(|out| out.len())
    );
}

/// The length of the metadata between two stripes, and its first bytes.
const MARKER_LEN: usize = 18;
const SIGNATURE: [u8; 4] = [0x9b, 0x54, 0x50, 0xe6];

/// Where the stripes of a stream end, or else the stream.
fn ends_of_stripes(stream: &[u8]) -> Vec<usize> {
    let starts = stream.windows(MARKER_LEN).enumerate();
    let markers = starts.filter(|(_, bytes)| bytes.starts_with(&SIGNATURE));
    let mut ends: Vec<_> = markers.map(|(start, _)| start + MARKER_LEN).collect();
    if ends.is_empty() {
        ends.push(stream.len());
    }
    ends
}

/// Turns the metadata at the end of `stream` into its last meta-block if the
/// header starts with a byte and is as long then.
fn end_at(stream: &mut [u8]) {
    let Some(start) = stream.len().checked_sub(MARKER_LEN + 2) else {
        return;
    };
    let header = &mut stream[start..start + 2];
    if header == (0b01_0110 | 17_u16 << 6).to_le_bytes() {
        header.copy_from_slice(&(0b010_1101 | 17_u16 << 7).to_le_bytes());
    }
}

/// The next three bytes, big-endian, or zero-padded.
fn u24(input: &mut Input<'_>) -> u32 {
    u32::from(input.u16()) << 8 | u32::from(input.byte())
}
