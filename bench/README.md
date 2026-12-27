# Benchmarks

`titanium-press-bench` measures the DEFLATE, zlib and gzip codecs of
titanium-press against [zlib-rs] (through flate2), [miniz_oxide] and
[libdeflate] (C, through libdeflater), and its LZ4 frames against [liblz4]
(C, through lz4-sys) and [lz4_flex]. It also runs the history-window
experiments that the Lean research proposed: the window growth policies
(`HistoryPolicy`) and the compact window transfer (`WindowTransfer`).

The crate is not a member of the workspace and has its own lockfile, like
the [fuzz targets](../fuzz/README.md). It is test tooling and never
published. CI checks its dependencies with the workspace's `cargo deny`
policy, and Dependabot proposes their updates, but no CI job builds it:
build it locally before merging an update. It allows `unsafe` only for its
counting allocator and the calls of liblz4.

## Running

```sh
bench/scripts/fetch-corpora.sh /tmp/corpora      # Canterbury and Silesia
cargo run --release --manifest-path bench/Cargo.toml -- \
  --corpus /tmp/corpora/silesia --corpus /tmp/corpora/large \
  --out results.csv > summary.md
```

Without `--corpus` a deterministic 12 MiB synthetic corpus (text, runs
and copies, random bytes) is used. `--only EXPERIMENT` (repeatable)
selects experiments, `--min-time SECONDS` sets the least time per
measurement (default 1) and `--quick` shortens everything for a smoke
test. `--accel portable` runs titanium-press with its portable code only
(no SIMD or dedicated-instruction kernels); the summary names the backend
of each family. Pin the CPU frequency and run on an otherwise idle machine for
numbers worth comparing; record the CPU, kernel and `rustc -vV`.

## Experiments

Every output is checked against the original data before it is timed; a
mismatch stops the run. Throughput is uncompressed bytes per second
(MB/s, 10^6 bytes), the median of at least three runs. `alloc_bytes` is
the total requested from the allocator by one run (per message in
`small`).

| Experiment | What is measured |
|---|---|
| `compress` | Raw DEFLATE at levels 1, 6 and 9: compressed size and speed. |
| `decompress` | Raw DEFLATE streams from zlib-rs and titanium-press at level 6, decoded one-shot into a growing buffer and in one call into a buffer of the known size (libdeflate needs the size). |
| `stream` | Streaming decoding through a 4 KiB and a 64 KiB output buffer. |
| `containers` | The same as `decompress` for zlib and gzip, with checksums. |
| `history` | titanium-press streaming at output buffers of 1 KiB to 1 MiB under every growth policy and window transfer. |
| `checksum` | CRC-32 and Adler-32 of each input: titanium-press under the chosen policy and with the portable code only, and libdeflate. |
| `small` | Inputs cut into 256 B to 16 KiB messages, each its own stream with a fresh decoder: every implementation, and titanium-press streaming under every growth policy. |
| `dictionary` | With feature `dictionary`, preparation and repeated dcz and dcb encoding and decoding with related and unrelated resources. |

[zlib-rs]: https://github.com/trifectatechfoundation/zlib-rs
[miniz_oxide]: https://github.com/Frommi/miniz_oxide
[libdeflate]: https://github.com/ebiggers/libdeflate
[liblz4]: https://github.com/lz4/lz4
[lz4_flex]: https://github.com/PSeitz/lz4_flex

The summary on standard output has one Markdown table per experiment; the
CSV has one row per measurement.

## Dictionary compression

The optional `dictionary` experiment enables the library's `tokio` feature
for the synchronous context pool. Run the deterministic smoke test with

```sh
cargo run --manifest-path bench/Cargo.toml --release --locked \
  --features dictionary -- --only dictionary --quick --out dictionary.csv
```

Omit `--quick` to measure up to 64 MiB per input instead of 512 KiB. Use
`--corpus` to supply files. Files shorter than eight bytes are skipped.
The related dictionary is the first 16 MiB or less of the measured
input, with byte zero and every 257th byte after it XORed with 0x5a. The
unrelated dictionary is a fixed pseudorandom sequence of the same length.

- `copy-and-hash` builds a shared dictionary. `index` prepares the encoder
  index from that handle. These rows use dictionary bytes for throughput
  and zero for `compressed`.
- Every other row uses those handles and the codec defaults. The harness
  checks encoded bytes against one-shot compression and decoded output
  against the input before timing. The percentage in the table is
  `100 * compressed / size` including the transport header.
- `parallel-2` requests up to two threads. A call can run on one thread,
  particularly when a stream fits in one Brotli stripe. A short smoke run
  cannot establish parallel speedup.
- `pool` checks out a streaming context from a warmed `ContextPool` that
  keeps one idle context per kind. Each call allocates its own output.
  The decoder grows it in 64 KiB increments. Allocations include the
  output, thread setup and worker allocations when applicable. They omit
  pool construction, dictionary preparation and any retained memory.

## Paired encoder runs

The separate `--encode` entry point measures one raw one-shot message in
a fresh process. Use `bench/scripts/encode.py` to drive it. Build the
same harness against each checkout and copy the binaries to distinct
filenames. For an older tree use the current `bench/` directory and the
older `crates/` directory, each with its own corresponding lockfile.

