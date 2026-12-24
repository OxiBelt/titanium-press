#!/usr/bin/env bash
# Only for the experiment: measures `zstd::decompress_parallel` with other
# settings, against another build of the benchmark tool.
#
#   two-level.sh DIR explore|times|scale|machine|limit|leave|frames|table
#
# DIR has `bench-main` and `bench-two` (builds of the tool from `main` and
# from here), `test-two` (the unit tests from here, built with `--release`),
# `silesia.bin` and the frames `silesia.N.zst`. `LOCK` is a file to hold
# while this measures.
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
  [[ $name != *main ]] || tool=./bench-main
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
      m 1-nofree TP_SET=1 TP_FREE=0
      m 1-own3 TP_SET=1 TP_OWN=3
      m 1-block TP_SET=1 TP_PORTION=1
      m 1-block-own3 TP_SET=1 TP_PORTION=1 TP_OWN=3
      m 1-block-own3-ahead175 TP_SET=1 TP_PORTION=1 TP_OWN=3 TP_AHEAD=175
      m 4 TP_SET=4
      m 4-nohelp TP_SET=4 TP_HELP=0
      m 4-own3 TP_SET=4 TP_OWN=3
      m 4-block TP_SET=4 TP_PORTION=1
      m 4-block-own3 TP_SET=4 TP_PORTION=1 TP_OWN=3
      m 4-block-own3-ahead175 TP_SET=4 TP_PORTION=1 TP_OWN=3 TP_AHEAD=175
      m 8-block TP_SET=8 TP_PORTION=1
      m 8-block-own3 TP_SET=8 TP_PORTION=1 TP_OWN=3
      m 8-block-own3-ahead175 TP_SET=8 TP_PORTION=1 TP_OWN=3 TP_AHEAD=175
      m 8-block-own3-ahead250 TP_SET=8 TP_PORTION=1 TP_OWN=3 TP_AHEAD=250
    done
  done
  table
  ;;
times)
  for setting in "TP_SET=1 TP_OWN=3" "TP_SET=2 TP_OWN=3" \
    "TP_SET=1 TP_PORTION=1 TP_OWN=3" "TP_SET=4 TP_PORTION=1 TP_OWN=3" \
    "TP_SET=8 TP_PORTION=1 TP_OWN=3 TP_AHEAD=175"; do
    for threads in 8 16 24 30; do
      echo "== $setting, silesia.3.zst"
      # shellcheck disable=SC2086
      flock "$lock" env TP_TIMES=1 $setting ./bench-two \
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
machine)
  # What the processors share, and what the calls do on them.
  cc -O2 -pthread "$(dirname "$0")/latency.c" -o latency
  flock "$lock" ./latency
  for threads in 1 8 16 30; do
    echo "$threads threads, 21 rounds"
    flock "$lock" perf stat -e task-clock,cycles,instructions \
      -e cache-references,cache-misses,context-switches,cpu-migrations \
      -e page-faults ./bench-main --threads "$threads" --format zstd \
      --rounds 21 silesia.3.zst 2>&1 >/dev/null | sed '/^$/d' || true
  done
  ;;
limit)
  # What the machine can do: frames that do not need each other, and calls
  # with large pages, for which the kernel has far less to do.
  huge=GLIBC_TUNABLES=glibc.malloc.hugetlb=1
  for variable in NONE=1 "$huge"; do
    # As the large output of one call, that of each frame is new memory.
    echo "== $variable"
    flock "$lock" env FILES=silesia.bin THREADS=30 "$variable" \
      MALLOC_MMAP_THRESHOLD_=1048576 ./test-two \
      zstd::decode::parallel::stats::apart --ignored --nocapture |
      grep threads
  done
  for _ in 1 2 3; do
    for file in silesia.3.zst silesia.9.zst; do
      m() { measure "$1" 1,4,8,12,16,20,24,30 5 "$file" "${@:2}"; }
      m huge-main "$huge"
      m main
      m 1-huge TP_SET=1 TP_OWN=3 "$huge"
      m 1 TP_SET=1 TP_OWN=3
      m 4-huge TP_SET=4 TP_PORTION=1 TP_OWN=3 TP_AHEAD=175 "$huge"
      m 4 TP_SET=4 TP_PORTION=1 TP_OWN=3 TP_AHEAD=175
    done
  done
  table
  ;;
leave)
  # Threads leave when they mostly wait.
  two="TP_SET=4 TP_PORTION=1 TP_OWN=3 TP_AHEAD=175"
  for _ in 1 2 3; do
    for file in silesia.1.zst silesia.3.zst silesia.9.zst; do
      # shellcheck disable=SC2086
      m() { measure "$1" 8,12,16,20,24,30 5 "$file" $2 ${3:-}; }
      m main NONE=1
      m 1 "TP_SET=1 TP_OWN=3"
      m 1-leave3 "TP_SET=1 TP_OWN=3" TP_LEAVE=3
      m 1-leave7 "TP_SET=1 TP_OWN=3" TP_LEAVE=7
      m 1-leave15 "TP_SET=1 TP_OWN=3" TP_LEAVE=15
      m 1-leave7-soon "TP_SET=1 TP_OWN=3" "TP_LEAVE=7 TP_LEAST=300"
      m 4 "$two"
      m 4-leave7 "$two" TP_LEAVE=7
    done
  done
  table
  ;;
frames)
  # The other way out: frames of so many MiB that do not need each other.
  for level in 1 3 9; do
    for size in 300 32 16 8 4 2; do
      echo "== level $level, frames of $size MiB"
      threads=30
      [[ $size != 300 ]] || threads=1
      flock "$lock" env FILES=silesia.bin THREADS=$threads SIZE=$size \
        LEVEL=$level ROUNDS=5 MALLOC_MMAP_THRESHOLD_=1048576 ./test-two \
        zstd::decode::parallel::stats::apart --ignored --nocapture |
        grep threads | sed 's/, fill.*//'
    done
  done
  ;;
table)
  read -ra settings <<<"${SETTINGS:-TP_SET=4 TP_PORTION=1 TP_OWN=3 TP_AHEAD=175}"
  for _ in 1 2 3; do
    for level in 1 3 9 19; do
      m() {
        measure "$1" 1,2,3,4,6,8,12,16,20,24,30 5 "silesia.$level.zst" "${@:2}"
      }
      m main
      m two "${settings[@]}"
      m one TP_SET=1 TP_OWN=3
    done
  done
  table
  ;;
esac
