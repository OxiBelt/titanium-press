//! The checksums of the DEFLATE containers: CRC-32 (gzip, RFC 1952) and
//! Adler-32 (zlib, RFC 1950).
//!
//! Both are incremental: feeding a stream in pieces of any size gives the
//! same value as feeding it at once.

mod adler32;
mod crc32;

pub use adler32::Adler32;
pub use crc32::Crc32;

pub(crate) use adler32::backend as adler32_backend;
pub(crate) use crc32::backend as crc32_backend;
