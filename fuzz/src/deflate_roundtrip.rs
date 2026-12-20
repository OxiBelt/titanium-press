//! `deflate_roundtrip`: the DEFLATE, zlib and gzip encoders over any data.

use titanium_press::deflate::{
    self, DecodeError, Deflater, InflateOptions, Inflater, Level, Status,
};
use titanium_press::{gzip, zlib};

use crate::input::Input;
use crate::split;
use crate::stream::{Decode, decode_split, level};

/// The most bytes of data a run compresses.
const MAX_DATA: usize = 1 << 16;

/// An encoder of one of the three containers.
#[derive(Clone)]
enum Encoder {
    Raw(Deflater),
    Zlib(zlib::Encoder),
    Gzip(gzip::Encoder),
}

impl Encoder {
    fn write(&mut self, input: &[u8], output: &mut Vec<u8>) {
        match self {
            Self::Raw(e) => e.write(input, output),
            Self::Zlib(e) => e.write(input, output),
            Self::Gzip(e) => e.write(input, output),
        }
    }

    fn flush(&mut self, output: &mut Vec<u8>) {
        match self {
            Self::Raw(e) => e.flush(output),
            Self::Zlib(e) => e.flush(output),
            Self::Gzip(e) => e.flush(output),
        }
    }

    fn finish(self, output: &mut Vec<u8>) {
        match self {
            Self::Raw(e) => e.finish(output),
            Self::Zlib(e) => e.finish(output),
            Self::Gzip(e) => e.finish(output),
        }
    }

    fn total_in(&self) -> u64 {
        match self {
            Self::Raw(e) => e.total_in(),
            Self::Zlib(e) => e.total_in(),
            Self::Gzip(e) => e.total_in(),
        }
    }
}

/// What a run encodes with.
struct Config<'a> {
    container: usize,
    level: Level,
    /// The zlib preset dictionary.
    dictionary: Option<&'a [u8]>,
    /// The gzip header fields, when not the default.
    header: Option<gzip::EncoderBuilder>,
}

impl Config<'_> {
    fn encoder(&self) -> Encoder {
        match (self.container, self.dictionary, &self.header) {
            (0, ..) => Encoder::Raw(Deflater::new(self.level)),
            (1, Some(dict), _) => Encoder::Zlib(zlib::Encoder::with_dictionary(self.level, dict)),
            (1, None, _) => Encoder::Zlib(zlib::Encoder::new(self.level)),
            (_, _, Some(header)) => Encoder::Gzip(header.build(self.level)),
            (_, _, None) => Encoder::Gzip(gzip::Encoder::new(self.level)),
        }
    }

    /// The one-shot encoding of `data`, for the configurations that have
    /// one.
    fn one_shot(&self, data: &[u8]) -> Option<Vec<u8>> {
        match (self.container, self.dictionary, &self.header) {
            (0, ..) => Some(deflate::deflate(data, self.level)),
            (1, None, _) => Some(zlib::compress(data, self.level)),
            (2, _, None) => Some(gzip::compress(data, self.level)),
            _ => None,
        }
    }

    fn decoder(&self) -> Box<dyn Decode> {
        match self.container {
            0 => Box::new(Inflater::new()),
            1 => Box::new(match self.dictionary {
                Some(dict) => zlib::Decoder::with_dictionary(dict),
                None => zlib::Decoder::new(),
            }),
            _ => Box::new(gzip::Decoder::new()),
        }
    }

    fn decode(&self, stream: &[u8]) -> Result<Vec<u8>, DecodeError> {
        let options = InflateOptions::default();
        match (self.container, self.dictionary) {
            (0, _) => deflate::inflate(stream, &options),
            (1, Some(dict)) => zlib::decompress_with_dictionary(stream, dict, &options),
            (1, None) => zlib::decompress(stream, &options),
            _ => gzip::decompress(stream, &options),
        }
    }
}

/// Reads gzip header fields from the input: the builder (`None` for the
/// default header) and the header a decoder must read back. A name or
/// comment with a zero byte must be refused at that byte; the part before
/// it is used.
fn gzip_header(
    input: &mut Input<'_>,
    level: Level,
) -> (Option<gzip::EncoderBuilder>, gzip::Header) {
    let mut expected = gzip::Header::default();
    expected.os = 255;
    expected.xfl = match level.get() {
        9 => 2,
        0 | 1 => 4,
        _ => 0,
    };
    let flags = input.byte();
    if flags == 0 {
        return (None, expected);
    }
    expected.mtime = input.u32();
    expected.os = input.byte();
    expected.header_crc = flags & 1 != 0;
    let mut builder = gzip::Encoder::builder()
        .mtime(expected.mtime)
        .os(expected.os)
        .header_crc(expected.header_crc);
    for (bit, field) in [(2, "name"), (4, "comment")] {
        if flags & bit == 0 {
            continue;
        }
        let mut value = input.short_field();
        let set = |b: gzip::EncoderBuilder, v: &[u8]| match field {
            "name" => b.name(v),
            _ => b.comment(v),
        };
        builder = match set(builder.clone(), value) {
            Ok(builder) => builder,
            Err(error) => {
                let zero = value.iter().position(|&b| b == 0);
                assert_eq!((error.field(), Some(error.position())), (field, zero));
                value = &value[..error.position()];
                set(builder, value).unwrap()
            }
        };
        let slot = match field {
            "name" => &mut expected.name,
            _ => &mut expected.comment,
        };
        *slot = Some(value.to_vec());
    }
    (Some(builder), expected)
}

