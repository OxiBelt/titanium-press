#!/usr/bin/env python3
"""Check the development version and stage the crates of an exact release tag.

The development tree always carries version `0.0.0-dev` and publishes
nothing. A release is staged from its tag in a disposable detached worktree:
the tag version replaces `0.0.0-dev` in the workspace, its exact pins and the
lockfile, and the released crates (`RELEASE_CRATES`) get
`publish = ["crates-io"]`. The staged crates are packaged and their archive
digests recorded, so that the publishing job and a manual bootstrap upload
can prove they upload exactly what the preflight tested
(docs/Maintenance.md#releases).

Commands:

    release_contract.py check-dev REVISION [--base BASE]
    release_contract.py package-check --stage-dir DIR --target-dir DIR
    release_contract.py stage VERSION REVISION --stage-dir DIR --target-dir DIR \
        --body-output FILE --digest-output FILE [--no-test] [--local]
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tarfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
REPOSITORY = "OxiBelt/titanium-press"
ORIGINS = {
    "https://github.com/OxiBelt/titanium-press",
    "https://github.com/OxiBelt/titanium-press.git",
    "git@github.com:OxiBelt/titanium-press.git",
}
DEV = "0.0.0-dev"
# The released crates, in publication (dependency) order.
RELEASE_CRATES = ("titanium-press",)
REGISTRY = ["crates-io"]
STABLE = re.compile(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\Z")
BETA = re.compile(
    r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)-beta\.[1-9][0-9]*\Z"
)
MAX_CRATE_BYTES = 10_000_000
# A full object name: the repository uses SHA-256 object names (64 hex
# digits); SHA-1 names (40) are accepted as well.
OBJECT_NAME = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")
# The version `package-check` stages; never tagged.
PACKAGE_CHECK_VERSION = "0.0.0"


def check_version(version: str) -> bool:
    """Return whether `version` is a prerelease; raise if it is not a release."""
    if STABLE.fullmatch(version):
        return False
    if BETA.fullmatch(version):
        return True
    raise ValueError(f"unsupported release version: {version!r} (X.Y.Z or X.Y.Z-beta.N)")


def release_section(version: str, changelog: str) -> tuple[str, bool]:
    """Return the CHANGELOG.md section of `version` and whether it is a beta."""
    prerelease = check_version(version)
    expected = f"## {version}"
    lines = changelog.replace("\r\n", "\n").splitlines()
    matches = [index for index, line in enumerate(lines) if line == expected]
    if len(matches) != 1:
        raise ValueError(f"CHANGELOG.md must contain exactly one {expected!r} heading")
    start = matches[0] + 1
    end = next((i for i in range(start, len(lines)) if lines[i].startswith("## ")), len(lines))
    body = "\n".join(lines[start:end]).strip("\n")
    if not body.strip():
        raise ValueError(f"changelog section {expected!r} is empty")
    if len(body.encode("utf-8")) >= 32 * 1024:
        raise ValueError("changelog section exceeds the 32 KiB release-notes limit")
    return body + "\n", prerelease


def git(*args: str, root: Path | None = None) -> str:
    return subprocess.check_output(["git", *args], cwd=root or ROOT, text=True).strip()


def members(workspace: dict) -> dict[str, str]:
    """Map each workspace member's manifest path to its directory."""
    return {f"{member}/Cargo.toml": member for member in workspace["workspace"]["members"]}


def metadata_paths(read) -> list[str]:
    workspace = tomllib.loads(read("Cargo.toml"))
    return ["Cargo.toml", "Cargo.lock", *members(workspace)]


