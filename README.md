# titanium-press

Compression and decompression formats written in Rust: DEFLATE with its
zlib and gzip containers, Zstandard, Brotli, xz, bzip2 and LZ4.

titanium-press is in initial development. The repository has its foundation
(workspace, CI and tooling), the `Format` type that names the formats and
detects them by their magic bytes, the DEFLATE, zlib, gzip, Zstandard,
Brotli, bzip2 and LZ4 decoders and encoders, and the xz decoder; the xz
encoder is not implemented yet.

- `crates/titanium-press`: the crate applications depend on
  ([README](crates/titanium-press/README.md)).
- `crates/titanium-press-e2e`: the unpublished compression peer of the
  [Docker end-to-end tests](tests/e2e/README.md).

The decoders do not limit the decoded size by default. Set `max_output` in
their options for untrusted input
([example](crates/titanium-press/README.md#decoding-untrusted-input)).

See [Architecture](docs/Architecture.md) for the design and
[Roadmap](docs/Roadmap.md) for the milestones. There are no published
releases or production-readiness claims.

Rust 1.100.1 is required (the MSRV, pinned in `rust-toolchain.toml`).
The Linux x86-64 release baseline is x86-64-v3 on GNU and musl.
Build with `RUSTFLAGS="-C target-cpu=x86-64-v3"`. AVX-512 is optional.

## Contributing

- [Contributor workflow and checks](CONTRIBUTING.md)
- [Agent guidance](AGENTS.md)
- [Maintenance and releases](docs/Maintenance.md)
- [Security policy and private reporting](SECURITY.md)

The repository layout and contributor workflow follow
[hypertxt](https://github.com/OxiBelt/hypertxt) and
[browntls](https://github.com/OxiBelt/browntls), adapted to a compression
library.

## License

[Apache-2.0](LICENSE).
