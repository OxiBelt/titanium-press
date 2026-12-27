# titanium-press

Compression and decompression formats written in Rust: DEFLATE with its
zlib and gzip containers, Zstandard, Brotli, xz, bzip2, LZ4 and the
dictionary content codings `dcz` and `dcb`.

The `titanium-press` crate has a decoder and an encoder for each of these
formats, for whole inputs and for streams, and detects most of them by their
magic bytes. It is `no_std` with `alloc` and has no dependencies by default.
Add it to a project with:

```sh
cargo add titanium-press
```

What each release contains is in the [changelog](CHANGELOG.md).

- `crates/titanium-press`: the crate applications depend on
  ([README](crates/titanium-press/README.md)).
- `crates/titanium-press-e2e`: the unpublished compression peer of the
  [Docker end-to-end tests](tests/e2e/README.md).

The [dictionary codings](crates/titanium-press/README.md#dictionary-codings)
default to 64 MiB of decoded output. Other decoders have no default limit.
Set `max_output` for untrusted input
([example](crates/titanium-press/README.md#decoding-untrusted-input)).

See [Architecture](docs/Architecture.md) for the design and
[Roadmap](docs/Roadmap.md) for the milestones. titanium-press is in initial
development: the crate is unaudited, makes no claim of production readiness,
and its API may change between minor versions before 1.0.0
([support policy](SECURITY.md#scope-and-support)).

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
