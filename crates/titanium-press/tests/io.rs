//! The `std::io` adapters over sources and sinks that split, interrupt
//! and fail.
#![cfg(feature = "std")]
#![allow(clippy::unwrap_used)]

mod common;

use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};

use common::text;
use titanium_press::deflate::{self, DecodeError, Deflater, InflateOptions, Inflater, Level};
use titanium_press::io::{DecodeReader, EncodeWriter};
use titanium_press::stream::{Decode, Encode};
use titanium_press::{brotli, gzip, xz, zlib, zstd};

/// A Zstandard frame of "hello" as a single raw block, without a checksum.
const ZSTD_HELLO: &[u8] = b"\x28\xB5\x2F\xFD\x20\x05\x29\x00\x00hello";

/// A source that gives `data` in pieces of the sizes it cycles through,
/// with an error of the kind `error`, if any, before each piece.
struct Pieces<'a> {
    data: &'a [u8],
    sizes: &'a [usize],
    error: Option<ErrorKind>,
    piece: usize,
    turn: usize,
    failed: bool,
}

impl<'a> Pieces<'a> {
    fn new(data: &'a [u8], sizes: &'a [usize], error: Option<ErrorKind>) -> Self {
        Self {
            data,
            sizes,
            error,
            piece: 0,
            turn: 0,
            failed: false,
        }
    }
}

impl Read for Pieces<'_> {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        unreachable!("the adapter reads through BufRead")
    }
}

impl BufRead for Pieces<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.piece == 0 {
            if let Some(kind) = self.error
                && !self.failed
            {
                self.failed = true;
                return Err(kind.into());
            }
            self.failed = false;
            self.piece = self.sizes[self.turn % self.sizes.len()].min(self.data.len());
            self.turn += 1;
        }
        Ok(&self.data[..self.piece])
    }

    fn consume(&mut self, n: usize) {
        assert!(n <= self.piece);
        self.piece -= n;
        self.data = &self.data[n..];
    }
}

/// A sink that takes at most `most` bytes of each write, after an error
/// of the kind `error`, if any.
struct Sink {
    data: Vec<u8>,
    most: usize,
    error: Option<ErrorKind>,
    failed: bool,
    flushes: usize,
}

impl Sink {
    fn new(most: usize, error: Option<ErrorKind>) -> Self {
        Self {
            data: Vec::new(),
            most,
            error,
            failed: false,
            flushes: 0,
        }
    }
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(kind) = self.error {
            self.failed = !self.failed;
            if self.failed {
                return Err(kind.into());
            }
        }
        let n = buf.len().min(self.most);
        self.data.extend_from_slice(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        Ok(())
    }
}

/// Repeats `call` while the underlying I/O would block.
fn retry<T>(mut call: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match call() {
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            result => return result,
        }
    }
}

