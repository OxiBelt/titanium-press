# Roadmap

titanium-press is in initial development. The first milestones are in the order
of the work, and everything in them has landed: it is the content of the first
release, 0.1.0. Each milestone lands as a chain of small pull requests with
unit tests, fuzz targets and the matching
[Docker end-to-end](../tests/e2e/README.md) capabilities.

## Milestone 0: foundation

- Cargo workspace, MSRV 1.100.1, lints and the contributor workflow.
- CI: repository checks, the Rust test matrix (MSRV, stable, beta and
  nightly on Linux, macOS and Windows), packaging, `cargo deny`.
- Docker end-to-end matrix with the reference tools and BusyBox on amd64
  and arm64; every titanium-press scenario pending.
- cargo-fuzz project and the Fuzz workflow, with `format_detect`.
- Release automation: tag-staged releases and crates.io Trusted
  Publishing.
- `titanium_press::Format` and magic-byte detection.

## Milestone 1: DEFLATE family

- Raw DEFLATE decoder (RFC 1951) with bounded memory and streaming input,
  then the zlib (RFC 1950) and gzip (RFC 1952) containers.
- Encoder with selectable levels. At levels 1 to 9 it starts over after
  every 1 MiB of input, so that encoders that each compress some of these
  segments write the bytes of a single one
  ([DEFLATE encoder](Architecture.md#deflate-encoder)).
- Fuzz targets for each decoder (round trips through the encoder, results
  independent of input splitting), and the `decompress:` and `compress:`
  capabilities of `gzip` and `zlib` in the end-to-end peer.

All of it has landed: `deflate`, `zlib` and `gzip` in `titanium-press`,
the `inflate`, `zlib_decode`, `gzip_decode` and `deflate_roundtrip` fuzz
targets ([Fuzz targets](../fuzz/README.md)), and the four capabilities of
the peer.

## Milestone 2: streaming API and I/O

- `no_std` (with `alloc`), with a `std` feature that is on by default.
  Landed.
- A streaming API shared by every format (`titanium_press::stream`).
  Landed.
- `std::io` adapters on top of it (`titanium_press::io`), with the
  `io_adapters` fuzz target. Landed.
- The same adapters for tokio's I/O traits, behind a `tokio` feature that
  is off by default. Landed.

## Milestone 3: one call on several threads

- One-shot compression of the DEFLATE family on several threads, with the
  bytes of the serial encoder. Landed.
- One-shot decompression of the DEFLATE family on several threads, with
  the results of the serial decoder. Landed.

## Milestone 4: pools for asynchronous code

- Reusable encoders and decoders (`titanium_press::pool::ContextPool`),
  with the `pool_contexts` fuzz target. Landed.
- An order by priority for any work (`QueryPool`), and whole inputs
  encoded and decoded in the background in that order (`Pool`), behind the
  `tokio` feature. Landed.

## Later milestones

The other formats, without an order between them:

- Zstandard (RFC 8878). The decoders and encoders have landed, also for one
  call on several threads, with the `zstd_decode`, `zstd_roundtrip`,
  `zstd_parallel` and `zstd_accel` fuzz targets.
- Brotli (RFC 7932). Landed: `brotli` in `titanium-press`, also on several
  threads for one call, with the `brotli_decode`, `brotli_roundtrip` and
  `brotli_parallel` fuzz targets and the capabilities `compress:brotli` and
  `decompress:brotli` of the end-to-end peer.
- xz and LZMA2. Landed: `xz` in `titanium-press`, also on several threads
  for one call, with the `xz_decode` and `xz_encode` fuzz targets and the
  capabilities `compress:xz` and `decompress:xz` of the end-to-end peer.
- bzip2. The decoder and the encoder have landed (`titanium_press::bzip2`),
  both also for one call on several threads, with the `bzip2_decode`,
  `bzip2_parallel` and `bzip2_roundtrip` fuzz targets and the capabilities of
  the end-to-end peer.
- LZ4 frame format. Decoding, and encoding at 12 levels, have landed, both
  also on several threads (`titanium_press::lz4`), with the `lz4_decode` and
  `lz4_roundtrip` fuzz targets and the scenarios of the Docker matrix.

## After 0.1.0 — Dictionary compression transport

Implement the binary content codings of
[RFC 9842](https://www.rfc-editor.org/rfc/rfc9842)
in stages. Start with raw dictionary preparation and header inspection.
Add Zstandard and Shared Brotli codecs, including several threads for one
call. Cover streaming, I/O and the pools, then qualify both directions with
independent peers, fuzz targets and benchmarks. See the
[design](Architecture.md#dictionary-compression-transport).
