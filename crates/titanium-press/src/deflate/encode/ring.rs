//! The window of the parsers: a ring of the last 64 KiB of the input.
//!
//! A position in the ring is the low 16 bits of an offset in the stream,
//! so the ring does not slide and positions do not change until a new
//! segment starts ([`Ring::keep_last`]). [`SPAN`] bytes past the end of
//! the ring repeat its start, so that as many bytes can be read from any
//! position as one slice, without a bounds check.

use alloc::boxed::Box;
use alloc::vec;

/// The size of the ring.
pub(super) const RING_SIZE: usize = 1 << 16;
/// The bytes that can be read from any position: a longest match
/// compared eight bytes at a time, and a little more.
pub(super) const SPAN: usize = 258 + 14;
const PADDED: usize = RING_SIZE + SPAN;

/// The ring.
#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct Ring {
    bytes: Box<[u8; PADDED]>,
}

impl Ring {
    pub(super) fn new() -> Self {
        let bytes: Box<[u8]> = vec![0; PADDED].into_boxed_slice();
        Self {
            bytes: bytes.try_into().unwrap_or_else(|_| Box::new([0; PADDED])),
        }
    }

    /// Stores `input`, at most [`RING_SIZE`] bytes, from the stream
    /// offset `offset` on.
    pub(super) fn write(&mut self, offset: usize, input: &[u8]) {
        debug_assert!(input.len() <= RING_SIZE);
        let start = offset % RING_SIZE;
        let (first, wrapped) = input.split_at(input.len().min(RING_SIZE - start));
        self.bytes[start..start + first.len()].copy_from_slice(first);
        self.bytes[..wrapped.len()].copy_from_slice(wrapped);
        if start < SPAN || !wrapped.is_empty() {
            // The start of the ring changed: repeat it past the end.
            self.bytes.copy_within(..SPAN, RING_SIZE);
        }
    }

    /// Moves the `len` bytes before the stream offset `end`, at most
    /// [`RING_SIZE`], to the start of the ring and clears the rest: the
    /// ring is then as new, with only these bytes written to it.
    pub(super) fn keep_last(&mut self, end: usize, len: usize) {
        let ring = &mut self.bytes[..RING_SIZE];
        ring.rotate_left((end - len) % RING_SIZE);
        ring[len..].fill(0);
        self.bytes.copy_within(..SPAN, RING_SIZE);
    }

    /// Clears a ring in which only the first `len` bytes were written, at
    /// most [`RING_SIZE`].
    #[cfg(feature = "std")]
    pub(super) fn clear_first(&mut self, len: usize) {
        self.bytes[..len].fill(0);
        self.bytes.copy_within(..SPAN, RING_SIZE);
    }

    /// The bytes of the ring, for reading.
    #[inline(always)]
    pub(super) fn view(&self) -> View<'_> {
        View { bytes: &self.bytes }
    }

    /// As [`View::u32_at`].
    #[inline(always)]
    pub(super) fn u32_at(&self, at: u16) -> u32 {
        self.view().u32_at(at)
    }

    /// The `len` bytes (at most [`RING_SIZE`]) from the stream offset
    /// `offset`, in two pieces.
    pub(super) fn pieces(&self, offset: usize, len: usize) -> (&[u8], &[u8]) {
        let len = len.min(RING_SIZE);
        let start = offset % RING_SIZE;
        let first = len.min(RING_SIZE - start);
        (
            &self.bytes[start..start + first],
            &self.bytes[..len - first],
        )
    }
}

/// The bytes of a [`Ring`]. A parser reads through a copy of this, so
/// that the address of the ring stays in a register.
#[derive(Clone, Copy)]
pub(super) struct View<'a> {
    bytes: &'a [u8; PADDED],
}

impl<'a> View<'a> {
    /// The [`SPAN`] bytes from the position `at`.
    #[inline(always)]
    pub(super) fn span(self, at: u16) -> &'a [u8; SPAN] {
        let at = usize::from(at);
        self.bytes[at..at + SPAN].try_into().unwrap_or(&[0; SPAN])
    }

    /// The 4 bytes at the position `at`, little-endian.
    #[inline(always)]
    pub(super) fn u32_at(self, at: u16) -> u32 {
        let at = usize::from(at);
        let b = self.bytes;
        u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
    }

    /// The 8 bytes at the position `at`, little-endian.
    #[inline(always)]
    pub(super) fn u64_at(self, at: u16) -> u64 {
        let at = usize::from(at);
        let b = self.bytes;
        u64::from_le_bytes([
            b[at],
            b[at + 1],
            b[at + 2],
            b[at + 3],
            b[at + 4],
            b[at + 5],
            b[at + 6],
            b[at + 7],
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn byte(offset: usize) -> u8 {
        (offset.wrapping_mul(2_654_435_761) >> 13) as u8
    }

    #[test]
    fn reads_follow_the_stream_across_the_wrap() {
        let mut ring = Ring::new();
        let mut offset = 0;
        // Pieces that wrap, end at the wrap, and start inside the part
        // that is repeated past the end.
        for len in [
            1usize, 300, 65_000, 235, 1, 271, 65_536, 40_000, 25_265, 272,
        ] {
            let input: Vec<u8> = (offset..offset + len).map(byte).collect();
            ring.write(offset, &input);
            offset += len;
            // Everything in the ring reads back, from any position.
            let oldest = offset.saturating_sub(RING_SIZE);
            for start in (oldest..offset).step_by(997).chain([oldest, offset - 1]) {
                let known = (offset - start).min(SPAN);
                let view = ring.view();
                let span = view.span(start as u16);
                for (i, &got) in span.iter().enumerate().take(known) {
                    assert_eq!(got, byte(start + i), "{start} {i}");
                }
                if known >= 8 {
                    let expected: Vec<u8> = (start..start + 8).map(byte).collect();
                    assert_eq!(view.u64_at(start as u16).to_le_bytes()[..], expected[..]);
                    assert_eq!(view.u32_at(start as u16).to_le_bytes()[..], expected[..4]);
                    assert_eq!(ring.u32_at(start as u16), view.u32_at(start as u16));
                }
            }
            let (a, b) = ring.pieces(oldest, offset - oldest);
            let all: Vec<u8> = a.iter().chain(b).copied().collect();
            let expected: Vec<u8> = (oldest..offset).map(byte).collect();
            assert_eq!(all, expected);
        }
    }

    #[test]
    fn a_ring_that_keeps_its_last_bytes_is_as_new() {
        for end in [RING_SIZE, 70_000, 2 * RING_SIZE + 32_767] {
            let input: Vec<u8> = (end - RING_SIZE..end).map(byte).collect();
            for len in [0, 1, SPAN - 1, SPAN, 32_768, RING_SIZE] {
                let mut ring = Ring::new();
                ring.write(end - RING_SIZE, &input);
                ring.keep_last(end, len);
                let mut new = Ring::new();
                new.write(0, &input[RING_SIZE - len..]);
                assert!(ring == new, "{end} {len}");
            }
        }
    }
}
