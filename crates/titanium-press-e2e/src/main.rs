//! The titanium-press peer of the Docker end-to-end tests (`tests/e2e/`).
//!
//! The harness runs this binary in a container, with the data on standard
//! input and the result on standard output, against the reference tools of
//! each format:
//!
//! - `capabilities`: what the peer can do, one `compress:<format>` or
//!   `decompress:<format>` line per operation and one `pool:<format>` line
//!   per format of the `pool` command, with the format names of
//!   [`Format::name`]. The harness runs the titanium-press scenarios of these
//!   operations and keeps the others pending (`tests/e2e/README.md`);
//! - `version`: the peer's version;
//! - `compress <format>`: compresses standard input to standard output;
//! - `decompress <format>`: decompresses standard input to standard output;
//! - `pool <high | low> <descending | ascending> <running>`: runs a batch of
//!   such operations through the pools ([`pool`]).
//!
//! The peer compresses and decompresses every format but raw DEFLATE:
//! `gzip`, `zlib`, `zstd`, `brotli`, `dcz`, `dcb`, `xz`, `bzip2` and `lz4`. It
//! streams through the `std::io` adapters with fixed-size buffers at the
//! default level. Longer data becomes several Zstandard frames. Decompression
//! reads every member of a gzip stream, every xz and bzip2 stream and every
//! Zstandard and LZ4 frame, and fails on truncated input and on bytes after
//! the stream. Every other operation is refused.

mod pool;

use std::io::{self, BufRead, BufReader, Read, Write};
use std::num::NonZeroU64;
use std::process::ExitCode;

use titanium_press::checksum::Sha256;
use titanium_press::deflate::{DecodeError, Level};
use titanium_press::dictionary::Dictionary;
use titanium_press::io::{DecodeReader, EncodeWriter};
use titanium_press::pool::{PriorityOrder, QueryOptions};
use titanium_press::stream::{Decode, Encode};
use titanium_press::{Format, brotli, bzip2, dcb, dcz, gzip, lz4, xz, zlib, zstd};

/// What the peer can do, in the harness's names.
const CAPABILITIES: &[&str] = &[
    "compress:gzip",
    "decompress:gzip",
    "compress:zlib",
    "decompress:zlib",
    "compress:zstd",
    "decompress:zstd",
    "compress:brotli",
    "decompress:brotli",
    "compress:xz",
    "decompress:xz",
    "compress:bzip2",
    "decompress:bzip2",
    "compress:lz4",
    "decompress:lz4",
    "compress:dcb",
    "decompress:dcb",
    "compress:dcz",
    "decompress:dcz",
    "pool:dcb",
    "pool:dcz",
    "pool:gzip",
    "pool:zlib",
];

const USAGE: &str = "usage: titanium-press-e2e <capabilities | version | \
                     compress <format> | decompress <format> | \
                     pool <high | low> <descending | ascending> <running>>";

/// The size of the input buffer.
const BUFFER: usize = 64 * 1024;