```sh
export RUSTFLAGS='-C target-cpu=x86-64-v3'
export CARGO_TARGET_DIR="$(mktemp -d)"
export CFLAGS_x86_64_unknown_linux_gnu=-march=x86-64-v3
export CFLAGS_x86_64_unknown_linux_musl=-march=x86-64-v3
for abi in gnu musl; do
    target="x86_64-unknown-linux-$abi"
    cargo +1.100.1 build --manifest-path bench/Cargo.toml --release \
        --locked --target "$target"
    cp "$CARGO_TARGET_DIR/$target/release/titanium-press-bench" \
        "$CARGO_TARGET_DIR/trial-$abi"
done
# Replace 12 with an allowed idle CPU and supply the baseline build.
taskset -c 12 python3 bench/scripts/encode.py /tmp/corpora \
    /tmp/base-gnu "$CARGO_TARGET_DIR/trial-gnu" --peers > mini.csv
```

The default inputs are the middle 512 KiB of E.coli, nci, bible.txt,
mozilla and x-ray, three alternating DNA and binary inputs, and six
prefixes of a synthetic JSON response. Files are made in a temporary
directory. The three shifts have six segments at 50, 100 and 150 KiB
respectively. The encoder block limit is 48 KiB.

Use `--levels 0 1 2 3 4 5 6 7 8 9` to cover every level. Use
`--case E.coli` (repeatable) for focused runs. `--full` selects all
files in `large` and `silesia`. `--peers` adds zlib-rs and libdeflate
via the last build (libdeflate only for nonzero levels). Each round
reverses the build order at each case and level. Pin the CPU and keep
other measurements off the machine. For each case the harness validates
a separate output through another library before timing, then repeats
compression with a new encoder until `--ms` milliseconds have elapsed.
Zero measures sizes and allocations only. Default is six rounds of 50 ms.

CSV `ns` covers `runs` encodes. Divide by `runs` for latency in ns or
multiply `size * runs / ns` by 1000 for MB/s. `load` is the one-minute
system load before launch. `init_bytes` counts heap requests at
`Deflater::new` for titanium-press only. `alloc_bytes` measures a
separate complete encode including the output, counting reallocations
as growth. These are neither resident sizes nor external C allocations.
See the [DEFLATE experiment notes](research/deflate.md).

## Several threads

`--threads` measures `gzip::compress_parallel` and
`gzip::decompress_parallel` by the number of threads, or with
`--format zstd`, `--format brotli`, `--format xz` or `--format bzip2` those of
that format:

```sh
cargo run --release --manifest-path bench/Cargo.toml -- \
  --threads 1,2,4,8,16 --levels 1,6 --rounds 5 /tmp/corpora/silesia \
  > threads.csv
```

Each path is one input. The files of a directory are joined. A path that
ends in `.gz`, or `.zst`, `.br`, `.xz` or `.bz2` for the other formats, is a
stream to decode, for instance one of pigz, zstd, brotli, xz or bzip2. Every
output is compared with that of the serial functions first. Without
`--levels`, the levels are 1 and 6 for gzip, brotli and xz, 1, 3 and 9 for
zstd, and 1 and 9 for bzip2. Those of zstd may be below 0, such as
`--levels -5,-1,1`.

`compressed` is the size of the stream. `call_ms` is the median time of one
call, `call_best_ms` the least. The time ends when the output is there: that
to free it is not included.
`apart_ms` is the same work on as many threads without a joint: they compress
units of the input, or decode a stream for each, and keep what they get. A
unit is a segment for gzip, brotli and xz, 1 MiB, and for zstd, 2 MiB, or 4
MiB at levels 9 to 15 and 1 MiB at 16 to 19, and as much input as fits into
one block for bzip2. For zstd levels from 16 on, a thread has seen only its
own units, so it has less to search. For brotli and xz each is a stream of its
own, whose encoder does not know the data before it and so has less to search.
This time shows how far the machine itself scales, for instance with two
threads per core. The difference of the two is what one stream costs: for
`compress` to divide the input and to join the output, for `decompress` to
find the places to start at and, for gzip and zstd, to decode without the data
before them and to fill that in later. Both include the start of the threads.

Brotli streams can be decoded on several threads only from one stripe to the
next. The encoder starts one after every 16 MiB of input at levels 0 to 4, 32
MiB at 5 to 9 and 64 MiB at 10 and 11, so an input has to have as many of
them as there are threads.

A Zstandard frame is decoded about four times as fast at most, however many
threads there are, but several frames can be decoded at the same time.
`--frame-sizes 0,16777216,4194304` compares streams with a new frame after so
many bytes of input. Zero makes a single frame, as without the option.

An xz stream can be decoded on several threads only from one block to the
next. By default the encoder starts one after 48 times the dictionary size,
which is 384 MiB at level 6, so shorter inputs are decoded on one thread.
`--block-budgets 0,10,50` compares streams with more blocks, which may cost so
many ten-thousandths of the output. Zero stands for the default. To measure
the decoder on other blocks, pass a file of another encoder, such as one of
`xz -T0` or `xz --block-size=4MiB`.

## LZ4

`--lz4` measures `lz4::compress_parallel` and `lz4::decompress_parallel` in
the same way:

```sh
cargo run --release --manifest-path bench/Cargo.toml -- \
  --lz4 1,2,4,8,16 --levels 1,9 --frames 4M,64K-linked,4M-content \
  --rounds 5 --peers /tmp/corpora/silesia > lz4.csv
```

A frame is named after the size of its blocks: `64K`, `256K`, `1M` or `4M`.
With `-linked`, the blocks refer to the data before them; `-content` adds
the checksum of the whole content. Blocks always have checksums. `apart_ms`
is the same work without a joint: a frame for each 1 MiB of the input. With
one thread, `call_ms` is the time of the serial functions.

`--peers` also measures liblz4 with the same options and level, and lz4_flex
at level 1, on one thread. All decoders get the frame of titanium-press.
