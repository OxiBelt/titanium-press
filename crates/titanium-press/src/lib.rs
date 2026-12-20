//! Compression and decompression formats in Rust.
//!
//! titanium-press is in initial development. This crate names the formats
//! the project plans to support ([`Format`]), recognizes their encoded
//! streams by their leading magic bytes ([`Format::detect`]), and decodes
//! and encodes raw DEFLATE ([`deflate`]) and its [`zlib`] and [`gzip`]
//! containers; see the
//! [roadmap](https://github.com/OxiBelt/titanium-press/blob/main/docs/Roadmap.md).

// `unsafe_code` is denied by the workspace lints. Only the architecture
// backend modules (`x86_64.rs` and `aarch64.rs` files) allow it; see
// docs/Architecture.md, "Unsafe code".

pub mod accel;
pub mod checksum;
pub mod deflate;
mod format;
pub mod gzip;
pub mod zlib;

pub use format::{Format, ParseFormatError};
