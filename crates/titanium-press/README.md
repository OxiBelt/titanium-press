# titanium-press

Compression and decompression formats written in Rust: DEFLATE with its
zlib and gzip containers, Zstandard, Brotli, xz, bzip2 and LZ4.

The crate is in initial development. It names the formats (`Format`),
detects an encoded stream by its leading magic bytes (`Format::detect`) and
decodes raw DEFLATE (`deflate::inflate` and the streaming
`deflate::Inflater`) and its zlib and gzip containers (`zlib::decompress`,
`gzip::decompress` and their streaming `Decoder`s). It encodes them at
levels 0 to 9 (`deflate::deflate`, `zlib::compress`, `gzip::compress` and
the streaming `Deflater` and `Encoder`s). It has no dependencies. See the
[project README](https://github.com/OxiBelt/titanium-press#readme).

## Decoding untrusted input

DEFLATE can expand its input about a thousandfold, so a megabyte of
compressed data can decode to a gigabyte. The decoders do not limit the
decoded size by default: `InflateOptions::default()` has
`max_output: None`. Set `max_output` to the most bytes the application
accepts whenever the input is not trusted. A stream that decodes to more
is the error `DecodeError::OutputLimit`:

```rust
use titanium_press::deflate::{DecodeError, InflateOptions, Level};
use titanium_press::gzip;

let stream = gzip::compress(&[0; 1_000_000], Level::DEFAULT);

let options = InflateOptions {
    max_output: Some(64 * 1024), // bytes
    ..InflateOptions::default()
};
let result = gzip::decompress(&stream, &options);
assert_eq!(result, Err(DecodeError::OutputLimit));
```

The limit works the same for raw DEFLATE, zlib and gzip, and in the
streaming decoders (`with_options`). For gzip it counts the output of all
members together. The one-shot functions keep the whole output in memory.
A streaming decoder writes into the caller's buffer, so its own memory
stays bounded without a limit, but the total output does not.

## Features

- `std` (default): detects the processor's instructions at run time.
  Without it (`default-features = false`) the crate is `no_std` and needs
  only `alloc`; every format works the same, with the instructions that
  the build target has.

## Requirements

Rust 1.100.1 or newer is required. Licensed under
[Apache-2.0](https://github.com/OxiBelt/titanium-press/blob/main/LICENSE).
