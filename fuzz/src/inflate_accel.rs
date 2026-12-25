//! `inflate_accel`: the accelerated decoder backends against the portable
//! code, over any bytes.

use titanium_press::accel::{self, Policy};
use titanium_press::deflate::{self, DecodeError, InflateOptions, Inflater, Level, Status};
use titanium_press::{gzip, zlib};

use crate::input::Input;
use crate::policies::{POLICIES, Restore, mixed};
use crate::stream::{
    Decode, Encoder, MAX_OUTPUT, MAX_STREAM, MAX_UNLIMITED, inflate_options, level,
};

/// The most bytes of data compressed into a stream to decode.
const MAX_SOURCE: usize = 1 << 16;

/// The most calls of a streaming decode; a run stops there (the same way
/// under every policy).
const MAX_CALLS: usize = 1 << 16;

/// The largest output buffer of a streaming call.
const MAX_SLICE: usize = 3000;

/// What an output buffer holds before a call.
const CANARY: u8 = 0xa5;

/// What a streaming decode did: each call's result (consumed, produced,
/// status) and the output.
#[derive(PartialEq, Eq)]
struct Run {
    calls: Vec<Result<(usize, usize, Status), DecodeError>>,
    output: Vec<u8>,
}

/// The container to decode and its parameters.
struct Config<'a> {
    /// 0: raw DEFLATE, 1: zlib, 2: gzip.
    container: usize,
    options: InflateOptions,
    /// The zlib preset dictionary.
    dictionary: Option<&'a [u8]>,
}

impl Config<'_> {
    fn one_shot(&self, stream: &[u8]) -> Result<Vec<u8>, DecodeError> {
        match (self.container, self.dictionary) {
            (0, _) => deflate::inflate(stream, &self.options),
            (1, Some(dict)) => zlib::decompress_with_dictionary(stream, dict, &self.options),
            (1, None) => zlib::decompress(stream, &self.options),
            _ => gzip::decompress(stream, &self.options),
        }
    }

    fn decoder(&self) -> Box<dyn Decode> {
        match self.container {
            0 => Box::new(Inflater::with_options(self.options)),
            1 => {
                let mut decoder = zlib::Decoder::with_options(self.options);
                if let Some(dict) = self.dictionary {
                    decoder.set_dictionary(dict);
                }
                Box::new(decoder)
            }
            _ => Box::new(gzip::Decoder::with_options(self.options)),
        }
    }

    /// `source` compressed into this container.
    fn compress(&self, source: &[u8], level: Level) -> Vec<u8> {
        let mut encoder = match (self.container, self.dictionary) {
            (0, _) => Encoder::Raw(deflate::Deflater::new(level)),
            (1, Some(dict)) => Encoder::Zlib(zlib::Encoder::with_dictionary(level, dict)),
            (1, None) => Encoder::Zlib(zlib::Encoder::new(level)),
            _ => Encoder::Gzip(gzip::Encoder::new(level)),
        };
        let mut stream = Vec::new();
        encoder.write(source, &mut stream);
        encoder.finish(&mut stream);
        stream
    }

    /// Decodes `stream` with a streaming decoder, call number `k` offering
    /// the next `in_sizes[k]` bytes (cycled, at least one) of what is left
    /// and a new buffer of exactly `out_sizes[k] % MAX_SLICE + 1` bytes
    /// (cycled), under `policy(k)`. Stops at the end of the stream, at the
    /// end of the input, at an error or after [`MAX_CALLS`] calls.
    ///
    /// Checks that a call consumes and produces no more than it was
    /// offered and writes nothing past the output limit.
    fn stream(
        &self,
        stream: &[u8],
        in_sizes: &[u16],
        out_sizes: &[u16],
        policy: impl Fn(usize) -> Policy,
    ) -> Run {
        let mut decoder = self.decoder();
        let mut run = Run {
            calls: Vec::new(),
            output: Vec::new(),
        };
        let mut pos = 0;
        for call in 0..MAX_CALLS {
            let take = usize::from(in_sizes[call % in_sizes.len()]).max(1);
            let piece = &stream[pos..stream.len().min(pos + take)];
            let size = usize::from(out_sizes[call % out_sizes.len()]) % MAX_SLICE + 1;
            // A buffer of its own, of exactly this size, so that
            // AddressSanitizer reports a write or read past its end.
            let mut buffer = vec![CANARY; size].into_boxed_slice();
            let room = self
                .options
                .max_output
                .map(|max| max.saturating_sub(decoder.total_out()));
            accel::set_policy(policy(call));
            let p = match decoder.decompress(piece, &mut buffer) {
                Ok(p) => p,
                Err(error) => {
                    run.calls.push(Err(error));
                    break;
                }
            };
            assert!(p.consumed <= piece.len() && p.produced <= size, "{p:?}");
            if let Some(room) = room.and_then(|r| usize::try_from(r).ok())
                && room < size
            {
                assert!(
                    buffer[room..].iter().all(|&b| b == CANARY),
                    "written past the output limit"
                );
            }
            run.output.extend_from_slice(&buffer[..p.produced]);
            pos += p.consumed;
            run.calls.push(Ok((p.consumed, p.produced, p.status)));
            if p.status == Status::Done || p.status == Status::NeedsInput && pos == stream.len() {
                break;
            }
        }
        run
    }
}

