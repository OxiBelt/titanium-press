//! `deflate_accel`: the accelerated encoder backends against the portable
//! code, over any data.

use titanium_press::accel::{self, Policy};
use titanium_press::deflate::{self, Deflater, InflateOptions, Level};
use titanium_press::{gzip, zlib};

use crate::input::Input;
use crate::policies::{POLICIES, Restore, mixed};
use crate::split;
use crate::stream::{Encoder, level};

/// The most bytes of data a run compresses.
const MAX_DATA: usize = 1 << 16;

/// What a run encodes with.
struct Config<'a> {
    /// 0: raw DEFLATE, 1: zlib, 2: gzip.
    container: usize,
    level: Level,
    /// The zlib preset dictionary.
    dictionary: Option<&'a [u8]>,
}

impl Config<'_> {
    fn encoder(&self) -> Encoder {
        match (self.container, self.dictionary) {
            (0, _) => Encoder::Raw(Deflater::new(self.level)),
            (1, Some(dict)) => Encoder::Zlib(zlib::Encoder::with_dictionary(self.level, dict)),
            (1, None) => Encoder::Zlib(zlib::Encoder::new(self.level)),
            _ => Encoder::Gzip(gzip::Encoder::new(self.level)),
        }
    }

    /// The one-shot encoding of `data`, without a dictionary.
    fn one_shot(&self, data: &[u8]) -> Option<Vec<u8>> {
        match (self.container, self.dictionary) {
            (0, _) => Some(deflate::deflate(data, self.level)),
            (1, None) => Some(zlib::compress(data, self.level)),
            (2, _) => Some(gzip::compress(data, self.level)),
            _ => None,
        }
    }

    fn decode(&self, stream: &[u8]) -> Vec<u8> {
        let options = InflateOptions::default();
        match (self.container, self.dictionary) {
            (0, _) => deflate::inflate(stream, &options),
            (1, Some(dict)) => zlib::decompress_with_dictionary(stream, dict, &options),
            (1, None) => zlib::decompress(stream, &options),
            _ => gzip::decompress(stream, &options),
        }
        .unwrap()
    }

    /// Compresses `pieces` with one encoder, writing each piece and
    /// flushing after piece `i` when bit `i` of `flushes` is set; step
    /// number `k` of the run (creating the encoder, each write, each
    /// flush, finishing) runs under `policy(k)`.
    fn compress(
        &self,
        pieces: &[&[u8]],
        flushes: &[u8],
        policy: impl Fn(usize) -> Policy,
    ) -> Vec<u8> {
        let mut step = 0;
        let mut next = || {
            accel::set_policy(policy(step));
            step += 1;
        };
        next();
        let mut encoder = self.encoder();
        let mut out = Vec::new();
        for (i, piece) in pieces.iter().enumerate() {
            next();
            encoder.write(piece, &mut out);
            if flushed(flushes, i) {
                next();
                encoder.flush(&mut out);
            }
        }
        next();
        encoder.finish(&mut out);
        out
    }
}

/// Whether bit `i` of `flushes` is set.
fn flushed(flushes: &[u8], i: usize) -> bool {
    flushes.get(i / 8).is_some_and(|f| f >> (i % 8) & 1 != 0)
}

/// Compresses data from the input with the raw DEFLATE, zlib or gzip
/// encoder, at a level, with an optional zlib dictionary and with input
/// pieces and sync flushes from the input, under the portable policy,
/// every kind of acceleration allowed, without SIMD and without the
/// dedicated instructions (`policies::POLICIES`), and under a policy that
/// changes on every write and flush; and checks that:
///
/// - every policy gives exactly the portable code's output;
/// - the one-shot function (where one exists) gives the same output
///   under every policy, which is the streaming output when there are no
///   flushes;
/// - the output decodes back to the data.
///
/// Input: the container (byte modulo 3: raw, zlib, gzip), the level byte,
/// a repeat count (byte modulo 8, plus one), the piece sizes and flush
/// bits (8-bit length-prefixed fields; bit `i` of the flush bits flushes
/// after piece `i`), eight bytes of per-step policy choices, for zlib a
/// byte whose low bit selects a dictionary and the dictionary (8-bit
/// length-prefixed); then the data, repeated.
pub fn deflate_accel(data: &[u8]) {
    let _restore = Restore::new();
    let mut input = Input::new(data);
    let container = input.choose(3);
    let level = level(&mut input);
    let repeat = input.choose(8) + 1;
    let sizes = input.short_field();
    let flushes = input.short_field();
    let bits = u64::from(input.u32()) << 32 | u64::from(input.u32());
    let dictionary = (container == 1 && input.bool()).then(|| input.short_field());
    let rest = input.rest();
    let len = (rest.len() * repeat).min(MAX_DATA);
    let data: Vec<u8> = rest.iter().copied().cycle().take(len).collect();
    let config = Config {
        container,
        level,
        dictionary,
    };
    let pieces = split(&data, sizes);

    let expected = config.compress(&pieces, flushes, |_| Policy::PORTABLE);
    for policy in &POLICIES[1..] {
        let out = config.compress(&pieces, flushes, |_| *policy);
        assert!(out == expected, "{level:?} under {policy:?} differs");
    }
    let out = config.compress(&pieces, flushes, |step| mixed(bits, step));
    assert!(out == expected, "{level:?} with a policy per step differs");

    accel::set_policy(Policy::PORTABLE);
    if let Some(one_shot) = config.one_shot(&data) {
        for policy in &POLICIES[1..] {
            accel::set_policy(*policy);
            assert!(
                config.one_shot(&data).as_ref() == Some(&one_shot),
                "one-shot {level:?} under {policy:?} differs"
            );
        }
        if !(0..pieces.len()).any(|i| flushed(flushes, i)) {
            assert!(expected == one_shot, "streaming and one-shot output differ");
        }
    }

    accel::set_policy(Policy::ACCELERATED);
    assert!(config.decode(&expected) == data, "{level:?} round trip");
}
