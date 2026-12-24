"""Regression tests for the fuzz matrix planner (scripts/fuzz/plan.py)."""

import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[2] / "scripts" / "fuzz"


def load(name):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


PLAN = load("plan")


def targets(changed):
    return {e["targets"] for e in PLAN.matrix("target", changed, None)["include"]}


class PlanTests(unittest.TestCase):
    def test_glob_double_star_spans_directories_single_star_does_not(self):
        self.assertTrue(PLAN.glob_match("crates/a/src/x/y.rs", "crates/a/src/**"))
        self.assertTrue(PLAN.glob_match("crates/a/src/parse_tests.rs", "crates/a/src/parse*.rs"))
        self.assertFalse(PLAN.glob_match("crates/a/src/x/y.rs", "crates/a/src/*.rs"))
        self.assertFalse(PLAN.glob_match("crates/ab/src/y.rs", "crates/a/**"))

    def test_repository_target_lists_agree(self):
        self.assertEqual(PLAN.check(), [])

    def test_full_matrix_has_one_entry_per_target(self):
        include = PLAN.matrix("target", None, None)["include"]
        self.assertEqual([e["name"] for e in include], list(PLAN.load_targets()))
        for entry in include:
            self.assertEqual(set(entry), {"name", "targets"})
            self.assertEqual(entry["name"], entry["targets"])

    def test_topic_matrix_groups_targets(self):
        include = PLAN.matrix("topic", None, None)["include"]
        names = [e["name"] for e in include]
        self.assertEqual(len(names), len(set(names)))
        grouped = sorted(t for e in include for t in e["targets"].split())
        self.assertEqual(grouped, sorted(PLAN.load_targets()))

    def test_changed_sources_select_their_targets(self):
        self.assertEqual(targets(["crates/titanium-press/src/format.rs"]), {"format_detect"})
        self.assertEqual(
            targets(["crates/titanium-press/src/deflate/inflate.rs"]),
            {
                "inflate",
                "zlib_decode",
                "gzip_decode",
                "deflate_roundtrip",
                "inflate_parallel",
                "brotli_decode",
                "brotli_parallel",
                "pool_contexts",
            },
        )
        self.assertEqual(
            targets(["crates/titanium-press/src/gzip/header.rs"]),
            {"gzip_decode", "deflate_roundtrip", "pool_contexts"},
        )

    def test_changed_harness_selects_its_targets(self):
        self.assertEqual(targets(["fuzz/src/format_detect.rs"]), {"format_detect"})
        self.assertEqual(targets(["fuzz/fuzz_targets/format_detect.rs"]), {"format_detect"})

    def test_crate_manifest_selects_that_crates_targets(self):
        self.assertEqual(targets(["crates/titanium-press/Cargo.toml"]), set(PLAN.load_targets()))
        self.assertEqual(targets(["crates/titanium-press-e2e/Cargo.toml"]), set())

    def test_shared_infrastructure_selects_everything(self):
        for path in (
            "fuzz/Cargo.lock",
            "fuzz/src/input.rs",
            "fuzz/src/new_helper.rs",
            ".github/workflows/fuzz.yml",
            "rust-toolchain.toml",
        ):
            include = PLAN.matrix("target", [path], None)["include"]
            self.assertEqual(len(include), len(PLAN.load_targets()), path)

    def test_unrelated_change_selects_nothing(self):
        self.assertEqual(PLAN.matrix("target", ["README.md"], None), {"include": []})
        self.assertEqual(PLAN.matrix("target", ["crates/titanium-press-e2e/src/main.rs"], None), {"include": []})
        self.assertEqual(json.dumps({"include": []}, separators=(",", ":")), '{"include":[]}')

    def test_target_filter(self):
        include = PLAN.matrix("target", None, {"format_detect"})["include"]
        self.assertEqual(include, [{"name": "format_detect", "targets": "format_detect"}])
        with self.assertRaises(SystemExit):
            PLAN.matrix("target", None, {"no_such_target"})


class CheckTests(unittest.TestCase):
    """plan.py check catches lists that drifted apart."""

    def check_with(self, toml_text):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "targets.toml"
            path.write_text(toml_text)
            original = PLAN.load_targets
            PLAN.load_targets = lambda path=path: original(path)
            try:
                return PLAN.check()
            finally:
                PLAN.load_targets = original

    def test_missing_and_extra_targets_are_reported(self):
        text = (PLAN.FUZZ / "targets.toml").read_text()
        text = text.replace("[targets.format_detect]", "[targets.format_renamed]")
        errors = self.check_with(text)
        self.assertTrue(any(e.startswith("format_renamed: in fuzz/targets.toml but not") for e in errors))
        self.assertTrue(any(e.startswith("format_detect: in fuzz/Cargo.toml") for e in errors))

    def test_patterns_that_match_nothing_are_reported(self):
        text = (PLAN.FUZZ / "targets.toml").read_text()
        text = text.replace('sources = ["crates/titanium-press/src/format.rs"]', 'sources = ["crates/gone/**"]')
        errors = self.check_with(text)
        self.assertIn("format_detect: pattern 'crates/gone/**' matches no file", errors)


if __name__ == "__main__":
    unittest.main()
