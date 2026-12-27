"""Tests of the end-to-end harness that need neither Docker nor Rust.

Run with `python3 -B -m unittest discover -s tests/e2e -p 'test_*.py'`.
"""

from __future__ import annotations

import contextlib
import dataclasses
import hashlib
import io
import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import e2e  # noqa: E402


class MatrixTest(unittest.TestCase):
    def test_matrix_covers_every_arch_suite_and_group(self) -> None:
        include = e2e.matrix()["include"]
        jobs = {(job["arch"], job["suite"], job["group"]) for job in include}
        self.assertEqual(len(jobs), len(include))
        self.assertEqual(jobs, {
            (arch, suite, group)
            for arch in e2e.ARCHES for suite in e2e.SUITES for group in e2e.GROUPS
        })
        # The names of the jobs.
        self.assertEqual(len({(job["arch"], job["description"]) for job in include}), len(jobs))
        for job in include:
            self.assertEqual(
                set(job), {"arch", "runner", "rust_target", "suite", "group", "description"}
            )

    def test_workflow_uses_the_keys_of_the_matrix(self) -> None:
        workflow = (e2e.ROOT / ".github" / "workflows" / "e2e.yml").read_text()
        used = set(re.findall(r"\$\{\{ matrix\.(\w+) \}\}", workflow))
        self.assertEqual(used, set(e2e.matrix()["include"][0]))
        # Jobs of one run must not upload under the same name.
        self.assertIn("name: titanium-press-e2e-logs-${{ matrix.arch }}-${{ matrix.suite }}"
                      "-${{ matrix.group }}\n", workflow)

    def test_matrix_command_prints_json(self) -> None:
        output = subprocess.run(
            [sys.executable, "-B", str(e2e.E2E_DIR / "e2e.py"), "matrix"],
            check=True, capture_output=True, text=True,
        ).stdout
        self.assertEqual(json.loads(output), e2e.matrix())

    def test_runners_are_known_to_actionlint(self) -> None:
        config = (e2e.ROOT / ".github" / "actionlint.yaml").read_text()
        for arch in e2e.ARCHES.values():
            with self.subTest(runner=arch.runner):
                self.assertIn(f"- {arch.runner}\n", config)


class HostTest(unittest.TestCase):
    ARCH = e2e.Arch("ubuntu-26.04", "test64-unknown-linux-musl", "linux/test64", "test64",
                    "qemu-test64")
    ENTRY = "enabled\ninterpreter /usr/bin/qemu-test64\nflags: POF\noffset 0\n"

    def check(self, arch: e2e.Arch, machine: str, entry: str | None = None) -> str | None:
        """The message `check_host` exits with, or None if it accepts the host."""
        with (
            tempfile.TemporaryDirectory() as binfmt,
            mock.patch.object(e2e, "BINFMT_DIR", Path(binfmt)),
            mock.patch.dict(e2e.ARCHES, {"test": arch}),
            mock.patch("platform.machine", return_value=machine),
        ):
            if entry is not None:
                (Path(binfmt) / "qemu-test64").write_text(entry)
            try:
                e2e.check_host("test")
            except SystemExit as error:
                return str(error)
            return None

    def test_native_host(self) -> None:
        self.assertIsNone(self.check(self.ARCH, "test64"))
        native = dataclasses.replace(self.ARCH, emulator="")
        self.assertIsNone(self.check(native, "test64"))
        self.assertIn("needs a native (test64) host, this is x86_64",
                      self.check(native, "x86_64", self.ENTRY) or "")

    def test_emulated(self) -> None:
        self.assertIsNone(self.check(self.ARCH, "x86_64", self.ENTRY))
        for entry in (None, self.ENTRY.replace("enabled", "disabled"),
                      self.ENTRY.replace("POF", "PO")):
            with self.subTest(entry=entry):
                self.assertIn("qemu-test64", self.check(self.ARCH, "x86_64", entry) or "")


