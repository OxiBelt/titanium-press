//! Compression and decompression formats in Rust.
//!
//! titanium-press is in initial development. This crate names the formats
//! the project plans to support ([`Format`]), recognizes their encoded
//! streams by their leading magic bytes ([`Format::detect`]) and decodes
//! raw DEFLATE ([`deflate`]) and its [`zlib`] and [`gzip`] containers. No
//! encoder is implemented yet; see the
//! [roadmap](https://github.com/OxiBelt/titanium-press/blob/main/docs/Roadmap.md).

#![forbid(unsafe_code)]

pub mod checksum;
pub mod deflate;
mod format;
pub mod gzip;
pub mod zlib;

pub use format::{Format, ParseFormatError};
