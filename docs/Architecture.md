# Architecture

This document records the intended structure of titanium-press. Only the parts
marked as implemented exist; the rest guides future work and changes with
it.

## Crates

| Crate | Published | Status |
|---|---|---|
| `titanium-press` | Yes, from release tags | `Format` and magic-byte detection implemented; codecs planned |
| `titanium-press-e2e` | No (test tooling) | The [Docker end-to-end](../tests/e2e/README.md) peer; reports no capabilities yet |

The project starts with a single published crate. Splitting a format into
a crate of its own (for example to let applications depend on one decoder
only) is decided when the format lands; cargo features of `titanium-press` are
the default way to select formats. Every published crate is listed in
`RELEASE_CRATES` of `scripts/release/release_contract.py`
([releases](Maintenance.md#releases)).

## Formats

`titanium_press::Format` names every planned format: raw DEFLATE, zlib, gzip,
Zstandard, Brotli, xz, bzip2 and LZ4 (frame format). Its names are shared
by the end-to-end harness, the peer's capabilities and the fuzz targets.
`Format::detect` recognizes a stream by its leading bytes; raw DEFLATE and
Brotli have no magic bytes and are never detected.

## Design principles

- Pure Rust, no `unsafe` code (`unsafe_code = "deny"` in the workspace,
  `forbid` in `titanium-press`). An exception needs the review described in the
  [contributor guide](../CONTRIBUTING.md#security-requirements).
- Compressed input is untrusted: decoders bound the memory and work a
  stream can cause (window sizes, dictionary sizes, output limits that the
  caller sets), and report malformed input as errors, never panics.
- Streaming first: decoders and encoders take input in pieces of any size
  and give the same result however the input is split; one-shot helpers
  build on them.
- Sans-I/O cores with `std::io` adapters on top, so the codecs can be used
  without `std` later.
- Interoperability is checked against the reference implementation of
  each format in the end-to-end matrix, both ways.
