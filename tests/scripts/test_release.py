"""Tests of the release scripts that need neither the network nor a tag.

Run with `python3 -B -m unittest discover -s tests/scripts -p 'test_*.py'`.
"""

from __future__ import annotations

import importlib.util
import io
import os
import shutil
import tarfile
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]


def load(name: str):
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / "release" / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


contract = load("release_contract")
registry = load("release_registry")


def copy_metadata(destination: Path) -> None:
    """Copy the manifests and the lockfile of the repository."""
    for path in contract.metadata_paths(lambda p: (ROOT / p).read_text()):
        target = destination / path
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / path, target)


class ReleaseSectionTest(unittest.TestCase):
    def test_stable_section_and_crlf(self) -> None:
        body, prerelease = contract.release_section(
            "1.2.3", "## Unreleased\r\n\r\n## 1.2.3\r\n\r\n- Stable\r\n"
        )
        self.assertEqual(body, "- Stable\n")
        self.assertFalse(prerelease)

    def test_beta_section(self) -> None:
        body, prerelease = contract.release_section("1.2.3-beta.1", "## 1.2.3-beta.1\n\n- Beta\n")
        self.assertEqual(body, "- Beta\n")
        self.assertTrue(prerelease)

    def test_rejects_invalid_versions_and_sections(self) -> None:
        for version, changelog in (
            ("v1.2.3", "## v1.2.3\n- prefixed\n"),
            ("01.2.3", "## 01.2.3\n- invalid\n"),
            ("1.2.3", "## 1.2.3\n- one\n## 1.2.3\n- two\n"),
            ("1.2.3", "## 1.2.3\n\n## Unreleased\n"),
            ("1.2.3", "## Unreleased\n- nothing\n"),
        ):
            with self.subTest(version=version):
                with self.assertRaises(ValueError):
                    contract.release_section(version, changelog)

    def test_rejects_another_event_ref(self) -> None:
        with patch.dict(os.environ, {"GITHUB_REPOSITORY": "OxiBelt/titanium-press",
                                     "GITHUB_REF": "refs/heads/main"}):
            with self.assertRaisesRegex(ValueError, "exact tag ref"):
                contract.validate("1.2.3", "a" * 64)


