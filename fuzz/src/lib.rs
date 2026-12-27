//! Fuzz harnesses for titanium-press.
//!
//! Each public function here is the body of the fuzz target of the same name
//! in `fuzz_targets/`. Keeping the bodies in a library lets the pinned stable
//! toolchain type-check them and run them over the generated inputs of
//! [`seeds`] (`cargo test`), so the harnesses cannot rot between fuzzing
//! runs; only the instrumented binaries need a nightly toolchain.
//!
//! Every harness takes untrusted bytes and must return without panicking.
//! A panic (including a failed property check), an abort (for example an
//! allocation beyond the fuzzer's memory limit) or a timeout is a finding.
//! The harnesses check properties of what the library returns, not only
//! that it returns: round trips through the encoders and decoders, results
//! that do not depend on how the input was split, the output limits of
//! the decoders, and accelerated backends that give exactly the portable
//! code's results.

pub mod input;
pub mod seeds;

mod brotli_decode;
mod brotli_parallel;
mod brotli_roundtrip;
mod bzip2_decode;
mod bzip2_parallel;
mod bzip2_roundtrip;
mod deflate_accel;
mod deflate_roundtrip;
mod deflate_segments;
mod dictionary;
mod format_detect;
mod gzip_decode;
mod inflate;
mod inflate_accel;
mod inflate_parallel;
mod io_adapters;
mod lz4_decode;
mod lz4_roundtrip;
mod policies;
mod pool_contexts;
mod stream;
mod xz_decode;
mod xz_encode;
mod zlib_decode;
mod zstd_accel;
mod zstd_decode;
mod zstd_parallel;
mod zstd_roundtrip;

pub use brotli_decode::brotli_decode;
pub use brotli_parallel::brotli_parallel;
pub use brotli_roundtrip::brotli_roundtrip;
pub use bzip2_decode::bzip2_decode;
pub use bzip2_parallel::bzip2_parallel;
pub use bzip2_roundtrip::bzip2_roundtrip;
pub use deflate_accel::deflate_accel;
pub use deflate_roundtrip::deflate_roundtrip;
pub use deflate_segments::deflate_segments;
pub use dictionary::{
    dcb_decode, dcb_parallel, dcb_roundtrip, dcz_decode, dcz_parallel, dcz_roundtrip,
};
pub use format_detect::format_detect;
pub use gzip_decode::gzip_decode;
pub use inflate::inflate;
pub use inflate_accel::inflate_accel;
pub use inflate_parallel::inflate_parallel;
pub use io_adapters::io_adapters;
pub use lz4_decode::lz4_decode;
pub use lz4_roundtrip::lz4_roundtrip;
pub use pool_contexts::pool_contexts;
pub use xz_decode::xz_decode;
pub use xz_encode::xz_encode;
pub use zlib_decode::zlib_decode;
pub use zstd_accel::zstd_accel;
pub use zstd_decode::zstd_decode;
pub use zstd_parallel::zstd_parallel;
pub use zstd_roundtrip::zstd_roundtrip;

/// The pieces `data` is split into: the next byte of `sizes` gives the
/// length of each piece (0 stands for 256), and once `sizes` runs out the
/// rest of `data` is one piece.
pub fn split<'a>(mut data: &'a [u8], sizes: &[u8]) -> Vec<&'a [u8]> {
    let mut pieces = Vec::new();
    for &size in sizes {
        if data.is_empty() {
            break;
        }
        let size = if size == 0 { 256 } else { usize::from(size) };
        let (piece, rest) = data.split_at(size.min(data.len()));
        pieces.push(piece);
        data = rest;
    }
    if !data.is_empty() {
        pieces.push(data);
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_covers_the_input_in_order() {
        let data: Vec<u8> = (0..=255).cycle().take(700).collect();
        let pieces = split(&data, &[1, 0, 3]);
        assert_eq!(
            pieces.iter().map(|p| p.len()).collect::<Vec<_>>(),
            [1, 256, 3, 440]
        );
        assert_eq!(pieces.concat(), data);
        assert!(split(b"", &[4]).is_empty());
    }

    /// Every harness holds on its seeds, their truncations and a few
    /// single-byte mutations.
    #[test]
    fn harnesses_hold_on_their_seeds() {
        for (name, harness, seeds) in seeds::TARGETS {
            let seeds = seeds();
            assert!(!seeds.is_empty(), "{name} has no seeds");
            for seed in seeds {
                harness(&seed);
                for len in 0..seed.len().min(64) {
                    harness(&seed[..len]);
                }
                for index in (0..seed.len()).step_by(seed.len() / 8 + 1) {
                    let mut mutated = seed.clone();
                    mutated[index] ^= 0x5a;
                    harness(&mutated);
                }
            }
        }
    }
}
