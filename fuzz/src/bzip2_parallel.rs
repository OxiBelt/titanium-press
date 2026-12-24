//! `bzip2_parallel`: decoding bzip2 on several threads against decoding on
//! one, over any bytes.

use std::num::NonZeroUsize;

use titanium_press::bzip2::{DecodeOptions, decompress, decompress_parallel};

use crate::bzip2_decode::{repair, small_blocks};
use crate::input::Input;

/// The most bytes of the stream in the input, and of all its copies.
const MAX_STREAM: usize = 1 << 14;
const MAX_INPUT: usize = 1 << 16;

/// The most output of a run.
const MAX_OUTPUT: u64 = 1 << 22;

/// Decodes bzip2 streams on one thread and on several, and checks that the
/// outputs or the errors are the same.
///
/// With `--cfg fuzzing`, as `cargo fuzz` builds it, the library cuts the
/// work hundreds of times finer than otherwise and decodes the blocks from
/// the last one on: then short streams are decoded on several threads, and
/// blocks have to wait for others.
///
/// The streams are copies of the one in the input, whose wrong checksums are
/// put right first, so that a change of it mostly gives a stream with other
/// data. Then up to three bytes of them are changed, and they are cut.
///
/// Input: a byte whose low two bits are the number of threads, less two, bit
/// 2 stops the decoders after the first stream, bit 3 leaves wrong checksums
/// and bit 4 the size of the blocks, which are otherwise the smallest; an
/// output limit (byte: 0 for the most; below 128 a 24-bit limit follows,
/// modulo the most; from 128 on the size of the output, 64 bytes fewer and
/// up to 63 more), the number of copies (byte modulo 32, plus one), three
/// changes, each a 16-bit position and a byte to XOR, the bytes to cut off
/// (16 bits), then the stream.
pub fn bzip2_parallel(data: &[u8]) {
    let mut input = Input::new(data);
    let mode = input.byte();
    let threads = NonZeroUsize::MIN.saturating_add(usize::from(mode & 3) + 1);
    let limit = input.byte();
    let given = match limit {
        1..128 => (u64::from(input.u16()) << 8 | u64::from(input.byte())) % MAX_OUTPUT,
        _ => MAX_OUTPUT,
    };
    let copies = input.choose(32) + 1;
    let changes: [(u16, u8); 3] = std::array::from_fn(|_| (input.u16(), input.byte()));
    let cut = usize::from(input.u16());
    let mut stream = input.rest().to_vec();
    if stream.len() > MAX_STREAM {
        return;
    }

    let mut options = DecodeOptions {
        max_output: Some(given),
        multi_stream: true,
    };
    if mode & 16 == 0 {
        small_blocks(&mut stream);
    }
    if mode & 8 == 0 {
        repair(&mut stream, options);
    }
    let copies = copies.min(MAX_INPUT / stream.len().max(1));
    let mut stream = stream.repeat(copies);
    let len = stream.len();
    if len > 0 {
        for (at, x) in changes {
            stream[usize::from(at) % len] ^= x;
        }
        stream.truncate(len - cut % len);
    }

    if limit >= 128 {
        let len = decompress(&stream, &options).map_or(0, |out| out.len() as u64);
        options.max_output = Some((len + u64::from(limit - 128)).saturating_sub(64));
    }
    options.multi_stream = mode & 4 == 0;
    let one = decompress(&stream, &options);
    let several = decompress_parallel(&stream, &options, threads);
    assert!(
        several == one,
        "{threads} threads: {:?} instead of {:?}",
        several.map(|out| out.len()),
        one.map(|out| out.len())
    );
}
