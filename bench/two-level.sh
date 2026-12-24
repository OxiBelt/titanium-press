#!/usr/bin/env bash
# Only for the experiment: measures `zstd::decompress_parallel` with other
# settings, against another build of the benchmark tool.
#
#   two-level.sh DIR explore|times|scale|table
#
# DIR has `bench-main` and `bench-two` (builds of the tool from `main` and
# from here), `test-two` (the unit tests from here, built with `--release`)
# and the frames `silesia.N.zst`. `LOCK` is a file to hold while this
# measures.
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
      m 1-own1 TP_SET=1 TP_OWN=1
      m 1-own3 TP_SET=1 TP_OWN=3
      m 1-own7 TP_SET=1 TP_OWN=7
      m 1-own3-ahead175 TP_SET=1 TP_OWN=3 TP_AHEAD=175
      m 2 TP_SET=2
      m 2-own3 TP_SET=2 TP_OWN=3
      m 3 TP_SET=3
      m 4 TP_SET=4
      m 4-own1 TP_SET=4 TP_OWN=1
      m 4-own3 TP_SET=4 TP_OWN=3
      m 4-own7 TP_SET=4 TP_OWN=7
      m 4-own3-ahead175 TP_SET=4 TP_OWN=3 TP_AHEAD=175
      m 4-own7-ahead175 TP_SET=4 TP_OWN=7 TP_AHEAD=175
      m 6 TP_SET=6
      m 6-own3-ahead175 TP_SET=6 TP_OWN=3 TP_AHEAD=175
    done
  done
  table
  ;;
times)
  for set in "1 0" "1 3" "1 7" "4 0" "4 3" "4 7"; do
    for threads in 8 16 24 30; do
      echo "== set and own $set, silesia.3.zst"
      # shellcheck disable=SC2086
      flock "$lock" env TP_TIMES=1 TP_SET=${set% *} TP_OWN=${set#* } ./bench-two \
        --threads "$threads" --format zstd --rounds 7 silesia.3.zst \
        2>&1 >/dev/null | sort -t' ' -k3,3n | sed -n 4p
    done
  done
  ;;
scale)
  # The same steps on threads that share nothing.
  for set in 1 4; do
    for threads in 1 8 16 24 30; do
      echo "set $set, $threads threads apart: $(
        flock "$lock" env FILES=silesia.3.zst SET=$set THREADS=$threads \
          ./test-two zstd::decode::parallel::stats::stages --ignored \
          --nocapture | sed -n 's/^silesia.3.zst: //p'
      )"
    done
  done
  uname -r
  cat /sys/kernel/mm/transparent_hugepage/enabled
  TIMEFORMAT="user %U s, system %S s"
  for threads in 1 8 16 30; do
    for rounds in 1 21; do
      echo "$threads threads, $rounds rounds"
      time flock "$lock" ./bench-main --threads "$threads" --format zstd \
        --rounds "$rounds" silesia.3.zst >/dev/null
    done
  done 2>&1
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
