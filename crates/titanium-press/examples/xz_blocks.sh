#!/bin/bash
# Research: times xz files whose blocks were cut by several rules.
#
#   xz_blocks.sh NEW OLD OUT LOCK FILE [MORE]
#
# NEW and OLD are directories with the built examples, OLD of the commit
# before the encoder was changed (only xz_time). OUT is a directory for the
# files and results.txt. FILE is measured in full, MORE only decoded. Every
# timed command holds LOCK.
set -u
NEW=$1 OLD=$2 OUT=$3 LOCK=$4 FILE=$5 MORE=${6:-}
R=$OUT/results.txt
RULES=today,bytes_16,near_16_0.25,budget_0.001_1.5,budget_0.0025_1.5,budget_0.005_1.5,causal_0.001_1.5
mkdir -p "$OUT/a" "$OUT/b" "$OUT/tmp"
say() { echo "# $(date -u +%T) load $(cut -d' ' -f1-3 /proc/loadavg) $*" >> "$R"; }
run() { flock "$LOCK" "$@" >> "$R" 2>&1 || echo "FAILED $?" >> "$R"; }
timed() { # LABEL COMMAND..: the time of a program
    run bash -c 's=$(date +%s%N); "${@:2}" > /dev/null; e=$(date +%s%N); echo "$1,$(((e - s) / 10000))e-2"' _ "$@"
}
say "$(xz --version | tr '\n' ' ')"
lscpu | grep -E '^(Model name|CPU\(s\)|Thread|Core|L3)' >> "$R"

say files
run "$NEW/xz_blocks" files 6 30 $RULES "$OUT/a" "$FILE"
run "$NEW/xz_blocks" files 1 30 today,bytes_16,bytes_32,budget_0.001_1.5 "$OUT/a" "$FILE"
[ -n "$MORE" ] && run "$NEW/xz_blocks" files 6 30 today,bytes_16,budget_0.001_1.5,budget_0.0025_1.5 "$OUT/b" "$MORE"
for f in "$OUT"/a/*.xz "$OUT"/b/*.xz; do
    [ -f "$f" ] && { xz -t -T16 "$f" && echo "accepted,$(basename "$f")" || echo "REJECTED,$(basename "$f")"; } >> "$R"
done

say decode
for round in 1 2 3 4 5 6 7; do
    run "$NEW/xz_time" decode 1,2,4,8,16,30 "$OUT"/a/*.xz
done
say decode more
[ -n "$MORE" ] && for round in 1 2 3; do
    run "$NEW/xz_time" decode 1,4,16,30 "$OUT"/b/*.xz
done
say decode with xz
for round in 1 2 3; do
    for rule in today bytes_16 budget_0.001_1.5 budget_0.0025_1.5; do
        f=$(ls "$OUT"/a/*.6.$rule.xz)
        for threads in 1 16; do timed "xz-d,$rule,$threads" xz -dc -T$threads "$f"; done
    done
done

say encode with plans
for round in 1 2 3 4 5; do
    run "$NEW/xz_blocks" encode 6 30,16 today,bytes_16,budget_0.001_1.5,budget_0.0025_1.5 "$FILE"
done
run "$NEW/xz_blocks" encode 6 1 today,budget_0.001_1.5 "$FILE"
run "$NEW/xz_blocks" encode 1 16 today,budget_0.001_1.5,today,budget_0.001_1.5,today,budget_0.001_1.5 "$FILE"

say encoder before and after
for round in 1 2 3 4 5; do
    for which in "$OLD" "$NEW"; do
        echo "which,$([ "$which" = "$OLD" ] && echo old || echo new)" >> "$R"
        run "$which/xz_time" encode 4,6,9 16 "$FILE"
    done
done
for round in 1 2; do
    for which in "$OLD" "$NEW"; do
        echo "which,$([ "$which" = "$OLD" ] && echo old || echo new)" >> "$R"
        run "$which/xz_time" encode 4,6 1 "$FILE"
    done
done
say done