/// The input of a Zstandard frame. Some inputs of the harness are longer.
const FRAME_SIZE: NonZeroU64 = NonZeroU64::new(200_000).unwrap();

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["capabilities"] => {
            for capability in CAPABILITIES {
                println!("{capability}");
            }
            ExitCode::SUCCESS
        }
        ["version"] => {
            println!("titanium-press-e2e {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        [operation @ ("compress" | "decompress"), format] => {
            let Ok(format) = format.parse::<Format>() else {
                eprintln!("unknown format `{format}`\n{USAGE}");
                return ExitCode::from(2);
            };
            let capability = format!("{operation}:{format}");
            if !CAPABILITIES.contains(&capability.as_str()) {
                eprintln!("titanium-press does not implement `{capability}` yet");
                return ExitCode::from(3);
            }
            let result = run(
                operation == &"compress",
                format,
                &mut io::stdin().lock(),
                &mut io::stdout().lock(),
            );
            report(&capability, result)
        }
        ["pool", api, order, running] => {
            let Some((api, options)) = pool_options(api, order, running) else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            let result = pool::run(
                api,
                options,
                &mut io::stdin().lock(),
                &mut io::stdout().lock(),
            );
            report("pool", result)
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn report(command: &str, result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("titanium-press-e2e {command}: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The arguments of `pool`.
fn pool_options(api: &str, order: &str, running: &str) -> Option<(pool::Api, QueryOptions)> {
    let api = match api {
        "high" => pool::Api::High,
        "low" => pool::Api::Low,
        _ => return None,
    };
    let order = match order {
        "descending" => PriorityOrder::Descending,
        "ascending" => PriorityOrder::Ascending,
        _ => return None,
    };
    let options = QueryOptions {
        max_running: running.parse().ok()?,
        order,
        ..QueryOptions::default()
    };
    Some((api, options))
}

/// The same deterministic raw dictionary as in `tests/e2e/e2e.py`.
fn dictionary() -> io::Result<Dictionary> {
    let bytes: Vec<u8> = (0..2048_u32)
        .flat_map(|i| Sha256::checksum(&i.to_be_bytes()))
        .collect();
    Dictionary::new(&bytes).map_err(io::Error::other)
}

/// Compresses or decompresses `input` to `output` in `format`.
fn run(
    compress: bool,
    format: Format,
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> io::Result<()> {
    let level = Level::DEFAULT;
    match (compress, format) {
        (true, Format::Gzip) => encode(gzip::Encoder::new(level), input, output),
        (true, Format::Zlib) => encode(zlib::Encoder::new(level), input, output),
        (true, Format::Zstd) => {
            let encoder = zstd::Encoder::builder()
                .checksum(true)
                .frame_size(Some(FRAME_SIZE));
            encode(encoder.build(zstd::Level::DEFAULT), input, output)
        }
        (true, Format::Dcb) => {
            let encoder = dcb::Encoder::new(dictionary()?.prepare(), dcb::EncodeOptions::default());
            encode(encoder.map_err(io::Error::other)?, input, output)
        }
        (true, Format::Dcz) => {
            let encoder = dcz::Encoder::new(dictionary()?.prepare(), dcz::EncodeOptions::default());
            encode(encoder.map_err(io::Error::other)?, input, output)
        }
        (true, Format::Brotli) => {
            let level = brotli::Level::DEFAULT;
            encode(brotli::Encoder::new(level), input, output)
        }
        (true, Format::Xz) => encode(xz::Encoder::new(xz::Level::DEFAULT), input, output),
        (true, Format::Bzip2) => {
            let encoder = bzip2::Encoder::new(bzip2::Level::DEFAULT);
            encode(encoder, input, output)
        }
        (true, Format::Lz4) => encode(lz4::Encoder::new(lz4::Level::DEFAULT), input, output),
        (false, Format::Gzip) => decode(gzip::Decoder::new(), input, output),
        (false, Format::Zlib) => decode(zlib::Decoder::new(), input, output),
        (false, Format::Zstd) => decode(zstd::Decoder::new(), input, output),
        (false, Format::Dcb) => {
            let decoder = dcb::Decoder::new(dictionary()?, dcb::DecodeOptions::default());
            decode(decoder.map_err(io::Error::other)?, input, output)
        }
        (false, Format::Dcz) => {
            let decoder = dcz::Decoder::new(dictionary()?, dcz::DecodeOptions::default());
            decode(decoder.map_err(io::Error::other)?, input, output)
        }
        (false, Format::Brotli) => decode(brotli::Decoder::new(), input, output),
        (false, Format::Xz) => decode(xz::Decoder::new(), input, output),
        (false, Format::Bzip2) => decode(bzip2::Decoder::new(), input, output),
        (false, Format::Lz4) => decode(lz4::Decoder::new(), input, output),
        // Every capability above needs its operation here.
        _ => Err(io::Error::other("no implementation in titanium-press-e2e")),
    }?;
    output.flush()
}

fn encode(encoder: impl Encode, input: &mut dyn Read, output: &mut dyn Write) -> io::Result<()> {
    let mut input = BufReader::with_capacity(BUFFER, input);
    let mut writer = EncodeWriter::new(output, encoder);
    io::copy(&mut input, &mut writer)?;
    writer.finish()?;
    Ok(())
}

fn decode(decoder: impl Decode, input: &mut dyn Read, output: &mut dyn Write) -> io::Result<()> {
    let input = BufReader::with_capacity(BUFFER, input);
    let mut reader = DecodeReader::new(input, decoder);
    io::copy(&mut reader, output)?;
    // A decoder of gzip, Zstandard, xz or bzip2 reads every member, frame or
    // stream and reports bytes that do not start one; a zlib or Brotli
    // decoder leaves what follows the stream.
    if !reader.into_inner().fill_buf()?.is_empty() {
        return Err(DecodeError::TrailingData.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::*;

    fn apply(compress: bool, format: Format, input: &[u8]) -> io::Result<Vec<u8>> {
        let mut output = Vec::new();
        run(compress, format, &mut &input[..], &mut output)?;
        Ok(output)
    }

    /// Mixed data longer than the buffers.
    fn sample() -> Vec<u8> {
        (0..300_000u32)
            .map(|i| ((i % 251) ^ (i / 1000)) as u8)
            .collect()
    }

    #[test]
    fn every_capability_round_trips() {
        for capability in CAPABILITIES {
            let (operation, name) = capability.split_once(':').unwrap();
            if operation == "pool" {
                continue; // See `pool::tests`.
            }
            let format: Format = name.parse().unwrap();
            for data in [Vec::new(), b"x".to_vec(), sample()] {
                let compressed = apply(true, format, &data).unwrap();
                if format != Format::Brotli {
                    // Brotli has no magic bytes.
                    assert_eq!(Format::detect(&compressed), Some(format));
                }
                assert_eq!(apply(false, format, &compressed).unwrap(), data, "{name}");
            }
        }
    }

    #[test]
    fn dictionary_slice_uses_the_dictionary() {
        let dictionary = dictionary().unwrap();
        let data = &dictionary.bytes()[512..65536 - 512];
        for format in [Format::Dcb, Format::Dcz] {
            let mut stream = apply(true, format, data).unwrap();
            assert!(stream.len() < data.len() / 8);
            assert_eq!(apply(false, format, &stream).unwrap(), data);
            // Corrupt the identifier before the body.
            stream[20] ^= 1;
            let error = apply(false, format, &stream).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData, "{format}");
        }
    }

    #[test]
    fn compresses_as_the_one_shot_functions() {
        let data = sample();
        let gzip = apply(true, Format::Gzip, &data).unwrap();
        assert_eq!(gzip, gzip::compress(&data, Level::DEFAULT));
        let zlib = apply(true, Format::Zlib, &data).unwrap();
        assert_eq!(zlib, zlib::compress(&data, Level::DEFAULT));
        let brotli = apply(true, Format::Brotli, &data).unwrap();
        assert_eq!(brotli, brotli::compress(&data, brotli::Level::DEFAULT));
        let xz = apply(true, Format::Xz, &data).unwrap();
        assert_eq!(xz, xz::compress(&data, xz::Level::DEFAULT));
        let bzip2 = apply(true, Format::Bzip2, &data).unwrap();
        assert_eq!(bzip2, bzip2::compress(&data, bzip2::Level::DEFAULT));
        let lz4 = apply(true, Format::Lz4, &data).unwrap();
        let options = lz4::EncodeOptions {
            content_size: false,
            ..lz4::EncodeOptions::default()
        };
        assert_eq!(lz4, lz4::compress(&data, &options));
    }

    #[test]
    fn compresses_to_several_zstandard_frames() {
        let data = sample();
        let stream = apply(true, Format::Zstd, &data).unwrap();
        // The second frame has the rest of the data.
        let start = stream.len() - apply(true, Format::Zstd, &data[200_000..]).unwrap().len();
        let first = apply(false, Format::Zstd, &stream[..start]).unwrap();
        assert_eq!(first, data[..200_000]);
        assert_eq!(Format::detect(&stream[start..]), Some(Format::Zstd));
    }

    #[test]
    fn decompresses_gzip_members_and_zstandard_frames() {
        let mut stream = gzip::compress(b"one ", Level::DEFAULT);
        stream.extend(gzip::compress(b"two", Level::BEST));
        assert_eq!(apply(false, Format::Gzip, &stream).unwrap(), b"one two");
        let mut stream = zstd::compress(b"one ", zstd::Level::DEFAULT);
        stream.extend(zstd::compress(b"two", zstd::Level::BEST));
        assert_eq!(apply(false, Format::Zstd, &stream).unwrap(), b"one two");
    }

    #[test]
    fn decompresses_xz_streams() {
        let mut file = xz::compress(b"one ", xz::Level::FASTEST);
        file.extend([0; 8]);
        file.extend(xz::compress(b"two", xz::Level::BEST));
        assert_eq!(apply(false, Format::Xz, &file).unwrap(), b"one two");
    }

    #[test]
    fn decompresses_bzip2() {
        // `printf 'hello hello hello' | bzip2`, version 1.0.8.
        let one = [
            0x42, 0x5a, 0x68, 0x39, 0x31, 0x41, 0x59, 0x26, 0x53, 0x59, 0x9e, 0x62, 0x5b, 0xfe,
            0x00, 0x00, 0x02, 0x91, 0x00, 0x40, 0x00, 0x02, 0x44, 0xa0, 0x00, 0x21, 0x14, 0x60,
            0x66, 0x82, 0x91, 0xef, 0x23, 0x47, 0x0b, 0xb9, 0x22, 0x9c, 0x28, 0x48, 0x4f, 0x31,
            0x2d, 0xff, 0x00,
        ];
        assert_eq!(Format::detect(&one), Some(Format::Bzip2));
        let two = [one, one].concat();
        let data = b"hello hello hello".repeat(2);
        assert_eq!(apply(false, Format::Bzip2, &two).unwrap(), data);
        for (input, kind) in [
            (&[][..], ErrorKind::UnexpectedEof),
            (&two[..two.len() - 1], ErrorKind::UnexpectedEof),
            (&[&one[..], b"rest"].concat(), ErrorKind::InvalidData),
        ] {
            let error = apply(false, Format::Bzip2, input).unwrap_err();
            assert_eq!(error.kind(), kind, "{error}");
        }
    }

    #[test]
    fn rejects_truncated_and_trailing_input() {
        let data = sample();
        for format in [
            Format::Gzip,
            Format::Zlib,
            Format::Zstd,
            Format::Brotli,
            Format::Dcb,
            Format::Dcz,
            Format::Xz,
            Format::Lz4,
        ] {
            let stream = apply(true, format, &data).unwrap();
            for bad in [&b""[..], &stream[..stream.len() - 1]] {
                let error = apply(false, format, bad).unwrap_err();
                assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
                assert!(error.to_string().contains("truncated"), "{error}");
            }
            let mut trailing = stream.clone();
            // Not zero, which is padding in an xz file.
            trailing.push(1);
            let error = apply(false, format, &trailing).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData, "{format}");
        }
    }
}