def check_metadata(read, version: str, staged: bool) -> None:
    """Check the versions and publication settings of a tree.

    `read(path)` returns a file of the tree. In the development tree
    (`staged` false) nothing is published and every version is `0.0.0-dev`;
    in a staged tree the released crates are published to crates.io only.
    """
    try:
        workspace = tomllib.loads(read("Cargo.toml"))
        package = workspace["workspace"]["package"]
        if package.get("version") != version:
            raise ValueError(f"Cargo.toml: expected workspace version {version}")
        if package.get("publish") is not False:
            raise ValueError("Cargo.toml: expected `publish = false` in [workspace.package]")
        for name, dependency in workspace["workspace"].get("dependencies", {}).items():
            if isinstance(dependency, dict) and "path" in dependency:
                if dependency.get("version") != f"={version}":
                    raise ValueError(f"Cargo.toml: expected {name} pinned to ={version}")

        names = set()
        for path in members(workspace):
            manifest = tomllib.loads(read(path))["package"]
            name = manifest["name"]
            names.add(name)
            if manifest.get("version") != {"workspace": True}:
                raise ValueError(f"{path}: expected `version.workspace = true`")
            publish = manifest.get("publish", True)
            if staged and name in RELEASE_CRATES:
                expected = REGISTRY
            elif name in RELEASE_CRATES:
                expected = {"workspace": True}
            else:
                expected = None
            if expected is None:
                if publish not in (False, {"workspace": True}):
                    raise ValueError(f"{path}: an unreleased crate must not be published")
            elif publish != expected:
                raise ValueError(f"{path}: expected publish = {expected!r}")
        missing = set(RELEASE_CRATES) - names
        if missing:
            raise ValueError(f"released crates are not workspace members: {sorted(missing)}")

        local = [
            item for item in tomllib.loads(read("Cargo.lock")).get("package", [])
            if "source" not in item
        ]
        if {item["name"] for item in local} != names or len(local) != len(names):
            raise ValueError("Cargo.lock: local packages differ from the workspace members")
        for item in local:
            if item.get("version") != version:
                raise ValueError(f"Cargo.lock: expected {item['name']} {version}")
    except (KeyError, TypeError, tomllib.TOMLDecodeError) as error:
        raise ValueError(f"unexpected manifest layout: {error}") from error


def check_dev(revision: str, base: str | None = None) -> None:
    """Check that every commit in `base..revision` is a development tree."""
    if not OBJECT_NAME.fullmatch(revision):
        raise ValueError("development check requires a full commit SHA")
    commits = [git("rev-parse", f"{revision}^{{commit}}")]
    if base is not None:
        if not OBJECT_NAME.fullmatch(base):
            raise ValueError("development check requires a full base commit SHA")
        subprocess.run(["git", "merge-base", "--is-ancestor", base, revision], cwd=ROOT, check=True)
        commits.extend(sha for sha in git("rev-list", f"{base}..{revision}").splitlines()
                       if sha != commits[0])
    for commit in commits:
        try:
            check_metadata(lambda path: git("show", f"{commit}:{path}"), DEV, staged=False)
        except (ValueError, subprocess.CalledProcessError) as error:
            raise ValueError(f"{commit}: {error}") from error


def validate(version: str, revision: str, *, local: bool = False) -> tuple[str, bool]:
    """Check the tag, its commit and its changelog; return the release notes."""
    check_version(version)
    if not OBJECT_NAME.fullmatch(revision):
        raise ValueError("release event must identify a full Git object SHA")
    tag = f"refs/tags/{version}"
    if local:
        if git("remote", "get-url", "origin") not in ORIGINS:
            raise ValueError("local staging requires the canonical origin")
    elif os.environ.get("GITHUB_REPOSITORY") != REPOSITORY or os.environ.get("GITHUB_REF") != tag:
        raise ValueError("release must run in the canonical repository from the exact tag ref")
    commit = git("rev-parse", f"{tag}^{{commit}}")
    if git("rev-parse", "HEAD") != commit or git("rev-parse", f"{revision}^{{commit}}") != commit:
        raise ValueError("tag commit, checkout, and release event revision differ")
    subprocess.run(["git", "merge-base", "--is-ancestor", commit, "refs/remotes/origin/main"],
                   cwd=ROOT, check=True)
    check_dev(commit)
    return release_section(version, git("show", f"{commit}:CHANGELOG.md"))


