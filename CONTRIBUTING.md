# Contributing to titanium-press

titanium-press is a Rust compression library project in initial development. Its
API may change between minor versions before 1.0.0, and only the latest release
is supported ([support policy](SECURITY.md#scope-and-support)). This document
is the source of truth for contributor workflow; [AGENTS.md](AGENTS.md)
provides agent orientation and [Architecture](docs/Architecture.md) the design.

## Repository layout

Root documents describe the project and its policies. Rust crates live in
`crates/`, technical documentation in `docs/`, CI and release helpers in
`scripts/`, portable repository checks in `tests/scripts/`, the Docker
end-to-end harness in `tests/e2e/`, the cargo-fuzz project in `fuzz/`
(outside the workspace), agent skills in `.agents/`, and GitHub automation
in `.github/`. Do not create empty runtime directories or modules to imply an
architecture:
[Architecture](docs/Architecture.md) records the intended structure until
code lands.

Use repository-relative paths in documentation and contribution
descriptions. State explicitly when a command must run outside the
repository root.

## Contribution workflow

1. Identify the affected behavior and applicable policies before editing.
2. Make the smallest coherent change. Discuss architecture separately from
   this repository's initial maintenance setup.
3. Add regression coverage for changed behavior, especially security-sensitive
   checks. Do not remove or suppress tests merely to make CI pass.
4. Update documentation for behavior, compatibility, tooling, and workflow
   changes.
5. Run applicable checks and report failures, omissions, and environmental
   limits.
6. Clean up generated files and resources; review the complete diff before
   landing.

Contributors normally use a branch and pull request. Deliver a larger change
as a chain of small pull requests, each based on the previous one (stacked
pull requests), so that each step can be reviewed on its own. Maintainers may
land explicitly authorized work directly on `main`; the same signing,
attribution, review, and validation rules apply. No automatic merge or
publication is implied.

## Local checks

Run from the repository root with Python 3.11 or newer, Git, and
[actionlint](https://github.com/rhysd/actionlint) 1.7.12 installed:

```sh
python3 -B -m unittest discover -s tests/scripts -p 'test_*.py'
python3 -B tests/scripts/check_markdown_links.py --repo-root .
python3 -B tests/scripts/check_line_width.py --repo-root .
python3 -B tests/scripts/check_rust_line_count.py --repo-root .
python3 -B tests/scripts/check_unsafe_scope.py --repo-root .
python3 -B scripts/ci/check_msrv.py --repo-root .
python3 -B scripts/release/release_contract.py check-dev "$(git rev-parse HEAD)"
actionlint -shellcheck= -pyflakes=
git diff --check
git diff --cached --check
git show --format= --check HEAD
```

The Markdown check examines Git-tracked files, including newly staged files.
Stage intended additions before checking their links. The checker covers
inline and explicit reference links, images, relative targets, and Markdown
anchors; it is not a complete CommonMark parser. External HTTP(S) and mail
links are not fetched.

The line width check fails when a line of a Git-tracked Markdown file, or a
full-line `//`, `///` or `//!` comment of a Git-tracked `.rs` file, is wider
than 80 characters and could be wrapped. A longer line passes when it holds a
single word after its indentation and list marker, such as a long URL or
intra-doc link. YAML front matter, fenced code blocks (also in doc comments),
table rows, headings and link reference definitions are not checked. Rust
code and trailing comments stay with rustfmt.

The line count check fails when a Git-tracked `.rs` file has more than 1000
lines. It counts every line, including comments, blank lines, tests and
generated tables, and has no exceptions: split a file that would grow past
the limit. CI enforces the limit in the `Rust file line limit` job of the
repository checks workflow.

The MSRV check fails when `rust-version` in `Cargo.toml` and the toolchain
pinned in `rust-toolchain.toml` differ, or when a crate does not inherit
`rust-version` from the workspace. The development version check fails when
the workspace version is not `0.0.0-dev` or anything is published from the
development tree ([releases](docs/Maintenance.md#releases)). CI runs the same
checks in the [repository checks](.github/workflows/check.yml) workflow
(whitespace with `git show --check` on the checked-out commit) and pins the
downloaded actionlint archive by SHA-256. Optional shellcheck and pyflakes
integrations are disabled so the documented actionlint result does not depend
on host-installed analyzers.

These checks validate repository maintenance files, not codec correctness.

Rust checks (the toolchain is pinned to the MSRV by `rust-toolchain.toml`):

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo test -p titanium-press --no-default-features --locked
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --all-features --no-deps --locked
```

The [Rust workflow](.github/workflows/rust.yml) runs these checks and an MSRV
job that installs exactly the `rust-version` of `Cargo.toml`, independently of
`rust-toolchain.toml`. Its unit test matrix covers the MSRV and stable on
Linux x86-64, Linux aarch64, Linux riscv64, macOS 27 arm64, Windows x86-64 and
Windows 11 arm64, and beta and nightly on Linux x86-64 (nightly failures do
not fail the run). A `no_std` job tests `titanium-press` without its default
features, builds it for targets that have no `std`, and lints each feature
alone. The workflow also stages the released crates as a release would and
packages them (`release_contract.py package-check`), and runs `cargo deny`
(advisories, licences, bans, sources) with a checksum-pinned binary.

The fuzz harnesses in `fuzz/` (a cargo-fuzz project outside the workspace,
with its own lockfile) are checked with the pinned toolchain, and the fuzz
target list with the planner; both run in CI:

```sh
cargo fmt --manifest-path fuzz/Cargo.toml --check
cargo clippy --manifest-path fuzz/Cargo.toml --all-targets --locked -- -D warnings
cargo test --manifest-path fuzz/Cargo.toml --locked
python3 -B scripts/fuzz/plan.py check
```

Fuzzing itself needs a nightly toolchain and `cargo-fuzz`, pinned in the
[Fuzz workflow](.github/workflows/fuzz.yml), which fuzzes the targets whose
sources changed on pull requests and every target weekly. Changes to
format detection, decoders or encoders should fuzz the affected targets
locally for a few minutes, and new modules should add or extend a target;
see [Fuzz targets](fuzz/README.md):

```sh
FUZZ_TOOLCHAIN=nightly-2026-11-30 scripts/fuzz/run-targets.sh 120 format_detect
```

A fuzz crash is a potential vulnerability: handle it under
[SECURITY.md](SECURITY.md) and keep its input and log out of public issues,
pull requests and commits.

The Docker end-to-end matrix compresses and decompresses a generated corpus
with titanium-press and with the reference tools of each format (GNU gzip, pigz,
Zstandard, XZ Utils, bzip2, Brotli, LZ4) and BusyBox, each in its own
container, on Linux x86-64, Linux aarch64 and Linux riscv64 runners only; it
does not run on Windows or macOS.
Its titanium-press scenarios run for the operations titanium-press implements
and are pending for the others. It needs a Linux host with Docker and the
musl target of the host; see [Docker end-to-end tests](tests/e2e/README.md):

```sh
python3 -B -m unittest discover -s tests/e2e -p 'test_*.py'
python3 -B tests/e2e/e2e.py run --arch amd64 --suite reference
```

Releases are staged from version tags and published to crates.io with
Trusted Publishing after the GitHub release is published; see
[releases](docs/Maintenance.md#releases).

## Commit messages and signatures

All contribution commits must be cryptographically signed. Use Conventional
Commits with an imperative summary:

```text
<type>(<scope>): <subject>
```

Types: `feat`, `fix`, `chore`, `docs`, `ci`, `refactor`, `security`,
`tests`, or `perf`. Choose a responsibility-based scope. Put literal
identifiers, paths, and commands in inline code spans when used in prose.
Keep messages portable, sanitized, and understandable without
session-specific artifacts.

```sh
git commit -S
git verify-commit HEAD
```

Verify hosted signatures after pushing. Release tags must also be signed and
verified; see the [release steps](docs/Maintenance.md#release-steps).

## Portable public references

Keep public contribution records, including commits, issues, pull requests,
comments, and reviews, portable and repository-relevant. Do not reference
session-specific command aliases, absolute host paths, local-only environment
data or artifacts, or private evidence links. Describe the reproducible result
and any validation limits instead of inaccessible execution details.

When supporting context is useful, prefer stable sources that readers can
access publicly: tracked repository files, public GitHub projects, issues,
pull requests, and commits, published security advisories, and official
documentation. If no suitable public source exists, explain the necessary
context inline without citing inaccessible local or private material.
Sanitize all references and descriptions; never expose secrets, personal
data, or undisclosed vulnerability details. Follow [SECURITY.md](SECURITY.md)
for private vulnerability reporting and coordinated disclosure.

## LLM assistance notices

If any LLM agent participated in preparing or reviewing a contribution,
disclose that assistance on each affected commit, issue, comment, pull
request, review, or other account-authored contribution. Review by a person
does not remove the notice requirement. Identify the actual agent; never
attribute another tool's work to a different agent.

For every Codex-assisted commit, append this trailer after a blank line:

```text
Assisted-by: Codex <codex@openai.com>
```

For other agents, use an `Assisted-by` trailer identifying the agent, without
inventing an email identity (for example `Assisted-by: Claude Code`). For
comments, PR descriptions, and other prose, include an equivalent visible
notice. Keep the notice when editing an existing contribution.

## Security requirements

Follow [SECURITY.md](SECURITY.md) for undisclosed findings. Do not expose an
unpatched vulnerability through public issues, PRs, logs, or commit
descriptions.

Treat compressed input (headers, block structure, Huffman and entropy
tables, back-references, dictionaries, checksums and declared sizes) and
caller-controlled configuration as untrusted. For relevant changes, describe
the trust boundary, attacker-controlled inputs, failure behavior,
compatibility effects, and remaining risks. Bound the memory, output and work
a stream can cause (decompression bombs, oversized windows), and never let a
malformed stream read or write out of bounds. Never weaken
a security default without explicit review, tests, and documentation.

Do not add externally reachable panics or silently ignore security-sensitive
errors. Split Rust modules by responsibility, keep format logic separate
from I/O effects, and review files above 750 lines as an advisory signal. No
`.rs` file may exceed 1000 lines; the [local checks](#local-checks) enforce
that hard limit. Do not introduce allocation, dispatch, or synchronization
solely to split a hot path.

First-party Rust denies unsafe code by default (`unsafe_code = "deny"` in the
workspace lints). Any unsafe or FFI boundary needs a documented narrow
exception, safety invariants, a named non-author reviewer, and relevant Miri,
sanitizer, or fuzz evidence with applicability limits. The one exception so
far, the architecture kernels of `titanium-press`, is described in
[Architecture](docs/Architecture.md#unsafe-code).

Review direct and transitive dependencies, features, sources, build scripts,
licenses, maintenance, and unsafe code; record the review in
[maintenance](docs/Maintenance.md#dependencies). Security-critical additions
and exceptions need a named owner and tracking issue. Exceptions must be
exact, justified, and time-bounded. Never invent cargo-vet audits or use
wildcard exemptions.

## Independent review

Before landing substantive behavior or safety changes to decoders, encoders,
format detection, checksums, streaming state, resource limits, unsafe/FFI
boundaries, or the release automation, obtain review by a capable, named
non-author person or separate agent. This applies to behavior-changing
mechanical edits too; ordinary prose, comments, and formatting do not trigger
this gate.

The reviewer must inspect the actual diff and materially affected surrounding
code against the intended contract and safety invariants. A separate agent
using the same model is acceptable; changing providers alone establishes
neither independence nor correctness. Record reviewer identity, the reviewed
commit or reproducible diff, findings, verification, and remaining limits in
the task report. Keep public contribution messages portable and sanitized.

Resolve blocking findings and obtain review of material follow-up changes
before landing. If an eligible reviewer is unavailable, continue useful local
preparation and testing, report the gap, and leave affected changes unlanded.
Self-review does not satisfy the gate.

For delegated work, use the
[subagent delegation skill](.agents/skills/subagent-delegation/SKILL.md).
It defines bounded ownership, evidence reports, model selection, and
escalation; it does not waive contribution, review, signing, or disclosure
requirements.

## Tests and temporary resources

Generate test corpora, configurations, and logs per run in temporary
directories. Clean them up on failure where practical. Do not
commit real secrets, generated private keys, build artifacts, or security
scan evidence.

Docker checks must be reproducible locally and in CI. Rootful and rootless
Docker may be used where available; do not assume that both exist. Account
for remote-daemon mount paths, use run-specific names or labels, and clean up
only resources created by the run. Never use broad prune commands.

## Pull request checklist

- Explain the behavior change, affected area, and compatibility implications.
- Use signed Conventional Commits and disclose every LLM-assisted
  contribution.
- Include relevant tests, documentation, and exact validation results or
  limits.
- Describe security boundaries and independent review for high-risk changes.
- Review dependency, unsafe-code, MSRV, and release requirements when
  applicable.
- Remove temporary artifacts and confirm resource cleanup.

Public contributions are made under the repository's
[Apache-2.0 license](LICENSE).
