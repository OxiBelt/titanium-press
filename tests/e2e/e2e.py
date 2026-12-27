#!/usr/bin/env python3
"""Docker end-to-end test matrix of titanium-press.

Every scenario compresses a corpus input with one implementation and
decompresses the result with another, each tool running in its own
container without a network, and checks that the input comes back
unchanged. The matrix is the product of the target architectures
(`ARCHES`), the peer suites (`SUITES`) and the groups of scenarios
(`GROUPS`); one CI job runs one group of one suite on one architecture.

The implementations are the suite's tools (`peer`), the Python standard
library of the host (`python`, for the formats it has: gzip, zlib, bzip2
and xz) and the `titanium-press-e2e` peer (`titanium-press`). Two kinds of scenario
exist:

- baseline scenarios use the suite's tools and Python only. They check the
  matrix itself: images, tool options and the corpus;
- titanium-press scenarios put `titanium-press-e2e` on one side: decompressing what
  the suite's tool compressed (or Python, for a tool that only
  decompresses), and compressing what the suite's tool decompresses. They
  stay pending until `titanium-press-e2e capabilities` reports their operation;
  the run fails when the binary reports a capability the harness does not
  know.

The pool scenarios (`POOL_SCENARIOS`) are apart from these: each gives
`titanium-press-e2e pool` one batch of compressions and decompressions with
priorities and checks every result against the suite's tools, and the order
in which the operations started.

Commands (tests/e2e/README.md describes them):

    e2e.py matrix
    e2e.py build --arch amd64
    e2e.py build-peer --suite reference
    e2e.py run --arch amd64 --suite reference [--group pools] [--skip-build]
               [--artifact-dir DIR]
"""

from __future__ import annotations

import argparse
import bz2
import gzip
import hashlib
import itertools
import json
import lzma
import os
import platform
import secrets
import shutil
import subprocess
import sys
import tempfile
import zlib
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
E2E_DIR = ROOT / "tests" / "e2e"
PEER_DIR = E2E_DIR / "peer"

LABEL = "titanium-press-e2e.run"
# The longest a tool may take for one corpus input.
TOOL_TIMEOUT = 120.0
# Where Linux lists the interpreters it runs foreign binaries with.
BINFMT_DIR = Path("/proc/sys/fs/binfmt_misc")


@dataclass(frozen=True)
class Arch:
    runner: str
    rust_target: str
    platform: str
    # `uname -m` of a host that runs the architecture natively.
    machine: str
    # The QEMU user-mode emulator other hosts run the architecture with, by
    # its name in `BINFMT_DIR`; empty if only a native host will do.
    emulator: str = ""
    # What Cargo needs in its environment to build for the target.
    cargo_env: dict[str, str] = field(default_factory=dict)


ARCHES: dict[str, Arch] = {
    "amd64": Arch("ubuntu-26.04", "x86_64-unknown-linux-musl", "linux/amd64", "x86_64"),
    "arm64": Arch("ubuntu-26.04-arm", "aarch64-unknown-linux-musl", "linux/arm64", "aarch64"),
    # A runner of RISE (tests/e2e/README.md); GitHub hosts none for riscv64.
    # By default Rust links this target dynamically, and with the C compiler
    # of the host, which cannot link for riscv64 on another architecture.
    "riscv64": Arch(
        "ubuntu-24.04-riscv", "riscv64gc-unknown-linux-musl", "linux/riscv64", "riscv64",
        emulator="qemu-riscv64",
        cargo_env={
            "CARGO_TARGET_RISCV64GC_UNKNOWN_LINUX_MUSL_LINKER": "rust-lld",
            "CARGO_TARGET_RISCV64GC_UNKNOWN_LINUX_MUSL_RUSTFLAGS":
                "-C target-feature=+crt-static",
        },
    ),
}

# The formats of the harness, by their `titanium_press::Format` names. Raw
# DEFLATE has no command-line reference tool and is covered by zlib and
# gzip, which wrap it.
FORMATS: tuple[str, ...] = (
    "gzip", "zlib", "zstd", "xz", "bzip2", "brotli", "lz4", "dcb", "dcz",
)