class ContainerTest(unittest.TestCase):
    def test_only_the_titanium_press_image_has_the_platform_of_the_arch(self) -> None:
        done = subprocess.CompletedProcess([], 0, b"", b"")
        for image, count in ((e2e.titanium_press_image("arm64"), 1),
                             (e2e.peer_image("busybox"), 0)):
            with self.subTest(image=image), mock.patch("subprocess.run", return_value=done) as run:
                e2e.Run("arm64", "busybox").tool(image, ("version",), b"")
                argv = run.call_args.args[0]
                self.assertEqual(argv[-2:], [image, "version"])
                self.assertEqual(argv.count("--platform"), count)
                self.assertEqual(argv.count("linux/arm64"), count)

    def test_only_data_is_attached_as_the_standard_input(self) -> None:
        done = subprocess.CompletedProcess([], 0, b"", b"")
        for data in (b"", b"data"):
            with self.subTest(data=data), mock.patch("subprocess.run", return_value=done) as run:
                e2e.Run("amd64", "busybox").tool("image", ("version",), data)
                self.assertEqual("--interactive" in run.call_args.args[0], bool(data))
                self.assertEqual(run.call_args.kwargs["input"], data)


class SuiteTest(unittest.TestCase):
    def test_suites_use_known_formats_and_dockerfiles(self) -> None:
        for name, suite in e2e.SUITES.items():
            with self.subTest(suite=name):
                self.assertTrue(set(suite.tools) <= set(e2e.FORMATS))
                self.assertTrue((e2e.PEER_DIR / suite.dockerfile).is_file())

    def test_every_format_has_a_reference_tool_both_ways(self) -> None:
        tools = e2e.SUITES["reference"].tools
        self.assertEqual(set(tools), set(e2e.FORMATS))
        for name, tool in tools.items():
            with self.subTest(format=name):
                self.assertIsNotNone(tool.compress)

    def test_decompress_only_tools_have_a_python_codec(self) -> None:
        """Their baseline needs something else to compress."""
        for suite in e2e.SUITES.values():
            for name, tool in suite.tools.items():
                if tool.compress is None:
                    self.assertIn(name, e2e.PYTHON)

    def test_formats_are_titanium_press_format_names(self) -> None:
        source = (e2e.ROOT / "crates" / "titanium-press" / "src" / "format.rs").read_text()
        names = set(re.findall(r'=> "([a-z0-9]+)",', source))
        self.assertTrue(set(e2e.FORMATS) <= names)

    def test_peer_base_images_are_pinned_by_digest(self) -> None:
        for dockerfile in e2e.PEER_DIR.glob("*.Dockerfile"):
            with self.subTest(dockerfile=dockerfile.name):
                lines = [
                    line for line in dockerfile.read_text().splitlines()
                    if line.startswith("FROM ")
                ]
                self.assertEqual(len(lines), 1)
                self.assertRegex(lines[0], r"^FROM \S+:\S+@sha256:[0-9a-f]{64}$")

    def test_scenarios(self) -> None:
        for name, suite in e2e.SUITES.items():
            with self.subTest(suite=name):
                scenarios = e2e.scenarios(name)
                names = [scenario.name for scenario in scenarios]
                self.assertEqual(len(names), len(set(names)))
                baseline = [s for s in scenarios if not s.needs_titanium_press]
                self.assertEqual({s.format for s in baseline}, set(suite.tools))
                for scenario in baseline:
                    self.assertIn("peer", (scenario.compressor, scenario.decompressor))
                for format in suite.tools:
                    kinds = {
                        (s.compressor == "titanium-press", s.decompressor == "titanium-press")
                        for s in scenarios if s.needs_titanium_press and s.format == format
                    }
                    self.assertEqual(kinds, {(True, False), (False, True)})

    def test_corpus_is_deterministic_and_distinct(self) -> None:
        first, second = e2e.corpus(), e2e.corpus()
        self.assertEqual(first, second)
        self.assertEqual(len(set(first.values())), len(first))
        self.assertIn(b"", first.values())


def binary_capabilities() -> set[str]:
    """The names in `CAPABILITIES` of the peer's source."""
    source = (e2e.ROOT / "crates" / "titanium-press-e2e" / "src" / "main.rs").read_text()
    match = re.search(r"const CAPABILITIES: &\[&str\] = &\[(.*?)\];", source, re.S)
    assert match is not None, "CAPABILITIES not found"
    return set(re.findall(r'"([^"]+)"', match.group(1)))


