"""Measurement only: decoder constants by the number of threads.

usage: python3 -I bench/round3.py BENCH OUT-DIR PIGZ6.gz OWN-tp6.gz BIG-PIGZ6.gz [quick]
"""
import os
import re
import resource
import subprocess
import sys

bench, out, pigz, own, big = sys.argv[1:6]
quick = "quick" in sys.argv
os.makedirs(out, exist_ok=True)
clean = {k: v for k, v in os.environ.items() if not k.startswith("TP_")}
HUGE = {"GLIBC_TUNABLES": "glibc.malloc.hugetlb=1"}


def v(run, per, part, part_per, ahead, **more):
    return {
        "TP_RUN": str(run),
        "TP_PER_THREAD": str(per),
        "TP_PART": str(part),
        "TP_PART_PER_THREAD": str(part_per),
        "TP_AHEAD": str(ahead),
        **more,
    }


VARIANTS = {
    "usual": {},
    "r256-p1024-a1": v(256, 8, 1024, 32, 1),
    "r256-p1024-a4": v(256, 8, 1024, 32, 4),
    "r256-p1024-a2-local": v(256, 8, 1024, 32, 2, TP_LOCAL="1"),
    "r128-p1024-a2": v(128, 4, 1024, 32, 2),
    "r128-p1024-a1": v(128, 4, 1024, 32, 1),
    "r128-p1024-a2-local": v(128, 4, 1024, 32, 2, TP_LOCAL="1"),
    "r128-p512-a2": v(128, 4, 512, 16, 2),
    "r128-p512-a4": v(128, 4, 512, 16, 4),
    "r64-p1024-a2": v(64, 2, 1024, 32, 2),
    "r512-p2048-a2": v(512, 16, 2048, 64, 2),
    "r256-p2048-a2": v(256, 8, 2048, 64, 2),
    "r256-p512-a2": v(256, 8, 512, 16, 2),
    "usual-huge": HUGE,
}
COLUMNS = ["span", "free_time", "scratches", "lock_us", "jump_us", "front_us", "fill_us",
           "ahead_us", "lost_us", "start_us", "idle_us", "front_kib", "jumps", "aheads", "idles"]
print("file,threads,variant,call_ms,best_ms,cpu_user_ms,cpu_sys_ms,minflt," + ",".join(COLUMNS)
      .replace("_us", "_ms"), flush=True)


def to_ms(text):
    number, unit = re.fullmatch(r"([0-9.]+)(ns|µs|ms|s)", text).groups()
    return float(number) * {"ns": 1e-6, "µs": 1e-3, "ms": 1.0, "s": 1e3}[unit]


def measure(file, threads, name, rounds):
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    done = subprocess.run([bench, "--threads", str(threads), "--rounds", str(rounds), file],
                          env={**clean, **VARIANTS[name], "TP_TRACE": "1"}, capture_output=True,
                          text=True, check=True)
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    calls = rounds + 3
    row = done.stdout.strip().split("\n")[-1].split(",")
    sums = dict.fromkeys(COLUMNS, 0.0)
    lines = [line for line in done.stderr.split("\n") if f" threads={threads} " in line]
    for line in lines:
        fields = dict(field.split("=", 1) for field in line.split()[1:])
        for column in COLUMNS:
            text = fields[column]
            if column in ("span", "free_time"):
                value = to_ms(text)
            else:
                value = float(text) / (1000 if column.endswith("_us") else 1)
            sums[column] += value / len(lines)
    usage = [(after.ru_utime - before.ru_utime) * 1e3, (after.ru_stime - before.ru_stime) * 1e3,
             after.ru_minflt - before.ru_minflt]
    print(",".join([os.path.basename(file), str(threads), name, row[4], row[5]]
                   + [f"{x / calls:.0f}" for x in usage]
                   + [f"{sums[c]:.1f}" for c in COLUMNS]), flush=True)


if quick:
    for name in VARIANTS:
        measure(pigz, 4, name, 2)
    sys.exit()
for file in (pigz, own):
    for threads in (8, 16, 24, 30):
        for name in VARIANTS:
            measure(file, threads, name, 9)
    for threads in (12, 20):
        measure(file, threads, "usual", 9)
for threads in (8, 16, 24, 30):
    for name in ("usual", "r128-p1024-a2", "r128-p512-a2", "r256-p1024-a2-local", "usual-huge"):
        measure(big, threads, name, 5)