# The Rust peer generates this raw resource independently. Its first four
# bytes differ from Zstandard's trained-dictionary magic.
DICTIONARY = b"".join(
    hashlib.sha256(index.to_bytes(4, "big")).digest() for index in range(2048)
)
DIGEST = hashlib.sha256(DICTIONARY).digest()
HEADERS = {
    "dcb": b"\xffDCB" + DIGEST,
    "dcz": b"\x5e\x2a\x4d\x18\x20\x00\x00\x00" + DIGEST,
}
# A pseudo-random slice that a real dictionary reference can replace.
PREFIX = DICTIONARY[512:-512]


@dataclass(frozen=True)
class Codec:
    compress: Callable[[bytes], bytes]
    decompress: Callable[[bytes], bytes]


# The formats the Python standard library (3.11 and newer) implements.
PYTHON: dict[str, Codec] = {
    "gzip": Codec(lambda data: gzip.compress(data, mtime=0), gzip.decompress),
    "zlib": Codec(zlib.compress, zlib.decompress),
    "bzip2": Codec(bz2.compress, bz2.decompress),
    "xz": Codec(
        lambda data: lzma.compress(data, format=lzma.FORMAT_XZ),
        lambda data: lzma.decompress(data, format=lzma.FORMAT_XZ),
    ),
}


@dataclass(frozen=True)
class Tool:
    """A suite's command lines for one format, from stdin to stdout."""

    # None for a tool that only decompresses.
    compress: tuple[str, ...] | None
    decompress: tuple[str, ...]


@dataclass(frozen=True)
class Suite:
    description: str
    dockerfile: str
    tools: dict[str, Tool]


SUITES: dict[str, Suite] = {
    "reference": Suite(
        "reference tools (Alpine 3.25)",
        "reference.Dockerfile",
        {
            "gzip": Tool(("gzip", "-c", "-n"), ("gzip", "-d", "-c")),
            "zlib": Tool(("pigz", "-z", "-c"), ("pigz", "-d", "-c")),
            "zstd": Tool(("zstd", "-q", "-c"), ("zstd", "-q", "-d", "-c")),
            "xz": Tool(("xz", "-c"), ("xz", "-d", "-c")),
            "bzip2": Tool(("bzip2", "-c"), ("bzip2", "-d", "-c")),
            "brotli": Tool(("brotli", "-c"), ("brotli", "-d", "-c")),
            "lz4": Tool(("lz4", "-q", "-c"), ("lz4", "-q", "-d", "-c")),
            "dcb": Tool(
                ("brotli", "-c", "-D", "/dictionary"),
                ("brotli", "-d", "-c", "-D", "/dictionary"),
            ),
            "dcz": Tool(
                ("zstd", "-q", "-c", "-D", "/dictionary"),
                ("zstd", "-q", "-d", "-c", "-D", "/dictionary"),
            ),
        },
    ),
    "busybox": Suite(
        "BusyBox 1.38",
        "busybox.Dockerfile",
        {
            "gzip": Tool(("gzip", "-c"), ("gzip", "-d", "-c")),
            "bzip2": Tool(("bzip2", "-c"), ("bzip2", "-d", "-c")),
            "xz": Tool(None, ("xzcat",)),
        },
    ),
}


# The groups of scenarios, with what their CI jobs add to the description of
# the suite: one compression and one decompression at a time (`scenarios`),
# and batches through the pools (`POOL_SCENARIOS`).
GROUPS: dict[str, str] = {"streams": "", "pools": ", pools"}


def corpus() -> dict[str, bytes]:
    """The inputs every scenario runs over, generated deterministically."""
    words = b"titanium-press end-to-end corpus: the quick brown fox jumps over the lazy dog\n"
    stream = b"".join(
        hashlib.sha256(index.to_bytes(4, "big")).digest() for index in range(8192)
    )
    return {
        "empty": b"",
        "byte": b"\x00",
        "text": words * 1024,
        "random": stream,
        "zeros": bytes(1 << 20),
        "bytes": bytes(range(256)) * 64,
        "prefix": PREFIX,
    }


