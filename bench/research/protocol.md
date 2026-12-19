# Encoder comparison protocol

Assisted-by: Codex <codex@openai.com>

See the [runner](../README.md#paired-encoder-runs) and the
[experiment record](deflate.md). The same current benchmark crate,
including its locked dependencies, built against each library tree.
The historical table in the experiment record is separate.

## Controls

| CSV name | Library |
|---|---|
| 30 | #30 `b06c5dc`, final hardware-accelerated series |
| 33 | #33 `ad6a664`, ring and four-hop chains |
| 34 | #34 `33de03e`, prior-block minimum match |
| trial | #34 plus this encoder change |
| zlib-rs | zlib-rs 0.6.10 through flate2 1.1.11 |
| libdeflate | libdeflate 1.27 through libdeflater 1.27.1 |

All are raw one-shot DEFLATE. Every invocation checks a separate
compression through a different decoder before it starts the clock.
Each timed iteration includes fresh state, output allocation and drop.
It excludes process startup, input reads, validation and CSV writing.
The timer reads the clock after each message. Short-message latency
is a batch mean per process, not a service latency percentile.

## Machine and builds

- Linux 7.3.0-15-generic x86-64, KVM, AMD EPYC 4585PX (family 26,
  model 68, stepping 1), 30 virtual CPUs. Pinned to CPU 12 using
  `taskset`, one benchmark process at a time. No frequency control
  exposed. Guest scheduling and possible host contention remain.
- rustc 1.100.1 (`20ddd01716a87c0fcf06ae4752d85a4abc15bcdf`,
  2026-11-25), LLVM 23.1.5, Cargo 1.100.1. Locked release profile,
  one codegen unit, thin LTO, line tables.
- `x86_64-unknown-linux-gnu` (dynamic, glibc 2.44) and
  `x86_64-unknown-linux-musl` (static PIE), both with
  `RUSTFLAGS="-C target-cpu=x86-64-v3"` and target-specific
  `CFLAGS` of `-march=x86-64-v3` for the C reference.
- AVX2 and BMI1/2 are in v3. The guest also exposes AVX-512BW,
  VNNI and VPCLMULQDQ. The current runtime selected VPCLMULQDQ
  for CRC32, VNNI for Adler32 and BMI2/SSSE3 for inflate on both
  targets. #30 selected AVX-512BW for matching. The trial search
  is portable Rust.
- The host denied `perf stat` (`perf_event_paranoid=4`). No cycles,
  instructions, branch or cache counts were available. The profile
  counts logical work. It does not infer cycles from wall time.

## Reading the tables

- The [mini results](mini.csv) use six rounds at a 55 ms minimum
  per case. Each file and level ran in the order of the controls
  above, reversed on even rounds. The [level checks](levels.csv)
  give exact sizes and rates on both targets. Levels 1, 6 and 9
  use the mini runs. For the rest, four reversed-order rounds at
  35 ms each compared #34 and the trial on GNU and musl (one-minute
  load 1.25–1.44). A separate untimed run verified sizes for all
  ten levels. Both targets agreed on the bytes produced.
  Corpus files were checked against the local SHA-256 manifest
  from the [fetch script](../scripts/fetch-corpora.sh).
- For each input and encoder, `us` is the median across processes of
  elapsed time divided by iterations. `MB_s` is uncompressed bytes
  divided by that time, using decimal MB. `round_MB_s` shows the
  individual rates. An aggregate sums input, encoded bytes and
  per-case elapsed times within each round before taking the median.
  `@http` denotes one of each message, `@shifts` one of each
  transition interval, `@interior` the five 512 KiB inputs.
- `mad_pct` is median absolute relative rate deviation from the reported
  rate. Estimate repeat noise by pooling absolute relative deviations
  within each target and class (files, short messages or aggregates).
  Multiply their 95th percentile by √2 as an allowance for two noisy
  observations, then round up to whole percent. Use at least 4% per
  case and 3% in aggregate because of historical between-build drift.
  Require agreement on direction in at least two thirds of the paired
  rounds. This conservative decision rule is not a confidence interval.
- `frontier=1` means no other measured implementation at the **same
  level and input** had at most the same size and a speed advantage,
  or fewer bytes without a detectable speed loss. Exact equal sizes
  and indistinguishable speeds tie. The external comparison spans
  speed and bytes only. Context memory and short-message trade-offs
  are reported separately. The counting allocator sees Rust requests,
  including output, but misses allocations made directly by C.
