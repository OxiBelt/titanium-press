# titanium-press

Compression and decompression formats written in Rust: DEFLATE with its
zlib and gzip containers, Zstandard, Brotli, xz, bzip2 and LZ4.

The crate is in initial development. It names the formats (`Format`) and
detects an encoded stream by its leading magic bytes (`Format::detect`); no
encoder or decoder is implemented yet. It has no dependencies. See the
[project README](https://github.com/OxiBelt/titanium-press#readme).

Rust 1.100.0 or newer is required. Licensed under
[Apache-2.0](https://github.com/OxiBelt/titanium-press/blob/main/LICENSE).
