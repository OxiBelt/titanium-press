# Full-corpus comparison on GNU

Assisted-by: Codex <codex@openai.com>

Four alternating rounds at a minimum of 120 ms per encoder, input
and level. All entries are uncompressed MB/s and exact compressed
bytes. The [measurement record](full.csv) includes every per-file
competitor, individual rates, allocations, noise bounds and frontier
flags. The one-minute load ranged from 1.14 to 1.54. The 95th
percentiles of repeat rate deviations were 1.13% per file and 0.38%
in aggregate, giving floors of 4% and 3% respectively.
See [method and controls](protocol.md). Size differences are
exact. Reported speed differences within the floor count as ties.

## Aggregate

| L | #30 | #33 | #34 | Trial | zlib-rs | libdeflate | Frontier at level |
|---|---|---|---|---|---|---|---|
| 1 | 242.7 / 79,710,236 | 347.9 / 77,056,980 | 344.2 / 77,056,980 | 349.9 / 77,056,980 | 457.1 / 99,784,901 | 360.7 / 77,072,119 | #33, #34, Trial, zlib-rs, libdeflate |
| 6 | 87.6 / 71,374,606 | 140.8 / 71,089,425 | 135.6 / 70,804,053 | 138.9 / 70,797,584 | 111.0 / 72,120,564 | 168.8 / 70,669,734 | libdeflate |
| 9 | 66.8 / 70,957,898 | 80.4 / 70,548,850 | 77.0 / 70,301,226 | 88.9 / 70,249,682 | 40.3 / 70,776,589 | 79.6 / 69,826,324 | Trial, libdeflate |

Across all three levels, the measured speed and size frontier
contains zlib-rs L1, libdeflate L1, Trial L1, #33 L1, #34 L1,
libdeflate L6, Trial L9 and libdeflate L9.

## Per file

The columns compare the four titanium-press implementations.
The frontier also considers the two external references.

