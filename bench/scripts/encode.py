#!/usr/bin/env python3
"""Alternate single-process encoder measurements. See bench/README.md."""

import argparse
import csv
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

KIB = 1024
BLOCK = 48 * KIB
TP = "titanium-press"
FIELDS = (
    "round case level build codec load size compressed init_bytes init_calls "
    "alloc_bytes alloc_calls runs ns"
).split()


def corpus_files(root):
    return sorted(
        p for d in ("large", "silesia") for p in (root / d).iterdir() if p.is_file()
    )


def mini(root, dest):
    """Use interior samples to exclude file headers and index preambles."""
    inputs = {}
    for name in ("E.coli", "nci", "bible.txt", "mozilla", "x-ray"):
        folder = "large" if name in ("E.coli", "bible.txt") else "silesia"
        path = root / folder / name
        with path.open("rb") as src:
            src.seek(max(0, path.stat().st_size // 2 - 256 * KIB))
            inputs[name] = src.read(512 * KIB)
        if len(inputs[name]) != 512 * KIB:
            raise ValueError(f"short corpus file {path}")
    for interval in (50, 100, 150):
        step = interval * KIB
        inputs[f"shift{interval}"] = b"".join(
            inputs[name][i * step : (i + 1) * step]
            for i in range(3)
            for name in ("E.coli", "mozilla")
        )
    # Varied JSON records, with actual text and short repeated keys.
    text = inputs["bible.txt"].decode("ascii", errors="replace")
    response = json.dumps(
        [{"id": i, "value": text[i * 79 : i * 79 + 79], "cached": i % 3 == 0}
         for i in range(512)],
        separators=(",", ":"),
    ).encode()
    for n in (256, KIB, 4 * KIB, 16 * KIB, BLOCK - 1, BLOCK + 1):
        inputs[f"http{n}"] = response[:n]
    for name, data in inputs.items():
        (dest / name).write_bytes(data)
    return [dest / name for name in inputs]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("corpus", type=Path)
    parser.add_argument("build", type=Path, nargs="+", help="distinct binary names")
    parser.add_argument("--full", action="store_true")
    parser.add_argument("--case", action="append")
    parser.add_argument("--levels", type=int, default=[1, 6, 9], nargs="+")
    parser.add_argument("--ms", type=int, default=50)
    parser.add_argument("--rounds", type=int, default=6)
    parser.add_argument("--peers", action="store_true", help="via the last build")
    args = parser.parse_args()
    if len({b.name for b in args.build}) != len(args.build):
        parser.error("copy builds to distinct filenames")
    if args.ms < 0 or args.rounds <= 0 or not all(0 <= l <= 9 for l in args.levels):
        parser.error("need ms >= 0, rounds > 0 and levels 0 to 9")
    with tempfile.TemporaryDirectory() as tmp:
        files = corpus_files(args.corpus) if args.full else mini(args.corpus, Path(tmp))
        if not files or (args.case and set(args.case) - {p.name for p in files}):
            parser.error("missing input files")
        writer = csv.writer(sys.stdout, lineterminator="\n")
        writer.writerow(FIELDS)
        for r in range(args.rounds):
            for path in files:
                if args.case and path.name not in args.case:
                    continue
                for level in args.levels:
                    group = [(b, TP) for b in args.build]
                    if args.peers:
                        group.append((args.build[-1], "zlib-rs"))
                        if level:
                            group.append((args.build[-1], "libdeflate"))
                    if r % 2:
                        group.reverse()
                    for binary, codec in group:
                        load = os.getloadavg()[0]
                        output = subprocess.check_output(
                            [binary.resolve(), "--encode", path, str(level), codec, str(args.ms)],
                            text=True,
                        )
                        row = output.strip().split(",")
                        if len(row) != len(FIELDS) - 6:
                            raise ValueError(output)
                        writer.writerow([r + 1, path.name, level, binary.name, codec, load, *row])
                        sys.stdout.flush()


if __name__ == "__main__":
    main()
