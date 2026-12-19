# A possible formal model for bounded match search

Assisted-by: Codex <codex@openai.com>

**Empirical observation.** On the tested small-alphabet input, most
four-byte prefixes passed many candidates to the search, yet very few
matches paid for their distance. A short narrow-alphabet prefix can also
precede rich input. In the sparse control, applying a 256-byte prediction
to 4 KiB cost 21,448 bytes on 256 KiB at level 6. Rechecking at the next
parse position after 256 bytes reduced this to six.

**Algorithmic hypothesis.** For length `l` and distance `d`, a decision
can compare the sum of predicted literal lengths with the cost of the
length symbol, distance symbol and extra bits. To decide whether to keep
searching, compare the expected *incremental* savings over the best
known option against the work of the next group of candidates. The
exchange rate between work and bits is a parameter, not a format rule.
A cheap proxy is to spend less search effort on prefixes shorter than
the predicted break-even length by indexing a longer key. The local
alphabet bound is a heuristic, not an entropy guarantee.

**Required invariant.** At cursor `p` every emitted reference has
`1 <= d <= min(p, window)` counting any preset history, length in
`3..=258` within available input, and equal bytes at that displacement.
This includes overlapping copies. A key hit at offset `j` must refer
back to the start of the candidate after subtracting `j`. Check actual
history even if circular indexing maps a negative offset into a valid
array slot. Charge each visited group once against a finite budget,
including after a switch. Probe schedules must depend on the cursor
and available fixed lookahead or a specified end/flush.

**Possible theorem.** If a search uses a fixed table snapshot, only
strictly improves its incumbent, and reads the same next link as the
current one, another traversal cannot improve the result. Separately,
any match improving length `b` must agree on every four-byte substring
of the required `b + 1` prefix. Completeness after switching chains
would require a complete index at that offset. Mixed key widths and
bounded depth do not imply it. Prove validity and a work bound first.

**Hardware-specific assumption.** Four positions per load can hide
dependent memory latency. The two-position variant lost throughput on
the tested CPU. That observation supplies no architecture-independent
price of a candidate.
