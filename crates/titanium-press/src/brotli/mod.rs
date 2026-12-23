//! Brotli (RFC 7932).

// Until every part is in place.
#![allow(dead_code)]

mod codes;
mod context;
mod dictionary;
mod encode;

pub use encode::Level;

/// The distances of the static dictionary start behind this many bytes of
/// the window: a window of `bits` bits holds `(1 << bits) - 16` bytes.
const WINDOW_GAP: usize = 16;

/// The bytes that a distance may reach back with a window of `bits` bits.
const fn window_size(bits: u32) -> usize {
    (1 << bits) - WINDOW_GAP
}
