#!/usr/bin/env python3
"""Check crates.io's official sparse index for safe, idempotent publishing.

Both commands read a digest list written by `release_contract.py stage`
(one `NAME VERSION SHA256` line per released crate, in publication order).

- `check` prints the GitHub Actions outputs `crates` (the crates still to
  upload, in order) and `publish` (`true` when there are any). A version
  that already exists with the same checksum is skipped, so a re-run or the
  manual bootstrap upload is not uploaded twice; a yanked version or another
  checksum fails.
- `verify` waits until every crate appears in the index with its checksum.
"""

from __future__ import annotations

import json
import re
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

INDEX = "https://index.crates.io"
MAX_INDEX_BYTES = 4 * 1024 * 1024


def index_url(name: str) -> str:
    """The sparse index URL of a crate (the index's path layout)."""
    lower = name.lower()
    if len(lower) <= 2:
        path = f"{len(lower)}/{lower}"
    elif len(lower) == 3:
        path = f"3/{lower[0]}/{lower}"
    else:
        path = f"{lower[:2]}/{lower[2:4]}/{lower}"
    return f"{INDEX}/{path}"


def read_digests(path: Path) -> list[tuple[str, str, str]]:
    result = []
    for line in path.read_text().splitlines():
        fields = line.split()
        if len(fields) != 3 or not re.fullmatch(r"[0-9a-f]{64}", fields[2]):
            raise RuntimeError(f"invalid digest line: {line!r}")
        result.append((fields[0], fields[1], fields[2]))
    if not result:
        raise RuntimeError("the digest list is empty")
    return result


def entries(name: str) -> list[dict[str, object]]:
    url = index_url(name)
    request = urllib.request.Request(url, headers={"User-Agent": "titanium-press-release"})
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            if response.status != 200 or response.geturl() != url:
                raise RuntimeError(f"unexpected response from the crates.io index for {name}")
            data = response.read(MAX_INDEX_BYTES + 1)
    except urllib.error.HTTPError as error:
        if error.code == 404 and error.geturl() == url:
            return []
        raise
    if not data or len(data) > MAX_INDEX_BYTES:
        raise RuntimeError(f"the index of {name} is empty or exceeds the response limit")
    items = [json.loads(line) for line in data.decode("utf-8").splitlines()]
    if any(not isinstance(item, dict) or item.get("name") != name
           or not isinstance(item.get("vers"), str) or type(item.get("yanked")) is not bool
           or not isinstance(item.get("cksum"), str)
           or not re.fullmatch(r"[0-9a-f]{64}", item["cksum"])
           for item in items):
        raise RuntimeError(f"the crates.io index returned invalid entries for {name}")
    return items


def find(name: str, version: str) -> dict[str, object] | None:
    matches = [item for item in entries(name) if item["vers"] == version]
    if len(matches) > 1:
        raise RuntimeError(f"the index lists {name} {version} more than once")
    return matches[0] if matches else None


def matches(item: dict[str, object], digest: str) -> bool:
    return item.get("yanked") is False and item.get("cksum") == digest


def check(digests: list[tuple[str, str, str]]) -> list[str]:
    """Return the crates still to upload; raise on a conflicting version."""
    pending = []
    for name, version, digest in digests:
        item = find(name, version)
        if item is None:
            pending.append(name)
        elif not matches(item, digest):
            raise RuntimeError(
                f"{name} {version} exists on crates.io yanked or with another checksum"
            )
    return pending


def verify(digests: list[tuple[str, str, str]], attempts: int = 8) -> None:
    for name, version, digest in digests:
        for attempt in range(attempts):
            item = find(name, version)
            if item is not None:
                if not matches(item, digest):
                    raise RuntimeError(f"{name} {version}: checksum or yank state does not match")
                break
            time.sleep(min(2**attempt, 30))
        else:
            raise RuntimeError(f"{name} {version} did not appear in the crates.io index")


def main() -> int:
    if len(sys.argv) != 3 or sys.argv[1] not in {"check", "verify"}:
        print("usage: release_registry.py check|verify DIGEST_FILE", file=sys.stderr)
        return 2
    try:
        digests = read_digests(Path(sys.argv[2]))
        if sys.argv[1] == "check":
            pending = check(digests)
            print(f"crates={' '.join(pending)}")
            print(f"publish={'true' if pending else 'false'}")
        else:
            verify(digests)
        return 0
    except (OSError, UnicodeError, json.JSONDecodeError, RuntimeError,
            urllib.error.URLError) as error:
        print(error, file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