@dataclass(frozen=True)
class Scenario:
    name: str
    format: str
    # "peer", "python" or "titanium-press".
    compressor: str
    decompressor: str

    @property
    def needs_titanium_press(self) -> bool:
        return "titanium-press" in (self.compressor, self.decompressor)

    @property
    def capabilities(self) -> set[str]:
        """The `titanium-press-e2e capabilities` the scenario needs."""
        result = set()
        if self.compressor == "titanium-press":
            result.add(f"compress:{self.format}")
        if self.decompressor == "titanium-press":
            result.add(f"decompress:{self.format}")
        return result


def scenarios(suite: str) -> list[Scenario]:
    """The scenarios of a suite: baselines first, then titanium-press ones."""
    baseline = []
    titanium_press = []
    for name, tool in SUITES[suite].tools.items():
        # What titanium-press decompresses: the suite's own output where it can
        # compress, Python's otherwise.
        source = "peer" if tool.compress is not None else "python"
        pairs = []
        if tool.compress is not None:
            pairs.append(("peer", "peer"))
        if name in PYTHON:
            pairs.append(("python", "peer"))
            if tool.compress is not None:
                pairs.append(("peer", "python"))
        for compressor, decompressor in pairs:
            baseline.append(Scenario(
                f"{label(compressor, suite)} -> {label(decompressor, suite)} ({name})",
                name, compressor, decompressor,
            ))
        titanium_press.append(Scenario(
            f"{label(source, suite)} -> titanium-press ({name})", name, source, "titanium-press"
        ))
        titanium_press.append(Scenario(
            f"titanium-press -> {suite} ({name})", name, "titanium-press", "peer"
        ))
    return baseline + titanium_press


@dataclass(frozen=True)
class PoolScenario:
    # "high" or "low", the part of `titanium_press::pool` that is used.
    api: str
    # "descending" or "ascending": which priorities go first.
    order: str
    # How many operations run at the same time.
    running: int

    @property
    def name(self) -> str:
        return (f"titanium-press pools ({self.api}-level API, {self.order}, "
                f"{self.running} at a time)")

    @property
    def command(self) -> tuple[str, ...]:
        return ("pool", self.api, self.order, str(self.running))


POOL_SCENARIOS: tuple[PoolScenario, ...] = tuple(
    PoolScenario(*values)
    for values in itertools.product(("high", "low"), ("descending", "ascending"), (1, 4))
)

# The priorities of a batch, in turn: equal ones, negative ones, and the
# largest and the smallest.
PRIORITIES: tuple[int, ...] = (0, 5, -3, 5, (1 << 63) - 1, -(1 << 63), 1)


@dataclass(frozen=True)
class Query:
    """An operation of a pool batch."""

    name: str
    # "compress" or "decompress".
    operation: str
    format: str
    priority: int
    data: bytes
    # The uncompressed data, or None if `data` is damaged.
    plain: bytes | None


@dataclass(frozen=True)
class Reply:
    number: int
    status: str
    data: bytes


def label(side: str, suite: str) -> str:
    return suite if side == "peer" else side


def known_capabilities() -> set[str]:
    streams = {
        capability
        for suite in SUITES
        for scenario in scenarios(suite)
        for capability in scenario.capabilities
    }
    return streams | {f"pool:{name}" for suite in SUITES.values() for name in suite.tools}


def unknown_capabilities(capabilities: set[str]) -> set[str]:
    """The capabilities no scenario of the harness needs."""
    return capabilities - known_capabilities()


def matrix() -> dict[str, list[dict[str, str]]]:
    include = []
    for arch_name, arch in ARCHES.items():
        for suite_name, suite in SUITES.items():
            for group, description in GROUPS.items():
                include.append(
                    {
                        "arch": arch_name,
                        "runner": arch.runner,
                        "rust_target": arch.rust_target,
                        "suite": suite_name,
                        "group": group,
                        "description": suite.description + description,
                    }
                )
    return {"include": include}


def titanium_press_image(arch: str) -> str:
    return f"titanium-press-e2e:{arch}"


def peer_image(suite: str) -> str:
    return f"titanium-press-e2e-peer:{suite}"


def log(message: str) -> None:
    print(message, flush=True)


def docker(*args: str, check: bool = True, capture: bool = False) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["docker", *args],
        check=check,
        text=True,
        stdout=subprocess.PIPE if capture else None,
        stderr=subprocess.PIPE if capture else None,
    )


