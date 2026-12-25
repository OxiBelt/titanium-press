# titanium-press

Compression and decompression formats written in Rust: DEFLATE with its
zlib and gzip containers, Zstandard, Brotli, xz, bzip2 and LZ4.

The crate is in initial development. It names the formats (`Format`),
detects an encoded stream by its leading magic bytes (`Format::detect`) and
decodes raw DEFLATE (`deflate::inflate` and the streaming
`deflate::Inflater`) and its zlib and gzip containers (`zlib::decompress`,
`gzip::decompress` and their streaming `Decoder`s). It encodes them at
levels 0 to 9 (`deflate::deflate`, `zlib::compress`, `gzip::compress` and
the streaming `Deflater` and `Encoder`s). It decodes Zstandard
(`zstd::decompress` and the streaming `zstd::Decoder`) and encodes it at
levels 1 to 22 and below 0 (`zstd::compress` and the streaming
`zstd::Encoder`). It decodes and encodes Brotli, at levels 0 to 11
(`brotli::decompress`, `brotli::compress` and the streaming
`brotli::Decoder` and `brotli::Encoder`). It decodes xz files
(`xz::decompress` and the streaming `xz::Decoder`) and encodes them at
levels 0 to 9 (`xz::compress` and the streaming `xz::Encoder`). It decodes
bzip2 (`bzip2::decompress` and the streaming `bzip2::Decoder`) and encodes
it at levels 1 to 9 (`bzip2::compress` and the streaming `bzip2::Encoder`).
It decodes LZ4 frames (`lz4::decompress` and the streaming `lz4::Decoder`)
and encodes them at levels 1 to 12 (`lz4::compress` and the streaming
`lz4::Encoder`). It has no dependencies unless the `tokio` feature is on.
See the [project README](https://github.com/OxiBelt/titanium-press#readme).

## Decoding untrusted input

DEFLATE can expand its input about a thousandfold, so a megabyte of
compressed data can decode to a gigabyte, and Brotli has no such bound: a few
bytes can stand for many megabytes. The decoders do not limit the
decoded size by default: `InflateOptions::default()` has
`max_output: None`. Set `max_output` to the most bytes the application
accepts whenever the input is not trusted. A stream that decodes to more
is the error `DecodeError::OutputLimit`:

```rust
use titanium_press::deflate::{DecodeError, InflateOptions, Level};
use titanium_press::gzip;

let stream = gzip::compress(&[0; 1_000_000], Level::DEFAULT);

let options = InflateOptions {
    max_output: Some(64 * 1024), // bytes
    ..InflateOptions::default()
};
let result = gzip::decompress(&stream, &options);
assert_eq!(result, Err(DecodeError::OutputLimit));
```

The limit works the same for raw DEFLATE, zlib and gzip, for Brotli
(`brotli::DecodeOptions`), and in the streaming decoders (`with_options`).
For gzip it counts the output of all members together. Zstandard frames and
bzip2 streams can expand their input more than ten thousandfold, xz streams
about 7,000 times and LZ4 frames up to 255 times; `zstd::DecodeOptions`,
`xz::DecodeOptions`, `bzip2::DecodeOptions` and `lz4::DecodeOptions` have the
same limit for all frames or streams together. The one-shot functions keep
the whole output in memory. A streaming decoder writes into the caller's
buffer, so its own memory stays bounded without a limit, but the total output
does not. That of xz keeps as much of its latest output as the file says that
it needs, up to 4 GiB; `xz::DecodeOptions::max_dictionary` limits this.

## Reading and writing streams

The streaming decoders and encoders do no I/O themselves. `io::DecodeReader`
and `io::EncodeWriter` put any of them on a `std::io` source or sink:

```rust
use std::io::{Read, Write};

use titanium_press::deflate::Level;
use titanium_press::gzip;
use titanium_press::io::{DecodeReader, EncodeWriter};

fn main() -> std::io::Result<()> {
    let mut writer = EncodeWriter::new(Vec::new(), gzip::Encoder::new(Level::DEFAULT));
    writer.write_all(b"hello, world")?;
    let stream = writer.finish()?;

    let mut reader = DecodeReader::new(&stream[..], gzip::Decoder::new());
    let mut data = String::new();
    reader.read_to_string(&mut data)?;
    assert_eq!(data, "hello, world");
    Ok(())
}
```

The source of a `DecodeReader` is a `BufRead`: wrap a file or a socket in a
`BufReader`. An `EncodeWriter` must be finished; dropping it leaves a
truncated stream.

With the `tokio` feature the same types implement tokio's `AsyncRead` (over
an `AsyncBufRead`, such as tokio's `BufReader`) and `AsyncWrite`; there,
`shutdown` ends the stream:

```toml
[dependencies]
titanium-press = { version = "...", features = ["tokio"] }
```

## Priorities

With the `tokio` feature, `pool::Pool` encodes and decodes whole inputs on
the runtime's threads for blocking work. Each query has a priority. When
more queries wait than may run at the same time, the one with the largest
number goes first, or with `PriorityOrder::Ascending` the one with the
smallest:

```rust,ignore
use titanium_press::deflate::{InflateOptions, Level};
use titanium_press::pool::{Decoding, Encoding, Pool, PoolError, QueryOptions};

async fn example() -> Result<(), PoolError> {
    let pool = Pool::new(QueryOptions::default());
    let backup = pool.encode(Encoding::Gzip(Level::BEST), vec![0; 100_000], 1);
    let answer = pool.encode(Encoding::Zlib(Level::FASTEST), "hello, world", 10);
    let (answer, backup) = (answer.await?, backup.await?);

    let options = InflateOptions {
        max_output: Some(1 << 20), // bytes
        ..InflateOptions::default()
    };
    let data = pool.decode(Decoding::Zlib(options), answer, 10).await?;
    assert_eq!(data, b"hello, world");
    let data = pool.decode(Decoding::Gzip(options), backup, 1).await?;
    assert_eq!(data.len(), 100_000);
    Ok(())
}
```

Below it are `pool::QueryPool`, which gives any work its turn, for instance
each piece of a long stream, and `pool::ContextPool`, which lends streaming
encoders and decoders that use the memory of earlier ones.

## Features

- `std` (default): adds the `std::io` adapters and the functions that use
  several threads (`gzip::compress_parallel`, `zstd::decompress_parallel`
  and their like), and detects the processor's instructions at run time.
  Without it (`default-features = false`) the crate is `no_std` and needs
  only `alloc`; every format works the same, with the instructions that
  the build target has.
- `tokio` (off by default): implements tokio's I/O traits for the adapters
  and adds the `pool` module. It enables the features `rt` and `sync` of
  the `tokio` crate; the application chooses its runtime. Implies `std`.

## Requirements

Rust 1.100.1 or newer is required. Licensed under
[Apache-2.0](https://github.com/OxiBelt/titanium-press/blob/main/LICENSE).
