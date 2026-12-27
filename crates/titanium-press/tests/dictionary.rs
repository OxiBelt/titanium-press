//! Common contracts for RFC 9842 codecs.
#![allow(clippy::unwrap_used)]
use titanium_press::deflate::{DecodeError, Status};
use titanium_press::dictionary::{Dictionary, DictionaryError, Header};
use titanium_press::stream::{Decode, Encode};
use titanium_press::{Format, dcb, dcz};

fn resource() -> Vec<u8> {
    (0..8192u32)
        .flat_map(|x| x.wrapping_mul(0x95af_37b1).to_be_bytes())
        .collect()
}

fn incremental(mut encoder: impl Encode, mut decoder: impl Decode, data: &[u8], expected: &[u8]) {
    let mut out = Vec::new();
    for input in data.chunks(53) {
        encoder.write(input, &mut out);
    }
    assert_eq!(encoder.total_in(), data.len() as u64);
    encoder.finish(&mut out);
    assert!(out == expected);
    let mut result = Vec::new();
    for byte in out {
        let mut chunk = &[byte][..];
        loop {
            let mut buf = [0; 7];
            let p = decoder.decompress(chunk, &mut buf).unwrap();
            result.extend_from_slice(&buf[..p.produced]);
            chunk = &chunk[p.consumed..];
            if p.status != Status::NeedsOutput {
                assert!(chunk.is_empty());
                break;
            }
            assert_eq!(p.produced, buf.len());
        }
    }
    assert!(decoder.is_done());
    assert_eq!(decoder.total_out(), data.len() as u64);
    assert!(result == data);
}

#[cfg(feature = "std")]
fn synchronous(encoder: impl Encode, decoder: impl Decode, data: &[u8], expected: &[u8]) {
    use std::io::{BufReader, Read, Write};
    use titanium_press::io::{DecodeReader, EncodeWriter};
    let mut writer = EncodeWriter::new(Vec::new(), encoder);
    writer.write_all(data).unwrap();
    let bytes = writer.finish().unwrap();
    assert!(bytes == expected);
    let mut reader = DecodeReader::new(BufReader::with_capacity(3, bytes.as_slice()), decoder);
    let mut output = Vec::new();
    reader.read_to_end(&mut output).unwrap();
    assert!(output == data);
}

#[cfg(feature = "tokio")]
async fn asynchronous(encoder: impl Encode + Unpin, decoder: impl Decode + Unpin, data: &[u8]) {
    use titanium_press::io::{DecodeReader, EncodeWriter};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader, duplex};
    let (send, recv) = duplex(9);
    let mut writer = EncodeWriter::new(send, encoder);
    let mut reader = DecodeReader::new(BufReader::with_capacity(5, recv), decoder);
    let mut result = Vec::new();
    let send = async {
        writer.write_all(&data[..43]).await.unwrap();
        writer.flush().await.unwrap();
        writer.write_all(&data[43..]).await.unwrap();
        writer.shutdown().await.unwrap();
    };
    let read = async {
        reader.read_to_end(&mut result).await.unwrap();
    };
    let mut send = core::pin::pin!(send);
    let mut read = core::pin::pin!(read);
    let (mut sent, mut got) = (false, false);
    core::future::poll_fn(|cx| {
        sent = sent || send.as_mut().poll(cx).is_ready();
        got = got || read.as_mut().poll(cx).is_ready();
        (sent && got)
            .then_some(())
            .map_or(core::task::Poll::Pending, core::task::Poll::Ready)
    })
    .await;
    assert!(result == data);
}

macro_rules! contract {
    ($name:ident,$format:ident) => {
        #[test]
        fn $name() {
            let bytes = resource();
            let dict = Dictionary::new(&bytes).unwrap();
            let prepared = dict.prepare();
            let data = bytes[13..].repeat(6);
            let opts = $name::DecodeOptions::default();
            assert_eq!(opts.max_output, Some(64 << 20));
            let stream = $name::compress(&data, &bytes).unwrap();
            let header = Header::parse(&stream).unwrap().unwrap();
            assert_eq!(header.format, Format::$format);
            assert_eq!(header.digest, dict.digest());
            let encoder = || $name::Encoder::new(prepared.clone(), Default::default()).unwrap();
            let decoder = || $name::Decoder::new(dict.clone(), opts).unwrap();
            incremental(encoder(), decoder(), &data, &stream);
            for (n, ok) in [(0, false), (data.len() - 1, false), (data.len(), true)] {
                let mut options = opts;
                options.max_output = Some(n as u64);
                let answer = $name::decompress_with(&stream, &dict, &options);
                if ok {
                    assert!(answer.as_deref() == Ok(data.as_slice()));
                } else {
                    assert_eq!(answer, Err(DecodeError::OutputLimit));
                }
            }
            for i in 0..header.header_len {
                assert_eq!(
                    $name::decompress_with(&stream[..i], &dict, &opts),
                    Err(DecodeError::Truncated)
                );
                let mut bad = stream.clone();
                bad[i] ^= 1;
                let mut d = decoder();
                let mut out = [0xaa; 16];
                let e = d.decompress(&bad, &mut out).unwrap_err();
                assert_eq!(out, [0xaa; 16]);
                assert_eq!(d.decompress(&stream, &mut out), Err(e.clone()));
                if i >= header.header_len - 32 {
                    assert_eq!(e, DictionaryError::Mismatch.into());
                }
                d.reset();
                assert_eq!(d.total_out(), 0);
                assert!(d.decompress(&stream, &mut out).is_ok());
            }
            assert_eq!(
                $name::decompress_with(&stream[..stream.len() - 1], &dict, &opts),
                Err(DecodeError::Truncated)
            );
            assert_eq!(
                $name::decompress_with(&[stream.as_slice(), b"suffix"].concat(), &dict, &opts),
                Err(DecodeError::TrailingData)
            );
            #[cfg(feature = "std")]
            {
                synchronous(encoder(), decoder(), &data, &stream);
                let t = std::num::NonZeroUsize::new(3).unwrap();
                assert!($name::compress_parallel(&data, &bytes, t).unwrap() == stream);
                assert!($name::decompress_parallel(&stream, &bytes, t).unwrap() == data);
            }
            #[cfg(feature = "tokio")]
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(asynchronous(encoder(), decoder(), &data));
        }
    };
}
contract!(dcb, Dcb);
contract!(dcz, Dcz);

#[test]
fn dictionary_and_window_boundaries() {
    assert_eq!(
        dcz::compress(b"", b"1234567"),
        Err(DictionaryError::TooShort)
    );
    assert_eq!(dcb::compress(b"", b""), Err(DictionaryError::TooShort));
    let d = Dictionary::new(b"12345678").unwrap();
    let prepared = d.prepare();
    let opts = dcz::EncodeOptions {
        max_window: Some(1023),
        ..Default::default()
    };
    assert_eq!(
        dcz::compress_with(b"", &prepared, &opts),
        Err(DictionaryError::Window)
    );
    let mut stream = dcz::compress(b"", d.bytes()).unwrap();
    stream.truncate(40);
    // Empty last block with a window of 8 MiB, then one step above it.
    stream.extend_from_slice(b"\x28\xb5\x2f\xfd\x00\x68\x01\0\0");
    assert!(dcz::decompress(&stream, d.bytes()).unwrap().is_empty());
    stream[45] += 1;
    assert!(matches!(
        dcz::decompress(&stream, d.bytes()),
        Err(DecodeError::Zstd(_))
    ));
}
