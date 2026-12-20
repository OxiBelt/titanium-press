# Changelog

Release notes are maintained here. Each version section (`## X.Y.Z` or
`## X.Y.Z-beta.N`) is used verbatim for its GitHub release and covers every
published crate of the workspace (docs/Maintenance.md#releases).

## Unreleased

- `titanium-press`: raw DEFLATE decoder (RFC 1951): the streaming
  `deflate::Inflater`, independent of how input and output are split, and
  the one-shot `deflate::inflate`. Bounded memory (a history window of at
  most 32 KiB, grown along a selectable `HistoryPolicy`), an optional
  output limit, and errors instead of panics on malformed input.
- `titanium-press`: `checksum::Crc32` (gzip) and `checksum::Adler32` (zlib),
  incremental and independent of how the input is split.
- `titanium-press`: `Format` names the supported formats (raw DEFLATE, zlib,
  gzip, Zstandard, Brotli, xz, bzip2, LZ4) and detects them by their magic
  bytes.
- Repository foundation: workspace and crate layout, MSRV 1.100.0, CI,
  Docker end-to-end matrix against the reference tools, fuzzing and
  crates.io release automation. No encoder or decoder yet.
