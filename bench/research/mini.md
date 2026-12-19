# Development measurements

Assisted-by: Codex <codex@openai.com>

The [protocol](protocol.md) defines noise and dominance. Each cell in
the next tables gives decimal MB/s and exact bytes, aggregated within
a round before taking medians. The frontier includes the two external
codecs. The [per-case data](mini.csv) include all six encoders, rates
for individual rounds, total requested allocations and exact outputs.
See also [levels 0 through 9](levels.csv) for rates and exact sizes.

The one-minute load ranged from 1.12 to 1.30 on GNU and 1.09 to 1.25
on musl. The 95th percentiles of repeat deviation were 1.70 / 1.37%
for files, 3.21 / 2.50% for short messages and 0.97 / 0.98% for
aggregates (GNU / musl). The decision floors were 4% per file,
5 / 4% per short message and 3% in aggregate.

## GNU

| Group | Level | #30 | #33 | #34 | Trial | Frontier |
|---|---|---|---|---|---|---|
| Five inputs | 1 | 208.5 / 1,102,317 | 366.9 / 1,066,422 | 362.4 / 1,066,422 | 367.8 / 1,066,422 | #33, #34, Trial, libdeflate, zlib-rs |
| Five inputs | 6 | 43.6 / 993,642 | 119.1 / 985,745 | 98.3 / 974,500 | 131.4 / 972,269 | Trial |
| Five inputs | 9 | 29.7 / 989,692 | 48.9 / 977,120 | 39.9 / 969,384 | 100.7 / 967,226 | Trial, libdeflate |
| Shifts | 1 | 218.8 / 785,084 | 327.9 / 747,532 | 322.5 / 747,532 | 327.3 / 747,532 | libdeflate, zlib-rs |
| Shifts | 6 | 25.8 / 701,128 | 98.3 / 695,675 | 84.5 / 736,911 | 116.8 / 690,438 | Trial, libdeflate |
| Shifts | 9 | 17.0 / 700,396 | 37.2 / 690,387 | 31.3 / 730,426 | 93.8 / 689,015 | Trial, libdeflate |
| Responses | 1 | 334.9 / 40,015 | 456.6 / 38,177 | 456.6 / 38,177 | 474.6 / 38,177 | libdeflate, zlib-rs |
| Responses | 6 | 100.7 / 35,369 | 89.3 / 35,325 | 88.3 / 35,325 | 116.7 / 35,325 | libdeflate |
| Responses | 9 | 87.3 / 35,317 | 21.9 / 35,266 | 21.6 / 35,266 | 93.6 / 35,268 | Trial, libdeflate |

## musl

| Group | Level | #30 | #33 | #34 | Trial | Frontier |
|---|---|---|---|---|---|---|
| Five inputs | 1 | 194.7 / 1,102,317 | 330.5 / 1,066,422 | 328.3 / 1,066,422 | 328.6 / 1,066,422 | #33, #34, Trial, libdeflate, zlib-rs |
| Five inputs | 6 | 44.8 / 993,642 | 114.4 / 985,745 | 93.7 / 974,500 | 125.8 / 972,269 | Trial |
| Five inputs | 9 | 30.6 / 989,692 | 48.1 / 977,120 | 38.9 / 969,384 | 97.3 / 967,226 | Trial, libdeflate |
| Shifts | 1 | 207.0 / 785,084 | 300.8 / 747,532 | 297.1 / 747,532 | 299.0 / 747,532 | libdeflate, zlib-rs |
| Shifts | 6 | 26.6 / 701,128 | 96.5 / 695,675 | 82.0 / 736,911 | 113.7 / 690,438 | Trial, libdeflate |
| Shifts | 9 | 17.4 / 700,396 | 37.3 / 690,387 | 30.8 / 730,426 | 91.9 / 689,015 | Trial, libdeflate |
| Responses | 1 | 198.6 / 40,015 | 203.2 / 38,177 | 201.1 / 38,177 | 207.6 / 38,177 | libdeflate |
| Responses | 6 | 88.1 / 35,369 | 72.4 / 35,325 | 71.6 / 35,325 | 82.2 / 35,325 | libdeflate |
| Responses | 9 | 78.1 / 35,317 | 20.4 / 35,266 | 19.9 / 35,266 | 70.5 / 35,268 | #30, Trial, libdeflate |

## Mandatory probes

