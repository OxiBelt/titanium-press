//! `xz_encode`: the xz encoders over any data.

mod data;
mod seeds;

use std::num::{NonZeroU16, NonZeroU64, NonZeroUsize};

use titanium_press::deflate::Status;
use titanium_press::xz::{self, Check, DecodeOptions, EncodeOptions, Level};

pub(crate) use self::seeds::seeds;
use crate::deflate_roundtrip::feed;
use crate::input::Input;

/// The levels that the input chooses from: more often the fast ones.
const LEVELS: [u8; 16] = [0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 6, 7, 8, 9];

/// The most blocks of a size from the input.
const MAX_BLOCKS: u64 = 64;

/// In the 16 bits for a piece of the input: a flush follows it.
const FLUSH: u16 = 1 << 15;

/// The encoder gets an empty vector after it.
const TAKE: u16 = 1 << 14;

/// The most bytes of data at a level: less for the slow ones.
fn most(level: Level) -> u64 {
    match level.get() {
        0..=3 => 32 << 10,
        _ => 12 << 10,
    }
}

/// Compresses data from the input with [`xz::compress_with`], on up to four
/// threads with [`xz::compress_parallel_with`] and with an [`xz::Encoder`]
/// in pieces and with flushes from the input, and checks that:
///
/// - the output decodes back to the data, whole, on several threads and
///   streaming;
/// - the output does not depend on the number of threads;
/// - after each flush, the output so far decodes to all the data so far;
/// - without flushes, the output does not depend on the pieces, but it is
///   that without a block budget, for which the encoder would need all data.
///
/// The data can be much longer than the input (see `data::Step`), and with
/// `--cfg fuzzing`, as `cargo fuzz` builds it, the library works with far
/// smaller segments, chunks, dictionaries and blocks. So the inputs get to
/// where these end.
///
/// Input: the level (a byte that chooses one of `LEVELS`), the integrity
/// check (byte modulo 4), the blocks (byte modulo 4: 0 for the default, 1
/// for two bytes that give a budget, 2 for two bytes that give a size, less
/// one, 3 for the largest size), the number of threads (byte modulo 4, plus
/// one), the pieces (8-bit length-prefixed field of 16 bits each: `FLUSH`,
/// `TAKE` and the length), then the steps that make the data.
pub fn xz_encode(data: &[u8]) {
    let mut input = Input::new(data);
    let mut options = EncodeOptions {
        level: Level::new(*input.pick(&LEVELS)).unwrap(),
        check: *input.pick(&[Check::Crc64, Check::Crc32, Check::Sha256, Check::None]),
        ..EncodeOptions::default()
    };
    match input.choose(4) {
        0 => {}
        1 => options.block_budget = NonZeroU16::new(input.u16()),
        2 => options.block_size = NonZeroU64::new(1 + u64::from(input.u16())),
        _ => options.block_size = Some(NonZeroU64::MAX),
    }
    let threads = NonZeroUsize::MIN.saturating_add(input.choose(4));
    let pieces = input.short_field();
    let block = options.block_size.map_or(u64::MAX, NonZeroU64::get);
    let most = most(options.level).min(block.saturating_mul(MAX_BLOCKS));
    let data = data::data(&mut input, most as usize);

    let whole = xz::compress_with(&data, &options);
    let decoding = DecodeOptions::default();
    let decoded = xz::decompress(&whole, &decoding);
    assert!(decoded.as_ref() == Ok(&data), "{options:?}: other data");
    if threads.get() > 1 {
        let several = xz::compress_parallel_with(&data, &options, threads);
        assert!(several == whole, "{options:?}: {threads} threads differ");
    }
    let decoded = xz::decompress_parallel(&whole, &decoding, threads);
    assert!(decoded.as_ref() == Ok(&data), "{options:?}: other data");

    let mut encoder = xz::Encoder::with_options(options);
    let mut decoder = xz::Decoder::new();
    let (mut part, mut stream, mut decoded) = (Vec::new(), Vec::new(), Vec::new());
    let (mut fed, mut flushed) = (0, false);
    let mut rest = &data[..];
    for &piece in pieces.as_chunks().0 {
        let piece = u16::from_be_bytes(piece);
        let len = usize::from(piece & (TAKE - 1)).min(rest.len());
        encoder.write(&rest[..len], &mut part);
        rest = &rest[len..];
        if piece & FLUSH != 0 {
            encoder.flush(&mut part);
        }
        if piece & (FLUSH | TAKE) != 0 {
            stream.append(&mut part);
        }
        if piece & FLUSH != 0 {
            flushed = true;
            let status = feed(&mut decoder, &stream[fed..], &mut decoded);
            assert_eq!(status, Status::NeedsInput);
            fed = stream.len();
            let written = data.len() - rest.len();
            assert!(
                decoded == data[..written],
                "{options:?}: {} of {written} bytes after a flush",
                decoded.len()
            );
        }
    }
    encoder.write(rest, &mut part);
    assert_eq!(encoder.total_in(), data.len() as u64);
    encoder.finish(&mut part);
    stream.append(&mut part);
    let status = feed(&mut decoder, &stream[fed..], &mut decoded);
    assert_eq!(status, Status::Done);
    assert!(decoded == data, "{options:?}: other data in pieces");
    // The encoder cannot use a budget, as it never has all the data.
    let expected = match options.block_budget.take() {
        Some(_) => xz::compress_with(&data, &options),
        None => whole,
    };
    assert!(
        flushed || stream == expected,
        "{options:?}: the output depends on the pieces"
    );
}
