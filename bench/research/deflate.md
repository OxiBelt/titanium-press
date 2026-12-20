# DEFLATE search experiments

Assisted-by: Codex <codex@openai.com>

[Full comparison](full.md) · [Mini measurements](mini.md) ·
[Protocol](protocol.md) · [Formal handoff](handoff.md)

## Decision

Keep the bounded scalar search for review. It improves the level 9
frontier and removes the worst observed costs of a cold chain and a
four-byte key on DNA. The new policy spends at most two additional
hash probes in a deep search and reuses the existing link budget.
Small one-shot messages get a smaller allocation with the same parse.

- On 223,098,062 input bytes, level 9 reached **88.9 MB/s** and
  **70,249,682 bytes** vs #34 at 77.0 MB/s and 70,301,226 bytes.
  Libdeflate offers smaller output at lower speed. Without E.coli,
  the trial still reaches 88.2 vs 84.0 MB/s and saves 50,245 bytes.
- Levels 1 and 6 tie #34 for speed under the 3% aggregate floor.
  Level 1 sizes match. Level 6 saves 6,469 bytes overall. Excluding
  E.coli it costs 1,546 extra bytes at 139.0 vs 141.2 MB/s. Libdeflate
  wins on both axes in the full level 6 aggregate.
- The full E.coli L6 result is 135.0 MB/s and 1,238,376 bytes, beating
  both the #33 speed control and the #34 size control. On full nci
  L9, 129.2 MB/s and 2,954,332 bytes beat #34 on both axes. Against
  #30 the new result saves 18,577 bytes at a 7.2% speed cost.
  Libdeflate is effectively tied on speed and saves 29,089 more
  bytes. The smaller nci sample overstates the gain.
- At L6, mozilla, mr, nci and samba grew by 915, 629, 1 and 1
  bytes respectively. The largest relative increase was 0.018%.
  Their speed changes fell inside the file floor. An eight-round
  follow-up on bible.txt L6 measured 135.4 MB/s for #34, 135.9
  without the short specialization and 131.1 in the trial, all at
  1,191,557 bytes. The 3.2% difference is inside the 4% bound.
  These data do not establish a cause for between-build drift.
