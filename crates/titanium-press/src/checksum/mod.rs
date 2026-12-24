//! The checksums of the containers: CRC-32 (gzip, RFC 1952), Adler-32
//! (zlib, RFC 1950), XXH64 (Zstandard, RFC 8878) and xxHash32 with the seed
//! 0 (LZ4 frames).
//!
//! All are incremental: feeding a stream in pieces of any size gives the
//! same value as feeding it at once.

mod adler32;
mod crc32;
mod xxh32;
mod xxh64;

pub use adler32::Adler32;
pub use crc32::Crc32;
pub use xxh32::Xxh32;
pub use xxh64::Xxh64;

pub(crate) use adler32::backend as adler32_backend;
pub(crate) use crc32::backend as crc32_backend;

/// The checksum that a container keeps of its data; `()` keeps none.
#[cfg(feature = "std")]
pub(crate) trait Check: Copy + Default + Send {
    /// Feeds `data`.
    fn update(&mut self, data: &[u8]);
    /// Feeds `len` bytes whose checksum is `next`.
    fn append(&mut self, next: Self, len: u64);
}

#[cfg(feature = "std")]
impl Check for () {
    fn update(&mut self, _data: &[u8]) {}
    fn append(&mut self, _next: Self, _len: u64) {}
}

#[cfg(feature = "std")]
impl Check for Adler32 {
    fn update(&mut self, data: &[u8]) {
        Self::update(self, data);
    }
    fn append(&mut self, next: Self, len: u64) {
        Self::append(self, next, len);
    }
}

#[cfg(feature = "std")]
impl Check for Crc32 {
    fn update(&mut self, data: &[u8]) {
        Self::update(self, data);
    }
    fn append(&mut self, next: Self, len: u64) {
        Self::append(self, next, len);
    }
}