| File | L | #30 | #33 | #34 | Trial | Frontier at level |
|---|---|---|---|---|---|---|
| E.coli | 1 | 296.0 / 1,560,133 | 377.2 / 1,417,107 | 370.9 / 1,417,107 | 366.8 / 1,417,107 | zlib-rs, libdeflate |
| E.coli | 6 | 13.5 / 1,306,824 | 90.0 / 1,345,206 | 47.3 / 1,246,391 | 135.0 / 1,238,376 | Trial |
| E.coli | 9 | 8.1 / 1,299,720 | 25.3 / 1,303,919 | 15.6 / 1,239,675 | 135.4 / 1,238,376 | Trial, libdeflate |
| bible.txt | 1 | 264.2 / 1,421,077 | 301.8 / 1,346,975 | 298.3 / 1,346,975 | 305.7 / 1,346,975 | zlib-rs, libdeflate |
| bible.txt | 6 | 77.6 / 1,180,757 | 133.1 / 1,196,548 | 135.5 / 1,191,557 | 130.7 / 1,191,557 | #30, zlib-rs, libdeflate |
| bible.txt | 9 | 68.2 / 1,177,370 | 73.7 / 1,178,590 | 74.9 / 1,173,278 | 81.0 / 1,173,060 | Trial, libdeflate |
| dickens | 1 | 198.5 / 4,359,589 | 260.1 / 4,221,474 | 258.7 / 4,221,474 | 260.7 / 4,221,474 | zlib-rs, libdeflate |
| dickens | 6 | 66.0 / 3,855,944 | 112.1 / 3,882,120 | 113.6 / 3,861,738 | 110.7 / 3,861,738 | #30, libdeflate |
| dickens | 9 | 64.3 / 3,854,604 | 80.8 / 3,857,365 | 80.6 / 3,836,473 | 81.6 / 3,836,442 | Trial, libdeflate |
| mozilla | 1 | 218.0 / 20,647,697 | 333.8 / 20,143,362 | 331.4 / 20,143,362 | 337.2 / 20,143,362 | #33, #34, Trial, zlib-rs |
| mozilla | 6 | 98.5 / 19,104,077 | 127.8 / 18,930,142 | 125.2 / 18,930,706 | 123.8 / 18,931,621 | libdeflate |
| mozilla | 9 | 70.6 / 19,065,768 | 62.1 / 18,850,296 | 61.7 / 18,850,933 | 65.2 / 18,848,268 | libdeflate |
| mr | 1 | 235.2 / 3,786,297 | 367.1 / 3,737,824 | 363.4 / 3,737,824 | 368.7 / 3,737,824 | #33, #34, Trial, zlib-rs |
| mr | 6 | 55.2 / 3,672,700 | 131.1 / 3,646,219 | 127.6 / 3,623,838 | 125.2 / 3,624,467 | #34, zlib-rs, libdeflate |
| mr | 9 | 36.0 / 3,667,736 | 85.5 / 3,633,985 | 83.6 / 3,610,457 | 84.2 / 3,609,859 | Trial |
| nci | 1 | 793.1 / 4,156,549 | 639.2 / 3,848,145 | 632.1 / 3,848,145 | 639.8 / 3,848,145 | zlib-rs, libdeflate |
| nci | 6 | 235.7 / 3,160,955 | 281.7 / 3,134,542 | 283.3 / 3,083,526 | 275.8 / 3,083,527 | #34, libdeflate |
| nci | 9 | 139.2 / 2,972,909 | 122.9 / 3,034,232 | 122.0 / 2,994,609 | 129.2 / 2,954,332 | #30, libdeflate |
| ooffice | 1 | 143.8 / 3,332,805 | 256.8 / 3,274,379 | 254.5 / 3,274,379 | 260.6 / 3,274,379 | #33, #34, Trial, zlib-rs |
| ooffice | 6 | 73.7 / 3,100,141 | 99.0 / 3,077,293 | 96.1 / 3,077,293 | 95.8 / 3,077,293 | libdeflate |
| ooffice | 9 | 68.0 / 3,097,923 | 74.1 / 3,071,633 | 72.2 / 3,071,633 | 76.0 / 3,071,451 | libdeflate |
| osdb | 1 | 268.4 / 3,914,019 | 435.1 / 3,872,551 | 432.8 / 3,872,551 | 438.3 / 3,872,551 | #33, #34, Trial, zlib-rs, libdeflate |
| osdb | 6 | 120.2 / 3,674,061 | 157.4 / 3,672,738 | 152.3 / 3,672,738 | 152.8 / 3,672,738 | libdeflate |
| osdb | 9 | 111.0 / 3,673,772 | 147.2 / 3,672,274 | 143.1 / 3,672,274 | 147.7 / 3,672,274 | libdeflate |
| reymont | 1 | 266.0 / 2,310,059 | 311.7 / 2,198,284 | 308.3 / 2,198,284 | 314.1 / 2,198,284 | zlib-rs, libdeflate |
| reymont | 6 | 62.9 / 1,840,784 | 125.7 / 1,878,534 | 128.9 / 1,876,845 | 124.4 / 1,876,845 | #30, libdeflate |
| reymont | 9 | 52.7 / 1,823,133 | 55.9 / 1,822,555 | 57.2 / 1,819,209 | 62.7 / 1,818,747 | Trial, libdeflate |
| samba | 1 | 324.8 / 6,188,413 | 396.5 / 5,863,212 | 390.4 / 5,863,212 | 396.2 / 5,863,212 | #33, #34, Trial, zlib-rs, libdeflate |
| samba | 6 | 131.7 / 5,446,781 | 175.2 / 5,332,272 | 175.7 / 5,333,783 | 172.7 / 5,333,784 | #33, libdeflate |
| samba | 9 | 102.9 / 5,402,230 | 99.6 / 5,310,561 | 99.9 / 5,313,438 | 104.2 / 5,309,205 | libdeflate |
| sao | 1 | 115.9 / 5,561,895 | 332.5 / 5,568,460 | 328.8 / 5,568,460 | 332.0 / 5,568,460 | #30, #33, #34, Trial |
| sao | 6 | 63.0 / 5,330,876 | 84.4 / 5,322,748 | 81.6 / 5,322,748 | 81.4 / 5,322,748 | #33, #34, Trial, libdeflate |
| sao | 9 | 63.0 / 5,330,680 | 73.4 / 5,311,414 | 71.2 / 5,311,414 | 73.6 / 5,311,413 | Trial, libdeflate |
| webster | 1 | 233.4 / 14,358,222 | 276.2 / 13,572,073 | 272.1 / 13,572,073 | 277.1 / 13,572,073 | zlib-rs, libdeflate |
| webster | 6 | 94.7 / 12,156,432 | 137.3 / 12,244,522 | 138.2 / 12,160,498 | 135.3 / 12,160,498 | libdeflate |
| webster | 9 | 83.1 / 12,073,657 | 91.1 / 12,101,486 | 92.2 / 12,011,678 | 96.3 / 12,010,961 | Trial, libdeflate |
| world192.txt | 1 | 234.2 / 860,381 | 286.4 / 808,622 | 282.1 / 808,622 | 287.5 / 808,622 | zlib-rs, libdeflate |
| world192.txt | 6 | 107.8 / 723,036 | 151.1 / 725,480 | 153.4 / 723,331 | 151.7 / 723,331 | libdeflate |
| world192.txt | 9 | 100.3 / 722,137 | 95.3 / 722,222 | 96.0 / 719,836 | 111.0 / 719,624 | Trial, libdeflate |
| x-ray | 1 | 105.1 / 6,344,430 | 299.6 / 6,296,029 | 294.1 / 6,296,029 | 300.5 / 6,296,029 | #33, #34, Trial, libdeflate |
| x-ray | 6 | 74.0 / 6,137,475 | 96.8 / 6,017,569 | 94.0 / 6,017,569 | 93.2 / 6,017,569 | libdeflate |
| x-ray | 9 | 74.3 / 6,137,471 | 90.7 / 6,017,568 | 87.7 / 6,017,568 | 93.3 / 6,017,568 | zlib-rs, libdeflate |
| xml | 1 | 564.6 / 908,670 | 515.3 / 888,483 | 512.6 / 888,483 | 523.3 / 888,483 | zlib-rs, libdeflate |
| xml | 6 | 203.3 / 683,763 | 256.4 / 683,492 | 258.5 / 681,492 | 253.2 / 681,492 | #34, Trial, libdeflate |
| xml | 9 | 155.3 / 658,788 | 153.1 / 660,750 | 153.6 / 658,751 | 168.8 / 658,102 | Trial, libdeflate |

