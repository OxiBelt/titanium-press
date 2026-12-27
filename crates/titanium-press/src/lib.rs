//! Compression and decompression formats in Rust.
//!
//! titanium-press is in initial development: the crate is unaudited, and its
//! API may change between minor versions before 1.0.0. It names the formats
//! that it supports ([`Format`]), recognizes their encoded streams by their
//! leading magic bytes ([`Format::detect`]), and decodes and encodes raw
//! DEFLATE ([`deflate`]) and its [`zlib`] and [`gzip`] containers, Zstandard
//! ([`zstd`]), Brotli ([`brotli`]), [`xz`], [`bzip2`] and LZ4 frames
//! ([`lz4`]). The [`dcz`] and [`dcb`] codings share raw resources from
//! [`dictionary`]. The [`stream`] traits cover streaming decoders and encoders
//! of every format, and `io` has `std::io` adapters over them. See the
//! [roadmap](https://github.com/OxiBelt/titanium-press/blob/main/docs/Roadmap.md).
//!
//! # `no_std`
//!
//! The crate needs `alloc`, not `std`. The `std` feature, on by default,
//! adds the `io` module, the functions that use several threads, such as
//! `gzip::compress_parallel`, and the run-time detection of processor
//! instructions ([`accel`]). Without it (`default-features = false`) every
//! format works the same and uses the instructions that the build target
//! has. The `tokio` feature, off by default, adds tokio's I/O traits to the
//! adapters of the `io` module, and the `pool` module, which encodes and
//! decodes by priority.

// `unsafe_code` is denied by the workspace lints. Only the architecture
// backend modules (`x86_64.rs` and `aarch64.rs` files) allow it; see
// docs/Architecture.md, "Unsafe code".

#![cfg_attr(not(test), no_std)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

pub mod accel;
pub mod brotli;
pub mod bzip2;
pub mod checksum;
pub mod dcb;
pub mod dcz;
pub mod deflate;
pub mod dictionary;
mod format;
pub mod gzip;
#[cfg(feature = "std")]
pub mod io;
pub mod lz4;
#[cfg(feature = "tokio")]
pub mod pool;
pub mod stream;
mod trees;
pub mod xz;
pub mod zlib;
pub mod zstd;

pub use format::{Format, ParseFormatError};
