# Architecture

This document records the intended structure of titanium-press. Only the parts
marked as implemented exist; the rest guides future work and changes with
it.

## Crates

| Crate | Published | Status |
|---|---|---|
| `titanium-press` | Yes, from release tags | `Format`, magic-byte detection and the DEFLATE, zlib and gzip decoders and encoders implemented; other codecs planned |
| `titanium-press-e2e` | No (test tooling) | The [Docker end-to-end](../tests/e2e/README.md) peer; compresses and decompresses gzip and zlib |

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

- Pure Rust, `unsafe` code denied (`unsafe_code = "deny"` in the workspace)
  except in the architecture backend modules of `titanium-press`
  ([Unsafe code](#unsafe-code)). Any other exception needs the review
  described in the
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
  The primary part is built by writing each code once and doubling the
  filled part, so a small block's tables cost little to build.
- `inflate`: the state machine. Each step either completes or leaves the
  state untouched, so input and output can be split anywhere; input is
  taken a byte at a time only when a step needs it, except that the code
  lengths of a dynamic block are read eight bytes at a time while eight
  remain, giving back the whole bytes read ahead.
- `fast`: the inner loop, used while at least 15 input and 280 output
  bytes remain. It refills a 64-bit bit buffer eight bytes at a time,
  decodes up to three literals per refill and copies matches, from the
  output or the window, in chunks that may overrun the match end into the
  output slack; it gives back the whole bytes it read ahead. Its exact
  mode decodes the last 280 bytes of an output buffer one symbol per
  refill with exact copies, so a streaming call leaves the slow path
  only the end of the input.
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
history and keeps no window. Since the decoder writes into initialized
output, the vector grows in zeroed steps that double up to 256 KiB, so
zeroing stays a step ahead of the output and in cache; stored blocks are
appended straight from the input without zeroing. The capacity is
reserved from the expected size (twice the input, or a size the
container claims) up to 64 MiB, and doubles beyond it.

## zlib and gzip decoders

`titanium_press::zlib` and `titanium_press::gzip` wrap the DEFLATE decoder;
they are implemented in `decode.rs` files beside the encoders.
Their streaming decoders read the container fields in pieces of any size
and pass the body to an `Inflater`, checksumming its output as it goes;
the one-shot functions decode the body into one vector.

- zlib: the header check, method and window size (CINFO) are verified;
  the window size is the ceiling of the history, so a match reaching
  farther back is an error even when the bytes are in the output. A
  preset dictionary (FDICT) must have the stream's Adler-32 identifier;
  its last window's worth of bytes becomes the history.
- gzip: concatenated members decode as one stream by default, each with
  fresh history. The header CRC (FHCRC) is the low 16 bits of a CRC-32
  kept with its full 32-bit state over the whole header. The extra field,
  file name and comment are bounded by `GzipOptions`; the first member's
  header is reported. Bytes after a member that do not start another one
  are trailing data. The one-shot function takes the size field at the
  end of the input as a hint for the first member's capacity, ignored
  beyond the 1032:1 ratio DEFLATE allows; it is never trusted otherwise.
  A forged size field can still make one call reserve, without touching,
  up to 64 MiB (at most 1032 times the input and the output limit),
  which counts against systems that commit memory on reservation.

## DEFLATE encoder

`titanium_press::deflate::Deflater` (streaming) and `deflate::deflate`
(one shot) compress at a `Level` from 0 to 9, in `deflate/encode/`:

- `window`: a ring of the last 64 KiB of input, for level 1. A position
  in it is the low 16 bits of a stream offset, so nothing slides and no
  table is rebased. The ring keeps the 32 KiB before the parse position
  and the input of the block in progress, from which the block's
  literals are written. A table entry older than the ring names a
  position that holds other bytes of the stream: every candidate match
  is compared byte by byte and must lie at most 32 KiB back.
- `fast` (level 1): greedy parsing with a table of the two latest
  positions of each 4-byte hash, in blocks of at most 48 KiB of input.
- `matcher` (levels 2 to 9): a 64 KiB sliding window with 4-byte hash
  chains (zlib's level table: greedy parsing at levels 2 and 3, lazy
  matching at 4 to 9). Lazy levels also keep the latest position of each
  3-byte hash for nearby 3-byte matches. Levels 6 to 9 switch chains
  during a search, as zlib-ng does at level 9: a longer match must also
  match the 4 bytes at each offset within the best match so far, so the
  search follows the chain of the offset that skips the most candidates.
  Every candidate match is compared byte by byte; a hash hit alone
  proves nothing.
- `block`: blocks of at most 16384 symbols, or at level 1 of at most
  16384 matches, kept as the matches with the number of literals before
  each, and as the literals unless they stay in the window, and written
  as the smallest of a stored, fixed or dynamic block by exact bit
  count.
- `codes`: the symbol tables and the packed code tables that a block is
  written from.
- `huffman`: length-limited canonical codes (15 bits, 7 for the
  code-length code), always complete.
- `writer`: the 64-bit bit writer, and the sink that writes the symbols
  of a block into output reserved by its exact bit count.

The parsers only advance with a full lookahead, the window slides at
fixed positions and the blocks of level 1 end at positions that depend
only on the data, so the output does not depend on how the input is
split, except at a `flush` (a sync flush). `zlib::Encoder` (with preset
dictionaries) and `gzip::Encoder` (with optional header fields) wrap it.

## Hardware acceleration

`titanium_press::accel` chooses, on each call, a backend for each family of
hot loops: CRC-32, Adler-32, the DEFLATE decoder's main loop and the
encoder's match search. A backend is the portable Rust code or a kernel
that uses processor instructions of one or both kinds:

| Kind | Instructions |
|---|---|
| SIMD | SSE, AVX2 and AVX-512 on x86-64; Advanced SIMD (NEON) on aarch64 |
| Dedicated | PCLMULQDQ, VPCLMULQDQ, BMI1/BMI2; the Armv8 CRC-32 and PMULL instructions |

The first kernel of a family (the best first) that the processor supports,
detected at run time with `std::arch::is_x86_feature_detected!` or
`is_aarch64_feature_detected!`, and that the process-wide `accel::Policy`
permits is used; otherwise the portable code. The policy allows each kind
or not (`Policy::ACCELERATED`, the default, allows both;
`Policy::PORTABLE` neither), and `accel::backend` reports the choice.
Every kernel gives exactly the portable code's output, so changing the
policy mid-stream is harmless and compressed output does not depend on
the processor. `--cfg titanium_press_force_soft` removes every kernel at
build time. No x86-64 level beyond the target's default is required: a
build with `-C target-cpu=x86-64-v3` or `native` still detects the
instructions at run time, and alone did not change the crate's throughput
measurably, since its hot loops are serial.

The kernels so far:

| Family | Kernels, the best first | Kinds |
|---|---|---|
| CRC-32 | x86-64: VPCLMULQDQ on four 512-bit (AVX-512) or 256-bit (AVX2) vectors, PCLMULQDQ on four 128-bit lanes with a Barrett reduction; aarch64: the CRC32X instruction on three interleaved streams combined with PMULL, or on one stream | Dedicated; the VPCLMULQDQ ones also SIMD |
| Inflate | x86-64: BMI1/BMI2 with SSSE3 match copies, BMI1/BMI2 alone | Dedicated; the first also SIMD |
| Match (levels 4 to 9) | x86-64: AVX-512BW, AVX2; aarch64: Advanced SIMD | SIMD |
| Adler-32 | x86-64: AVX-512 with VNNI (VPDPBUSD), AVX-512BW, AVX2 (PSADBW byte sums, PMADDUBSW weighted sums); aarch64: Advanced SIMD | SIMD |

Inputs shorter than a kernel's minimum (32 bytes for CRC-32 on x86-64,
16 on aarch64, 64 for Adler-32) take the portable code; `accel::backend`
reports the kernel used for longer ones. The CRC-32 folding and shift
constants are derived in the modules' documentation and recomputed from
the polynomial by the tests.

The decoder's kernels run the portable fast loop's decoding, on the same
tables with the same checks in the same order, with the next table entry
looked up before each refill, bit fields extracted with `shrx` and
`bzhi`, input loads and literal stores without bounds checks, and
(SSSE3) 16-byte match copies with a `pshufb` repeat for distances below
16. Their bounds follow from the loop's input and output margins,
checked once per iteration; table lookups and matches that reach into
the streaming window stay bounds-checked. A kernel stops at its own,
larger output margin (291 bytes) and leaves the rest of the block to the
portable loop. aarch64 uses the portable loop.

The encoder's match search is generic over two steps: the length of a
match and, at levels 6 to 9, the bound that the chain links of a match
put on the next candidate when switching chains. At the lazy levels (4
to 9) a kernel runs the whole parse as a copy compiled for its features,
with SIMD versions of these steps: AVX-512BW compares 64 bytes and takes
16 links at a time, AVX2 32 bytes and 8 links, Advanced SIMD 16 bytes
and 8 links. The greedy levels (2 and 3) keep the portable code, where
the kernels gained nothing. The steps return exactly the portable steps'
results, so the compressed output is the same on every processor and
under every policy.

The fuzz targets `inflate_accel` and `deflate_accel` compare the
backends that `accel::Policy` selects (portable, all kinds, no SIMD, no
dedicated instructions, and a policy per call) through the public API;
kernels that no policy selects on the fuzzing machine are covered by the
unit tests.

### Unsafe code

The kernels need `core::arch` intrinsics, and calling a
`#[target_feature]` function, or an intrinsic that loads or stores through
a raw pointer, is `unsafe`. That is the crate's only exception to
`unsafe_code = "deny"`
([tracking issue](https://github.com/OxiBelt/titanium-press/issues/23)):

- Only files named `x86_64.rs` or `aarch64.rs` under
  `crates/titanium-press/src/` may carry `#![allow(unsafe_code)]`;
  `tests/scripts/check_unsafe_scope.py` enforces it in CI.
- Each such module states its invariants at its top, and every `unsafe`
  block has a `SAFETY` comment (`clippy::undocumented_unsafe_blocks` is
  denied). A `#[target_feature]` function is called only after the
  detection of every feature it enables.
- Memory is reached through slices; raw pointers come only from a slice
  whose length the block has checked, and never outlive it.
- The unit tests compare every kernel the processor supports with the
  portable code, whatever the policy; CI runs them on x86-64 and aarch64
  runners, under Miri where Miri implements the intrinsics, and without
  kernels (`titanium_press_force_soft`).
- Each kernel is reviewed by a non-author before it lands
  ([independent review](../CONTRIBUTING.md#independent-review)).