/// 16-bit sizes from `field`, two bytes each, big-endian (a last odd byte
/// is the high byte); `default` when the field is empty.
fn sizes(field: &[u8], default: u16) -> Vec<u16> {
    if field.is_empty() {
        return vec![default];
    }
    field
        .chunks(2)
        .map(|c| u16::from_be_bytes([c[0], c.get(1).copied().unwrap_or(0)]))
        .collect()
}

/// `rest` with copies: a byte with its top two bits set copies earlier
/// bytes instead of standing for itself, so that the encoder finds long
/// matches. At most [`MAX_SOURCE`] bytes.
pub(crate) fn source(rest: &[u8]) -> Vec<u8> {
    let mut source = Vec::new();
    for (k, &b) in rest.iter().enumerate() {
        if source.len() >= MAX_SOURCE {
            break;
        }
        if b & 0xc0 == 0xc0 && !source.is_empty() {
            let distance = (usize::from(b & 0x3f) + 1 + k % 7).min(source.len());
            let len = usize::from(rest[(k + 1) % rest.len()]) + 3;
            for _ in 0..len {
                source.push(source[source.len() - distance]);
            }
        } else {
            source.push(b);
        }
    }
    source.truncate(MAX_SOURCE);
    source
}

/// Decodes a raw DEFLATE, zlib or gzip stream under the portable policy,
/// every kind of acceleration allowed, without SIMD and without the
/// dedicated instructions (`policies::POLICIES`), and checks that every
/// policy gives the same result as the portable code:
///
/// - the one-shot functions return the same output or the same error;
/// - a streaming decoder fed fuzzed input pieces and exact-size output
///   buffers returns the same progress (consumed, produced, status) or
///   the same error on every call, and the same output, also when the
///   policy changes on every call; it never writes past the output limit.
///
/// The stream is the input itself, or data from the input (with copies,
/// see `source`) compressed by titanium-press, then optionally corrupted
/// and truncated.
///
/// Input: the container (byte modulo 3: raw, zlib, gzip), options (see
/// `stream::inflate_options`), a mode byte (bit 0: compress the data;
/// bit 1: corrupt it; bit 2: truncate it), the level byte, for zlib a
/// byte whose low bit selects a dictionary and the dictionary (8-bit
/// length-prefixed), the input piece sizes and output buffer sizes (8-bit
/// length-prefixed fields of 16-bit big-endian sizes), eight bytes of
/// per-call policy choices, a count (byte modulo 8) of corruptions, each
/// a 16-bit position and a byte to XOR, a 16-bit truncation length, then
/// the stream or the data.
pub fn inflate_accel(data: &[u8]) {
    let _restore = Restore::new();
    let mut input = Input::new(data);
    let container = input.choose(3);
    let options = inflate_options(&mut input, data.len());
    let mode = input.byte();
    let level = level(&mut input);
    let dictionary = (container == 1 && input.bool()).then(|| input.short_field());
    let in_sizes = sizes(input.short_field(), u16::MAX);
    let out_sizes = sizes(input.short_field(), MAX_SLICE as u16 - 1);
    let bits = u64::from(input.u32()) << 32 | u64::from(input.u32());
    let corruptions: Vec<(u16, u8)> = (0..input.choose(8))
        .map(|_| (input.u16(), input.byte()))
        .collect();
    let truncate = input.u16();
    let rest = input.rest();
    if rest.len() > MAX_STREAM {
        return;
    }
    let mut config = Config {
        container,
        options,
        dictionary,
    };
    let stream = if mode & 1 == 0 {
        rest.to_vec()
    } else {
        accel::set_policy(Policy::PORTABLE);
        let mut stream = config.compress(&source(rest), level);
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
    // Data compressed at level 0 can make a stream longer than the input
    // that `inflate_options` was told about.
    if stream.len() > MAX_UNLIMITED {
        config.options.max_output.get_or_insert(MAX_OUTPUT);
    }

    accel::set_policy(Policy::PORTABLE);
    let expected = config.one_shot(&stream);
    for policy in &POLICIES[1..] {
        accel::set_policy(*policy);
        assert!(
            config.one_shot(&stream) == expected,
            "one-shot result under {policy:?} differs"
        );
    }
    let expected = config.stream(&stream, &in_sizes, &out_sizes, |_| Policy::PORTABLE);
    for policy in &POLICIES[1..] {
        let run = config.stream(&stream, &in_sizes, &out_sizes, |_| *policy);
        check_runs(&run, &expected, &format!("{policy:?}"));
    }
    let run = config.stream(&stream, &in_sizes, &out_sizes, |call| mixed(bits, call));
    check_runs(&run, &expected, "a policy per call");
}

/// Checks that `run` did what `expected`, the portable run, did.
fn check_runs(run: &Run, expected: &Run, label: &str) {
    if run == expected {
        return;
    }
    let call = run
        .calls
        .iter()
        .zip(&expected.calls)
        .position(|(a, b)| a != b);
    match call {
        Some(k) => panic!(
            "streaming under {label}: call {k} gave {:?}, the portable code {:?}",
            run.calls[k], expected.calls[k]
        ),
        None if run.calls.len() != expected.calls.len() => panic!(
            "streaming under {label}: {} calls, the portable code {}",
            run.calls.len(),
            expected.calls.len()
        ),
        None => {
            let at = run
                .output
                .iter()
                .zip(&expected.output)
                .position(|(a, b)| a != b);
            panic!("streaming under {label}: output differs at {at:?}");
        }
    }
}
