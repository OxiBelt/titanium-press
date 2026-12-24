//! `lz4_roundtrip`: the LZ4 frame encoders over any data.

use std::num::NonZeroUsize;

use titanium_press::deflate::Status;
use titanium_press::lz4::{self, BlockSize, DecodeOptions, EncodeOptions, Level};

use crate::input::Input;
use crate::split;

/// The most data that is encoded: more than a segment of the encoder, which
/// is shorter with `--cfg fuzzing`, and several of the smaller blocks.
const MAX_DATA: usize = if cfg!(fuzzing) {
    1 << 18
} else {
    (1 << 20) + (1 << 17)
};

/// Reads encoder options: the level, then a byte with the block size in its
/// lowest 2 bits and a flag in each of the next 4.
pub(crate) fn encode_options(input: &mut Input<'_>) -> EncodeOptions {
    let level = 1 + input.byte() % Level::BEST.get();
    let bits = input.byte();
    let sizes = [
        BlockSize::MiB4,
        BlockSize::KiB64,
        BlockSize::KiB256,
        BlockSize::MiB1,
    ];
    EncodeOptions {
        level: Level::new(level).unwrap(),
        block_size: sizes[usize::from(bits & 3)],
        linked_blocks: bits & 4 != 0,
        block_checksums: bits & 8 != 0,
        content_checksum: bits & 16 != 0,
        content_size: bits & 32 != 0,
    }
}

/// Reads data that may be longer than the input: a repeat count for the
/// rest of it, of 16 bits.
pub(crate) fn repeated(input: &mut Input<'_>, most: usize) -> Vec<u8> {
    let count = 1 + usize::from(input.byte()) + (usize::from(input.byte()) << 8);
    let rest = input.rest();
    let len = (rest.len() * count).min(most);
    rest.iter().copied().cycle().take(len).collect()
}

/// Checks the blocks of a frame for what the format asks of an encoder, and
/// decoders like the reference one rely on: the last 5 bytes of a block are
/// literals, and the last match starts at least 12 bytes before its end.
fn check_blocks(frame: &[u8], options: &EncodeOptions) {
    let word = |at: usize| u32::from_le_bytes(frame[at..at + 4].try_into().unwrap());
    let mut at = if options.content_size { 15 } else { 7 };
    while word(at) != 0 {
        let stored = (word(at) & !(1 << 31)) as usize;
        let raw = word(at) >> 31 != 0;
        at += 4;
        if !raw {
            check_block(&frame[at..at + stored]);
        }
        at += stored + if options.block_checksums { 4 } else { 0 };
    }
}

/// [`check_blocks`] for the data of a compressed block.
fn check_block(block: &[u8]) {
    let mut at = 0;
    let length = |at: &mut usize, code: u8| {
        let mut len = usize::from(code);
        if code == 15 {
            loop {
                let more = block[*at];
                *at += 1;
                len += usize::from(more);
                if more < 255 {
                    break;
                }
            }
        }
        len
    };
    let mut before = None;
    loop {
        let token = block[at];
        at += 1;
        let run = length(&mut at, token >> 4);
        at += run;
        if at == block.len() {
            if let Some(len) = before {
                assert!(run >= 5 && run + len >= 12, "{len}, then {run} literals");
            }
            return;
        }
        at += 2;
        before = Some(4 + length(&mut at, token & 15));
    }
}

/// Compresses data from the input with any options, one-shot and with an
/// [`lz4::Encoder`] that gets it in pieces and is flushed after some of
/// them, and checks that:
///
/// - both outputs decode back to the data;
/// - every block ends as the format asks for;
/// - after each flush, the output so far decodes to all the data so far;
/// - without flushes, both outputs are the same, but for the content size;
/// - on 2 to 4 threads, the output is the same as on one.
///
/// Input: the options, the piece sizes and flush bits (8-bit
/// length-prefixed fields; bit `i` of the flush bits flushes after piece
/// `i`), a repeat count, then the data.
pub fn lz4_roundtrip(data: &[u8]) {
    let mut input = Input::new(data);
    let options = encode_options(&mut input);
    let sizes = input.short_field();
    let flushes = input.short_field();
    let data = repeated(&mut input, MAX_DATA);

    let whole = lz4::compress(&data, &options);
    let decoded = lz4::decompress(&whole, &DecodeOptions::default());
    assert!(decoded.is_ok_and(|decoded| decoded == data), "{options:?}");
    check_blocks(&whole, &options);
    let threads = NonZeroUsize::MIN.saturating_add(1 + sizes.len() % 3);
    assert!(lz4::compress_parallel(&data, &options, threads) == whole);

    let mut encoder = lz4::Encoder::with_options(options);
    let mut decoder = lz4::Decoder::new();
    // More room than data shows output that is too long.
    let mut decoded = vec![0; data.len() + 1];
    let (mut done, mut written, mut flushed) = (0, 0, false);
    let mut stream = Vec::new();
    let mut fed = 0;
    for (i, piece) in split(&data, sizes).into_iter().enumerate() {
        encoder.write(piece, &mut stream);
        written += piece.len();
        if flushes.get(i / 8).is_some_and(|f| f >> (i % 8) & 1 != 0) {
            encoder.flush(&mut stream);
            flushed = true;
            let progress = decoder
                .decompress(&stream[fed..], &mut decoded[done..])
                .unwrap();
            fed += progress.consumed;
            done += progress.produced;
            assert_eq!((fed, done), (stream.len(), written));
        }
    }
    assert_eq!(encoder.total_in(), data.len() as u64);
    encoder.finish(&mut stream);
    let progress = decoder
        .decompress(&stream[fed..], &mut decoded[done..])
        .unwrap();
    assert_eq!(progress.status, Status::Done);
    assert_eq!(done + progress.produced, data.len());
    assert!(decoded[..data.len()] == data, "{options:?}");
    let unsized_options = EncodeOptions {
        content_size: false,
        ..options
    };
    check_blocks(&stream, &unsized_options);
    if !flushed {
        assert!(stream == lz4::compress(&data, &unsized_options));
    }
}
