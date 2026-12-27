# Changelog

Release notes are maintained here. Each version section (`## X.Y.Z` or
`## X.Y.Z-beta.N`) is used verbatim for its GitHub release and covers every
published crate of the workspace (docs/Maintenance.md#releases).

## 0.2.0

Version 0.2.0 adds dictionary-compressed Zstandard (`dcz`) and
dictionary-compressed Brotli (`dcb`), the two content codings of
[RFC 9842](https://www.rfc-editor.org/rfc/rfc9842). For example, a server
can compress a new version of a resource using an older version that
the client already has.

### Using a shared dictionary

- Give both sides the same raw bytes. For a single use, call
  `dcz::compress(input, bytes)` and `dcz::decompress(&wire, bytes)`,
  or the corresponding `dcb` functions.
- For repeated use, create a `dictionary::Dictionary` once. Call
  `prepare()` to build a reusable match index for `compress_with`.
  Pass the original dictionary to `decompress_with`.
- Both codings support whole inputs and streams with `no_std` and
  `alloc`. The default `std` feature adds parallel calls and synchronous
  I/O. The optional `tokio` feature adds asynchronous I/O, reusable
  codec leases and priority scheduling through `pool::Pool`.

### Upgrading from 0.1

- Set `titanium-press = "0.2"` in `Cargo.toml`. Rust 1.100.1 remains
  the minimum. The default build still has no dependencies.
- `Format::ALL` now includes `Format::Dcz` and `Format::Dcb`. Update
  format allowlists and size detection buffers with `Format::DETECT_LEN`,
  which grew from six to eight bytes. `Format::detect` recognizes the
  eight-byte `dcz` signature even though it also starts a Zstandard
  skippable frame. Use the `dcz` decoder to verify the dictionary.
- Ordinary `brotli::Encoder` and `brotli::Decoder` remain `Send + Sync`
  on targets without pointer atomics. Dictionary handles on those
  targets use `Rc` and must stay on one thread.

### Limits and responsibilities

- Dictionaries need at least eight bytes for `dcz` and one for `dcb`.
  The default maximum is 16 MiB, configurable up to 128 MiB. The
  prepared index uses up to another 16 MiB.
- Both new decoders limit output to 64 MiB per resource by default.
  Set `max_output` to suit your application. Other decoders still
  have no default output limit.
- Use `dictionary::Header::parse` to select a permitted dictionary.
  Pass the entire stream, including the header, to the decoder.
  The digest identifies the dictionary but cannot authenticate the
  response. Applications handle HTTP negotiation, authorization and
  caching. Keep secrets separate from untrusted content.

The crate remains unaudited and in initial development. Only the latest
release on crates.io receives security fixes. Support for 0.1.0 ends
when 0.2.0 is published there.

## 0.1.0

The first release. `titanium-press` compresses and decompresses in pure Rust,
without dependencies by default. It is in initial development: the crate is
unaudited, and its API may change between minor versions before 1.0.0.

### Formats

Every format has functions for whole inputs and a streaming decoder and
encoder, whose result does not depend on how the input is split. The
decoders give an error for malformed input.

- Raw DEFLATE (RFC 1951, `deflate`), zlib (RFC 1950, `zlib`) and gzip
  (RFC 1952, `gzip`), at levels 0 to 9. Preset dictionaries for raw DEFLATE
  and zlib; several members and optional header fields for gzip.
- Zstandard (RFC 8878, `zstd`), at levels 1 to 22 and below 0, down to
  -131072. `frame_size` divides the output into several frames, which
  decoders can work on at the same time. The decoders take dictionaries, the
  encoders do not.
- Brotli (RFC 7932, `brotli`), at levels 0 to 11. Windows of more than 24 bits,
  an extension of the format, are not supported.
- xz (`xz`), at levels 0 to 9 with the dictionary sizes of the `xz` program.
  The decoder knows every integrity check that `xz` writes, the Delta filter
  and all BCJ filters, and files of several blocks and streams. `block_size`
  and `block_budget` divide the output into blocks, which decoders can work on
  at the same time. The encoder uses the LZMA2 filter alone.
- bzip2 (`bzip2`), at levels 1 to 9, also several streams one after another.
- LZ4 frames (`lz4`), at levels 1 to 12, with independent or linked blocks and
  optional checksums. Dictionaries and legacy frames are not supported.
- `Format` names the formats and detects them by their magic bytes, which raw
  DEFLATE and Brotli do not have.

### Several threads

- Every format compresses and decompresses one input on several threads, with
  the functions whose names end in `_parallel` (and `_parallel_with`). They
  need the `std` feature.
- The compressed bytes are those of the function for one thread, whatever the
  number of threads. The decoders give the same output or the same error.
- How much the threads can share when they decode depends on the stream. The
  streams of this crate have places to start from: DEFLATE after every 1 MiB,
  Brotli in streams for more than 16 MiB of data (32 MiB at levels 5 to 9,
  64 MiB at 10 and 11). So do those of `pigz` and `xz -T0`, bzip2 streams of
  more than one block, LZ4 frames and the Zstandard frames of any encoder; a
  single Zstandard frame gets about four times as fast at most.

### Streams, I/O and pools

- The `stream::Decode` and `stream::Encode` traits cover the streaming
  decoders and encoders of every format.
- `io::DecodeReader` and `io::EncodeWriter` put them on `std::io` sources and
  sinks. With the `tokio` feature, off by default, they also implement
  tokio's `AsyncRead` and `AsyncWrite`.
- With the `tokio` feature, the `pool` module encodes and decodes raw DEFLATE,
  zlib and gzip in the background and decides by a priority number which
  operation goes first (`pool::Pool`). `pool::QueryPool` gives any work its
  turn, and `pool::ContextPool` lends encoders and decoders that use the
  memory of earlier ones.
- `checksum` has the checksums of the formats: CRC-32, Adler-32, CRC-64,
  SHA-256, xxHash32 and XXH64.

### Platforms

- The crate is `no_std` with `alloc`. The `std` feature, on by default, adds
  the I/O adapters, the functions for several threads and the run-time
  detection of processor instructions.
- Kernels for x86-64 (CRC-32, Adler-32, decoding DEFLATE and Zstandard, and
  the fastest Zstandard levels) and aarch64 (CRC-32 and Adler-32) give the
  same output as the portable code. `accel` reports and restricts them, and
  `--cfg titanium_press_force_soft` removes them. Only these kernels contain
  `unsafe` code.
- Rust 1.100.1 or later is required.
- The tests run on Linux (x86-64, aarch64 and riscv64), macOS (arm64) and
  Windows (x86-64 and arm64). On Linux, the formats are also checked both ways
  against their reference tools, except raw DEFLATE.

### Before you use it

- The decoders do not limit the size of their output by default. Set
  `max_output` in their options for input that is not trusted.
- The Zstandard encoder needs much more memory from level 16 on: about 300 MiB
  at level 16 and up to 4 GiB at level 22.
- Compressed bytes may change between releases. Do not rely on them being
  equal, for example in hashes of compressed data.