def replace_exact(text: str, pattern: str, replacement: str, count: int | None, what: str) -> str:
    new, found = re.subn(pattern, replacement, text, flags=re.M)
    if found == 0 or (count is not None and found != count):
        raise ValueError(f"cannot locate {what}")
    return new


def patch_metadata(stage: Path, version: str) -> None:
    """Turn the development tree in `stage` into the release of `version`."""
    manifest = stage / "Cargo.toml"
    text = manifest.read_text()
    text = replace_exact(text, r'^version = "0\.0\.0-dev"$', f'version = "{version}"', 1,
                         "the workspace development version")
    text = replace_exact(text, r'version = "=0\.0\.0-dev"', f'version = "={version}"', None,
                         "the exact pins of the workspace dependencies")
    manifest.write_text(text)

    workspace = tomllib.loads(text)
    for path in members(workspace):
        file = stage / path
        if tomllib.loads(file.read_text())["package"]["name"] in RELEASE_CRATES:
            file.write_text(replace_exact(
                file.read_text(), r"^publish\.workspace = true$", 'publish = ["crates-io"]', 1,
                f"{path}: publish.workspace = true",
            ))

    lock = stage / "Cargo.lock"
    sections = re.split(r"(?m)(?=^\[\[package\]\]$)", lock.read_text())
    for index, section in enumerate(sections):
        if section.startswith("[[package]]\n") and not re.search(r"(?m)^source = ", section):
            sections[index] = replace_exact(
                section, r'^version = "0\.0\.0-dev"$', f'version = "{version}"', 1,
                "a local package version in Cargo.lock",
            )
    lock.write_text("".join(sections))
    check_metadata(lambda path: (stage / path).read_text(), version, staged=True)


def check_stage(stage: Path) -> None:
    expected = set(metadata_paths(lambda path: (stage / path).read_text()))
    changed = set(git("diff", "--name-only", "--no-renames", "HEAD", "--", root=stage).splitlines())
    if (not changed <= expected
            or git("diff", "--cached", "--name-only", root=stage)
            or git("ls-files", "--others", "--exclude-standard", root=stage)):
        raise ValueError("unexpected changes in the release worktree")


def crate_dirs(stage: Path) -> dict[str, str]:
    workspace = tomllib.loads((stage / "Cargo.toml").read_text())
    result = {}
    for path, directory in members(workspace).items():
        name = tomllib.loads((stage / path).read_text())["package"]["name"]
        result[name] = directory
    return result


# Archive members that `cargo package` generates rather than copies.
GENERATED = {"Cargo.toml", "Cargo.toml.orig", "Cargo.lock", ".cargo_vcs_info.json"}


