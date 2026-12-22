//! The tokio adapters over sources and sinks that are not always ready.
#![cfg(feature = "tokio")]
#![allow(clippy::unwrap_used)]

mod common;

use std::io::{self, ErrorKind};
use std::pin::{Pin, pin};
use std::task::{Context, Poll, Waker, ready};

use common::text;
use titanium_press::deflate::{self, DecodeError, Deflater, InflateOptions, Inflater, Level};
use titanium_press::io::{DecodeReader, EncodeWriter};
use titanium_press::stream::{Decode, Encode};
use titanium_press::{gzip, zlib};
use tokio::io::{
    AsyncBufRead, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf,
};

/// Is not ready every other time it is asked.
#[derive(Default)]
struct Turns {
    ready: bool,
}

impl Turns {
    fn poll(&mut self, cx: &Context<'_>) -> Poll<()> {
        self.ready = !self.ready;
        if self.ready {
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        Poll::Ready(())
    }
}

/// A source that gives its data in pieces of at most `size` bytes.
struct Pieces<'a> {
    data: &'a [u8],
    size: usize,
    piece: usize,
    turns: Turns,
}

impl<'a> Pieces<'a> {
    fn new(data: &'a [u8], size: usize) -> Self {
        Self {
            data,
            size,
            piece: 0,
            turns: Turns::default(),
        }
    }
}

impl AsyncRead for Pieces<'_> {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        unreachable!("the adapter reads through AsyncBufRead")
    }
}

impl AsyncBufRead for Pieces<'_> {
    fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        let this = self.get_mut();
        if this.piece == 0 {
            ready!(this.turns.poll(cx));
            this.piece = this.size.min(this.data.len());
        }
        Poll::Ready(Ok(&this.data[..this.piece]))
    }

    fn consume(mut self: Pin<&mut Self>, n: usize) {
        assert!(n <= self.piece);
        self.piece -= n;
        self.data = &self.data[n..];
    }
}

/// A sink that takes at most `most` bytes of each write.
struct Sink {
    data: Vec<u8>,
    most: usize,
    turns: Turns,
    flushes: usize,
    shut_down: bool,
}

impl Sink {
    fn new(most: usize) -> Self {
        Self {
            data: Vec::new(),
            most,
            turns: Turns::default(),
            flushes: 0,
            shut_down: false,
        }
    }
}

impl AsyncWrite for Sink {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        assert!(!self.shut_down);
        ready!(self.turns.poll(cx));
        let n = buf.len().min(self.most);
        self.data.extend_from_slice(&buf[..n]);
        Poll::Ready(Ok(n))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.turns.poll(cx));
        self.flushes += 1;
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.turns.poll(cx));
        self.shut_down = true;
        Poll::Ready(Ok(()))
    }
}

fn run<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(future)
}

/// Reads all of `reader` with buffers of `size` bytes.
async fn read_all(reader: &mut (impl AsyncRead + Unpin), size: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = vec![0; size];
    loop {
        match reader.read(&mut buf).await? {
            0 => return Ok(out),
            n => out.extend_from_slice(&buf[..n]),
        }
    }
}

fn cause(error: &io::Error) -> Option<&DecodeError> {
    error.get_ref()?.downcast_ref()
}

#[test]
fn reads_what_the_one_shot_decoders_decode() {
    async fn check<D: Decode + Unpin>(stream: &[u8], data: &[u8], decoder: impl Fn() -> D) {
        for piece in [1, 300, usize::MAX] {
            for size in [1, 100, 1 << 20] {
                let source = Pieces::new(stream, piece);
                let mut reader = DecodeReader::new(source, decoder());
                assert_eq!(read_all(&mut reader, size).await.unwrap(), data);
                assert_eq!(reader.read(&mut [0; 4]).await.unwrap(), 0);
                assert!(reader.decoder().is_done());
            }
        }
    }
    run(async {
        for len in [0, 1, 20_000] {
            let data = text(len, 5);
            let level = Level::DEFAULT;
            check(&deflate::deflate(&data, level), &data, Inflater::new).await;
            check(&zlib::compress(&data, level), &data, zlib::Decoder::new).await;
            let mut stream = gzip::compress(&data, level);
            stream.extend(gzip::compress(b"more", Level::NONE));
            let data = [&data[..], b"more"].concat();
            check(&stream, &data, gzip::Decoder::new).await;
        }
    });
}

#[test]
fn writes_what_the_one_shot_encoders_encode() {
    async fn check<E: Encode + Unpin>(expected: &[u8], data: &[u8], encoder: impl Fn() -> E) {
        for size in [1, 1000, 1 << 20] {
            for most in [100, usize::MAX] {
                let mut writer = EncodeWriter::new(Sink::new(most), encoder());
                for piece in data.chunks(size) {
                    writer.write_all(piece).await.unwrap();
                }
                writer.shutdown().await.unwrap();
                let error = writer.write(b"more").await.unwrap_err();
                assert_eq!(error.kind(), ErrorKind::BrokenPipe);
                let sink = writer.into_inner();
                assert!(sink.shut_down);
                assert!(sink.data == expected, "{size} {most}");
            }
        }
    }
    run(async {
        let data = text(100_000, 4);
        for data in [&data[..], b""] {
            for level in [Level::NONE, Level::DEFAULT] {
                let expected = deflate::deflate(data, level);
                check(&expected, data, || Deflater::new(level)).await;
                let expected = zlib::compress(data, level);
                check(&expected, data, || zlib::Encoder::new(level)).await;
                let expected = gzip::compress(data, level);
                check(&expected, data, || gzip::Encoder::new(level)).await;
            }
        }
    });
}