class MetadataTest(unittest.TestCase):
    def test_repository_is_a_development_tree(self) -> None:
        contract.check_metadata(lambda path: (ROOT / path).read_text(), contract.DEV, staged=False)

    def test_patch_stages_the_release(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            stage = Path(directory)
            copy_metadata(stage)
            contract.patch_metadata(stage, "1.2.3")
            workspace = tomllib.loads((stage / "Cargo.toml").read_text())["workspace"]
            self.assertEqual(workspace["package"]["version"], "1.2.3")
            self.assertIs(workspace["package"]["publish"], False)
            for dependency in workspace["dependencies"].values():
                # Only the workspace crates are pinned to the release.
                if "path" in dependency:
                    self.assertEqual(dependency["version"], "=1.2.3")
                else:
                    self.assertNotIn("0.0.0-dev", dependency["version"])
            for path in contract.members(tomllib.loads((stage / "Cargo.toml").read_text())):
                package = tomllib.loads((stage / path).read_text())["package"]
                if package["name"] in contract.RELEASE_CRATES:
                    self.assertEqual(package["publish"], ["crates-io"])
                else:
                    self.assertNotEqual(package.get("publish"), ["crates-io"])
            with self.assertRaises(ValueError):
                contract.check_metadata(lambda p: (stage / p).read_text(), contract.DEV, False)

    def test_rejects_a_published_development_tree(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            tree = Path(directory)
            copy_metadata(tree)
            manifest = tree / "crates" / "titanium-press-e2e" / "Cargo.toml"
            manifest.write_text(
                manifest.read_text().replace("publish.workspace = true", "publish = true")
            )
            with self.assertRaisesRegex(ValueError, "unreleased crate"):
                contract.check_metadata(lambda p: (tree / p).read_text(), contract.DEV, False)

    def test_release_crates_are_in_dependency_order(self) -> None:
        position = {name: index for index, name in enumerate(contract.RELEASE_CRATES)}
        for name in contract.RELEASE_CRATES:
            manifest = tomllib.loads(
                (ROOT / "crates" / name / "Cargo.toml").read_text()
            )
            for dependency in manifest.get("dependencies", {}):
                if dependency in position:
                    self.assertLess(position[dependency], position[name])


class ArchiveTest(unittest.TestCase):
    """Without `.cargo_vcs_info.json` (SHA-256 repositories), the archive's
    sources must equal the staged checkout's."""

    def archive(self, directory: Path, files: dict[str, bytes]) -> Path:
        path = directory / "titanium-press-1.2.3.crate"
        with tarfile.open(path, "w:gz") as package:
            for name, data in files.items():
                member = tarfile.TarInfo(f"titanium-press-1.2.3/{name}")
                member.size = len(data)
                package.addfile(member, io.BytesIO(data))
        return path

    def verify(self, files: dict[str, bytes], object_format: str = "sha256") -> str:
        with tempfile.TemporaryDirectory() as directory:
            stage = Path(directory) / "stage"
            (stage / "crates" / "titanium-press" / "src").mkdir(parents=True)
            (stage / "crates" / "titanium-press" / "src" / "lib.rs").write_bytes(b"//! lib\n")
            archive = self.archive(Path(directory), files)
            with patch.object(contract, "git", return_value=object_format):
                return contract.verify_archive(
                    archive, stage, "titanium-press", "crates/titanium-press", "1.2.3"
                )

    def manifest(self) -> dict[str, bytes]:
        return {"Cargo.toml": b'[package]\nname = "titanium-press"\nversion = "1.2.3"\n',
                "Cargo.toml.orig": b"original"}

    def test_matching_sources_pass(self) -> None:
        digest = self.verify({**self.manifest(), "src/lib.rs": b"//! lib\n"})
        self.assertRegex(digest, r"^[0-9a-f]{64}$")

    def test_changed_source_fails(self) -> None:
        with self.assertRaisesRegex(ValueError, "differs from the staged checkout"):
            self.verify({**self.manifest(), "src/lib.rs": b"//! other\n"})

    def test_sha1_repository_needs_provenance(self) -> None:
        with self.assertRaisesRegex(ValueError, "no .cargo_vcs_info.json"):
            self.verify({**self.manifest(), "src/lib.rs": b"//! lib\n"}, "sha1")


class RegistryTest(unittest.TestCase):
    def test_index_paths(self) -> None:
        self.assertEqual(registry.index_url("titanium-press"), "https://index.crates.io/ti/ta/titanium-press")
        self.assertEqual(registry.index_url("Abc"), "https://index.crates.io/3/a/abc")
        self.assertEqual(registry.index_url("ab"), "https://index.crates.io/2/ab")
        self.assertEqual(registry.index_url("a"), "https://index.crates.io/1/a")

    def test_check_skips_identical_and_rejects_conflicts(self) -> None:
        digest = "a" * 64
        digests = [("titanium-press-core", "1.2.3", digest), ("titanium-press", "1.2.3", digest)]
        existing = {"name": "titanium-press-core", "vers": "1.2.3", "yanked": False, "cksum": digest}
        with patch.object(registry, "find", side_effect=[existing, None]):
            self.assertEqual(registry.check(digests), ["titanium-press"])
        for conflict in ({**existing, "cksum": "b" * 64}, {**existing, "yanked": True}):
            with patch.object(registry, "find", return_value=conflict):
                with self.assertRaises(RuntimeError):
                    registry.check(digests[:1])

    def test_digest_list(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "digests.txt"
            path.write_text(f"titanium-press 1.2.3 {'c' * 64}\n")
            self.assertEqual(registry.read_digests(path), [("titanium-press", "1.2.3", "c" * 64)])
            path.write_text("titanium-press 1.2.3 nothex\n")
            with self.assertRaises(RuntimeError):
                registry.read_digests(path)


if __name__ == "__main__":
    unittest.main()