| File | Level | ABI | #30 | #33 | #34 | Trial | Frontier |
|---|---|---|---|---|---|---|---|
| E.coli | 6 | gnu | 13.8 / 148,417 | 89.4 / 152,295 | 51.0 / 142,347 | 138.2 / 140,116 | Trial |
| E.coli | 6 | musl | 14.4 / 148,417 | 89.6 / 152,295 | 50.1 / 142,347 | 130.1 / 140,116 | Trial |
| nci | 9 | gnu | 148.9 / 44,000 | 122.7 / 44,874 | 121.2 / 44,345 | 149.1 / 43,569 | Trial, libdeflate |
| nci | 9 | musl | 147.3 / 44,000 | 118.6 / 44,874 | 114.4 / 44,345 | 139.2 / 43,569 | #30, Trial, libdeflate |
| bible.txt | 6 | gnu | 71.5 / 167,820 | 123.0 / 169,761 | 125.4 / 169,117 | 123.2 / 169,117 | #30, libdeflate |
| bible.txt | 6 | musl | 72.9 / 167,820 | 118.6 / 169,761 | 116.7 / 169,117 | 117.7 / 169,117 | #30, libdeflate |
| mozilla | 9 | gnu | 82.0 / 234,883 | 55.7 / 231,404 | 54.3 / 231,404 | 76.9 / 231,402 | libdeflate |
| mozilla | 9 | musl | 82.4 / 234,883 | 53.6 / 231,404 | 52.1 / 231,404 | 75.3 / 231,402 | libdeflate |
| x-ray | 9 | gnu | 78.4 / 395,515 | 52.5 / 385,249 | 50.8 / 385,249 | 97.6 / 385,249 | libdeflate, zlib-rs |
| x-ray | 9 | musl | 78.7 / 395,515 | 50.4 / 385,249 | 49.1 / 385,249 | 94.8 / 385,249 | libdeflate, zlib-rs |
| shift50 | 6 | gnu | 28.9 / 120,592 | 97.2 / 117,347 | 96.5 / 123,022 | 113.5 / 116,995 | Trial, libdeflate |
| shift50 | 6 | musl | 29.7 / 120,592 | 94.3 / 117,347 | 92.5 / 123,022 | 110.9 / 116,995 | Trial, libdeflate |
| shift100 | 6 | gnu | 25.8 / 232,723 | 99.8 / 232,705 | 90.7 / 252,635 | 117.6 / 231,409 | Trial, libdeflate |
| shift100 | 6 | musl | 26.5 / 232,723 | 96.7 / 232,705 | 87.1 / 252,635 | 113.9 / 231,409 | Trial, libdeflate |
| shift150 | 6 | gnu | 24.9 / 347,813 | 98.1 / 345,623 | 78.2 / 361,254 | 117.4 / 342,034 | Trial, libdeflate |
| shift150 | 6 | musl | 25.8 / 347,813 | 96.9 / 345,623 | 76.4 / 361,254 | 114.6 / 342,034 | Trial, libdeflate |

## Fresh response latency

Times are µs per stream. GNU and musl sizes match. The three levels
measured here had two size increases against #34, each one byte at
level 9, just below and above the block limit.

| Input B | Level | GNU #30 | GNU #34 | GNU trial | musl #30 | musl #34 | musl trial | Trial B | Trial Rust heap B including output |
|---|---|---|---|---|---|---|---|---|---|
| 256 | 1 | 5.50 | 2.65 | 2.65 | 39.22 | 56.40 | 51.59 | 152 | 199192 |
| 256 | 6 | 10.79 | 23.16 | 3.84 | 41.07 | 87.94 | 80.83 | 154 | 329168 |
| 256 | 9 | 10.82 | 64.88 | 3.84 | 40.91 | 122.10 | 81.08 | 154 | 329168 |
| 1024 | 1 | 8.80 | 8.39 | 3.84 | 42.81 | 56.82 | 53.55 | 465 | 202648 |
| 1024 | 6 | 13.62 | 76.46 | 7.01 | 47.47 | 98.94 | 86.21 | 463 | 332624 |
| 1024 | 9 | 13.65 | 183.72 | 6.98 | 47.61 | 206.25 | 86.56 | 463 | 332624 |
| 4096 | 1 | 25.46 | 13.64 | 7.98 | 47.51 | 64.51 | 59.27 | 1475 | 216472 |
| 4096 | 6 | 39.36 | 104.85 | 18.39 | 60.03 | 135.07 | 105.30 | 1435 | 346448 |
| 4096 | 9 | 40.55 | 390.25 | 18.56 | 60.84 | 428.93 | 105.99 | 1435 | 346448 |
| 16384 | 1 | 45.42 | 35.56 | 35.77 | 75.23 | 88.00 | 87.44 | 5206 | 271768 |
| 16384 | 6 | 109.58 | 197.75 | 142.44 | 134.60 | 251.39 | 197.90 | 4832 | 599536 |
| 16384 | 9 | 123.13 | 988.55 | 151.27 | 146.31 | 1083.85 | 209.49 | 4821 | 599536 |
| 49151 | 1 | 139.82 | 100.55 | 101.56 | 202.55 | 166.02 | 164.06 | 15438 | 353687 |
| 49151 | 6 | 509.61 | 476.65 | 426.62 | 542.26 | 551.84 | 494.23 | 14220 | 681455 |
| 49151 | 9 | 593.17 | 1961.76 | 548.83 | 620.60 | 2093.55 | 608.89 | 14197 | 681455 |
| 49153 | 1 | 133.12 | 101.65 | 101.25 | 195.74 | 164.06 | 162.48 | 15441 | 353688 |
| 49153 | 6 | 512.07 | 476.93 | 430.30 | 539.29 | 548.45 | 494.35 | 14221 | 681456 |
| 49153 | 9 | 594.02 | 1936.13 | 549.31 | 619.88 | 2101.41 | 609.94 | 14198 | 681456 |

