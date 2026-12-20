//! Compression and decompression formats in Rust.
//!
//! titanium-press is in initial development. This crate currently names the
//! formats the project plans to support ([`Format`]) and recognizes their
//! encoded streams by their leading magic bytes ([`Format::detect`]). No
//! encoder or decoder is implemented yet; see the
//! [roadmap](https://github.com/OxiBelt/titanium-press/blob/main/docs/Roadmap.md).

#![forbid(unsafe_code)]

pub mod checksum;
mod format;

pub use format::{Format, ParseFormatError};
