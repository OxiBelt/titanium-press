# Agent guidance

titanium-press is a Rust compression library project: DEFLATE with its zlib and
gzip containers, Zstandard, Brotli, xz, bzip2 and LZ4. Its architecture is
described in [Architecture](docs/Architecture.md) and its status in
[Roadmap](docs/Roadmap.md). The repository foundation, the `Format` type
(format names and magic-byte detection) and the DEFLATE, zlib, gzip,
Zstandard, Brotli, bzip2 and LZ4 decoders and encoders exist; the rest is not
implemented yet.

## Source of truth

[CONTRIBUTING.md](CONTRIBUTING.md) governs contribution workflow, validation,
security requirements, signed commits, and LLM assistance notices. Follow it
when this orientation file diverges. See [maintenance](docs/Maintenance.md)
for the MSRV, dependency and release prerequisites and
[SECURITY.md](SECURITY.md) for reporting and disclosure.

Current layout:

- Root Markdown files: project and contributor guidance; `CHANGELOG.md`
  holds the release notes.
- `crates/titanium-press/`: the crate applications depend on.
- `crates/titanium-press-e2e/`: compression peer of the Docker end-to-end tests
  (test tooling, not published).
- `docs/`: technical and maintenance documentation.
- `scripts/ci/`: CI helpers (toolchain installation, MSRV check).
- `scripts/release/`: release staging and crates.io index checks.
- `scripts/fuzz/`: fuzz matrix planner, fuzz runner and the sealing of
  fuzz findings.
- `tests/scripts/`: portable repository checks and their regression tests.
- `tests/e2e/`: Docker end-to-end matrix and its harness tests.
- `bench/`: throughput benchmarks against other DEFLATE and LZ4
  implementations, outside the workspace with its own lockfile
  ([Benchmarks](bench/README.md)).
- `fuzz/`: cargo-fuzz targets for the format detection, decoders and
  encoders, outside the workspace with its own lockfile
  ([Fuzz targets](fuzz/README.md)).
- `.agents/` (linked from `.claude/`): agent skills.
- `.github/`: workflows, contribution templates, and update automation.

The workspace version stays `0.0.0-dev` and nothing is published from the
development tree; releases are staged from tags
([releases](docs/Maintenance.md#releases)). Do not add functionality outside the
milestone that owns it ([Roadmap](docs/Roadmap.md)).

## Working principles

Inspect the affected code and policies before editing. Make bounded changes,
preserve documented behavior, and update tests and documentation together.
Report evidence separately from inference, including skipped checks and
limits. Never present successful documentation CI as validation of a codec
implementation. Deliver source changes as a chain of small pull requests,
each based on the previous one, rather than one large pull request.

Delegate only when useful tools are available and the task has a clear
boundary. Parallelize independent investigation; give write tasks
non-overlapping ownership. Require concise evidence and verification from
workers. Apply the mandatory
[independent review gate](CONTRIBUTING.md#independent-review) to substantive
behavior or safety changes in sensitive areas. If a suitable reviewer is
unavailable, continue useful preparation and testing but leave those changes
unlanded; report the gap rather than inventing a reviewer.

Use the [subagent delegation skill](.agents/skills/subagent-delegation/SKILL.md)
when delegation materially helps. It supports GPT and Claude workers in the
same application and is also discoverable by Codex and Claude Code. Keep roles
capability-based; resolve permitted model choices against the active runtime
rather than assuming particular model names or subscription capabilities
exist.

Start security review from a trustworthy baseline and cover the change plus
affected surrounding surfaces. Expand coverage when evidence warrants it;
record gaps explicitly. Do not run a monolithic repository scan by default.

## Attribution and disclosure

Every LLM-assisted commit and account-authored issue, comment, PR, or review
needs the assistance notice required by CONTRIBUTING.md. Keep commit context
portable: no absolute host paths, session aliases, private evidence links,
credentials, or undisclosed vulnerability details. When additional context is
useful, prefer publicly accessible tracked repository files, GitHub projects,
issues, pull requests and commits, published security advisories, and
official documentation. If no suitable public reference exists, explain the
context inline without citing inaccessible local or private material. Follow
the full [public reference policy](CONTRIBUTING.md#portable-public-references).

For validated report-worthy vulnerabilities, use one private repository
advisory per finding until disclosure is authorized. Preview the exact
payload and obtain explicit approval before submitting or publishing an
advisory. Verify identity, repository, immutable source revision, duplicates,
permissions, and visibility; read back writes. Do not request a CVE unless
explicitly authorized. If private reporting is unavailable, stop that
submission rather than using a public issue.