## Across levels

These sets pool the measured levels and use the same timing rule.
They describe this corpus and machine. The external libraries do
not expose comparable allocation data through the counting allocator.

| Input | Speed and size frontier across L1, L6 and L9 |
|---|---|
| E.coli | zlib-rs L1, libdeflate L1, Trial L9, Trial L6, libdeflate L9 |
| bible.txt | zlib-rs L1, libdeflate L1, libdeflate L6, zlib-rs L6, Trial L9, libdeflate L9 |
| dickens | zlib-rs L1, libdeflate L1, libdeflate L6, Trial L9, libdeflate L9 |
| mozilla | zlib-rs L1, Trial L1, #33 L1, #34 L1, libdeflate L6, libdeflate L9 |
| mr | zlib-rs L1, Trial L1, #33 L1, #34 L1, libdeflate L6, #34 L6, zlib-rs L6 |
| nci | zlib-rs L1, libdeflate L1, libdeflate L6, #34 L6, #30 L9, libdeflate L9 |
| ooffice | zlib-rs L1, Trial L1, #33 L1, #34 L1, libdeflate L6, libdeflate L9 |
| osdb | zlib-rs L1, Trial L1, #33 L1, #34 L1, libdeflate L1, libdeflate L6, libdeflate L9 |
| reymont | zlib-rs L1, libdeflate L1, libdeflate L6, Trial L9, libdeflate L9 |
| samba | zlib-rs L1, libdeflate L1, #33 L1, Trial L1, #34 L1, libdeflate L6, #33 L6, libdeflate L9 |
| sao | #33 L1, Trial L1, #34 L1, libdeflate L6, libdeflate L9, #33 L6, #34 L6, Trial L6, Trial L9 |
| webster | zlib-rs L1, libdeflate L1, libdeflate L6, Trial L9, libdeflate L9 |
| world192.txt | zlib-rs L1, libdeflate L1, libdeflate L6, Trial L9, libdeflate L9 |
| x-ray | Trial L1, #33 L1, #34 L1, libdeflate L1, libdeflate L6, libdeflate L9, zlib-rs L9 |
| xml | zlib-rs L1, libdeflate L1, libdeflate L6, #34 L6, Trial L6, Trial L9, libdeflate L9 |
