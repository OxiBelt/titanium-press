//! The pools of the `tokio` feature.
#![cfg(feature = "tokio")]
#![allow(clippy::unwrap_used)]

use titanium_press::deflate::{self, InflateOptions, Level};
use titanium_press::pool::{ContextPool, Decoding, Encoding};
use titanium_press::{gzip, zlib};
use tokio::runtime::{Builder, Runtime};

fn runtime() -> Runtime {
    Builder::new_current_thread().build().unwrap()
}

/// Text, runs and noise.
fn sample(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_u32;
    let text = b"the query with the largest number goes first; ";
    (0..len)
        .map(|i| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            match (i / 3000) % 4 {
                0 | 2 => text[(i ^ i >> 9) % text.len()],
                1 => b'z',
                _ => state as u8,
            }
        })
        .collect()
}

type Compress = fn(&[u8], Level) -> Vec<u8>;

/// A format with its function for a whole input.
type Functions = (
    fn(Level) -> Encoding,
    Compress,
    fn(InflateOptions) -> Decoding,
);

const FORMATS: [Functions; 3] = [
    (Encoding::Deflate, deflate::deflate, Decoding::Deflate),
    (Encoding::Zlib, zlib::compress, Decoding::Zlib),
    (Encoding::Gzip, gzip::compress, Decoding::Gzip),
];

#[test]
fn contexts_work_in_the_io_adapters() {
    use titanium_press::io::{DecodeReader, EncodeWriter};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let data = sample(100_000);
    let contexts = ContextPool::default();
    runtime().block_on(async {
        for (encoding, compress, decoding) in FORMATS {
            let encoder = contexts.encoder(encoding(Level::DEFAULT));
            let mut writer = EncodeWriter::new(Vec::new(), encoder);
            writer.write_all(&data).await.unwrap();
            writer.shutdown().await.unwrap();
            let stream = writer.get_ref();
            assert!(*stream == compress(&data, Level::DEFAULT));

            let decoder = contexts.decoder(decoding(InflateOptions::default()));
            let mut reader = DecodeReader::new(&stream[..], decoder);
            let mut output = Vec::new();
            reader.read_to_end(&mut output).await.unwrap();
            assert!(output == data);
        }
    });
}
