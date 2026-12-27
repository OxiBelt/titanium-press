# titanium-press

Compression and decompression formats written in Rust: DEFLATE with its
zlib and gzip containers, Zstandard, Brotli, xz, bzip2, LZ4 and the
dictionary content codings `dcz` and `dcb`.

The crate is in initial development: it is unaudited, and its API may change
between minor versions before 1.0.0. Add it with `cargo add titanium-press`,
or in `Cargo.toml`:

```toml
[dependencies]
titanium-press = "0.2"
```

Each format has a module with functions for whole inputs and a streaming
decoder and encoder:

| Format | Module | Levels | Whole inputs | Streaming |
|---|---|---|---|---|
| Raw DEFLATE | `deflate` | 0 to 9 | `inflate`, `deflate` | `Inflater`, `Deflater` |
| zlib | `zlib` | 0 to 9 | `decompress`, `compress` | `Decoder`, `Encoder` |
| gzip | `gzip` | 0 to 9 | `decompress`, `compress` | `Decoder`, `Encoder` |
| Zstandard | `zstd` | 1 to 22 and below 0 | `decompress`, `compress` | `Decoder`, `Encoder` |
| Brotli | `brotli` | 0 to 11 | `decompress`, `compress` | `Decoder`, `Encoder` |
| Dictionary-compressed Zstandard | `dcz` | 1 to 22 and below 0 | `decompress`, `compress` | `Decoder`, `Encoder` |
| Dictionary-compressed Brotli | `dcb` | 0 to 11 | `decompress`, `compress` | `Decoder`, `Encoder` |
| xz | `xz` | 0 to 9 | `decompress`, `compress` | `Decoder`, `Encoder` |
| bzip2 | `bzip2` | 1 to 9 | `decompress`, `compress` | `Decoder`, `Encoder` |
| LZ4 frames | `lz4` | 1 to 12 | `decompress`, `compress` | `Decoder`, `Encoder` |

The functions for whole inputs also exist for several threads, with the
suffix `_parallel` and the same output. `Format` names the formats, and
`Format::detect` recognizes a stream by its leading magic bytes, which raw
DEFLATE and Brotli do not have. The crate has no dependencies unless the
`tokio` feature is on. See the
[project README](https://github.com/OxiBelt/titanium-press#readme) and the
[changelog](https://github.com/OxiBelt/titanium-press/blob/main/CHANGELOG.md).

## Dictionary codings

Version 0.2.0 adds the binary content codings of
[RFC 9842](https://www.rfc-editor.org/rfc/rfc9842). Supply the exact raw
dictionary resource to both sides. The application handles negotiation,
authorization and caching. A matching hash identifies a dictionary but
does not authenticate the response. Avoid mixing secrets and untrusted
content. The compressed size can reveal what they have in common.

```rust
use titanium_press::{Format, dcb, dcz, dictionary::{Dictionary, Header}};

let dict = Dictionary::new(b"Welcome to our application").unwrap();
let index = dict.prepare();
let input = b"Welcome to our application version 2";
let wire = dcz::compress_with(input, &index, &Default::default()).unwrap();
assert_eq!(Format::detect(&wire), Some(Format::Dcz));
let header = Header::parse(&wire).unwrap().unwrap();
assert_eq!(header.digest, dict.digest());
assert_eq!(dcz::decompress_with(&wire, &dict, &Default::default()).unwrap(), input);
let wire = dcb::compress_with(input, &index, &Default::default()).unwrap();
assert_eq!(dcb::decompress_with(&wire, &dict, &Default::default()).unwrap(), input);
```

Use at least eight bytes for `dcz` and one for `dcb`. The default maximum
is 16 MiB. `Dictionary::with_options` accepts a limit up to 128 MiB.
Reuse the index (up to 16 MiB) across encoders, including parallel calls.

When upgrading from 0.1, size detection buffers with `Format::DETECT_LEN`.
It grew from six to eight bytes to recognize the full `dcz` signature.
Use the `dcz` decoder for that coding. A plain Zstandard decoder skips
the header without verifying the dictionary.

To select a cached dictionary, give `Header::parse` the first 40 bytes for
`dcz` or 36 for `dcb`. If it returns `Ok(None)`, keep the bytes and read
more. Look up the digest among dictionaries the application allows for
this resource. Replay the entire stream, including the header, to the
decoder. Both decoders verify the header before any output.

Pass these encoders and decoders to the same stream and I/O adapters as
other formats. With `tokio`, use `ContextPool::dcz_encoder` or
`ContextPool::dcz_decoder` for a lease and `QueryPool` for a permit.
`Pool::encode_dcz` and `Pool::decode_dcz` combine scheduling and reuse.
The corresponding `dcb` methods share the queue and idle buffer budget.

## Decoding untrusted input

DEFLATE can expand its input about a thousandfold, so a megabyte of
compressed data can decode to a gigabyte, and Brotli has no such bound: a few
bytes can stand for many megabytes. Only `dcz` and `dcb` have a default
output limit (64 MiB per resource). For example, `InflateOptions::default()` has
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
titanium-press = { version = "0.2", features = ["tokio"] }
```

## Priorities

With the `tokio` feature, `pool::Pool` encodes and decodes whole inputs of
raw DEFLATE, zlib, gzip, `dcz` and `dcb` on blocking threads. Each
query has a priority. When more queries wait than may run at the same time,
the one with the largest number goes first, or with
`PriorityOrder::Ascending` the one with the smallest:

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
