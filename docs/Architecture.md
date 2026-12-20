# Architecture

This document records the intended structure of titanium-press. Only the parts
marked as implemented exist; the rest guides future work and changes with
it.

## Crates

| Crate | Published | Status |
|---|---|---|
| `titanium-press` | Yes, from release tags | `Format`, magic-byte detection and the raw DEFLATE decoder implemented; other codecs planned |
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

## DEFLATE decoder

`titanium_press::deflate` decodes raw DEFLATE (RFC 1951); it is
implemented. Its modules:

- `huffman`: canonical Huffman decoding tables. An 11-bit primary
  literal/length table and an 8-bit primary distance table with
  subtables for longer codes; each entry packs the symbol value, its code
  length and its extra bits, so a literal or a length decodes in one
  lookup. Incomplete codes are accepted only where zlib accepts them.
- `inflate`: the state machine. Each step either completes or leaves the
  state untouched, so input and output can be split anywhere; input is
  taken a byte at a time only when a step needs it.
- `fast`: the inner loop, used while at least 15 input and 280 output
  bytes remain. It refills a 64-bit bit buffer eight bytes at a time,
  decodes up to three literals per refill and copies matches in chunks
  that may overrun the match end into the output slack; it gives back
  the whole bytes it read ahead.
- `window`: the history ring of the streaming decoder.

The streaming `Inflater` writes directly into the caller's output; a
match that reaches before the current output reads the window, which is
updated from each call's output afterwards. The window keeps the ceiling
(32 KiB), its capacity, the live history and the cursor apart. Its
capacity follows a `HistoryPolicy` as the demand `min(output, ceiling)`
grows (`Eager`, or the `Powers`, `Minimax` and `Terminal` reservation
schedules of the project's Lean research), and growth copies the live
history in order. With `WindowTransfer::Compact` a batch larger than the
window writes only its last window's worth of bytes and advances the
cursor by the batch length modulo the capacity; `Every` writes every byte.
The one-shot `inflate` decodes into a growing vector that is its own
history and keeps no window.