def verify_archive(archive: Path, stage: Path, name: str, directory: str, version: str) -> str:
    if archive.stat().st_size > MAX_CRATE_BYTES:
        raise ValueError(f"{archive.name} exceeds the crates.io size limit")
    with tarfile.open(archive, "r:gz") as package:
        def read(path: str) -> bytes:
            member = package.extractfile(f"{name}-{version}/{path}")
            if member is None:
                raise ValueError(f"{archive.name}: archive member is not a file: {path}")
            with member:
                return member.read()

        manifest = tomllib.loads(read("Cargo.toml").decode())["package"]
        if manifest.get("name") != name or manifest.get("version") != version:
            raise ValueError(f"{archive.name}: manifest does not identify the staged release")
        prefix = f"{name}-{version}/"
        paths = {member.name.removeprefix(prefix) for member in package.getmembers()}
        if ".cargo_vcs_info.json" in paths:
            vcs = json.loads(read(".cargo_vcs_info.json"))
            if (vcs.get("git") != {"sha1": git("rev-parse", "HEAD", root=stage), "dirty": True}
                    or vcs.get("path_in_vcs") != directory):
                raise ValueError(
                    f"{archive.name}: provenance does not identify the staged checkout"
                )
        elif git("rev-parse", "--show-object-format", root=stage) != "sha256":
            raise ValueError(f"{archive.name}: the archive has no .cargo_vcs_info.json")
        # Cargo records no provenance for a SHA-256 repository, which it
        # cannot open; then the sources must equal the staged checkout's.
        # Cargo writes the manifests and the lockfile itself.
        for path in sorted(paths - GENERATED):
            if read(path) != (stage / directory / path).read_bytes():
                raise ValueError(f"{archive.name}: {path} differs from the staged checkout")
    with archive.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def stage_release(stage: Path, target: Path, version: str, test: bool,
                  verify_build: bool | None = None) -> str:
    """Stage, package (and test) the release; return the digest list.

    `cargo package` builds each archive unless `verify_build` is false; by
    default it builds when `test` is set.
    """
    if (stage.exists() or stage.is_relative_to(ROOT)
            or target.is_relative_to(ROOT) or target.is_relative_to(stage)):
        raise ValueError("use a fresh stage and a target directory outside both checkouts")
    git("worktree", "add", "--detach", str(stage), "HEAD")
    patch_metadata(stage, version)
    check_stage(stage)
    command = ["cargo", "package", "--allow-dirty", "--locked", "--registry", "crates-io",
               "--target-dir", str(target)]
    for name in RELEASE_CRATES:
        command += ["--package", name]
    if not (test if verify_build is None else verify_build):
        command.append("--no-verify")
    subprocess.run(command, cwd=stage, check=True)
    if test:
        subprocess.run(["cargo", "test", "--workspace", "--all-features", "--locked",
                        "--target-dir", str(target)], cwd=stage, check=True)
    check_stage(stage)
    dirs = crate_dirs(stage)
    lines = []
    for name in RELEASE_CRATES:
        archive = target / "package" / f"{name}-{version}.crate"
        digest = verify_archive(archive, stage, name, dirs[name], version)
        lines.append(f"{name} {version} {digest}\n")
    return "".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    dev = commands.add_parser("check-dev", help="check that commits are development trees")
    dev.add_argument("revision")
    dev.add_argument("--base")
    package_parser = commands.add_parser(
        "package-check",
        help=f"stage HEAD as version {PACKAGE_CHECK_VERSION} and package it (no tag needed)",
    )
    package_parser.add_argument("--target-dir", type=Path, required=True)
    package_parser.add_argument("--stage-dir", type=Path, required=True)
    stage_parser = commands.add_parser("stage", help="stage and package a release tag")
    stage_parser.add_argument("version")
    stage_parser.add_argument("revision")
    stage_parser.add_argument("--body-output", type=Path, required=True)
    stage_parser.add_argument("--digest-output", type=Path, required=True)
    stage_parser.add_argument("--target-dir", type=Path, required=True)
    stage_parser.add_argument("--stage-dir", type=Path, required=True)
    stage_parser.add_argument("--no-test", action="store_true",
                              help="package without building and testing (publishing job)")
    stage_parser.add_argument("--local", action="store_true",
                              help="stage outside GitHub Actions from the canonical origin")
    args = parser.parse_args()
    try:
        if args.command == "check-dev":
            check_dev(args.revision, args.base)
            print(f"{args.revision}: development tree ({DEV}, nothing published)")
            return 0
        if args.command == "package-check":
            # Every change: the released crates must stage and package as a
            # release would, without a tag, a changelog section or tests.
            check_dev(git("rev-parse", "HEAD"))
            stage = args.stage_dir.resolve()
            try:
                print(stage_release(stage, args.target_dir.resolve(), PACKAGE_CHECK_VERSION,
                                    test=False, verify_build=True), end="")
            finally:
                if stage.exists():
                    git("worktree", "remove", "--force", str(stage))
            return 0
        body, _ = validate(args.version, args.revision, local=args.local)
        digests = stage_release(args.stage_dir.resolve(), args.target_dir.resolve(),
                                args.version, test=not args.no_test)
        args.body_output.write_text(body)
        args.digest_output.write_text(digests)
        print(digests, end="")
    except (OSError, ValueError, KeyError, tarfile.TarError,
            subprocess.CalledProcessError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