class CapabilitiesTest(unittest.TestCase):
    def test_binary_capabilities_are_known(self) -> None:
        """`CAPABILITIES` in the peer only names operations the harness runs."""
        self.assertEqual(e2e.unknown_capabilities(binary_capabilities()), set())

    def test_known_capabilities(self) -> None:
        known = e2e.known_capabilities()
        self.assertEqual(
            known,
            {f"{op}:{f}" for op in ("compress", "decompress", "pool") for f in e2e.FORMATS},
        )
        self.assertEqual(e2e.unknown_capabilities({"decompress:gzip", "lzip"}), {"lzip"})


class FakeRun(e2e.Run):
    """Runs Python in place of every container."""

    def __init__(self, broken: str | None = None) -> None:
        super().__init__("amd64", "busybox")
        self.calls: list[tuple[str, ...]] = []
        self.broken = broken

    def tool(self, image: str, command: tuple[str, ...], data: bytes) -> e2e.Result:
        self.calls.append((image, *command))
        if self.broken is not None and self.broken in command:
            return e2e.Result(1, b"", "broken")
        if command[0] == "xzcat":
            return self.operate("python", "decompress", "xz", data)
        if command[:2] == ("decompress", "xz"):
            return e2e.Result(0, data[:-1], "")
        return e2e.Result(0, data, "")


class DictionaryTest(unittest.TestCase):
    def test_raw_resource_in_a_temporary_build_context(self) -> None:
        contexts = []

        def build(*args: str) -> None:
            context = Path(args[-1])
            contexts.append(context)
            self.assertTrue((context / "Dockerfile").is_file())
            if args[2] == e2e.peer_image("reference"):
                dictionary = (context / "dictionary").read_bytes()
                self.assertEqual(dictionary, e2e.DICTIONARY)
                self.assertEqual(len(dictionary), 64 * 1024)
                self.assertFalse(dictionary.startswith(bytes.fromhex("37a430ec")))
            else:
                self.assertFalse((context / "dictionary").exists())

        with mock.patch.object(e2e, "docker", side_effect=build):
            for suite in e2e.SUITES:
                e2e.build_peer(suite)
        self.assertEqual(len(contexts), len(e2e.SUITES))
        self.assertFalse(any(context.exists() for context in contexts))

    def test_reference_header_and_hash_are_checked_before_decoding(self) -> None:
        run = e2e.Run("amd64", "reference")
        for name, magic in [
            ("dcb", bytes.fromhex("ff444342")),
            ("dcz", bytes.fromhex("5e2a4d1820000000")),
        ]:
            header = magic + hashlib.sha256(e2e.DICTIONARY).digest()
            tools = e2e.SUITES["reference"].tools[name]
            with self.subTest(format=name), mock.patch.object(run, "tool") as tool:
                tool.return_value = e2e.Result(0, b"body", "")
                encoded = run.compress("peer", name, b"plain")
                self.assertEqual(encoded.output, header + b"body")
                tool.assert_called_once_with(e2e.peer_image("reference"), tools.compress, b"plain")
                tool.reset_mock()
                for broken in [header[:-1], b"X" + header[1:] + b"body", magic + bytes(32) + b"body"]:
                    failed = run.decompress("peer", name, broken)
                    self.assertNotEqual(failed.status, 0)
                tool.assert_not_called()
                run.decompress("peer", name, encoded.output)
                tool.assert_called_once_with(e2e.peer_image("reference"), tools.decompress, b"body")
                for command in (tools.compress, tools.decompress):
                    self.assertEqual(command[-2:], ("-D", "/dictionary"))

    def test_prefix_requires_real_dictionary_compression(self) -> None:
        self.assertIn(e2e.PREFIX, e2e.DICTIONARY)
        self.assertIn(e2e.PREFIX, e2e.corpus().values())
        capabilities = binary_capabilities()
        for name, header in e2e.HEADERS.items():
            for operation in ("compress", "decompress", "pool"):
                self.assertIn(f"{operation}:{name}", capabilities)
            self.assertIsNotNone(e2e.check_prefix(name, e2e.PREFIX, header + e2e.PREFIX))
            self.assertIsNone(e2e.check_prefix(name, e2e.PREFIX, header + b"body"))
        self.assertIsNone(e2e.check_prefix("zstd", e2e.PREFIX, e2e.PREFIX))


