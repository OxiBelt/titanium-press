#!/usr/bin/env python3
"""Keep `unsafe` code inside the architecture backend modules.

The workspace denies `unsafe_code`; a module opts out with an inner
`#![allow(unsafe_code)]`. Only the architecture backend modules of the
`titanium-press` crate may do that: files named `x86_64.rs` or `aarch64.rs`
under `crates/titanium-press/src/` (docs/Architecture.md, "Unsafe code").
Any other `allow`, `expect` or `warn` of `unsafe_code` in a tracked Rust file
of `crates/` is reported. `bench/` and `fuzz/` keep their own lint settings.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path, PurePosixPath


SCOPE = PurePosixPath("crates")
BACKEND_ROOT = PurePosixPath("crates/titanium-press/src")
BACKEND_NAMES = frozenset({"x86_64.rs", "aarch64.rs"})
# `allow`, `expect` or `warn` of the `unsafe_code` lint, inner or outer, also
# inside a list such as `allow(dead_code, unsafe_code)`.
OPT_OUT = re.compile(r"#!?\[\s*(?:allow|expect|warn)\s*\([^\]]*\bunsafe_code\b")


@dataclass(frozen=True, order=True)
class Diagnostic:
    path: str
    line: int
    message: str

    def render(self) -> str:
        return f"{self.path}:{self.line}: {self.message}"


def _tracked_rust_files(repo_root: Path) -> list[PurePosixPath]:
    result = subprocess.run(
        ["git", "-C", str(repo_root), "ls-files", "-z", "--", "*.rs"],
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    return sorted(
        PurePosixPath(value.decode("utf-8", "surrogateescape"))
        for value in result.stdout.split(b"\0")
        if value
    )


def is_backend(name: PurePosixPath) -> bool:
    """Whether `name` is an architecture backend module."""
    return name.name in BACKEND_NAMES and BACKEND_ROOT in name.parents


def scan_text(name: PurePosixPath, text: str) -> list[Diagnostic]:
    diagnostics = []
    backend = is_backend(name)
    for number, line in enumerate(text.splitlines(), start=1):
        if not OPT_OUT.search(line):
            continue
        if backend and line.strip() == "#![allow(unsafe_code)]":
            continue
        diagnostics.append(
            Diagnostic(
                str(name),
                number,
                "unsafe_code is allowed only by `#![allow(unsafe_code)]` in "
                "the architecture backend modules (x86_64.rs, aarch64.rs)",
            )
        )
    return diagnostics


def scan_repository(repo_root: Path) -> tuple[list[Diagnostic], int, int]:
    """Returns the diagnostics, the files examined and the backends among them."""
    repo_root = repo_root.resolve()
    diagnostics: list[Diagnostic] = []
    examined = backends = 0
    for name in _tracked_rust_files(repo_root):
        if SCOPE not in name.parents:
            continue
        path = repo_root / name
        if path.is_symlink() or not path.exists():
            continue
        try:
            text = path.read_text(encoding="utf-8")
        except (OSError, UnicodeError) as error:
            diagnostics.append(Diagnostic(str(name), 1, f"cannot read tracked Rust file: {error}"))
            continue
        examined += 1
        backends += is_backend(name)
        diagnostics.extend(scan_text(name, text))
    return sorted(diagnostics), examined, backends


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=(__doc__ or "").split("\n\n", maxsplit=1)[0]
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path(__file__).resolve().parents[2],
        help="repository root (defaults to the script's repository)",
    )
    args = parser.parse_args(argv)
    try:
        diagnostics, examined, backends = scan_repository(args.repo_root)
    except (OSError, subprocess.CalledProcessError) as error:
        print(f"unsafe scope check could not start: {error}", file=sys.stderr)
        return 2
    if diagnostics:
        for diagnostic in diagnostics:
            print(diagnostic.render(), file=sys.stderr)
        print(
            f"unsafe scope check failed with {len(diagnostics)} error(s)",
            file=sys.stderr,
        )
        return 1
    print(f"validated {examined} tracked Rust files, {backends} of them backends")
    return 0


if __name__ == "__main__":
    sys.exit(main())