/// Feeds `stream` to `decoder` and appends the output to `out`; returns
/// the last status.
fn feed(decoder: &mut dyn Decode, mut stream: &[u8], out: &mut Vec<u8>) -> Status {
    let mut buffer = [0u8; 4096];
    loop {
        let p = decoder.decompress(stream, &mut buffer).unwrap();
        out.extend_from_slice(&buffer[..p.produced]);
        stream = &stream[p.consumed..];
        if p.status != Status::NeedsOutput {
            assert!(stream.is_empty());
            return p.status;
        }
    }
}

/// Compresses data from the input with the raw DEFLATE, zlib or gzip
/// encoder, at a level, with a zlib dictionary or gzip header fields and
/// with input pieces and sync flushes from the input, and checks that:
///
/// - the output decodes back to the data, one-shot and streaming, and the
///   gzip header fields read back unchanged;
/// - after each flush, the output so far decodes to all the data so far;
/// - without flushes, the output is the same as one write of the whole
///   data (and as the one-shot function, where one exists).
///
/// Input: the container (byte modulo 3), the level byte, a repeat count
/// (byte modulo 8, plus one), the piece sizes and flush bits (8-bit
/// length-prefixed fields; bit `i` of the flush bits flushes after piece
/// `i`), for zlib a byte whose low bit selects a dictionary and the
/// dictionary (8-bit length-prefixed), for gzip a flags byte (0: default
/// header; bits 0, 1 and 2: header CRC, name, comment), the mtime, the OS
/// byte, the name and the comment; then the data, repeated.
pub fn deflate_roundtrip(data: &[u8]) {
    let mut input = Input::new(data);
    let container = input.choose(3);
    let level = level(&mut input);
    let repeat = input.choose(8) + 1;
    let sizes = input.short_field();
    let flushes = input.short_field();
    let mut config = Config {
        container,
        level,
        dictionary: None,
        header: None,
    };
    let mut expected_header = None;
    match container {
        1 if input.bool() => config.dictionary = Some(input.short_field()),
        2 => {
            let (builder, expected) = gzip_header(&mut input, level);
            config.header = builder;
            expected_header = Some(expected);
        }
        _ => {}
    }
    let rest = input.rest();
    let len = (rest.len() * repeat).min(MAX_DATA);
    let data: Vec<u8> = rest.iter().copied().cycle().take(len).collect();

    let mut encoder = config.encoder();
    let reference = encoder.clone();
    let mut decoder = config.decoder();
    let (mut out, mut decoded, mut fed, mut written) = (Vec::new(), Vec::new(), 0, 0);
    let mut flushed = false;
    for (i, piece) in split(&data, sizes).into_iter().enumerate() {
        encoder.write(piece, &mut out);
        written += piece.len();
        if flushes.get(i / 8).is_some_and(|f| f >> (i % 8) & 1 != 0) {
            encoder.flush(&mut out);
            flushed = true;
            assert_eq!(
                feed(&mut *decoder, &out[fed..], &mut decoded),
                Status::NeedsInput
            );
            fed = out.len();
            assert!(decoded == data[..written], "flush after {written} bytes");
        }
    }
    assert_eq!(encoder.total_in(), data.len() as u64);
    encoder.finish(&mut out);
    assert_eq!(feed(&mut *decoder, &out[fed..], &mut decoded), Status::Done);
    assert!(decoded == data, "streaming decode differs");
    assert!(config.decode(&out).as_deref() == Ok(&data[..]), "{level:?}");
    let mut decoder = config.decoder();
    let again = decode_split(&mut *decoder, &out, sizes, flushes, None);
    assert!(again.as_deref() == Ok(&data[..]));

    if let Some(expected) = &expected_header {
        let mut decoder = gzip::Decoder::new();
        feed(&mut decoder, &out, &mut Vec::new());
        assert_eq!(decoder.header(), Some(expected));
    }

    if !flushed {
        let mut whole = Vec::new();
        let mut single = reference;
        single.write(&data, &mut whole);
        single.finish(&mut whole);
        assert!(out == whole, "output depends on the input split");
        if let Some(one_shot) = config.one_shot(&data) {
            assert!(out == one_shot, "streaming and one-shot output differ");
        }
    }
}
