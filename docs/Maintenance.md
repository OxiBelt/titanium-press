# Maintenance

## Current baseline

titanium-press has a Cargo workspace (the crate applications depend on,
`titanium-press`, and the unpublished end-to-end peer `titanium-press-e2e`)
described in [Architecture](Architecture.md). Its releases are listed in the
[changelog](../CHANGELOG.md), which is part of each release's tag. The
[contributor guide](../CONTRIBUTING.md) owns workflow and commit rules; the
[security policy](../SECURITY.md) owns disclosure and support.

## Rust toolchain and MSRV

The MSRV is Rust 1.100.1. It appears in two places that must stay equal:
`rust-version` in the workspace `Cargo.toml` (inherited by every crate) and
`channel` in `rust-toolchain.toml`, which pins the toolchain of local builds
to the MSRV. Raising the MSRV is a deliberate change: update both in the same
commit and note it in the release notes.

`Cargo.lock` is committed and every check runs with `--locked`.

## CI and automation

The workflows are described in the
[contributor guide](../CONTRIBUTING.md#local-checks). Pin
third-party Actions to full commit SHAs with release comments, and
downloaded tools to explicit versions with SHA-256 checksums from the
official upstream release. Jobs get `contents: read` unless they need more,
and checkouts do not persist credentials.

Dependabot proposes weekly updates of the GitHub Actions and Cargo
dependencies (the workspace, the fuzz project and the benchmark harness) and
of the digest-pinned images of the
[end-to-end peers](../tests/e2e/README.md). Review the generated changes
before merging; there is no automatic merge.

The riscv64 jobs of the Rust and Docker E2E workflows run on the third-party
[RISE RISC-V Runners](../tests/e2e/README.md#matrix), whose GitHub App
registers self-hosted runners for the organization. They are for tests only:
no job there has secrets or builds a release. The release preflight needs
these jobs as well, so a release waits while the service is down.

The repository checks, Rust and Docker E2E workflows run on pushes to
`main` and tags, on pull requests, weekly and by hand. Other branches are
checked through their pull requests (GitHub runs none while a pull request
has a merge conflict), so a push to a pull request's branch starts one run
of each, not two. A newer push to a pull request cancels the runs of the
older one (a `concurrency` group per workflow and pull request); runs on
`main`, tags and schedules are never cancelled, and the release preflight
needs the `push` runs of the tagged `main` commit.
The fuzz workflow runs on pull requests, weekly and by hand, and cancels
the runs of an older push to a pull request the same way.

## Dependencies

`deny.toml` holds the policy that `cargo deny` applies to the dependencies
(advisories, licences, bans, sources). Review each new direct and transitive
dependency for its features, sources, build scripts, licences, maintenance
and `unsafe` code, and record the reason for it here.

`titanium-press` has no dependencies by default; the optional `tokio` feature
adds `tokio` for its I/O traits and its threads for blocking work.

The architecture kernels of `titanium-press` are the workspace's only
`unsafe` code ([Architecture](Architecture.md#unsafe-code)). The exception
is owned by the maintainer, tracked in
[issue 23](https://github.com/OxiBelt/titanium-press/issues/23), and due for
review by 2027-06-18 and whenever a kernel is added or its invariants
change.

| Manifest | Lockfile | Checked by |
|---|---|---|
| `Cargo.toml` (workspace) | `Cargo.lock` | Every Rust CI job with `--locked`; `cargo deny` |
| `fuzz/Cargo.toml` (cargo-fuzz project, outside the workspace) | `fuzz/Cargo.lock` | The fuzz harness job of the Rust workflow and the Fuzz workflow with `--locked`; `cargo deny` with the same `deny.toml` |
| `bench/Cargo.toml` (benchmark harness, outside the workspace) | `bench/Cargo.lock` | `cargo deny` with the same `deny.toml`; no CI job builds it |

| Dependency | Used by | Why | Review notes |
|---|---|---|---|
| `tokio` (`1.49`) | `titanium-press` with the `tokio` feature (off by default); its tests; `fuzz/`, `titanium-press-e2e` and the optional `bench/` dictionary suite, for the pools | The `AsyncRead`, `AsyncBufRead` and `AsyncWrite` traits that the I/O adapters implement; `spawn_blocking` and the `oneshot` channel for the pools | MIT, from crates.io, maintained by the Tokio project. The feature uses tokio without default features and enables `rt` and `sync`, which add code of tokio but no dependency. That leaves one transitive dependency, `pin-project-lite` (Apache-2.0 or MIT, no dependencies). Neither has a build script. Both contain `unsafe` code, of which the crate uses only safe APIs. The tests and `titanium-press-e2e` also enable `io-util`, which adds `bytes` (MIT), and `titanium-press-e2e` enables `rt-multi-thread`, which adds no dependency. |
| `libfuzzer-sys` (`0.4`) | `fuzz/` only | The libFuzzer runtime and `fuzz_target!` of the cargo-fuzz targets | Development tooling, never part of a titanium-press build. "(MIT OR Apache-2.0) AND NCSA": it bundles LLVM's libFuzzer (C++, NCSA licence), which `deny.toml` admits for the exact locked version only; the exception is due for review by 2027-06-11 and has to be revisited whenever the version changes. It builds the C++ sources with `cc` (with `jobserver`, `shlex`, `find-msvc-tools`) and depends on `arbitrary`; all MIT or Apache-2.0, from crates.io. |
| `flate2` (`1.1`), `miniz_oxide` (`0.9`), `libdeflater` (`1.27`), `lz4-sys` (`1.11`), `lz4_flex` (`0.14`) | `bench/` only | The DEFLATE and LZ4 implementations the benchmarks compare titanium-press with; `flate2` runs `zlib-rs` | Development tooling, never part of a titanium-press build. All from crates.io, and MIT, Apache-2.0 or a choice that includes them, except `zlib-rs` (Zlib), which `deny.toml` admits for the exact locked version only; the exception is due for review by 2027-06-21 and has to be revisited whenever the version changes. `libdeflate-sys` and `lz4-sys` build the C sources of libdeflate and liblz4 with `cc`. |

### Fuzzing

[`fuzz/`](../fuzz/README.md) holds cargo-fuzz targets for the format
detection and, as they land, the decoders and encoders of `titanium-press`.
CI builds the harnesses with the pinned stable toolchain and runs them over
generated seeds; the [Fuzz workflow](../.github/workflows/fuzz.yml) fuzzes
the targets as a matrix with a pinned nightly toolchain: for two minutes on
pull requests for the targets whose sources changed, and weekly for twenty
minutes per target on one x86-64 runner, keeping corpora in the Actions
cache. The nightly toolchain and `cargo-fuzz` versions are pinned in the
workflow and upgraded explicitly. A crash is handled as a
potential vulnerability under [SECURITY.md](../SECURITY.md): a failing CI
job prints only the target, the kind of finding and the input's hash,
uploads its findings only encrypted to the maintainers' recipient
certificate (`FUZZ_FINDINGS_RECIPIENT`, see
[fuzz/README.md](../fuzz/README.md#continuous-fuzzing)), and saves no corpus
to the Actions cache, which pull requests can read (the failing input may be
a corpus entry).

## Releases

The release process follows
[hypertxt](https://github.com/OxiBelt/hypertxt): the
development tree never carries a release version, the tag is staged and
tested in a disposable worktree, publishing the GitHub release is the
approval, and crates.io Trusted Publishing (OIDC) uploads without a stored
token.

### Development version

The workspace version on `main` is always `0.0.0-dev`, the exact pins between
the workspace crates are `=0.0.0-dev`, and nothing is published (`publish =
false` in `[workspace.package]`). The released crates are listed in publication
order in `RELEASE_CRATES` of `scripts/release/release_contract.py`:
`titanium-press` for now. `titanium-press-e2e` is not released. The
repository checks run `release_contract.py check-dev` on every change, and the
Rust workflow's package job runs `release_contract.py package-check`, which
stages HEAD as version `0.0.0` and packages and builds the released crates.

`release_contract.py stage` checks the tag (`X.Y.Z` or `X.Y.Z-beta.N`, no
`v`), that its commit is on `main` and is a development tree, and that
`CHANGELOG.md` has exactly one non-empty section for the version. In a
detached worktree it replaces `0.0.0-dev` with the version in the workspace,
the pins and `Cargo.lock`, sets `publish = ["crates-io"]` on the released
crates, packages them, runs the tests, and writes the SHA-256 digest of each
`.crate` archive. Packaging is reproducible, so every later step can prove
it uploads exactly those archives.

The repository uses SHA-256 Git object names. Cargo cannot open such a
repository, so the archives carry no `.cargo_vcs_info.json`; instead
`release_contract.py` checks that every file of each archive, except the
manifests and lockfile that Cargo generates, equals the staged checkout's.

### Workflows

| Workflow | Trigger | What it does |
|---|---|---|
| [`prepare-release-draft.yml`](../.github/workflows/prepare-release-draft.yml) | Push of a version tag | Preflight, then a draft GitHub release with the changelog section; the job summary lists the archive digests |
| [`publish-crates.yml`](../.github/workflows/publish-crates.yml) | Publication of that release | Preflight again, check the release, reproduce the digests before authenticating, upload the crates crates.io does not have yet, verify the index checksums |
| [`release-preflight.yml`](../.github/workflows/release-preflight.yml) | Called by both | Require successful `push` runs of the repository checks, Rust and Docker E2E workflows on the tagged `main` commit; stage, test and package |

The publishing job runs in the `crates-io` environment with
`id-token: write` and gets a short-lived token from
`rust-lang/crates-io-auth-action`, which revokes it when the job ends.
`scripts/release/release_registry.py` reads the official sparse index: a
version that already exists with the same checksum is skipped (re-runs, the
bootstrap below), and a yanked version or another checksum fails the job.

### Release steps

1. Prepare a pull request that turns `## Unreleased` into `## X.Y.Z` (or
   `## X.Y.Z-beta.N`) in `CHANGELOG.md`; the section is the release notes of
   every published crate. Keep `0.0.0-dev` everywhere. Check that the support
   policy in [SECURITY.md](../SECURITY.md) still holds.
2. Merge it and wait for successful `push` runs of the repository checks,
   Rust and Docker E2E workflows on its exact `main` commit. Push the
   unprefixed version tag on that commit.
3. Review the draft release and the digests in the job summary, then publish
   the draft to start the upload. Use **Re-run all jobs** for transient
   failures, so that the workflow rechecks everything on the original tag.

### Repository settings

- Environment `crates-io`: allow only tags matching `[0-9]*.[0-9]*.[0-9]*`.
  Publishing the GitHub release is the approval; add required reviewers if
  a second approval is wanted.
- Enable immutable releases (the publishing job requires them) and a tag
  ruleset that blocks updates and deletions of version tags, limited to the
  release managers.

### First release (bootstrap)

crates.io accepts Trusted Publishing only for crates that already exist, so
the first version of each released crate is uploaded once by hand, from the
same staged archives:

1. Push the tag and wait for the draft. In a clean Linux checkout of the
   exact tag, with the canonical `origin` and its current `origin/main`,
   stage locally (`version` is the tag):

   ```sh
   release_tmp="$(mktemp -d)"
   python3 -B scripts/release/release_contract.py stage "$version" \
     "$(git rev-parse HEAD)" --local \
     --stage-dir "$release_tmp/stage" --target-dir "$release_tmp/target" \
     --body-output "$release_tmp/notes.md" \
     --digest-output "$release_tmp/digests.txt"
   cat "$release_tmp/digests.txt"
   ```

2. Compare the digests with the draft workflow's job summary. With a
   short-lived crates.io API token limited to `publish-new`, upload each
   crate in the listed order from the staging directory:

   ```sh
   cd "$release_tmp/stage"
   for crate in titanium-press; do
     cargo publish --package "$crate" --allow-dirty --locked \
       --registry crates-io --no-verify --target-dir "$release_tmp/target"
   done
   ```

   Revoke the token and remove the worktree with
   `git worktree remove --force "$release_tmp/stage"`.
3. In each crate's Trusted Publishing settings on crates.io, add GitHub
   owner `OxiBelt`, repository `titanium-press`, workflow filename
   `publish-crates.yml` and environment `crates-io`, and enable Trusted
   Publishing Only.
4. Publish the GitHub draft. The workflow finds every crate on crates.io
   with the expected checksum and uploads nothing; the next release
   exercises the OIDC upload. See the
   [crates.io documentation](https://crates.io/docs/trusted-publishing).

A crate added to `RELEASE_CRATES` later repeats the
bootstrap for its first version.
