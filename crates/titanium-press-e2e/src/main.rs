//! The titanium-press peer of the Docker end-to-end tests (`tests/e2e/`).
//!
//! The harness runs this binary in a container, with the data on standard
//! input and the result on standard output, against the reference tools of
//! each format:
//!
//! - `capabilities`: what the peer can do, one `compress:<format>` or
//!   `decompress:<format>` line per operation, with the format names of
//!   [`Format::name`]. The harness runs the titanium-press scenarios of these
//!   operations and keeps the others pending (`tests/e2e/README.md`);
//! - `version`: the peer's version;
//! - `compress <format>`: compresses standard input to standard output;
//! - `decompress <format>`: decompresses standard input to standard output.
//!
//! The peer compresses and decompresses `gzip` and `zlib`, streaming
//! through the crate's encoders and decoders with fixed-size buffers, at
//! the default level. Decompression reads every member of a gzip stream
//! and fails on truncated input and on bytes after the stream. Every other
//! operation is refused.

use std::io::{self, ErrorKind, Read, Write};
use std::process::ExitCode;

use titanium_press::deflate::{DecodeError, Level, Progress, Status};
use titanium_press::{Format, gzip, zlib};

/// What the peer can do, in the harness's names.
const CAPABILITIES: &[&str] = &[
    "compress:gzip",
    "decompress:gzip",
    "compress:zlib",
    "decompress:zlib",
];

const USAGE: &str = "usage: titanium-press-e2e <capabilities | version | \
                     compress <format> | decompress <format>>";

/// The size of the input and output buffers.
const BUFFER: usize = 64 * 1024;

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
            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("titanium-press-e2e {capability}: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Compresses or decompresses `input` to `output` in `format`.
fn run(
    compress: bool,
    format: Format,
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> io::Result<()> {
    match (compress, format) {
        (true, Format::Gzip) => encode(
            Encoder::Gzip(gzip::Encoder::new(Level::DEFAULT)),
            input,
            output,
        ),
        (true, Format::Zlib) => encode(
            Encoder::Zlib(zlib::Encoder::new(Level::DEFAULT)),
            input,
            output,
        ),
        (false, Format::Gzip) => {
            let mut decoder = gzip::Decoder::new();
            decode(|i, o| decoder.decompress(i, o), input, output)
        }
        (false, Format::Zlib) => {
            let mut decoder = zlib::Decoder::new();
            decode(|i, o| decoder.decompress(i, o), input, output)
        }
        // Every capability above needs its operation here.
        _ => Err(io::Error::other("no implementation in titanium-press-e2e")),
    }?;
    output.flush()
}

enum Encoder {
    Gzip(gzip::Encoder),
    Zlib(zlib::Encoder),
}

/// Reads up to `buffer.len()` bytes, retrying interrupted reads; 0 at the
/// end of the input.
fn read(input: &mut dyn Read, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        match input.read(buffer) {
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

fn encode(mut encoder: Encoder, input: &mut dyn Read, output: &mut dyn Write) -> io::Result<()> {
    let mut buffer = vec![0u8; BUFFER];
    let mut out = Vec::with_capacity(BUFFER);
    loop {
        let n = read(input, &mut buffer)?;
        if n == 0 {
            break;
        }
        match &mut encoder {
            Encoder::Gzip(e) => e.write(&buffer[..n], &mut out),
            Encoder::Zlib(e) => e.write(&buffer[..n], &mut out),
        }
        output.write_all(&out)?;
        out.clear();
    }
    match encoder {
        Encoder::Gzip(e) => e.finish(&mut out),
        Encoder::Zlib(e) => e.finish(&mut out),
    }
    output.write_all(&out)
}

fn decode(
    mut decompress: impl FnMut(&[u8], &mut [u8]) -> Result<Progress, DecodeError>,
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> io::Result<()> {
    let invalid = |error: DecodeError| io::Error::new(ErrorKind::InvalidData, error);
    let mut buffer = vec![0u8; BUFFER];
    let mut out = vec![0u8; BUFFER];
    let mut done = false;
    loop {
        let n = read(input, &mut buffer)?;
        if n == 0 {
            break;
        }
        let mut chunk = &buffer[..n];
        loop {
            let p = decompress(chunk, &mut out).map_err(invalid)?;
            output.write_all(&out[..p.produced])?;
            chunk = &chunk[p.consumed..];
            done = p.status == Status::Done;
            match p.status {
                Status::NeedsOutput => {}
                // A gzip decoder reads every member and reports bytes that
                // do not start one; a zlib decoder consumes nothing after
                // its trailer.
                Status::Done if !chunk.is_empty() => {
                    return Err(invalid(DecodeError::TrailingData));
                }
                _ => break,
            }
        }
    }
    if done {
        Ok(())
    } else {
        Err(invalid(DecodeError::Truncated))
    }
}

#[cfg(test)]
mod tests {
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
            let (_, name) = capability.split_once(':').unwrap();
            let format: Format = name.parse().unwrap();
            for data in [Vec::new(), b"x".to_vec(), sample()] {
                let compressed = apply(true, format, &data).unwrap();
                assert_eq!(Format::detect(&compressed), Some(format));
                assert_eq!(apply(false, format, &compressed).unwrap(), data, "{name}");
            }
        }
    }

    #[test]
    fn compresses_as_the_one_shot_functions() {
        let data = sample();
        let gzip = apply(true, Format::Gzip, &data).unwrap();
        assert_eq!(gzip, gzip::compress(&data, Level::DEFAULT));
        let zlib = apply(true, Format::Zlib, &data).unwrap();
        assert_eq!(zlib, zlib::compress(&data, Level::DEFAULT));
    }

    #[test]
    fn decompresses_gzip_members() {
        let mut stream = gzip::compress(b"one ", Level::DEFAULT);
        stream.extend(gzip::compress(b"two", Level::BEST));
        assert_eq!(apply(false, Format::Gzip, &stream).unwrap(), b"one two");
    }

    #[test]
    fn rejects_truncated_and_trailing_input() {
        let data = sample();
        for format in [Format::Gzip, Format::Zlib] {
            let stream = apply(true, format, &data).unwrap();
            for bad in [&b""[..], &stream[..stream.len() - 1]] {
                let error = apply(false, format, bad).unwrap_err();
                assert_eq!(error.kind(), ErrorKind::InvalidData);
                assert!(error.to_string().contains("truncated"), "{error}");
            }
            let mut trailing = stream.clone();
            trailing.push(0);
            let error = apply(false, format, &trailing).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData, "{format}");
        }
    }
}
