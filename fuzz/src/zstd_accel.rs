//! `zstd_accel`: the accelerated backends of the Zstandard encoder and
//! decoder against the portable code.

use titanium_press::accel::{self, Policy};
use titanium_press::deflate::{DecodeError, Progress};
use titanium_press::zstd::{self, DecodeOptions, Level};

use crate::inflate_accel::source;
use crate::input::Input;
use crate::policies::{POLICIES, Restore, mixed};
use crate::stream::{Decode, MAX_OUTPUT, MAX_STREAM, check_agree, decode_split};
use crate::zstd_roundtrip::LEVELS;

/// A decoder that sets the policy before each call, from two bits of
/// `bits` ([`mixed`]).
struct Mixed {
    decoder: zstd::Decoder,
    bits: u64,
    calls: usize,
}

impl Decode for Mixed {
    fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        accel::set_policy(mixed(self.bits, self.calls));
        self.calls += 1;
        self.decoder.decompress(input, output)
    }
    fn total_out(&self) -> u64 {
        self.decoder.total_out()
    }
    fn is_done(&self) -> bool {
        self.decoder.is_done()
    }
}

/// Compresses data from the input under every policy, and checks that this
/// gives the same bytes. Decodes a Zstandard stream under the portable
/// policy, with every kind of acceleration allowed, without SIMD and without
/// the dedicated instructions (`policies::POLICIES`), and checks that every
/// policy gives the output or the error of the portable code, as does a
/// [`zstd::Decoder`] fed fuzzed input pieces and output slices under a
/// policy that changes on every call.
///
/// The stream is the input itself, or that compressed data (with copies, see
/// `inflate_accel::source`), optionally corrupted and truncated.
///
/// Input: a mode byte (bit 0: compress the data; bit 1: corrupt it; bit 2:
/// truncate it), the level (byte modulo 16, one of `zstd_roundtrip::LEVELS`),
/// the output limit (16-bit, or 1 MiB if it is 0), the input piece and output
/// slice sizes (8-bit length-prefixed), eight bytes of per-call policy
/// choices, a count (byte modulo 8) of corruptions, each a 16-bit position
/// and a byte to XOR, a 16-bit truncation length, then the stream or the
/// data.
pub fn zstd_accel(data: &[u8]) {
    let _restore = Restore::new();
    let mut input = Input::new(data);
    let mode = input.byte();
    let level = Level::new(*input.pick(&LEVELS)).unwrap();
    let options = DecodeOptions {
        max_output: match input.u16() {
            0 => Some(MAX_OUTPUT),
            limit => Some(u64::from(limit)),
        },
        ..DecodeOptions::default()
    };
    let in_sizes = input.short_field();
    let out_sizes = input.short_field();
    let bits = u64::from(input.u32()) << 32 | u64::from(input.u32());
    let corruptions: Vec<(u16, u8)> = (0..input.choose(8))
        .map(|_| (input.u16(), input.byte()))
        .collect();
    let truncate = input.u16();
    let rest = input.rest();
    if rest.len() > MAX_STREAM {
        return;
    }
    let stream = if mode & 1 == 0 {
        rest.to_vec()
    } else {
        accel::set_policy(Policy::PORTABLE);
        let source = source(rest);
        let mut stream = zstd::compress(&source, level);
        for policy in &POLICIES[1..] {
            accel::set_policy(*policy);
            assert!(
                zstd::compress(&source, level) == stream,
                "compressed under {policy:?} differs"
            );
        }
        if mode & 2 != 0 {
            for &(at, x) in &corruptions {
                let len = stream.len();
                stream[usize::from(at) % len] ^= x;
            }
        }
        if mode & 4 != 0 {
            stream.truncate(usize::from(truncate) % stream.len());
        }
        stream
    };

    accel::set_policy(Policy::PORTABLE);
    let expected = zstd::decompress(&stream, &options);
    for policy in &POLICIES[1..] {
        accel::set_policy(*policy);
        assert!(
            zstd::decompress(&stream, &options) == expected,
            "one-shot result under {policy:?} differs"
        );
    }
    let mut decoder = Mixed {
        decoder: zstd::Decoder::with_options(options),
        bits,
        calls: 0,
    };
    let streaming = decode_split(
        &mut decoder,
        &stream,
        in_sizes,
        out_sizes,
        options.max_output,
    );
    check_agree(&expected, &streaming, options.max_output);
}
