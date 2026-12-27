//! `io_adapters`: the `std::io` adapters over any stream and any data.

use std::io::{self, BufRead, ErrorKind, Read, Write};

use titanium_press::deflate::{self, DecodeError, Deflater, InflateOptions, Inflater};
use titanium_press::io::{DecodeReader, EncodeWriter};
use titanium_press::stream::{Decode, Encode};
use titanium_press::{Format, dcb, dcz, gzip, zlib};

use crate::input::Input;
use crate::stream::{MAX_STREAM, inflate_options, level};

/// The most bytes of data a run compresses.
const MAX_DATA: usize = 1 << 16;

/// The sizes of a series of calls, cycled, and whether a call fails first.
#[derive(Clone)]
struct Calls<'a> {
    sizes: &'a [u8],
    errors: u8,
    turn: usize,
    failed: bool,
}

impl<'a> Calls<'a> {
    fn read(input: &mut Input<'a>) -> Self {
        Self {
            sizes: input.short_field(),
            errors: input.byte(),
            turn: 0,
            failed: false,
        }
    }

    /// The size of the next call (at least 1), or an error in its place,
    /// but never two in a row.
    fn next(&mut self) -> io::Result<usize> {
        let turn = self.turn;
        if !self.failed && self.errors >> (turn % 8) & 1 != 0 {
            self.failed = true;
            let kinds = [ErrorKind::WouldBlock, ErrorKind::Interrupted];
            return Err(kinds[turn % 2].into());
        }
        self.failed = false;
        self.turn += 1;
        Ok(match self.sizes {
            [] => 4096,
            sizes => match sizes[turn % sizes.len()] {
                0 => 256,
                size => usize::from(size),
            },
        })
    }
}

/// A source that gives its data in pieces, with errors between them.
struct Source<'a> {
    data: &'a [u8],
    piece: usize,
    calls: Calls<'a>,
}

impl Read for Source<'_> {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        unreachable!("the adapter reads through BufRead")
    }
}

impl BufRead for Source<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.piece == 0 {
            self.piece = self.calls.next()?.min(self.data.len());
        }
        Ok(&self.data[..self.piece])
    }

    fn consume(&mut self, n: usize) {
        assert!(n <= self.piece, "more consumed than given");
        self.piece -= n;
        self.data = &self.data[n..];
    }
}

/// A sink that takes a part of each write, with errors between them.
struct Sink<'a> {
    data: Vec<u8>,
    calls: Calls<'a>,
}

impl Write for Sink<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        assert!(!buf.is_empty(), "an empty write");
        let n = self.calls.next()?.min(buf.len());
        self.data.extend_from_slice(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Repeats `call` over the errors that ask for it.
fn retry<T>(mut call: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match call() {
            Err(error)
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            result => return result,
        }
    }
}

/// Reads `stream` through a [`DecodeReader`]; returns the data or the
/// error, and what is left of the stream.
fn read<'a, D: Decode>(
    decoder: D,
    stream: &'a [u8],
    source: Calls<'a>,
    mut reads: Calls<'_>,
) -> (Result<Vec<u8>, DecodeError>, &'a [u8]) {
    let source = Source {
        data: stream,
        piece: 0,
        calls: source,
    };
    let mut reader = DecodeReader::new(source, decoder);
    let mut buffer = [0u8; 4096];
    let mut out = Vec::new();
    loop {
        let size = retry(|| reads.next()).unwrap();
        match retry(|| reader.read(&mut buffer[..size])) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buffer[..n]),
            Err(error) => {
                let kind = error.kind();
                let error = error.into_inner().unwrap();
                let error = *error.downcast::<DecodeError>().unwrap();
                let expected = match error {
                    DecodeError::Truncated => ErrorKind::UnexpectedEof,
                    _ => ErrorKind::InvalidData,
                };
                assert_eq!(kind, expected);
                return (Err(error), reader.into_inner().data);
            }
        }
    }
    assert!(reader.decoder().is_done());
    assert_eq!(reader.decoder().total_out(), out.len() as u64);
    // The end is reported again.
    assert_eq!(retry(|| reader.read(&mut buffer)).unwrap(), 0);
    (Ok(out), reader.into_inner().data)
}

/// Writes `data` through an [`EncodeWriter`] in pieces, flushing after
/// those that `flushes` names, and checks that the stream decodes to it.
/// Returns the stream.
fn write<E: Encode>(
    encoder: E,
    data: &[u8],
    mut writes: Calls<'_>,
    flushes: u8,
    sink: Calls<'_>,
    decoder: impl Fn() -> Box<dyn Decode>,
) -> Vec<u8> {
    let sink = Sink {
        data: Vec::new(),
        calls: sink,
    };
    let mut writer = EncodeWriter::new(sink, encoder);
    let mut rest = data;
    let mut turn = 0;
    while !rest.is_empty() {
        let size = retry(|| writes.next()).unwrap().min(rest.len());
        let n = retry(|| writer.write(&rest[..size])).unwrap();
        assert!(n > 0 && n <= size);
        rest = &rest[n..];
        // Few flushes: each one is checked from the start.
        if turn < 8 && flushes >> turn & 1 != 0 {
            retry(|| writer.flush()).unwrap();
            let sent = &data[..data.len() - rest.len()];
            let mut out = vec![0; sent.len() + 1];
            let stream = &writer.get_ref().data;
            let p = decoder().decompress(stream, &mut out).unwrap();
            assert_eq!(p.consumed, stream.len());
            assert!(out[..p.produced] == *sent, "flush after {}", sent.len());
        }
        turn += 1;
    }
    retry(|| writer.try_finish()).unwrap();
    assert!(writer.write(b"more").is_err());
    writer.finish().unwrap().data
}