/// Reads all of `reader` with buffers of `size` bytes, over errors of the
/// source that can be retried.
fn read_all(reader: &mut impl Read, size: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = vec![0; size];
    loop {
        match retry(|| reader.read(&mut buf)) {
            Ok(0) => return Ok(out),
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn cause(error: &io::Error) -> Option<&DecodeError> {
    error.get_ref()?.downcast_ref()
}

const ERRORS: [Option<ErrorKind>; 3] = [
    None,
    Some(ErrorKind::Interrupted),
    Some(ErrorKind::WouldBlock),
];

#[test]
fn reads_what_the_one_shot_decoders_decode() {
    fn check<D: Decode>(stream: &[u8], data: &[u8], decoder: impl Fn() -> D) {
        for sizes in [&[usize::MAX][..], &[1], &[7, 1, 300]] {
            for size in [1, 100, 1 << 20] {
                for error in ERRORS {
                    let source = Pieces::new(stream, sizes, error);
                    let mut reader = DecodeReader::new(source, decoder());
                    assert_eq!(read_all(&mut reader, size).unwrap(), data);
                    assert_eq!(read_all(&mut reader, 4).unwrap(), b"");
                    assert!(reader.decoder().is_done());
                }
            }
        }
    }
    for len in [0, 1, 20_000] {
        let data = text(len, 5);
        let level = Level::DEFAULT;
        check(&deflate::deflate(&data, level), &data, Inflater::new);
        check(&zlib::compress(&data, level), &data, zlib::Decoder::new);
        check(&gzip::compress(&data, level), &data, gzip::Decoder::new);
        check(
            &gzip::compress(&data, Level::NONE),
            &data,
            gzip::Decoder::new,
        );
        let stream = brotli::compress(&data, brotli::Level::DEFAULT);
        check(&stream, &data, brotli::Decoder::new);
    }
    check(ZSTD_HELLO, b"hello", zstd::Decoder::new);
}

#[test]
fn leaves_what_follows_the_stream_in_the_source() {
    fn check<D: Decode>(mut stream: Vec<u8>, decoder: impl Fn() -> D) {
        stream.extend_from_slice(b"rest");
        // With small buffers the decoder still holds output after it has
        // read the end of the stream.
        for size in [1, 2, 9] {
            let source = BufReader::new(&stream[..]);
            let mut reader = DecodeReader::new(source, decoder());
            assert_eq!(read_all(&mut reader, size).unwrap(), b"hello");
            let mut rest = String::new();
            reader.into_inner().read_to_string(&mut rest).unwrap();
            assert_eq!(rest, "rest");
        }
    }
    let level = Level::DEFAULT;
    check(deflate::deflate(b"hello", level), Inflater::new);
    check(zlib::compress(b"hello", level), zlib::Decoder::new);
    let one_member = gzip::GzipOptions {
        multi_member: false,
        ..gzip::GzipOptions::default()
    };
    check(gzip::compress(b"hello", level), || {
        gzip::Decoder::with_gzip_options(InflateOptions::default(), one_member)
    });
    let one_frame = zstd::DecodeOptions {
        multi_frame: false,
        ..zstd::DecodeOptions::default()
    };
    check(ZSTD_HELLO.to_vec(), || {
        zstd::Decoder::with_options(one_frame)
    });
    let stream = brotli::compress(b"hello", brotli::Level::DEFAULT);
    check(stream, brotli::Decoder::new);
}

#[test]
fn reads_zstandard_frames_to_the_end_of_the_source() {
    let skippable = b"\x50\x2A\x4D\x18\x02\x00\x00\x00\xFF\xFF";
    let mut stream = [ZSTD_HELLO, skippable, ZSTD_HELLO].concat();
    let mut reader = DecodeReader::new(&stream[..], zstd::Decoder::new());
    assert_eq!(read_all(&mut reader, 3).unwrap(), b"hellohello");

    stream.extend_from_slice(b"rest");
    let mut reader = DecodeReader::new(&stream[..], zstd::Decoder::new());
    let error = read_all(&mut reader, 3).unwrap_err();
    assert_eq!(cause(&error), Some(&DecodeError::TrailingData));
}

#[test]
fn reads_gzip_members_to_the_end_of_the_source() {
    let mut stream = gzip::compress(b"one ", Level::DEFAULT);
    stream.extend(gzip::compress(b"", Level::DEFAULT));
    stream.extend(gzip::compress(b"two", Level::BEST));
    let mut reader = DecodeReader::new(&stream[..], gzip::Decoder::new());
    assert_eq!(read_all(&mut reader, 100).unwrap(), b"one two");

    stream.extend_from_slice(b"rest");
    let mut reader = DecodeReader::new(&stream[..], gzip::Decoder::new());
    let error = read_all(&mut reader, 100).unwrap_err();
    assert_eq!(cause(&error), Some(&DecodeError::TrailingData));
}

#[test]
fn reads_xz_streams_to_the_end_of_the_source() {
    // Two streams of the `xz` program with padding between them.
    let file = include_bytes!("data/xz/text-blocks.xz");
    let mut stream = [&file[..], &[0; 8], file].concat();
    let data = text(20_000, 7).repeat(2);
    for size in [1, 100, 1 << 16] {
        let mut reader = DecodeReader::new(&stream[..], xz::Decoder::new());
        assert!(read_all(&mut reader, size).unwrap() == data);
    }
    stream.extend_from_slice(b"rest");
    let mut reader = DecodeReader::new(&stream[..], xz::Decoder::new());
    let error = read_all(&mut reader, 100).unwrap_err();
    assert_eq!(cause(&error), Some(&DecodeError::TrailingData));
    let mut reader = DecodeReader::new(&file[..5000], xz::Decoder::new());
    let error = read_all(&mut reader, 100).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
}

/// A source that must not be asked for more once `data` is consumed, like
/// a peer that waits for an answer.
struct Peer<'a>(&'a [u8]);

impl Read for Peer<'_> {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        unreachable!("the adapter reads through BufRead")
    }
}

