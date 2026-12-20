# Changelog

Release notes are maintained here. Each version section (`## X.Y.Z` or
`## X.Y.Z-beta.N`) is used verbatim for its GitHub release and covers every
published crate of the workspace (docs/Maintenance.md#releases).

## Unreleased

- `titanium-press`: `checksum::Crc32` (gzip) and `checksum::Adler32` (zlib),
  incremental and independent of how the input is split.
- `titanium-press`: `Format` names the supported formats (raw DEFLATE, zlib,
  gzip, Zstandard, Brotli, xz, bzip2, LZ4) and detects them by their magic
  bytes.
- Repository foundation: workspace and crate layout, MSRV 1.100.0, CI,
  Docker end-to-end matrix against the reference tools, fuzzing and
  crates.io release automation. No encoder or decoder yet.