The compact raw path covers at most 8 KiB. GNU 16 KiB at level 6
still trails #30 at equal size. On musl the 1 KiB trial gains much
less than on GNU. The same choices and encoded sizes do not give the
same allocator, startup or code placement costs. A control trace of
the GNU build before specialization saw 348 heap-break calls over
114 timed 1 KiB messages plus validation and startup. This suggests
allocator effects. It does not quantify their share of elapsed time.

## Shallow search trade-off

With just eight candidates at levels 2 and 4, the new key can cost
more than the probes it replaces. Changes below are against #34,
using the [all-level runs](levels.csv). Negative rates mean slower.

| Input | Level | GNU speed | musl speed | Bytes before | Bytes after |
|---|---|---|---|---|---|
| E.coli | 2 | -14.8% | -14.3% | 144340 | 140321 |
| E.coli | 4 | -18.7% | -18.1% | 144308 | 140131 |
| shift50 | 2 | -19.3% | -19.1% | 126758 | 119071 |
| shift50 | 4 | -12.7% | -12.6% | 125674 | 117573 |
| shift100 | 2 | -15.6% | -15.1% | 260663 | 235653 |

At level 2 on shift50 the parser starts 139,949 searches vs 95,796,
accepts 27,832 matches vs 41,900 and reads 170,435 link groups vs
146,668. Replacing short matches with cheap literals uncovers more
positions. On E.coli at the same level, groups actually drop from
849,405 to 281,327 but accepted matches double to 32,368. Fewer
probes alone do not predict speed. The larger set of keys may hurt
locality. Cache counters would be needed to confirm that explanation.

Keep this trade in the trial because it saves 2.8–9.6% on the
affected inputs. At level 2 on shift50 even #34 level 1 already
beats #34 level 2 on both axes. The new parse saves 6,813 bytes
over that level 1 result. For speed-sensitive workloads the #34
shallow path remains useful. Even with 16 candidates, shift50
loses 11.3% and 7.7% on GNU at levels 3 and 5 respectively, while
saving 6,775 and 4,782 bytes. These results are sample-specific.
No full-suite claim at these levels.

## Per-context memory

Heap requests during `Deflater::new`, excluding the 48-byte trial handle,
temporary stack space and caller output, on x86-64.

| Levels | #30 | #33 | #34 | Trial | Trial after reserving 16,384 matches |
|---|---|---|---|---|---|
| 1 | 263,640 | 329,048 | 329,048 | 197,976 | 329,048 |
| 2–9 | 280,024 | 656,792 | 656,808 | 525,744 | 656,816 |

For levels 2–9, the ring uses 65,808 bytes, the heads 196,608,
the links 262,144, and the boxed stream 1,184. Sequence storage
starts empty and takes eight bytes per entry. A thousand fresh
contexts request about 501 MiB, rising to 626 MiB at full reservation.
The latter is eight bytes per context above #34. This is still much
larger than #30. Keeping the four-hop representation buys throughput
on deep chains. The two-hop experiment lost that advantage.

For raw one-shot messages through 8 KiB, links take 65,536 bytes.
The stream itself lives on the stack. Fixed heap requests before
sequences and output total 327,952 bytes. Neither these figures nor
the allocation columns include allocator metadata or measure RSS.
