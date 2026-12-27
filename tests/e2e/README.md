# Docker end-to-end tests

The end-to-end matrix checks titanium-press against other implementations of
each compressed format. Every scenario compresses a corpus input with one
implementation and decompresses the result with another, each tool in a
container of its own, and checks that the input comes back unchanged.
`e2e.py` defines the matrix, the suites, the scenarios and the checks; the
[Docker E2E workflow](../../.github/workflows/e2e.yml) runs one group of the
scenarios of one suite on one architecture per job.

## Matrix

| Architecture | Runner | Rust target |
|---|---|---|
| `amd64` | `ubuntu-26.04` | `x86_64-unknown-linux-musl` |
| `arm64` | `ubuntu-26.04-arm` | `aarch64-unknown-linux-musl` |
| `riscv64` | `ubuntu-24.04-riscv` | `riscv64gc-unknown-linux-musl` |

GitHub hosts no riscv64 runners. `ubuntu-24.04-riscv` is a label of the
[RISE RISC-V Runners](https://github.com/riseproject-dev/riscv-runner), a
service that is free for open source projects and runs each job on a
riscv64 machine of its own. Its GitHub App has to be installed on the
organization and allowed for the repository. Without it, or while the
service is down, the `riscv64` jobs wait for a runner. A fork has to install
it too, or its own runs wait. titanium-press has no riscv64 kernels, so
these jobs run its portable code.

The matrix runs on Linux runners only. Windows and macOS have no Docker E2E
jobs; their CI coverage is the unit test matrix of the
[Rust workflow](../../.github/workflows/rust.yml).

| Suite | Tools | Formats |
|---|---|---|
| `reference` | GNU gzip, pigz, Zstandard, XZ Utils, bzip2, Brotli, LZ4 (Alpine 3.25) | `gzip`, `zlib`, `zstd`, `xz`, `bzip2`, `brotli`, `lz4`, `dcb`, `dcz` |
| `busybox` | BusyBox 1.38 | `gzip`, `bzip2`, `xz` (decompression only) |

| Group | Scenarios |
|---|---|
| `streams` | One compression and one decompression: the baseline and titanium-press |
| `pools` | Batches through `titanium_press::pool`: titanium-press pools |

The format names are those of `titanium_press::Format`. Raw DEFLATE has no
command-line reference tool; zlib and gzip cover it, since both wrap it.
The peer images are the official base images, pinned by digest in
`tests/e2e/peer/` and updated by Dependabot. The Alpine packages come from
the release branch the base image pins and are not pinned further.

The corpus (`corpus()` in `e2e.py`) is generated for each run: an empty
input, one byte, repeated text, 256 KiB of pseudo-random bytes, 1 MiB of
zeros, every byte value and a slice of a generated dictionary. Every
scenario runs over every input.

### Dictionary-compressed streams

The reference suite runs Brotli and Zstandard with `-D /dictionary`. The
harness generates a 64 KiB raw dictionary in the temporary image build
context and copies it into the image read-only. The Rust peer independently
generates the same bytes by concatenating SHA-256 digests of the integers
0 through 2047 encoded as four big-endian bytes. The fixture does not start
with the magic of a trained Zstandard dictionary.

The harness wraps the reference output with the magic and dictionary digest
specified by [RFC 9842](https://www.rfc-editor.org/rfc/rfc9842.html). It
checks every byte of that header before sending the body to a reference
decoder. Both directions must recover the original data. For the 64,512-byte
pseudo-random dictionary slice, every `dcb` and `dcz` encoder must also
reduce it to less than one eighth of its size. This catches encoders that
emit a correct header and ignore dictionary matches.

## Scenarios

- **Baseline**: the suite's tool compresses and decompresses, and where the
  Python standard library has the format (gzip, zlib, bzip2, xz) Python
  compresses for the tool and decompresses the tool's output. These check
  the matrix itself: images, tool options and the corpus. A tool that only
  decompresses (BusyBox `xzcat`) gets its input from Python.
- **titanium-press**: the `titanium-press-e2e` peer
  (`crates/titanium-press-e2e`) decompresses what the suite's tool compressed
  (`reference -> titanium-press`, or `python -> titanium-press` for a
  decompress-only tool) and compresses what the suite's tool decompresses
  (`titanium-press -> reference`). They run for the operations that
  `titanium-press-e2e capabilities` reports and are pending for the others;
  the run fails if the binary reports a capability no scenario needs.

- **titanium-press pools**: `titanium_press::pool` runs one batch of
  compressions and decompressions. The matrix is the high-level or the
  low-level API, the largest or the smallest priority first, and one or
  four operations at a time (`POOL_SCENARIOS`).

The batch has every input in every format of the suite that the pools
implement, compressed by the pools and decompressed from what the suite's
tool compressed, and a truncated stream of each format. The priorities
repeat and include the smallest and the largest number. Every compressed
result has to come back unchanged from the suite's tool, every
decompressed one has to be the input, and only the truncated streams may
give an error. With one operation at a time, they have to start by
priority, and in the order of their arrival where it is equal; with four,
the order in which they note their start is not exact and not checked.

The capability names are `compress:<format>`, `decompress:<format>` and,
for both operations of the pools, `pool:<format>`. The peer reports all
three for `gzip`, `zlib`, `dcb` and `dcz`, and the first two for `zstd`,
`brotli`, `xz`, `bzip2` and `lz4`, whose scenarios with the pools are pending.
The peer's commands are `compress <format>` and `decompress <format>`, from
standard input to standard output. They stream through the crate's
encoders and decoders with fixed-size buffers and compress at the default
level, for `zstd` with a new frame after every 200,000 bytes, so that the
longest inputs have several; decompression reads every gzip member, Zstandard
frame and xz or bzip2 stream and fails on truncated input and on bytes after
the stream. When an operation lands, add it to `CAPABILITIES` and to the
command in the same change; the harness unit tests check that every
capability is one a scenario needs, and the peer's unit tests
(`cargo test -p titanium-press-e2e`) round-trip every capability.

The command `pool <high | low> <descending | ascending> <running>` runs a
batch of such operations through `titanium_press::pool`, at most `running`
at the same time, with the high-level `Pool` or the low-level `QueryPool`
and `ContextPool`. Its input has the data and the priority of each
operation, its output the results in the order in which the operations
started (`crates/titanium-press-e2e/src/pool.rs`).

Every run builds the `titanium-press-e2e` image (a static musl binary in a
`scratch` image) and checks its version, so the image pipeline is tested on
each architecture whatever titanium-press implements.

Every tool runs with `--network none`, a read-only root file system, no
capabilities, `no-new-privileges`, user 65532 and memory and process
limits, and gets two minutes per input.

## Running locally

Docker, Python 3.11 or newer and the musl target of the host architecture
are needed. Run from the repository root:

```sh
python3 -B -m unittest discover -s tests/e2e -p 'test_*.py'
rustup target add x86_64-unknown-linux-musl
python3 -B tests/e2e/e2e.py run --arch amd64 --suite reference
```

`run` runs both groups unless `--group` names one. It builds the images
first unless `--skip-build` is given (then build them with `build --arch`
and `build-peer --suite`). `--arch` must match the host, unless `ARCHES` in
`e2e.py` names an emulator for it and Linux has that registered for foreign
binaries ("binfmt") with the flag `F`, which containers need. Only
titanium-press is emulated then; the suite's tools are always those of the
host. For riscv64 without its
hardware, on Debian or Ubuntu:

```sh
sudo apt-get install qemu-user-binfmt  # qemu-user-static before Ubuntu 26.04
rustup target add riscv64gc-unknown-linux-musl
python3 -B tests/e2e/e2e.py run --arch riscv64 --suite reference
```

Every container of a run carries the label `titanium-press-e2e.run` with
the run's name and is removed at the end of the run, also when it fails;
`--artifact-dir` keeps the error output of the tools that failed.
