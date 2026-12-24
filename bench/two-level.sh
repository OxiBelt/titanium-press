#!/usr/bin/env bash
# Only for the experiment: measures `zstd::decompress_parallel` with other
# settings, against another build of the benchmark tool.
#
#   two-level.sh DIR explore|times|table
#
# DIR has `bench-main` and `bench-two` (builds of the tool from `main` and
# from here) and the frames `silesia.N.zst`. `LOCK` is a file to hold while
# this measures.
set -euo pipefail

cd "$1"
mode=$2
lock=${LOCK:-lock}
raw="two-level.$mode.csv"
: > "$raw"

# measure NAME THREADS ROUNDS FILES [VARIABLE=VALUE]...
measure() {
  local name=$1 threads=$2 rounds=$3 files=$4 tool=./bench-two
  shift 4
  [[ $name != main ]] || tool=./bench-main
  # shellcheck disable=SC2086
  flock "$lock" env "$@" "$tool" --threads "$threads" --format zstd \
    --rounds "$rounds" $files | sed "/^input/d;s/^/$name,/" >> "$raw"
}

# Prints the medians of all runs: a row for each setting.
table() {
  sort -t, -k2,2 -k1,1 -k5,5n -k6,6n "$raw" | awk -F, '
    { key = $2 "," $1 "," $5 }
    key != last { flush(); last = key; n = 0; file = $2; name = $1; at = $5 }
    { v[++n] = $6 }
    function flush() {
      if (!n) return
      if (!(at in seen)) { seen[at] = 1; ts[++tn] = at }
      if (!((file, name) in rows)) { rows[file, name] = 1; r[++rn] = file SUBSEP name }
      value[file, name, at] = v[int((n + 1) / 2)]
    }
    END {
      flush()
      for (i = 1; i <= tn; i++) for (j = i + 1; j <= tn; j++)
        if (ts[j] + 0 < ts[i] + 0) { t = ts[i]; ts[i] = ts[j]; ts[j] = t }
      printf "%-14s %-28s", "file", "setting"
      for (i = 1; i <= tn; i++) printf " %7s", ts[i]
      print ""
      for (k = 1; k <= rn; k++) {
        split(r[k], p, SUBSEP)
        printf "%-14s %-28s", p[1], p[2]
        for (i = 1; i <= tn; i++) printf " %7.1f", value[p[1], p[2], ts[i]]
        print ""
      }
    }'
}

case $mode in
explore)
  for _ in 1 2 3; do
    for file in silesia.3.zst silesia.9.zst; do
      m() { measure "$1" 8,12,16,20,24,30 5 "$file" "${@:2}"; }
      m main
      m 1 TP_SET=1
      m 1-every TP_SET=1 TP_EVERY=2000
      m 1-every-runs512 TP_SET=1 TP_EVERY=2000 TP_RUNS=512
      m 1-every-runs256 TP_SET=1 TP_EVERY=2000 TP_RUNS=256
      m 1-spin TP_SET=1 TP_LOOKING=30 TP_LOOK=1000
      m 1-every-runs256-spin TP_SET=1 TP_EVERY=2000 TP_RUNS=256 \
        TP_LOOKING=30 TP_LOOK=1000
      m 2 TP_SET=2
      m 3 TP_SET=3
      m 4 TP_SET=4
      m 6 TP_SET=6
      m 8 TP_SET=8
      m 12 TP_SET=12
      m 4-ahead175 TP_SET=4 TP_AHEAD=175
      m 4-ahead250 TP_SET=4 TP_AHEAD=250
      m 8-ahead175 TP_SET=8 TP_AHEAD=175
      m 8-ahead250 TP_SET=8 TP_AHEAD=250
      m 4-early4 TP_SET=4 TP_EARLY=4
      m 4-early16 TP_SET=4 TP_EARLY=16
      m 4-every TP_SET=4 TP_EVERY=2000
      m 4-every-runs512 TP_SET=4 TP_EVERY=2000 TP_RUNS=512
      m 4-spin TP_SET=4 TP_LOOKING=30 TP_LOOK=1000
    done
  done
  table
  ;;
times)
  for set in 1 2 4 8; do
    for threads in 8 16 24 30; do
      echo "== set $set, silesia.3.zst"
      flock "$lock" env TP_TIMES=1 TP_SET=$set ./bench-two \
        --threads "$threads" --format zstd --rounds 7 silesia.3.zst \
        2>&1 >/dev/null | sort -t' ' -k3,3n | sed -n 4p
    done
  done
  ;;
table)
  for _ in 1 2 3; do
    for level in 1 3 9 19; do
      m() {
        measure "$1" 1,2,3,4,6,8,12,16,20,24,30 5 "silesia.$level.zst" "${@:2}"
      }
      m main
      m two "${SETTINGS[@]:-TP_SET=4}"
    done
  done
  table
  ;;
esac
