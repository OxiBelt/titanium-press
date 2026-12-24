//! Helpers of the xz tests: what every decoder must make of a stream,
//! a writer of streams and random streams.

pub(crate) mod random;
pub(crate) mod writer;

use titanium_press::deflate::DecodeError;
use titanium_press::xz::{DecodeOptions, Decoder, decompress};

use super::drive;

pub(crate) fn opts() -> DecodeOptions {
    DecodeOptions::default()
}

/// Asserts what the one-shot decoder and the streaming decoder with
/// several splits make of `input`.
pub(crate) fn check_with(
    input: &[u8],
    options: DecodeOptions,
    expected: &Result<Vec<u8>, DecodeError>,
) {
    let same = |got: &Result<Vec<u8>, DecodeError>, how: &str| {
        let len = |r: &Result<Vec<u8>, _>| r.as_ref().map(Vec::len).map_err(Clone::clone);
        assert_eq!(len(got), len(expected), "{how}");
        assert!(got == expected, "{how}: other data");
    };
    same(&decompress(input, &options), "one-shot");
    for (cuts, outs) in [
        (&[1usize][..], &[1usize][..]),
        (&[2, 0, 9, 700], &[3, 0, 40_000]),
        (&[1 << 16], &[1000]),
        (&[input.len().max(1)], &[1 << 20]),
    ] {
        let got = drive(&mut Decoder::with_options(options), input, cuts, outs);
        same(&got, &format!("streaming, {cuts:?} to {outs:?}"));
    }
}

pub(crate) fn decodes(input: &[u8], expected: &[u8]) {
    check_with(input, opts(), &Ok(expected.to_vec()));
}

pub(crate) fn fails(input: &[u8], error: impl Into<DecodeError>) {
    check_with(input, opts(), &Err(error.into()));
}