def build(arch_name: str) -> None:
    """Build the static `titanium-press-e2e` binary and its scratch image."""
    arch = ARCHES[arch_name]
    subprocess.run(
        [
            "cargo", "build", "--release", "--locked",
            "-p", "titanium-press-e2e", "--target", arch.rust_target,
        ],
        check=True,
        cwd=ROOT,
        env=os.environ | arch.cargo_env,
    )
    binary = ROOT / "target" / arch.rust_target / "release" / "titanium-press-e2e"
    with tempfile.TemporaryDirectory(prefix="titanium-press-e2e-image.") as context:
        shutil.copy2(binary, Path(context) / "titanium-press-e2e")
        shutil.copy2(E2E_DIR / "Dockerfile", Path(context) / "Dockerfile")
        docker(
            "build", "--platform", arch.platform,
            "--tag", titanium_press_image(arch_name), context,
        )


def build_peer(suite: str) -> None:
    """Build the suite's tool image, for the architecture of the host."""
    with tempfile.TemporaryDirectory(prefix="titanium-press-e2e-peer.") as context:
        shutil.copy2(PEER_DIR / SUITES[suite].dockerfile, Path(context) / "Dockerfile")
        if suite == "reference":
            (Path(context) / "dictionary").write_bytes(DICTIONARY)
        docker("build", "--tag", peer_image(suite), context)


@dataclass(frozen=True)
class Result:
    status: int
    output: bytes
    errors: str


class Run:
    """The containers of one run, labelled and removed afterwards.

    Every tool runs in a container of its own, without a network, with a
    read-only root file system, no capabilities and an unprivileged user,
    reading the data from standard input and writing to standard output.
    """

    def __init__(self, arch: str, suite: str) -> None:
        self.arch = arch
        self.suite = suite
        self.id = f"titanium-press-e2e-{suite}-{arch}-{secrets.token_hex(4)}"
        self.count = 0
        self.failed: list[tuple[str, str]] = []

    def __enter__(self) -> Run:
        return self

    def __exit__(self, *exc: object) -> None:
        names = docker(
            "ps", "--all", "--quiet", "--filter", f"label={LABEL}={self.id}",
            check=False, capture=True,
        ).stdout.split()
        if names:
            docker("rm", "--force", *names, check=False, capture=True)

    def tool(self, image: str, command: tuple[str, ...], data: bytes) -> Result:
        """Run `command` of `image` on `data`."""
        self.count += 1
        name = f"{self.id}-{self.count}"
        # The other images are for the host.
        ours = image == titanium_press_image(self.arch)
        argv = [
            "docker", "run", "--rm", "--name", name,
            # Without data the input is not attached but /dev/null: Docker can
            # close an empty one before the container's side of it is open,
            # and then the tool waits for its end forever.
            *(("--interactive",) if data else ()),
            "--label", f"{LABEL}={self.id}",
            "--network", "none", "--read-only", "--cap-drop", "ALL",
            "--security-opt", "no-new-privileges", "--user", "65532:65532",
            "--memory", "1g", "--pids-limit", "64",
            *(("--platform", ARCHES[self.arch].platform) if ours else ()),
            image, *command,
        ]
        try:
            result = subprocess.run(argv, input=data, capture_output=True, timeout=TOOL_TIMEOUT)
        except subprocess.TimeoutExpired:
            docker("rm", "--force", name, check=False, capture=True)
            return Result(-1, b"", f"timed out after {TOOL_TIMEOUT:.0f} s")
        errors = result.stderr.decode("utf-8", "replace")
        if result.returncode != 0:
            self.failed.append((" ".join(command), errors))
        return Result(result.returncode, result.stdout, errors)

    def compress(self, side: str, format: str, data: bytes) -> Result:
        return self.operate(side, "compress", format, data)

    def decompress(self, side: str, format: str, data: bytes) -> Result:
        return self.operate(side, "decompress", format, data)

    def operate(self, side: str, operation: str, format: str, data: bytes) -> Result:
        if side == "python":
            codec = PYTHON[format]
            function = codec.compress if operation == "compress" else codec.decompress
            try:
                return Result(0, function(data), "")
            except (OSError, ValueError, EOFError, zlib.error, lzma.LZMAError) as error:
                return Result(1, b"", f"python: {error}")
        if side == "titanium-press":
            return self.tool(titanium_press_image(self.arch), (operation, format), data)
        tool = SUITES[self.suite].tools[format]
        command = tool.compress if operation == "compress" else tool.decompress
        assert command is not None
        # The CLIs implement the raw formats. Supply or check the entire
        # RFC 9842 header independently of the Rust implementation.
        header = HEADERS.get(format, b"")
        if operation == "decompress":
            if not data.startswith(header):
                return Result(1, b"", "wrong dictionary magic or SHA-256")
            data = data[len(header):]
        result = self.tool(peer_image(self.suite), command, data)
        if operation == "compress" and result.status == 0:
            return Result(0, header + result.output, result.errors)
        return result

    def save_logs(self, artifact_dir: Path | None) -> None:
        if not self.failed:
            return
        text = "".join(f"--- {command} ---\n{errors}\n" for command, errors in self.failed)
        if artifact_dir is None:
            log(text)
            return
        artifact_dir.mkdir(parents=True, exist_ok=True)
        (artifact_dir / f"{self.id}.log").write_text(text)


