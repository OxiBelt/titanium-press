# Benchmarks

`titanium-press-bench` measures the DEFLATE, zlib and gzip codecs of
titanium-press against [zlib-rs] (through flate2), [miniz_oxide] and
[libdeflate] (C, through libdeflater). It also runs the history-window
experiments that the Lean research proposed: the window growth policies
(`HistoryPolicy`) and the compact window transfer (`WindowTransfer`).

The crate is not a member of the workspace and has its own lockfile, like
the [fuzz targets](../fuzz/README.md). It is test tooling: never
published, and its dependencies are not covered by the workspace's
`cargo deny` policy. It allows `unsafe` only for its counting allocator.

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

[zlib-rs]: https://github.com/trifectatechfoundation/zlib-rs
[miniz_oxide]: https://github.com/Frommi/miniz_oxide
[libdeflate]: https://github.com/ebiggers/libdeflate

The summary on standard output has one Markdown table per experiment; the
CSV has one row per measurement.