- The [untimed instrumentation](profile.csv) is from #34. Depth bins
  for valid chain candidates end at 0, 4, 16, 32, 64, 128, 256 and
  512. See [the profile notes](deflate.md)
  for the other bins. At level 1, visits count hash probes and full
  comparisons count both eight-byte prefixes on a scan hit. Fields
  specific to chains are empty. Timers vary between passes.

## Validation

- Rust 1.100.1 passed 171 workspace tests per configuration in debug
  and release on GNU and musl, and 171 with the portable backends
  forced on GNU. Both release runners also compressed and validated
  a 512 KiB probe under QEMU Haswell without AVX-512. QEMU warned
  that HLE and RTM were unavailable. No emulated timing was used.
- Python zlib 1.3.2 independently decoded 1,640 streams per target
  and verified 8,600 sync-flush boundaries each. The 41 inputs
  comprised the mini suite, 11 adversarial samples and 16 sizes
  from empty through 64 KiB. Each used all ten levels. Raw one-shot
  and uneven streaming writes agreed byte for byte. Raw and zlib
  streams used a 50,000-byte preset dictionary with flushes, and
  gzip covered the wrapper without one. The stream digests matched
  between targets.
- Replaying the diagnostic patch on #34 reproduced all 42 mini sizes
  and logical counters. The instrumented trial also reproduced all
  42 uninstrumented sizes. Timings were excluded from this check.
- The AMD64 Docker reference suite passed 19 scenarios, including
  both directions for gzip and zlib with six inputs each. Ten
  scenarios for unimplemented formats remain pending. The 16 E2E
  unit tests, 91 repository tests, 6 fuzz harness tests, lint,
  format, rustdoc, MSRV, release, workflow, unsafe-scope and Git
  whitespace checks passed.
- The repository runner completed 120 seconds each on
  `deflate_roundtrip` (82,637 executions) and `deflate_accel`
  (27,392) with AddressSanitizer and debug assertions, nightly
  2026-11-30 and cargo-fuzz 0.13.2. Both exited successfully.
  In an initial sandboxed run LeakSanitizer could not inspect
  processes at shutdown. The counts above come from fresh runs
  outside that sandbox with leak checking enabled.

## Review scope and trust boundaries

The encoder consumes caller bytes, optional dictionary bytes, levels
and flushes. A false candidate may cost work or lose a match. Before
emission the parser checks the bytes and limits the distance to a
window. When an interior key is used it additionally checks available
history before the first wrap. No search extends the level budget.
Each probe inspects at most 256 bytes of initialized lookahead. All
code in the new search is safe Rust. The decoder, validation defaults,
wire format and external dependencies are unchanged.

The independent Codex reviewer `encoder_review` (requested GPT-6.1-Sol, high
effort, no separate worker-side model metadata) inspected the final
seven-file behavior and test diff and affected callers. The follow-up
covered the short specialization, all constants used for indexing and
the new deep-level rebase test. No blocking finding. This was a source
review and whitespace check. The reviewer did not execute the tests or
endorse numerical claims.

To identify the reviewed diff, compare against `33de03e` from the
repository root using standard Git diff settings.

```sh
git diff --binary 33de03e -- crates/titanium-press/src/deflate/encode \
    crates/titanium-press/tests/encode_roundtrip.rs | sha256sum
# 48e9b882b022e1f92ed983f578755376357425aa06fbe848be7d8197b6522a16
```

## Limits and useful follow-up

The 15-file comparison covers GNU at levels 1, 6 and 9. Remaining
full-corpus work is to repeat those four-round comparisons on musl
and cover levels 0, 2–5, 7 and 8 on both targets. In particular,
check the shallow DNA trade against adjacent levels. Omit libdeflate
at level 0. Repeat on physical v3 hardware with stable frequency
and counters for cycles and instructions per input byte, branch
misses and cache misses. These would test the locality hypothesis.
Streaming was checked for correctness. Long-lived stream throughput,
concurrent RSS and service tail latencies were not measured. Neither
the shorter musl gains nor the GNU allocator trace establishes how a
particular deployment will perform.