- On the [extra levels](mini.md#shallow-search-trade-off), levels
  2 and 4 lose up to 19.3% throughput on the DNA and shift probes.
  They also save 2.8–9.6% of the bytes there. Keep #34 available
  as the fast shallow-search control.
- No full file lost both speed beyond noise and size to an earlier
  titanium-press control at the same tested level. This does not
  imply a universal win. In particular the streaming state remains
  larger than #30 and not every small-message workload is competitive.

## Historical controls

Read the descriptions of PRs #15, #21, #30, #33 and #34 and extracted
the following from their benchmark CSVs. Raw one-shot DEFLATE on the
15 large Canterbury and Silesia files. Each cell gives MB/s and exact
compressed bytes. For a corpus, divide total input by total time
(reconstructed from per-file rates), then average runs. These are
historical observations on a Zen 5 guest, separate from new v3 builds.
Use them for selecting controls, not paired inference.

| Ref | L1 | L6 | L9 | E.coli 6 | nci 9 | x-ray 6 | mozilla 9 |
|---|---|---|---|---|---|---|---|
| 15 | 259.2/80911601 | 53.0/71454850 | 18.6/70838919 | 9.4/1341985 | 28.1/2987988 | 55.9/6045058 | 14.4/19041283 |
| 21 | 258.5/79710236 | 88.1/71374606 | 65.8/70957898 | 14.2/1306824 | 121.6/2972909 | 79.3/6137475 | 69.8/19065768 |
| probe | 256.7/79710236 | 88.5/71374606 | 66.2/70957898 | 14.2/1306824 | 122.8/2972909 | 78.3/6137475 | 70.2/19065768 |
| 30 | 252.7/79710236 | 90.7/71374606 | 68.6/70957898 | 14.1/1306824 | 143.7/2972909 | 77.8/6137475 | 72.4/19065768 |
| 33 | 355.7/77056980 | 145.5/71089425 | 82.7/70548850 | 93.6/1345206 | 125.7/3034232 | 99.2/6017569 | 63.5/18850296 |
| 34 | 354.0/77056980 | 137.9/70804053 | 78.0/70301226 | 48.0/1246391 | 123.4/2994609 | 94.7/6017569 | 62.0/18850933 |

- #15 `ef679fc` introduced the harness. #21 `6330327` switched to
  four-byte chains and near probes. Its separate checksum probe
  `dd30451` and v3 builds did little for encode. One run each.
- #30 `b06c5dc` ended the accelerated series. Its SIMD match search is
  the nci L9 and mozilla L9 speed control. On nci it also beats #34 on
  size. Round 4 base, two runs.
- #33 `ad6a664` replaced the sliding matcher with four-hop links in a
  ring. It is the E.coli L6 speed and poor-compression control.
- #34 `33de03e` estimates the cheapest useful length from prior codes.
  It is the E.coli size control and starting point. Round 5 base and
  new, two runs each. Historical unchanged code moved up to about 4%
  per file between builds, even with much lower repeat noise.

## Untimed profile before changing the algorithm

A separate instrumented source copy of #34 counted the 512 KiB middle
samples. All mini sizes matched the clean build. Counts include lazy
probes. Visits include the terminating position, full means entering
prefix extension, compared counts the widths of logical comparison
operands once per pair (including repeated tests). Found means beating
the search floor, including a lazy alternative. Rejected counts failed
searches with a shorter four-byte prefix or a valid near triple, checked
by a shadow probe outside the counters. Covered is input represented by
matches. Groups count four-hop link reads.

| File, level | Searches | Visits | Full | Compared | Found | Rejected | Accepted | Covered | Groups |
|---|---|---|---|---|---|---|---|---|---|
| E.coli 6 | 359931 | 13845035 | 85739 | 56433748 | 29120 | 330766 | 24930 | 214213 | 3461957 |
| nci 9 | 42113 | 4516160 | 78610 | 20202344 | 17248 | 16136 | 12717 | 507350 | 1143668 |
| bible.txt 6 | 154218 | 2226626 | 118859 | 10025076 | 79647 | 61456 | 62875 | 495816 | 600096 |
| mozilla 9 | 219314 | 11053143 | 70867 | 44746808 | 82879 | 33859 | 60091 | 425144 | 2857712 |
| x-ray 9 | 386898 | 12437253 | 22270 | 49226916 | 109201 | 18402 | 106557 | 350497 | 3296827 |

The skipped search positions were 164354, 482175, 370068, 304974
and 137387 in row order. Subtract one start per match and each losing
lazy comparison from covered bytes. All five emitted 11 dynamic
blocks. Length bins end at 3, 4, 7, 15,
31, 127 and 258. Distance bins end at 64, 1024, 8192, 16384 and 32768.

| Case | Lengths | Distances | Sampling / literal codes / block costing (µs) |
|---|---|---|---|
| E.coli 6 | 30 99 5270 19489 26 16 0 | 508 4558 15603 3720 541 | 18 / 10 / 55 |
| nci 9 | 155 70 1217 2708 2725 5407 435 | 370 3180 4775 1994 2398 | 30 / 31 / 53 |
| x-ray 9 | 86743 9336 10468 10 0 0 0 | 13549 19747 60011 4956 8294 | 15 / 70 / 171 |

Timers bracketed the sampling loop, both literal-only codes and the
block histogram through bit counts, respectively. They indicate scale
only. A 4 KiB response paid about 6.5 µs for a forecast never used.
E.coli spent 38 visits per search for very few accepted short matches.
At nci L9, 2,539,537 visits past depth 128 produced 639 search winners,
so a blanket depth cap risks lost matches.

## Hypotheses and mini gates

1. Empty chains point to position zero. The initial link points back
   to itself. On x-ray L9, 2,915,839 of 3,296,827 groups repeated the
   same link. On nci L9 it was 299,285 groups. Stop on a fixed point
   after checking it once. This should help cold streams without a
   single byte of output change. Reject for size changes, no short
   message win or meaningful extra cost on long chains such as DNA.

   Four alternating 32 ms rounds kept every size and improved x-ray
   L9 by about 93%, nci L9 by 12% and 4 KiB L9 by 365%. DNA L6 moved
   within 3%. Retain for the next trial.
2. Four equally likely symbols imply about two bits per literal. At the
   default 18 bits a match needs about nine bytes. Index eight bytes
   in this regime so we skip whole families of unprofitable prefixes.
   Classify 256 bytes of fixed lookahead about every 4 KiB, including
   the first block. Test whether the speed and size gains on DNA and
   shifts justify the extra code and sampling. Falsifiers include a
   material steady-text or binary slowdown, worse DNA size, or a
   spurious switch on structured, sparse data.

   The first trial cut E.coli L6 from 13,842,985 valid candidates to
   568,371 and from 142,347 to 140,116 encoded bytes. Versus (1) its
   throughput rose from 47.8 to 140.6 MB/s and the shifts gained 25%
   to 58% at L6. A unit test caught an early return at a sample
   boundary. The fixed parser completes the caller's stop or block,
   and passed the release workspace tests.
3. The remaining nci L9 profile has 3,298,850 valid visits. 1,091,738
   already require a match longer than 16. Some four-byte prefixes
   occur 4,700 times per window. Try a bounded second search after
   the initial group(s), using an interior four-byte chain for long
   candidates. This revisits the idea in #21 with ring-relative
   distances. No external code. Require gains on nci L9 without
   material text, binary, DNA or short-message regression. Always
   validate the shifted source against real history.

   The two extra probes after 16 positions changed nci L9 from
   44,345 to 43,569 bytes (#30 was 44,000). Throughput rose about
   6%, from 136.5 to 145 MB/s. The two offsets are halfway to and at
   the last four-byte key needed to improve. Keep this for deep
   four-byte searches. Shifted distances must also fit the history
   actually available, especially when an empty head is zero.
4. State experiment. Two hops per link would save 131,072 bytes per
   context and reduce writes. Test with unchanged candidate budgets
   and shift point. Reject for convincing regressions on chain-heavy
   data or increased sizes, particularly nci and text at L9.

   Rejected. Halving links cost 14% on nci L9, 21% on bible.txt L9
   and 18% on mozilla L9 despite unchanged sizes. Keep four hops.
5. Avoid reserving 16,384 sequences for a response rarely using that
   many. Reserve 1,024 entries, grow geometrically up to the existing
   block limit, and omit the last block's unused predictor. This may
   help latency and allocated bytes, but growth could hurt workloads
   with many short matches. Check all mini levels on both libcs.

   Starting with 1,024 sequences saves 122,880 heap bytes. Growth
   hurt L1 on 16 KiB GNU and on both 48 KiB musl messages (14–23%).
   A trace of GNU 1 KiB counted 348 brk calls for 114 timed runs
   plus validation and startup. Allocator effects matter. Instead,
   reserve once from the first write, rounded up to a power of two
   and capped at the old bound. Keep nonfinal feedback intact.

   First-write sizing kept large-file speed within noise. A new
   chain encoder requests 525,744 heap bytes before input, plus
   up to 131,072 for the usual full block. The old one requested
   656,808 at construction. The last block no longer forecasts.
6. Profile after algorithm changes. On nci L9, 51,330 of 87,249
   extensions reach 12 bytes, 26,293 reach 36. On E.coli L6 only
   13 of 37,578 reach 36, and on x-ray none do. Test explicit AVX2
   after the first scalar word in a separate v3 build, against the
   exact same logic using scalar extension. Keep only for a clear
   whole-encoder win without a short-message or general regression.
   No basis for wider loads on the other inputs. Independent hash
   gathers, histogram conflicts and early-exit alphabet probes offer
   little contiguous work.

   The AVX2 trial passed every mismatch location and 32 alignments
   against a safe bytewise reference. It improved nci L9 by 5.7%
   on GNU with other changes below 2%. Recheck against safe wider
   comparisons on the corrected parser.
7. Counterexample before the full gate. A 256-byte run of zeros at
   each 4 KiB boundary before mixed bytes inflated 256 KiB by 21,448
   bytes at L6. A four-letter prefix before text added 15,291.
   Five letters and DNA with an occasional fifth also got larger.
   A narrow sample cannot justify a long-lived decision. Expire the
   long key after the sampled span, tolerate a fifth symbol, and
   check both steady and shifting inputs for size and scan cost.

   With short expiry and at most five sampled symbols, the sparse
   penalty fell to six bytes, prefix-before-text to 531 bytes (0.60%),
   and five symbols and DNA plus rare N both improved over #34. A
   stride-three sample can alias interleaved data. Check a full 256
   bytes, exiting on symbol six, to bound that risk.

   Full sampling cost about 1–2% vs stride three on E.coli, inside
   noise. On interleaved binary with a zero every third byte the
   405-byte L6 penalty vanished. Retain a full scan with early exit.

## Work after the changes

On the same 512 KiB probes, E.coli L6 visits 568,371 valid positions
vs 13,842,985 before. It accepts 32,137 matches vs 24,930. On nci L9,
valid visits drop from 4,483,730 to 2,461,939 even as full extensions
rise from 78,610 to 87,249. On x-ray L9, link groups fall from
3,296,827 to 421,750 with identical output size. Reducing candidate
work, preserving good long matches and limiting the duration of a
bad local estimate each matter on different inputs.

## Vector decision

On the corrected parser (six alternating 55 ms rounds per case),
after one eight-byte word, a safe 32-byte slice comparison changed
nci L9 by +0.9% GNU and -3.2% musl, and DNA L6 by -4.5% GNU.
The isolated AVX2 compare / movemask trial scored +5.7% and +3.6%
on nci L9. The latter is smaller than the +3.9% observed on musl
x-ray L6, which never reached that path. Short musl 16 KiB L6 lost
3.3%. GNU bench text sizes were 893,675 / 889,003 / 888,683 bytes
(scalar / safe wide / AVX2). This is whole-executable size. The
one repeatable GNU gain does not warrant a new dispatch family or
unsafe exception. Both wide variants were discarded. No AVX-512
dependency or new unsafe code.

## Last short-message check

Before specialization the GNU 1 KiB response cost 68 µs vs 14 for #30.
Try allocating at most one four-hop link per byte of known one-shot
input. This saves up to 256 KiB on short data, but slice bounds may
cost every long stream. Reject a sustained throughput loss or any
change to the output. Test in isolation before considering integration.

A dynamic slice saved 75 to 89% latency at 1–4 KiB on GNU but lost
up to 7% on longer files. Check a compile-time link count only for raw
one-shot messages up to the near distance (8 KiB). Every position
from such an input fits, so it must follow exactly the same chains.
No new policy is needed for flushes, dictionaries or streaming. Require
the small-response gains to persist without the general bounds cost.

The fixed 8 KiB specialization saved 196,608 link bytes. GNU 1 KiB L6
went from 67.7 to 7.0 µs and 4 KiB from 80.2 to 18.4 µs. Musl latency
changed little. GNU text of the whole benchmark grew 21,368 bytes,
and some larger inputs lost around 4% against the unspecialized
trial, including 4.5% on DNA L6. Accept this trade for the substantial
latency and allocation savings, subject to final checks. No changes
to the streaming link capacity or to emitted bytes in this step.
