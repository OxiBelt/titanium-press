"""Tests of the end-to-end harness that need neither Docker nor Rust.

Run with `python3 -B -m unittest discover -s tests/e2e -p 'test_*.py'`.
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import e2e  # noqa: E402


class MatrixTest(unittest.TestCase):
    def test_matrix_covers_every_arch_and_suite(self) -> None:
        include = e2e.matrix()["include"]
        pairs = {(job["arch"], job["suite"]) for job in include}
        self.assertEqual(len(pairs), len(include))
        self.assertEqual(pairs, {(a, s) for a in e2e.ARCHES for s in e2e.SUITES})
        for job in include:
            self.assertEqual(
                set(job), {"arch", "runner", "rust_target", "suite", "description"}
            )

    def test_matrix_command_prints_json(self) -> None:
        output = subprocess.run(
            [sys.executable, "-B", str(e2e.E2E_DIR / "e2e.py"), "matrix"],
            check=True, capture_output=True, text=True,
        ).stdout
        self.assertEqual(json.loads(output), e2e.matrix())

    def test_runners_are_known_to_actionlint(self) -> None:
        config = (e2e.ROOT / ".github" / "actionlint.yaml").read_text()
        for arch in e2e.ARCHES.values():
            if arch.runner.startswith("ubuntu-26.04"):
                self.assertIn(f"- {arch.runner}\n", config)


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
            {f"{op}:{f}" for op in ("compress", "decompress") for f in e2e.FORMATS},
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


if __name__ == "__main__":
    unittest.main()
