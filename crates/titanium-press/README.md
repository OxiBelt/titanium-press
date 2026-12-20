# titanium-press

Compression and decompression formats written in Rust: DEFLATE with its
zlib and gzip containers, Zstandard, Brotli, xz, bzip2 and LZ4.

The crate is in initial development. It names the formats (`Format`),
detects an encoded stream by its leading magic bytes (`Format::detect`) and
decodes raw DEFLATE (`deflate::inflate` and the streaming
`deflate::Inflater`) and its zlib and gzip containers (`zlib::decompress`,
`gzip::decompress` and their streaming `Decoder`s); no encoder is
implemented yet. It has no dependencies. See the
[project README](https://github.com/OxiBelt/titanium-press#readme).

Rust 1.100.0 or newer is required. Licensed under
[Apache-2.0](https://github.com/OxiBelt/titanium-press/blob/main/LICENSE).
