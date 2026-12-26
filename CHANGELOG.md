# Changelog

Release notes are maintained here. Each version section (`## X.Y.Z` or
`## X.Y.Z-beta.N`) is used verbatim for its GitHub release and covers every
published crate of the workspace (docs/Maintenance.md#releases).

## Unreleased

- `titanium-press`: `zstd::Level` has the levels below 0 of the reference
  implementation, down to -131072. They are faster than level 1 and make
  larger output: level -5 is like `zstd --fast=5`. So the number of a level
  is an `i32` now.
- `titanium-press`: `zstd::Level` has levels 13 to 22, and level 22 is
  `zstd::Level::BEST`. They look for matches at every position and choose
  the ones that take the fewest bits. The files of the Silesia corpus get
  0.3% to 3.6% smaller than at the same levels of the reference
  implementation, and 10.4% smaller at level 22 than at level 12. From level
  16 on, an encoder needs much more memory than at the levels below: about
  300 MiB at level 16 and up to 4 GiB at level 22. The threads of
  `zstd::compress_parallel` share most of it.
- `titanium-press`: the Zstandard encoder is 3 to 10% faster at the levels
  1, 2 and below 0 on x86-64 processors with BMI2, with the same output.
  `accel::Family` has the new variant `ZstdEncode` for this kernel.
- `titanium-press`: the Zstandard decoder is 15 to 30% faster on x86-64
  processors with BMI2 and SSSE3, for frames that one thread decodes, and
  more if the memory for the output was in use before.
  `accel::Family` has the new variant `ZstdDecode` for this kernel. The
  `zstd_accel` fuzz target compares it with the portable code.
- `titanium-press`: `xz::EncodeOptions` has a `block_budget`, a share of the
  output for more blocks, so that decoders can work on several at the same
  time. The encoder looks for the places where a new block costs the least
  and makes the longest block as short as the budget allows. It needs the
  whole input, so only `xz::compress_with` and `xz::compress_parallel_with`
  use it. Without one, blocks are as before.
- `titanium-press`: `zstd::EncodeOptions` has a `frame_size`, after which the
  Zstandard encoder starts a new frame, so that decoders can work on several
  at the same time. `zstd::compress_with` and `zstd::compress_parallel_with`
  take it, and `zstd::EncoderBuilder` has the same option for the streaming
  encoder. The default stays one frame.
- `titanium-press`: `zstd::decompress_parallel` decodes several frames at the
  same time if their headers say how long their content is. The output and
  the errors are the same as before.
- `titanium-press`: the `xz` module decodes xz files, whole ones with
  `xz::decompress` and in pieces with `xz::Decoder`, which works with the
  I/O adapters like the other decoders. It knows every integrity check
  that the `xz` program writes, the Delta filter and all BCJ filters, and
  files of several blocks and streams, and it verifies all sizes, checks
  and the index. `xz::DecodeOptions` limits the output and the dictionary.
  `DecodeError` has the new variant `Xz` for the errors of the format.
- `titanium-press`: `xz::decompress_parallel` decodes a whole xz file on
  several threads, with the data or the error of `xz::decompress`. A thread
  can start at every stream and block, and where the LZMA2 dictionary is
  reset inside a block. `xz -T0` writes files with several blocks. It needs
  the `std` feature.
- Fuzzing: the `xz_decode` target checks that the xz decoders agree, also on
  several threads, over any bytes and over files that it makes itself, whose
  headers and checks are right. The `xz_encode` target checks that what the
  xz encoders make of any data decodes back to it, and that it does not
  depend on the number of threads or on how the input is split.
- `titanium-press`: the `xz` module also encodes, at levels 0 to 9 with
  the dictionary sizes of the `xz` program: whole inputs with
  `xz::compress` and in pieces with `xz::Encoder`, whose output does not
  depend on the pieces. `xz::EncodeOptions` chooses the check, and a block
  size for streams that others decode on several threads. Without one, a
  new block starts only after so much data that this costs up to 0.1%.
- `titanium-press`: `xz::compress_parallel` and
  `xz::compress_parallel_with` compress one input on several threads. The
  output is that of the serial functions, byte for byte, and the stream is
  not divided into blocks for the threads. They need the `std` feature.
- `titanium-press`: `checksum::Crc64` and `checksum::Sha256`, the larger
  checks of xz files. Both are incremental, and `Crc64::append` joins the
  checksums of parts of a stream that were computed apart.
- `titanium-press`: the LZ4 decoders are faster on frames with checksums and
  long blocks.
- `titanium-press`: `lz4::decompress_parallel` also decodes frames of linked
  blocks on several threads.
- `titanium-press`: `lz4::decompress_parallel` decodes one input on several
  threads, with the output or the error of `lz4::decompress`. It takes
  frames with independent blocks apart, and inputs of several frames.
- `titanium-press`: `lz4::compress_parallel` compresses one input on several
  threads, to the bytes of `lz4::compress`.
- `titanium-press`: `lz4::compress` and the streaming `lz4::Encoder` write
  LZ4 frames at 12 levels. `lz4::EncodeOptions` chooses the level, the
  block size, linked blocks and the checksums.
- `titanium-press-e2e`: the peer compresses and decompresses `lz4`, so the
  Docker matrix runs its scenarios against the `lz4` tool.
- Fuzzing: the `lz4_roundtrip` target checks the LZ4 encoders over any data.
- `titanium-press`: `lz4::decompress` and the streaming `lz4::Decoder` decode
  LZ4 frames, with independent or linked blocks, and check every checksum.
  `DecodeError::Lz4` holds the errors that only this format has.
- Fuzzing: the `lz4_decode` target checks both decoders over any frames.
- `titanium-press`: `checksum::Xxh32` is xxHash32 with the seed 0, the
  checksum of LZ4 frames.
- `titanium-press`: the `brotli` module decodes and encodes Brotli (RFC
  7932), one-shot (`brotli::decompress`, `brotli::compress`) and streaming
  (`brotli::Decoder`, `brotli::Encoder`, also behind the `stream` traits and
  the I/O adapters), at levels 0 to 11. `DecodeError` has a new variant,
  `Brotli`, with the reason in `brotli::FormatError`.
- `titanium-press`: `brotli::compress_parallel` compresses one input on
  several threads, with the bytes of `brotli::compress`, and
  `brotli::decompress_parallel` decodes one stream on several, with the
  output or the error of `brotli::decompress`. The threads can share the
  decoding only of a stream of this encoder for more than 16 MiB of data (32
  MiB at levels 5 to 9, 64 MiB at 10 and 11); it has the places where they can
  start. They need the `std` feature.
- Fuzzing: the `brotli_decode`, `brotli_roundtrip` and `brotli_parallel`
  targets check the Brotli decoder, the encoder and the functions that use
  several threads.
- End-to-end tests: the Docker matrix checks Brotli against the reference
  tool, both ways.
- `titanium-press`: `bzip2::decompress_parallel` decodes one input on several
  threads, with the output or the error of `bzip2::decompress`. It works for
  the streams of any encoder that have more than one block and needs the
  `std` feature.
- Fuzzing: the `bzip2_parallel` target checks it against the serial function.
- `titanium-press`: `bzip2::decompress` and the streaming `bzip2::Decoder`
  decode bzip2 streams, also several ones after another. What is wrong with
  a stream is the `bzip2::FormatError` in the new `DecodeError::Bzip2`.
- End-to-end tests: `titanium-press-e2e` decompresses `bzip2`.
- Fuzzing: the `bzip2_decode` target checks the bzip2 decoders against each
  other.
- `titanium-press`: the bzip2 encoder: `bzip2::Encoder` (streaming, also
  through `stream::Encode`) and `bzip2::compress` (one shot), with the
  levels 1 to 9 of bzip2 (`bzip2::Level`). At level 9 it gives 0.26% fewer
  bytes than bzip2 1.0.8 for 15 files together. A `flush` ends the bzip2
  stream and starts another one, which decoders read as one with the first.
- End-to-end tests: the `titanium-press-e2e` peer compresses `bzip2`.
- Fuzzing: the `bzip2_roundtrip` target checks that the output of the bzip2
  encoder decodes to its input, also after each flush, and that it does not
  depend on the splits of the input or on the number of threads.
- `titanium-press`: `bzip2::compress_parallel` compresses one input on
  several threads. The output is that of `bzip2::compress`, byte for byte.
  It needs the `std` feature.
- `titanium-press`: `zstd::decompress_parallel` decodes Zstandard frames of
  any encoder on several threads, with the output or the error of
  `zstd::decompress`.
- Fuzzing: the `zstd_parallel` target checks that function against the
  serial one.
- `titanium-press`: `zstd::compress_parallel` compresses one input on
  several threads, into the frame of `zstd::compress`.
- `titanium-press`: `zstd::compress` and `zstd::Encoder` write Zstandard
  frames at levels 1 to 12 (`zstd::Level`), the latter also through
  `stream::Encode` and `io::EncodeWriter`, and with a checksum if asked.
- `titanium-press-e2e`: compresses and decompresses Zstandard, so its
  end-to-end scenarios are no longer pending.
- Fuzzing: the `zstd_roundtrip` target checks that the Zstandard encoders
  agree however the input is split, and that their output decodes back.
- `titanium-press`: `zstd::Decoder` decodes Zstandard frames as a stream,
  also through `stream::Decode` and `io::DecodeReader`.
- Fuzzing: the `zstd_decode` target checks that the Zstandard decoders
  agree however the input is split.
- `titanium-press`: `zstd::decompress` decodes Zstandard frames, and
  `zstd::decompress_with_dictionary` those that need a dictionary. Limits
  for the output and the window are in `zstd::DecodeOptions`. Errors are
  `DecodeError::Zstd` or one of the shared variants.
- `titanium-press`: `checksum::Xxh64` computes XXH64, the checksum of
  Zstandard frames.
- `titanium-press`: with the `tokio` feature, the `pool` module decides
  which encoding and decoding operations go first, by a priority number.
  `pool::Pool` encodes and decodes whole inputs in the background,
  `pool::QueryPool` gives any work its turn, and `pool::ContextPool` lends
  streaming encoders and decoders that use the memory of earlier ones. The
  largest or the smallest number goes first (`pool::PriorityOrder`). The
  feature now enables tokio's `rt` and `sync`, which add no dependency, and
  needs tokio 1.49 or later.
- End-to-end tests: `titanium-press-e2e pool` runs batches of operations
  with priorities through the pools, and the Docker matrix checks their
  results against the reference tools and BusyBox, and their order.
- The unit tests and the Docker end-to-end matrix also run on riscv64.
- Fuzzing: the `pool_contexts` target checks that encoders and decoders of
  a `ContextPool` do what new ones do.
- `titanium-press`: `deflate::deflate_parallel`, `zlib::compress_parallel`
  and `gzip::compress_parallel` compress one input on several threads. The
  output is that of the serial functions, byte for byte. They need the
  `std` feature.
- `titanium-press`: `deflate::inflate_parallel`, `zlib::decompress_parallel`
  and `gzip::decompress_parallel` decode one stream on several threads,
  with the output or the error of the serial functions. Streams of this
  crate longer than 1 MiB and those of pigz have the places that threads
  can start from. They need the `std` feature.
- Fuzzing: the `inflate_parallel` target checks these functions against the
  serial ones.
- `titanium-press`: `checksum::Crc32::append` and `Adler32::append` join
  the checksums of parts of a stream that were computed apart.
- `titanium-press`: DEFLATE levels 1 to 9 start over after every 1 MiB of
  input (`Deflater::SEGMENT_LEN`), with the last 32 KiB as their window.
  Encoders that each compress some of these segments, given the 32 KiB
  before them (`Deflater::for_segment`) and ended with a flush, now give
  exactly the bytes of a single encoder. Inputs longer than 1 MiB give
  other bytes than before: between 0.5% fewer and 0.1% more for each of 25
  files, and 0.01% more for all of them together.
- Fuzzing: the `deflate_segments` target checks that the joined output of
  an encoder for each segment is the output of a single encoder.
- `titanium-press`: DEFLATE levels 2 to 9 give the same bytes however the
  input is split between writes, as documented. The upkeep of the hash
  chains also ran where a write ended, which changed the matches of a few
  inputs. Every such stream decoded correctly.
- `titanium-press`: the `tokio` feature, off by default, implements tokio's
  `AsyncRead` for `io::DecodeReader` and `AsyncWrite` for
  `io::EncodeWriter`. Without it the crate still has no dependencies.
- `titanium-press`: `std::io` adapters for every format:
  `io::DecodeReader` reads the data of a compressed `BufRead` source and
  leaves what follows the stream in it, and `io::EncodeWriter` compresses
  into a `Write` sink. `DecodeError` converts into `io::Error`.
- Fuzzing: the `io_adapters` target checks the `std::io` adapters against
  the one-shot functions over sources and sinks that split and fail.
- `titanium-press`: the `stream::Decode` and `stream::Encode` traits cover
  the streaming decoders and encoders of every format.
  `gzip::Decoder::accepts_input` tells whether another member may follow.
- `titanium-press`: the crate is `no_std` with `alloc`. The new `std`
  feature, on by default, adds the `std::io` adapters and the run-time
  detection of processor instructions; without it a kernel is used only if
  the build target has its instructions. Targets without vector registers in
  their ABI, such as `x86_64-unknown-none`, use the portable code.
- `titanium-press`: DEFLATE levels 2 to 9 no longer follow hash chains
  from heads more than a ring size back, which read as recent positions
  and led searches through unrelated candidates. Compressed bytes may
  change slightly.
- Raise the minimum supported Rust version to 1.100.1. Document the
  x86-64-v3 Linux release baseline for GNU and musl.
- `titanium-press`: DEFLATE levels 2 to 9 stop repeated chain walks
  and use a longer hash key locally on small alphabets. Deep searches
  can switch keys within the required prefix. Compressed bytes may
  change. Write splits without a flush still give the same stream.
  Levels 1 to 9 size initial sequence storage from the first write.
  At levels 2 to 9, raw one-shot messages up to 8 KiB use a smaller
  link table with the same results as streaming.

- Fuzzing: the `inflate_accel` and `deflate_accel` targets check that
  every acceleration policy, including a policy that changes mid-stream,
  decodes and compresses exactly like the portable code.
- `titanium-press`: DEFLATE levels 2 to 9 estimate a useful match
  length from the previous block's codes and literal costs.
- `titanium-press`: DEFLATE levels 2 to 9 use a new match search: hash
  chains in the ring window of level 1, whose links hold four positions
  each, with level settings of their own instead of zlib's. Most levels
  compress faster at about the earlier size, levels 2 and 3 compress
  much smaller instead, and the streams differ from earlier ones but
  decode the same. The SIMD kernels of the earlier match search and the
  `accel` family `Match` are gone: the new search has no step that they
  speed up. An encoder uses about 640 KiB (320 KiB at level 1), and a
  preset dictionary counts up to its last 32768 bytes.
- `titanium-press`: DEFLATE level 1 uses a new parser: a ring window
  whose positions never move and a table of the two latest positions of
  each 4-byte hash. It compresses faster and smaller than before; its
  streams differ from earlier ones but decode the same.
- `titanium-press`: DEFLATE decoding on x86-64 uses kernels of its main
  loop built for BMI1/BMI2, with SSSE3 match copies when available
  (`accel` family `Inflate`).
- `titanium-press`: CRC-32 uses carry-less multiplication when the
  processor has it: PCLMULQDQ, and VPCLMULQDQ with AVX2 or AVX-512, on
  x86-64; the Armv8 CRC-32 instructions with PMULL on aarch64.
- `titanium-press`: Adler-32 uses vector kernels: AVX2, AVX-512 and
  AVX-512 VNNI on x86-64, Advanced SIMD on aarch64.
- `titanium-press`: `accel` reports and restricts the hardware acceleration
  of the codecs: a process-wide `Policy` allows SIMD and dedicated
  instructions or not, and `accel::backend` names the backend each family
  uses. Kernels are detected at run time and give exactly the portable
  code's output; `--cfg titanium_press_force_soft` removes them. The crate
  now allows `unsafe` code in its architecture backend modules only.
- Benchmark harness (`bench/`, unpublished): titanium-press against zlib-rs,
  miniz_oxide and libdeflate, and the history-window experiments.
- End-to-end tests: the `titanium-press-e2e` peer compresses and
  decompresses `gzip` and `zlib` (standard input to standard output,
  streaming, default level), so the titanium-press scenarios of both
  formats run against the reference tools and BusyBox.
- Fuzzing: the `inflate`, `zlib_decode` and `gzip_decode` targets check
  that the one-shot and streaming decoders agree however input and output
  are split, that output limits are exact and that decoded data
  round-trips through the encoders; `deflate_roundtrip` checks the raw
  DEFLATE, zlib and gzip encoders across levels, input splits, sync
  flushes, dictionaries and gzip header fields.
- `titanium-press`: the raw DEFLATE encoder (`deflate::Deflater`,
  `deflate::deflate`) with levels 0 to 9 (`deflate::Level`): stored
  blocks at level 0, greedy matching at levels 1 to 3 and lazy
  matching at levels 4 to 9, with each block emitted as the smallest of a
  stored, fixed or dynamic block. Its output does not depend on how the
  input is split; `flush` makes a sync flush. The zlib (`zlib::Encoder`,
  `zlib::compress`, with preset dictionaries) and gzip (`gzip::Encoder`,
  `gzip::compress`, with optional header fields) writers wrap it.
- `titanium-press`: zlib (RFC 1950) and gzip (RFC 1952) decoders, streaming
  (`zlib::Decoder`, `gzip::Decoder`) and one-shot (`zlib::decompress`,
  `zlib::decompress_with_dictionary`, `gzip::decompress`). zlib: header
  checks, the header's window size as the match distance limit, preset
  dictionaries checked by their Adler-32, the Adler-32 trailer. gzip:
  concatenated members with fresh history, the header CRC over the whole
  header, CRC-32 and size per member, bounded header fields
  (`gzip::GzipOptions`), and trailing data reported.
- `titanium-press`: raw DEFLATE decoder (RFC 1951): the streaming
  `deflate::Inflater`, independent of how input and output are split, and
  the one-shot `deflate::inflate`. Bounded memory (a history window of at
  most 32 KiB, grown along a selectable `HistoryPolicy`), an optional
  output limit, and errors instead of panics on malformed input.
- `titanium-press`: `checksum::Crc32` (gzip) and `checksum::Adler32` (zlib),
  incremental and independent of how the input is split.
- `titanium-press`: `Format` names the supported formats (raw DEFLATE, zlib,
  gzip, Zstandard, Brotli, xz, bzip2, LZ4) and detects them by their magic
  bytes.
- Repository foundation: workspace and crate layout, MSRV 1.100.0, CI,
  Docker end-to-end matrix against the reference tools, fuzzing and
  crates.io release automation. No encoder or decoder yet.