/// Runs the `std::io` adapters over a source and a sink that split the
/// bytes and fail with `WouldBlock` and `Interrupted` in between, and
/// checks that:
///
/// - reading any stream gives the one-shot decoder's data or error, and
///   leaves the bytes after a stream in the source;
/// - writing any data gives the one-shot encoder's stream if there is no
///   flush, and always a stream that reads back as the data;
/// - after a flush, all data so far can be decoded from the sink.
///
/// Input: the container (byte modulo 5), a byte whose low bit selects
/// writing, options (see `stream::inflate_options`), the calls of the
/// source or sink and those of the reader or writer (each an 8-bit
/// length-prefixed field of sizes and a byte whose bits are errors), the
/// level byte, the flush bits, an 8-bit length-prefixed dictionary for
/// dcz or dcb, then the stream or the data.
pub fn io_adapters(data: &[u8]) {
    let mut input = Input::new(data);
    let container = input.choose(5);
    let encode = input.bool();
    let options = inflate_options(&mut input, data.len());
    let inner = Calls::read(&mut input);
    let outer = Calls::read(&mut input);
    let level = level(&mut input);
    let flushes = input.byte();
    if container >= 3 {
        let bytes = input.short_field();
        let data = input.bytes(MAX_DATA);
        let max_output = Some(if encode {
            MAX_DATA as u64
        } else {
            options
                .max_output
                .unwrap_or(MAX_DATA as u64)
                .min(MAX_DATA as u64)
        });
        macro_rules! check {
            ($codec:ident, $format:ident, $options:expr) => {{
                let dict = crate::dictionary::dictionary(bytes, Format::$format);
                let options = $options;
                let new = || $codec::Decoder::new(dict.clone(), options).unwrap();
                let encoded;
                let stream = if encode {
                    let encoder = $codec::Encoder::new(dict.prepare(), Default::default()).unwrap();
                    encoded = write(encoder, data, outer.clone(), flushes, inner.clone(), || {
                        Box::new(new())
                    });
                    if flushes == 0 {
                        assert!(encoded == $codec::compress(data, dict.bytes()).unwrap());
                    }
                    &encoded[..]
                } else {
                    data
                };
                let (result, left) = read(new(), stream, inner, outer);
                let whole = $codec::decompress_with(stream, &dict, &options);
                if container == 4 && whole == Err(DecodeError::TrailingData) {
                    assert!(!left.is_empty());
                    let prefix = &stream[..stream.len() - left.len()];
                    assert!(result == $codec::decompress_with(prefix, &dict, &options));
                } else {
                    assert!(result == whole);
                    assert!(result.is_err() || left.is_empty());
                }
                if encode {
                    assert!(result.as_deref() == Ok(data));
                }
            }};
        }
        match container {
            3 => check!(
                dcz,
                Dcz,
                dcz::DecodeOptions {
                    max_output,
                    ..Default::default()
                }
            ),
            _ => check!(dcb, Dcb, dcb::DecodeOptions { max_output }),
        }
        return;
    }
    let rest = input.rest();

    let decode = |stream: &[u8], options: InflateOptions| {
        let one_shot = match container {
            0 => deflate::inflate(stream, &options),
            1 => zlib::decompress(stream, &options),
            _ => gzip::decompress(stream, &options),
        };
        let (inner, outer) = (inner.clone(), outer.clone());
        let (result, left) = match container {
            0 => read(Inflater::with_options(options), stream, inner, outer),
            1 => read(zlib::Decoder::with_options(options), stream, inner, outer),
            _ => read(gzip::Decoder::with_options(options), stream, inner, outer),
        };
        if container < 2 && one_shot == Err(DecodeError::TrailingData) {
            // The reader ends at the end of the stream.
            assert!(!left.is_empty());
            let stream = &stream[..stream.len() - left.len()];
            let again = match container {
                0 => deflate::inflate(stream, &options),
                _ => zlib::decompress(stream, &options),
            };
            assert!(again == result);
        } else {
            assert!(result == one_shot, "the reader and one-shot decoder differ");
            assert!(result.is_err() || left.is_empty());
        }
        result
    };

    if !encode {
        if rest.len() <= MAX_STREAM {
            let _ = decode(rest, options);
        }
        return;
    }
    let data = &rest[..rest.len().min(MAX_DATA)];
    let (sink, writes) = (inner.clone(), outer.clone());
    let (stream, one_shot) = match container {
        0 => (
            write(Deflater::new(level), data, writes, flushes, sink, || {
                Box::new(Inflater::new())
            }),
            deflate::deflate(data, level),
        ),
        1 => (
            write(
                zlib::Encoder::new(level),
                data,
                writes,
                flushes,
                sink,
                || Box::new(zlib::Decoder::new()),
            ),
            zlib::compress(data, level),
        ),
        _ => (
            write(
                gzip::Encoder::new(level),
                data,
                writes,
                flushes,
                sink,
                || Box::new(gzip::Decoder::new()),
            ),
            gzip::compress(data, level),
        ),
    };
    if flushes == 0 {
        assert!(stream == one_shot, "the writer and one-shot encoder differ");
    }
    let decoded = decode(&stream, InflateOptions::default());
    assert!(decoded.as_deref() == Ok(data), "{level:?}");
}