class RunScenarioTest(unittest.TestCase):
    def test_python_compresses_for_a_decompress_only_tool(self) -> None:
        fake = FakeRun()
        scenario = e2e.Scenario("s", "xz", "python", "peer")
        self.assertIsNone(e2e.run_scenario(fake, scenario, b"data"))
        self.assertEqual(fake.calls, [(e2e.peer_image("busybox"), "xzcat")])

    def test_titanium_press_side_uses_its_image(self) -> None:
        fake = FakeRun()
        scenario = e2e.Scenario("s", "gzip", "titanium-press", "peer")
        self.assertIsNone(e2e.run_scenario(fake, scenario, b"data"))
        self.assertEqual(fake.calls, [
            (e2e.titanium_press_image("amd64"), "compress", "gzip"),
            (e2e.peer_image("busybox"), "gzip", "-d", "-c"),
        ])

    def test_failures(self) -> None:
        scenario = e2e.Scenario("s", "xz", "python", "titanium-press")
        failure = e2e.run_scenario(FakeRun(), scenario, b"data")
        self.assertIn("different bytes", failure or "")
        failure = e2e.run_scenario(FakeRun(broken="decompress"), scenario, b"data")
        self.assertEqual(failure, "titanium-press decompress exited with 1: broken")
        scenario = e2e.Scenario("s", "xz", "peer", "python")
        self.assertRaises(AssertionError, e2e.run_scenario, FakeRun(), scenario, b"")
        scenario = e2e.Scenario("s", "gzip", "peer", "python")
        failure = e2e.run_scenario(FakeRun(), scenario, b"data")
        self.assertIn("python decompress exited with 1", failure or "")

    def test_python_codecs_round_trip(self) -> None:
        for name, codec in e2e.PYTHON.items():
            with self.subTest(format=name):
                data = e2e.corpus()["text"]
                self.assertEqual(codec.decompress(codec.compress(data)), data)


class FakePools(e2e.Run):
    """Runs Python in place of every container, the pools included."""

    def __init__(self) -> None:
        super().__init__("amd64", "busybox")
        self.commands: list[tuple[str, ...]] = []
        # Changes the replies of the pools.
        self.change = lambda replies: replies
        self.status = 0

    def tool(self, image: str, command: tuple[str, ...], data: bytes) -> e2e.Result:
        self.commands.append(command)
        if command[0] != "pool":
            operation = "decompress" if "-d" in command else "compress"
            return self.operate("python", operation, command[0], data)
        queries = []
        while data:
            header, _, data = data.partition(b"\n")
            operation, format, priority, length = header.decode().split(" ")
            queries.append(e2e.Query(
                "", operation, format, int(priority), data[:int(length)], None
            ))
            data = data[int(length):]
        replies = []
        for number in e2e.expected_order(queries, command[2]):
            query = queries[number]
            result = self.operate("python", query.operation, query.format, query.data)
            if result.status == 0:
                replies.append(e2e.Reply(number, "ok", result.output))
            else:
                replies.append(e2e.Reply(number, "error", b"truncated"))
        output = b"".join(
            f"{reply.number} {reply.status} {len(reply.data)}\n".encode() + reply.data
            for reply in self.change(replies)
        )
        return e2e.Result(self.status, output, "")