impl BufRead for Peer<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        assert!(!self.0.is_empty(), "the read waits for the peer");
        Ok(self.0)
    }

    fn consume(&mut self, n: usize) {
        self.0 = &self.0[n..];
    }
}

#[test]
fn returns_flushed_data_without_more_input() {
    // One match of the run is longer than a read, so the decoder holds
    // output after it has consumed all input.
    for data in [vec![b'x'; 1000], text(3000, 1)] {
        for size in [1, 3, 100, 257] {
            let mut stream = Vec::new();
            let mut encoder = zlib::Encoder::new(Level::DEFAULT);
            encoder.write(&data, &mut stream);
            encoder.flush(&mut stream);
            let mut reader = DecodeReader::new(Peer(&stream), zlib::Decoder::new());
            let mut out = Vec::new();
            while out.len() < data.len() {
                let mut buf = vec![0; size.min(data.len() - out.len())];
                let n = reader.read(&mut buf).unwrap();
                assert_ne!(n, 0);
                out.extend_from_slice(&buf[..n]);
            }
            assert_eq!(out, data);
        }
    }
}

#[test]
fn does_not_read_past_the_end_of_the_stream() {
    // The peer panics if it is asked for anything after the trailer.
    let stream = zlib::compress(b"hello", Level::DEFAULT);
    let mut reader = DecodeReader::new(Peer(&stream), zlib::Decoder::new());
    assert_eq!(read_all(&mut reader, 5).unwrap(), b"hello");
}

#[test]
fn reports_truncated_and_malformed_streams() {
    let data = text(5000, 2);
    let stream = gzip::compress(&data, Level::DEFAULT);
    for len in [0, 5, 100, stream.len() - 1] {
        let mut reader = DecodeReader::new(&stream[..len], gzip::Decoder::new());
        for _ in 0..2 {
            let error = read_all(&mut reader, 1000).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::UnexpectedEof, "{len}");
            assert_eq!(cause(&error), Some(&DecodeError::Truncated));
        }
    }
    let mut bad = stream.clone();
    let at = bad.len() - 5;
    bad[at] ^= 1;
    let mut reader = DecodeReader::new(&bad[..], gzip::Decoder::new());
    for _ in 0..2 {
        let error = read_all(&mut reader, 1000).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert!(matches!(
            cause(&error),
            Some(DecodeError::ChecksumMismatch { .. })
        ));
    }
}

#[test]
fn respects_the_output_limit() {
    let data = text(5000, 3);
    let stream = gzip::compress(&data, Level::DEFAULT);
    for size in [1, 1000, 5000, 9000] {
        for (limit, ok) in [(5000, true), (4999, false)] {
            let options = InflateOptions {
                max_output: Some(limit),
                ..InflateOptions::default()
            };
            let mut reader = DecodeReader::new(&stream[..], gzip::Decoder::with_options(options));
            match read_all(&mut reader, size) {
                Ok(out) => assert!(ok && out == data),
                Err(error) => {
                    assert!(!ok);
                    assert_eq!(cause(&error), Some(&DecodeError::OutputLimit));
                }
            }
        }
    }
}

