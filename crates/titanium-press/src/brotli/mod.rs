//! Brotli (RFC 7932).

// Not everything here is used yet: the rest of the format follows.
#![allow(dead_code)]

mod codes;
mod context;
mod dictionary;

/// The distances of the static dictionary start behind this many bytes of
/// the window: a window of `bits` bits holds `(1 << bits) - 16` bytes.
const WINDOW_GAP: usize = 16;

/// The bytes that a distance may reach back with a window of `bits` bits.
const fn window_size(bits: u32) -> usize {
    (1 << bits) - WINDOW_GAP
}
