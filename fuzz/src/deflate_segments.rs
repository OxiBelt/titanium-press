//! `deflate_segments`: encoders that each compress one segment of the
//! input against one that compresses all of it, over any data.

use std::sync::LazyLock;

use titanium_press::deflate::{self, Deflater, InflateOptions, Level};

use crate::input::Input;
use crate::split;

/// The most bytes of data a run compresses in each of the two segments:
/// the rest of the first one is zeros.
const MAX_DATA: usize = 1 << 16;

/// The zeros before the data.
const FILLER: usize = Deflater::SEGMENT_LEN - MAX_DATA;

/// An encoder that has taken the zeros, and its output for them. A run
/// starts from a copy, which is much faster than to compress them again.
struct Start {
    level: Level,
    encoder: Deflater,
    out: Vec<u8>,
}

/// One for each level from 1 to 9.
static STARTS: LazyLock<Vec<Start>> = LazyLock::new(|| {
    (1..=9)
        .filter_map(Level::new)
        .map(|level| {
            let mut encoder = Deflater::new(level);
            let mut out = Vec::new();
            encoder.write(&vec![0; FILLER], &mut out);
            Start {
                level,
                encoder,
                out,
            }
        })
        .collect()
});

/// Compresses data that crosses the end of the first segment
/// ([`Deflater::SEGMENT_LEN`]) with one encoder, in pieces from the input,
/// and with an encoder for each segment, the second of which only knows
/// the 32 KiB before its own, and checks that:
///
/// - the outputs of the latter, joined, are the output of the former;
/// - it decodes back to the data.
///
/// Input: the level (byte modulo 9, plus one), a repeat count (byte modulo
/// 8, plus one), the piece sizes (8-bit length-prefixed field), the end of
/// the first segment (16-bit length-prefixed field), which is repeated to
/// 64 KiB before it, and what follows the segment, repeated. The piece
/// sizes count from the start of the field on.
pub fn deflate_segments(data: &[u8]) {
    let mut input = Input::new(data);
    let start = &STARTS[input.choose(9)];
    let repeat = input.choose(8) + 1;
    let sizes = input.short_field();
    let last = input.field();
    let rest = input.rest();

    let last = if last.is_empty() { &[0] } else { last };
    let skip = last.len() - MAX_DATA % last.len();
    let mut data: Vec<u8> = (last.iter().copied().cycle().skip(skip))
        .take(MAX_DATA)
        .collect();
    let len = (rest.len() * repeat).min(MAX_DATA);
    data.extend(rest.iter().copied().cycle().take(len));
    let (first, second) = data.split_at(MAX_DATA);

    let mut encoder = start.encoder.clone();
    let mut one = start.out.clone();
    let (repeated, pieces) = data.split_at(MAX_DATA - last.len());
    encoder.write(repeated, &mut one);
    for piece in split(pieces, sizes) {
        encoder.write(piece, &mut one);
    }
    encoder.finish(&mut one);

    let mut encoder = start.encoder.clone();
    let mut joined = start.out.clone();
    encoder.write(first, &mut joined);
    if second.is_empty() {
        encoder.finish(&mut joined);
    } else {
        encoder.flush(&mut joined);
        let mut encoder = Deflater::with_dictionary(start.level, first);
        encoder.write(second, &mut joined);
        encoder.finish(&mut joined);
    }
    assert!(
        one == joined,
        "{:?}: the joined output differs",
        start.level
    );

    let decoded = deflate::inflate(&one, &InflateOptions::default()).unwrap();
    assert!(decoded.strip_prefix(&*vec![0; FILLER]) == Some(&data[..]));
}