def check_prefix(format: str, plain: bytes, encoded: bytes) -> str | None:
    """A header alone cannot compress a pseudo-random slice of the resource."""
    if format in HEADERS and plain == PREFIX and len(encoded) >= len(plain) // 8:
        return f"{format} failed to compress the dictionary slice ({len(encoded)} bytes)"
    return None


def run_scenario(current: Run, scenario: Scenario, data: bytes) -> str | None:
    """Compress and decompress `data`; return the failure, or None."""
    compressed = current.compress(scenario.compressor, scenario.format, data)
    if compressed.status != 0:
        return (f"{scenario.compressor} compress exited with {compressed.status}: "
                f"{compressed.errors.strip()}")
    if failure := check_prefix(scenario.format, data, compressed.output):
        return failure
    restored = current.decompress(scenario.decompressor, scenario.format, compressed.output)
    if restored.status != 0:
        return (f"{scenario.decompressor} decompress exited with {restored.status}: "
                f"{restored.errors.strip()}")
    if restored.output != data:
        return (f"{len(data)} bytes came back as {len(restored.output)} different bytes "
                f"({len(compressed.output)} compressed)")
    return None


def pool_queries(
    current: Run, formats: list[str], inputs: dict[str, bytes]
) -> tuple[list[Query], list[str]]:
    """The batch of the pool scenarios, and the failures of the tools for it.

    It compresses every input in every format, decompresses what the suite's
    tool made of it (or Python, for a tool that only decompresses), and has
    a truncated stream of every format.
    """
    parts: list[tuple[str, str, str, bytes, bytes | None]] = []
    failures = []
    for format in formats:
        tool = SUITES[current.suite].tools[format]
        source = "peer" if tool.compress is not None else "python"
        for input_name, data in inputs.items():
            result = current.compress(source, format, data)
            if result.status != 0:
                failures.append(f"{input_name}: {source} compress exited with "
                                f"{result.status}: {result.errors.strip()}")
                continue
            if failure := check_prefix(format, data, result.output):
                failures.append(f"{input_name}: {failure}")
                continue
            parts.append((input_name, "compress", format, data, data))
            parts.append((input_name, "decompress", format, result.output, data))
            if input_name == "text":
                half = result.output[:len(result.output) // 2]
                parts.append(("truncated", "decompress", format, half, None))
    queries = [
        Query(f"{operation} {format} {name}", operation, format, priority, data, plain)
        for (name, operation, format, data, plain), priority
        in zip(parts, itertools.cycle(PRIORITIES))
    ]
    return queries, failures


def encode_batch(queries: list[Query]) -> bytes:
    """The input of `titanium-press-e2e pool`."""
    return b"".join(
        f"{query.operation} {query.format} {query.priority} {len(query.data)}\n".encode()
        + query.data
        for query in queries
    )


def parse_replies(output: bytes) -> list[Reply]:
    """Parse the output of `titanium-press-e2e pool`; ValueError if malformed."""
    replies = []
    while output:
        header, newline, rest = output.partition(b"\n")
        number, status, length = header.decode("ascii").split(" ")
        if not newline or status not in ("ok", "error") or not 0 <= int(length) <= len(rest):
            raise ValueError(f"bad reply {header[:80]!r}")
        replies.append(Reply(int(number), status, rest[:int(length)]))
        output = rest[int(length):]
    return replies


def expected_order(queries: list[Query], order: str) -> list[int]:
    """The numbers of `queries` by priority, and by arrival among equals."""
    sign = -1 if order == "descending" else 1
    return sorted(range(len(queries)), key=lambda number: (sign * queries[number].priority, number))


def check_reply(
    current: Run, query: Query, reply: Reply, restored: dict[tuple[str, bytes], Result]
) -> str | None:
    """Return the failure of a reply, or None.

    `restored` has what the suite's tool made of the streams so far: most
    scenarios give the same ones.
    """
    if query.plain is None:
        if reply.status != "error" or b"truncated" not in reply.data:
            return f"a truncated stream gave {reply.status}: {reply.data[:80]!r}"
        return None
    if reply.status != "ok":
        return reply.data.decode("utf-8", "replace")
    if query.operation == "decompress":
        output = reply.data
    else:
        if failure := check_prefix(query.format, query.plain, reply.data):
            return failure
        key = (query.format, reply.data)
        if key not in restored:
            restored[key] = current.decompress("peer", query.format, reply.data)
        if restored[key].status != 0:
            return (f"peer decompress exited with {restored[key].status}: "
                    f"{restored[key].errors.strip()}")
        output = restored[key].output
    if output != query.plain:
        return f"{len(query.plain)} bytes came back as {len(output)} different bytes"
    return None


def run_pool_scenario(
    current: Run,
    scenario: PoolScenario,
    queries: list[Query],
    restored: dict[tuple[str, bytes], Result],
) -> list[str]:
    """Run a batch through the pools; return the failures."""
    image = titanium_press_image(current.arch)
    result = current.tool(image, scenario.command, encode_batch(queries))
    if result.status != 0:
        return [f"exited with {result.status}: {result.errors.strip()}"]
    try:
        replies = parse_replies(result.output)
    except ValueError as error:
        return [str(error)]
    numbers = [reply.number for reply in replies]
    if sorted(numbers) != list(range(len(queries))):
        return [f"{len(queries)} operations gave the replies {numbers}"]
    failures = []
    # Those that run at the same time note their starts in any order.
    expected = expected_order(queries, scenario.order)
    if scenario.running == 1 and numbers != expected:
        failures.append(f"started in the order {numbers} instead of {expected}")
    for reply in replies:
        failure = check_reply(current, queries[reply.number], reply, restored)
        if failure is not None:
            failures.append(f"{queries[reply.number].name}: {failure}")
    return failures


def run_pools(current: Run, capabilities: set[str], inputs: dict[str, bytes]) -> int:
    """Run the pool scenarios; return the number that failed."""
    formats = []
    for name in SUITES[current.suite].tools:
        if f"pool:{name}" in capabilities:
            formats.append(name)
        else:
            log(f"PENDING titanium-press pools ({name}): titanium-press does not "
                f"implement pool:{name} yet")
    if not formats:
        return 0
    queries, broken = pool_queries(current, formats, inputs)
    if broken:
        log(f"FAIL inputs of the titanium-press pools: {'; '.join(broken)}")
        return 1
    failures = 0
    restored: dict[tuple[str, bytes], Result] = {}
    for scenario in POOL_SCENARIOS:
        failed = run_pool_scenario(current, scenario, queries, restored)
        if failed:
            log(f"FAIL {scenario.name}: {'; '.join(failed)}")
            failures += 1
        else:
            log(f"PASS {scenario.name}: {len(queries)} operations ({', '.join(formats)})")
    return failures


def check_host(arch_name: str) -> None:
    """Exit unless the host runs the architecture, natively or emulated."""
    arch = ARCHES[arch_name]
    machine = platform.machine()
    if machine == arch.machine:
        return
    if not arch.emulator:
        raise SystemExit(
            f"--arch {arch_name} needs a native ({arch.machine}) host, this is {machine}"
        )
    try:
        lines = (BINFMT_DIR / arch.emulator).read_text().splitlines()
    except OSError:
        lines = []
    # With the flag F the kernel keeps the emulator open, so that it is
    # there for a container, which does not have its file.
    flags = "".join(line for line in lines if line.startswith("flags:"))
    if "enabled" not in lines or "F" not in flags:
        raise SystemExit(
            f"--arch {arch_name} needs a native ({arch.machine}) host or {arch.emulator} "
            f"registered in {BINFMT_DIR} with the flag F (tests/e2e/README.md), this is {machine}"
        )


def ask_titanium_press(arch: str, command: str) -> str:
    """The output of a `titanium-press-e2e` command that has no input."""
    return docker("run", "--rm", "--network", "none", "--platform", ARCHES[arch].platform,
                  titanium_press_image(arch), command, capture=True).stdout


def titanium_press_capabilities(arch: str) -> set[str]:
    output = ask_titanium_press(arch, "capabilities")
    return {line.strip() for line in output.splitlines() if line.strip()}


def run(
    arch: str,
    suite_name: str,
    groups: tuple[str, ...],
    skip_build: bool,
    artifact_dir: Path | None,
) -> int:
    check_host(arch)
    if not skip_build:
        build(arch)
        build_peer(suite_name)

    failures = 0
    inputs = corpus()
    with Run(arch, suite_name) as current:
        try:
            version = ask_titanium_press(arch, "version").strip()
            log(f"image: {version} ({ARCHES[arch].platform})")
            capabilities = titanium_press_capabilities(arch)
            log(f"titanium-press capabilities: {', '.join(sorted(capabilities)) or 'none'}")

            for name in sorted(unknown_capabilities(capabilities)):
                log(f"FAIL titanium-press-e2e reports `{name}`, which no scenario "
                    "of the harness needs; add its format to tests/e2e/e2e.py")
                failures += 1

            for scenario in scenarios(suite_name) if "streams" in groups else []:
                missing = scenario.capabilities - capabilities
                if missing:
                    log(f"PENDING {scenario.name}: titanium-press does not implement "
                        f"{', '.join(sorted(missing))} yet")
                    continue
                failed = []
                for input_name, data in inputs.items():
                    failure = run_scenario(current, scenario, data)
                    if failure is not None:
                        failed.append(f"{input_name}: {failure}")
                if failed:
                    log(f"FAIL {scenario.name}: {'; '.join(failed)}")
                    failures += 1
                else:
                    log(f"PASS {scenario.name}: {len(inputs)} inputs")

            if "pools" in groups:
                failures += run_pools(current, capabilities, inputs)
        except subprocess.CalledProcessError as error:
            log(f"ERROR {error}")
            failures += 1
        if failures:
            current.save_logs(artifact_dir)
    log(f"{failures} failure(s)")
    return 1 if failures else 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="titanium-press Docker end-to-end tests")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("matrix", help="print the CI job matrix as JSON")
    build_parser = commands.add_parser("build", help="build the titanium-press-e2e image")
    build_parser.add_argument("--arch", choices=ARCHES, required=True)
    peer_parser = commands.add_parser("build-peer", help="build a suite's tool image")
    peer_parser.add_argument("--suite", choices=SUITES, required=True)
    run_parser = commands.add_parser("run", help="run a suite on one architecture")
    run_parser.add_argument("--arch", choices=ARCHES, required=True)
    run_parser.add_argument("--suite", choices=SUITES, required=True)
    run_parser.add_argument("--group", choices=GROUPS,
                            help="run only these scenarios of the suite (default: all)")
    run_parser.add_argument("--skip-build", action="store_true",
                            help="use the images built by `build` and `build-peer`")
    run_parser.add_argument("--artifact-dir", type=Path,
                            help="write the failed tools' errors here")
    args = parser.parse_args(argv)

    if args.command == "matrix":
        print(json.dumps(matrix(), separators=(",", ":")))
        return 0
    if args.command == "build":
        check_host(args.arch)
        build(args.arch)
        return 0
    if args.command == "build-peer":
        build_peer(args.suite)
        return 0
    groups = tuple(GROUPS) if args.group is None else (args.group,)
    return run(args.arch, args.suite, groups, args.skip_build, args.artifact_dir)


if __name__ == "__main__":
    os.chdir(ROOT)
    sys.exit(main())