#[test]
fn an_interrupted_flush_starts_over_without_new_output() {
    let mut cx = Context::from_waker(Waker::noop());
    let writer = EncodeWriter::new(Sink::new(4), zlib::Encoder::new(Level::DEFAULT));
    let mut writer = pin!(writer);
    let n = writer.as_mut().poll_write(&mut cx, b"hello");
    assert!(matches!(n, Poll::Ready(Ok(5))));
    let mut pending = 0;
    while writer.as_mut().poll_flush(&mut cx).is_pending() {
        pending += 1;
    }
    assert!(pending > 2);
    assert_eq!(writer.get_ref().flushes, 1);
    let mut expected = Vec::new();
    let mut encoder = zlib::Encoder::new(Level::DEFAULT);
    encoder.write(b"hello", &mut expected);
    encoder.flush(&mut expected);
    assert_eq!(writer.get_ref().data, expected);
}

#[test]
fn a_conversation_over_a_pipe_does_not_wait_for_more() {
    // Each side answers only after it has read all of a message, and small
    // reads leave output in the decoder when all input has been taken.
    async fn receive(reader: &mut (impl AsyncRead + Unpin), len: usize) -> Vec<u8> {
        let mut message = vec![0; len];
        for part in message.chunks_mut(100) {
            reader.read_exact(part).await.unwrap();
        }
        message
    }
    run(async {
        let (client, server) = tokio::io::duplex(64);
        let echo = tokio::spawn(async move {
            let (source, sink) = tokio::io::split(server);
            let mut reader = DecodeReader::new(BufReader::new(source), zlib::Decoder::new());
            let mut writer = EncodeWriter::new(sink, zlib::Encoder::new(Level::DEFAULT));
            for len in [1000, 5000, 1] {
                let message = receive(&mut reader, len).await;
                writer.write_all(&message).await.unwrap();
                writer.flush().await.unwrap();
            }
            assert_eq!(reader.read(&mut [0; 1]).await.unwrap(), 0);
            writer.shutdown().await.unwrap();
        });
        let (source, sink) = tokio::io::split(client);
        let mut reader = DecodeReader::new(BufReader::new(source), zlib::Decoder::new());
        let mut writer = EncodeWriter::new(sink, zlib::Encoder::new(Level::DEFAULT));
        for message in [vec![b'x'; 1000], text(5000, 1), vec![b'y']] {
            writer.write_all(&message).await.unwrap();
            writer.flush().await.unwrap();
            assert_eq!(receive(&mut reader, message.len()).await, message);
        }
        writer.shutdown().await.unwrap();
        assert_eq!(reader.read(&mut [0; 1]).await.unwrap(), 0);
        echo.await.unwrap();
    });
}

#[test]
fn reports_decoding_errors() {
    run(async {
        let data = text(5000, 2);
        let stream = gzip::compress(&data, Level::DEFAULT);
        let source = Pieces::new(&stream[..stream.len() - 1], 100);
        let mut reader = DecodeReader::new(source, gzip::Decoder::new());
        let error = read_all(&mut reader, 1000).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
        assert_eq!(cause(&error), Some(&DecodeError::Truncated));

        let options = InflateOptions {
            max_output: Some(4999),
            ..InflateOptions::default()
        };
        let source = Pieces::new(&stream, 100);
        let mut reader = DecodeReader::new(source, gzip::Decoder::with_options(options));
        let error = read_all(&mut reader, 1000).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert_eq!(cause(&error), Some(&DecodeError::OutputLimit));
    });
}

#[test]
fn keeps_what_a_read_buffer_already_holds() {
    run(async {
        let stream = gzip::compress(b"world", Level::DEFAULT);
        let mut reader = DecodeReader::new(&stream[..], gzip::Decoder::new());
        let mut data = b"hello, ".to_vec();
        reader.read_to_end(&mut data).await.unwrap();
        assert_eq!(data, b"hello, world");
    });
}

#[test]
fn works_with_io_copy() {
    run(async {
        let data = text(200_000, 6);
        let mut writer = EncodeWriter::new(Vec::new(), gzip::Encoder::new(Level::DEFAULT));
        tokio::io::copy(&mut &data[..], &mut writer).await.unwrap();
        writer.shutdown().await.unwrap();
        let stream = writer.into_inner();
        let source = BufReader::with_capacity(1000, &stream[..]);
        let mut reader = DecodeReader::new(source, gzip::Decoder::new());
        let mut out = Vec::new();
        tokio::io::copy(&mut reader, &mut out).await.unwrap();
        assert!(out == data);
    });
}