#[test]
fn writes_what_the_one_shot_encoders_encode() {
    fn check<E: Encode>(expected: &[u8], data: &[u8], encoder: impl Fn() -> E) {
        for size in [1, 1000, 1 << 20] {
            for (most, error) in [(usize::MAX, None), (100, ERRORS[1]), (3000, ERRORS[2])] {
                let sink = Sink::new(most, error);
                let mut writer = EncodeWriter::new(sink, encoder());
                for mut piece in data.chunks(size) {
                    while !piece.is_empty() {
                        let n = retry(|| writer.write(piece)).unwrap();
                        piece = &piece[n..];
                    }
                }
                retry(|| writer.try_finish()).unwrap();
                assert_eq!(writer.get_ref().flushes, 0);
                assert!(writer.finish().unwrap().data == expected, "{size} {most}");
            }
        }
    }
    let mut data = text(100_000, 4);
    // Incompressible data makes the most output.
    let mut state = 1_u32;
    data.extend((0..100_000).map(|_| {
        state = state.wrapping_mul(0x915f_77f5).wrapping_add(1);
        (state >> 24) as u8
    }));
    for data in [&data[..], b""] {
        for level in [Level::NONE, Level::FASTEST, Level::DEFAULT] {
            check(&deflate::deflate(data, level), data, || {
                Deflater::new(level)
            });
            check(&zlib::compress(data, level), data, || {
                zlib::Encoder::new(level)
            });
            check(&gzip::compress(data, level), data, || {
                gzip::Encoder::new(level)
            });
        }
        let level = brotli::Level::DEFAULT;
        check(&brotli::compress(data, level), data, || {
            brotli::Encoder::new(level)
        });
    }
}

#[test]
fn a_flush_makes_the_data_decodable_and_costs_nothing_twice() {
    let sink = Sink::new(3, Some(ErrorKind::WouldBlock));
    let mut writer = EncodeWriter::new(sink, zlib::Encoder::new(Level::DEFAULT));
    writer.flush().unwrap();
    assert_eq!(writer.get_ref().data, b"");
    let mut sent = Vec::new();
    for part in [&b"hello, "[..], b"world"] {
        assert_eq!(writer.write(part).unwrap(), part.len());
        sent.extend_from_slice(part);
        retry(|| writer.flush()).unwrap();
        let mut out = vec![0; 100];
        let p = zlib::Decoder::new()
            .decompress(&writer.get_ref().data, &mut out)
            .unwrap();
        assert_eq!(out[..p.produced], sent);
        let len = writer.get_ref().data.len();
        writer.flush().unwrap();
        assert_eq!(writer.get_ref().data.len(), len);
    }
    assert_eq!(writer.get_ref().flushes, 5);
    retry(|| writer.try_finish()).unwrap();
    let stream = writer.into_inner().data;
    let data = zlib::decompress(&stream, &InflateOptions::default());
    assert_eq!(data.unwrap(), b"hello, world");
}

#[test]
fn writes_after_the_end_are_errors() {
    let mut writer = EncodeWriter::new(Vec::new(), gzip::Encoder::new(Level::DEFAULT));
    writer.write_all(b"data").unwrap();
    writer.try_finish().unwrap();
    let error = writer.write(b"more").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::BrokenPipe);
    writer.flush().unwrap();
    writer.try_finish().unwrap();
    assert_eq!(
        writer.finish().unwrap(),
        gzip::compress(b"data", Level::DEFAULT)
    );
}

#[test]
fn a_dropped_writer_leaves_a_truncated_stream() {
    let mut stream = Vec::new();
    let mut writer = EncodeWriter::new(&mut stream, gzip::Encoder::new(Level::DEFAULT));
    writer.write_all(b"data").unwrap();
    writer.flush().unwrap();
    drop(writer);
    let result = gzip::decompress(&stream, &InflateOptions::default());
    assert_eq!(result, Err(DecodeError::Truncated));
}

#[test]
fn a_sink_that_takes_nothing_is_an_error() {
    let sink = Sink::new(0, None);
    let mut writer = EncodeWriter::new(sink, gzip::Encoder::new(Level::DEFAULT));
    writer.write_all(b"data").unwrap();
    let error = writer.try_finish().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::WriteZero);
}

#[test]
fn works_with_io_copy() {
    let data = text(200_000, 6);
    let mut writer = EncodeWriter::new(Vec::new(), gzip::Encoder::new(Level::DEFAULT));
    io::copy(&mut &data[..], &mut writer).unwrap();
    let stream = writer.finish().unwrap();
    let source = BufReader::with_capacity(1000, &stream[..]);
    let mut reader = DecodeReader::new(source, gzip::Decoder::new());
    let mut out = Vec::new();
    io::copy(&mut reader, &mut out).unwrap();
    assert!(out == data);
}
