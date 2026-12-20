"""Regression coverage for the unsafe scope check."""

import importlib.util
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SPEC = importlib.util.spec_from_file_location(
    "check_unsafe_scope", Path(__file__).with_name("check_unsafe_scope.py")
)
CHECKER = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = CHECKER
SPEC.loader.exec_module(CHECKER)

ALLOW = "#![allow(unsafe_code)]\n"


class UnsafeScopeTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)

    def write(self, name, text, *, track=True):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        if track:
            subprocess.run(
                ["git", "-C", str(self.root), "add", "--", name], check=True
            )
        return path

    def messages(self):
        diagnostics, _, _ = CHECKER.scan_repository(self.root)
        return [f"{item.path}:{item.line}" for item in diagnostics]

    def test_backend_modules_may_allow_unsafe_code(self):
        self.write("crates/titanium-press/src/checksum/crc32/x86_64.rs", ALLOW)
        self.write("crates/titanium-press/src/aarch64.rs", "//! x\n" + ALLOW)
        self.assertEqual(([], 2, 2), CHECKER.scan_repository(self.root))

    def test_other_files_may_not(self):
        self.write("crates/titanium-press/src/lib.rs", ALLOW)
        self.write("crates/titanium-press/src/x86.rs", ALLOW)
        self.write("crates/titanium-press-e2e/src/x86_64.rs", ALLOW)
        self.write("crates/titanium-press/tests/x86_64.rs", ALLOW)
        self.assertEqual(
            [
                "crates/titanium-press-e2e/src/x86_64.rs:1",
                "crates/titanium-press/src/lib.rs:1",
                "crates/titanium-press/src/x86.rs:1",
                "crates/titanium-press/tests/x86_64.rs:1",
            ],
            self.messages(),
        )

    def test_backends_may_only_use_the_inner_allow(self):
        self.write(
            "crates/titanium-press/src/x86_64.rs",
            "#[allow(unsafe_code)]\nfn f() {}\n"
            "#![expect(unsafe_code)]\n#![warn(dead_code, unsafe_code)]\n",
        )
        self.assertEqual(
            [
                "crates/titanium-press/src/x86_64.rs:1",
                "crates/titanium-press/src/x86_64.rs:3",
                "crates/titanium-press/src/x86_64.rs:4",
            ],
            self.messages(),
        )

    def test_untracked_and_out_of_scope_files_are_ignored(self):
        self.write("crates/titanium-press/src/lib.rs", ALLOW, track=False)
        self.write("bench/src/main.rs", ALLOW)
        self.write("fuzz/fuzz_targets/x.rs", ALLOW)
        self.write("crates/titanium-press/src/forbid.rs", "#![forbid(unsafe_code)]\n")
        self.assertEqual(([], 1, 0), CHECKER.scan_repository(self.root))


if __name__ == "__main__":
    unittest.main()