class PoolTest(unittest.TestCase):
    ONE = e2e.PoolScenario("high", "descending", 1)
    FOUR = e2e.PoolScenario("low", "ascending", 4)

    def setUp(self) -> None:
        self.fake = FakePools()
        self.queries, broken = e2e.pool_queries(self.fake, ["gzip"], e2e.corpus())
        self.assertEqual(broken, [])

    def failures(self, scenario: e2e.PoolScenario, change=None) -> list[str]:
        if change is not None:
            self.fake.change = change
        return e2e.run_pool_scenario(self.fake, scenario, self.queries, {})

    def test_scenarios_cover_every_combination(self) -> None:
        commands = {scenario.command for scenario in e2e.POOL_SCENARIOS}
        self.assertEqual(len(commands), 8)
        self.assertEqual(len({scenario.name for scenario in e2e.POOL_SCENARIOS}), 8)

    def test_the_batch_covers_the_corpus_and_the_priorities(self) -> None:
        inputs = e2e.corpus()
        for operation in ("compress", "decompress"):
            plain = [
                query.plain for query in self.queries
                if query.operation == operation and query.plain is not None
            ]
            self.assertEqual(plain, list(inputs.values()))
        self.assertEqual(sum(query.plain is None for query in self.queries), 1)
        self.assertEqual({query.priority for query in self.queries}, set(e2e.PRIORITIES))
        orders = [e2e.expected_order(self.queries, o) for o in ("descending", "ascending")]
        arrival = list(range(len(self.queries)))
        # Neither the order of arrival nor each other's reverse, which would
        # hide what equal priorities do.
        for order in orders:
            self.assertNotIn(order, (arrival, arrival[::-1]))
        self.assertNotEqual(orders[0], orders[1][::-1])

    def test_order(self) -> None:
        queries = [
            e2e.Query("", "compress", "gzip", priority, b"", b"") for priority in (1, 2, -1, 2, 1)
        ]
        self.assertEqual(e2e.expected_order(queries, "descending"), [1, 3, 0, 4, 2])
        self.assertEqual(e2e.expected_order(queries, "ascending"), [2, 0, 4, 1, 3])

    def test_right_replies_pass(self) -> None:
        for scenario in e2e.POOL_SCENARIOS:
            with self.subTest(scenario=scenario.name):
                self.assertEqual(self.failures(scenario), [])

    def test_a_wrong_order_fails_with_one_at_a_time(self) -> None:
        self.assertIn("started in the order", self.failures(self.ONE, lambda r: r[::-1])[0])
        self.assertEqual(self.failures(self.FOUR), [])

    def test_wrong_replies_fail(self) -> None:
        def replace(name: str, status: str, data: bytes):
            number = [query.name for query in self.queries].index(name)
            return lambda replies: [
                e2e.Reply(number, status, data) if reply.number == number else reply
                for reply in replies
            ]

        truncated = "decompress gzip truncated"
        for change, expected in [
            (replace("compress gzip text", "ok", b"x"), "peer decompress exited with 1"),
            (replace("compress gzip text", "ok", e2e.PYTHON["gzip"].compress(b"x")), "different"),
            (replace("decompress gzip text", "ok", b"x"), "different bytes"),
            (replace("decompress gzip text", "error", b"message"), "gzip text: message"),
            (replace(truncated, "ok", b""), "a truncated stream gave ok"),
            (replace(truncated, "error", b"other"), "a truncated stream gave error"),
            (lambda replies: replies[1:], "gave the replies"),
            (lambda replies: [replies[0], *replies], "gave the replies"),
        ]:
            with self.subTest(expected=expected):
                failures = self.failures(self.FOUR, change)
                self.assertEqual(len(failures), 1)
                self.assertIn(expected, failures[0])

    def test_a_failed_command_fails(self) -> None:
        self.fake.status = 1
        self.assertEqual(self.failures(self.FOUR), ["exited with 1: "])

    def test_malformed_replies(self) -> None:
        self.assertEqual(e2e.parse_replies(b"1 ok 2\n\n\n0 error 0\n"), [
            e2e.Reply(1, "ok", b"\n\n"), e2e.Reply(0, "error", b""),
        ])
        for bad in (b"0 ok 2\nx", b"0 ok 0", b"0 ok\n", b"0 no 0\n", b"x ok 0\n", b"0 ok -1\n",
                    b"\xff ok 0\n", b"\n"):
            with self.subTest(bad=bad):
                self.assertRaises(ValueError, e2e.parse_replies, bad)

    def test_each_stream_is_decompressed_once(self) -> None:
        self.fake.commands.clear()
        with contextlib.redirect_stdout(io.StringIO()) as output:
            self.assertEqual(e2e.run_pools(self.fake, {"pool:gzip"}, e2e.corpus()), 0)
        kinds = [command[0] if command[0] == "pool" else "-d" in command
                 for command in self.fake.commands]
        self.assertEqual((kinds.count("pool"), kinds.count(True), kinds.count(False)),
                         (len(e2e.POOL_SCENARIOS), len(e2e.corpus()), len(e2e.corpus())))
        lines = output.getvalue().splitlines()
        self.assertEqual(sum(line.startswith("PASS") for line in lines), 8)
        self.assertEqual(sum(line.startswith("PENDING") for line in lines), 2)

    def test_failed_scenarios_are_counted(self) -> None:
        self.fake.change = lambda replies: replies[::-1]
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(e2e.run_pools(self.fake, {"pool:gzip"}, e2e.corpus()), 4)
            self.assertEqual(e2e.run_pools(self.fake, set(), e2e.corpus()), 0)


if __name__ == "__main__":
    unittest.main()
