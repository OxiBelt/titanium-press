//! Compression on several threads.
//!
//! The serial encoder starts over after every [`SEGMENT_LEN`] bytes of
//! input, so a segment can be compressed by an encoder of its own that
//! knows only the 32 KiB before it
//! ([segments](crate::deflate::Deflater#segments)).
//!
//! The threads take the segments in order, each one into a buffer of its
//! own. The place of a segment in the output is known once all segments
//! before it are compressed. The thread that finds this out gives the
//! places away and copies these segments, outside the lock and while the
//! others compress on. So there is no step at the end that joins the
//! output: only the last segments are still to be copied then. What the
//! threads do one after the other is a little bookkeeping per segment.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::num::NonZeroUsize;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use super::{lock, on_threads};
use crate::checksum::Check;
use crate::deflate::{Deflater, Level, WINDOW_SIZE};

/// The input of a job.
const SEGMENT_LEN: usize = Deflater::SEGMENT_LEN;

/// Whether `len` bytes of input keep several threads busy. Level 0 only
/// copies its input, and one thread does that as fast.
pub(crate) fn splits(len: usize, level: Level, threads: NonZeroUsize) -> bool {
    threads.get() > 1 && level != Level::NONE && len > SEGMENT_LEN
}

/// A compressed segment.
struct Piece<C> {
    bytes: Vec<u8>,
    /// The checksum of its input, and the length of that.
    check: C,
    len: usize,
}

/// The output, in which every segment gets the place after the one before.
struct Places<'a, C> {
    /// The segment that gets the next place.
    next: usize,
    /// The output from that place on.
    rest: &'a mut [u8],
    /// Later segments that are already compressed.
    waiting: BTreeMap<usize, Piece<C>>,
    /// Segments from the first on that `rest` has no room for.
    overflow: Vec<Vec<u8>>,
    /// The checksum of the input of all segments before `next`.
    check: C,
}

impl<'a, C: Check> Places<'a, C> {
    /// Takes note of a compressed segment and returns the segments whose
    /// place this settles, to be copied there.
    fn settle(&mut self, segment: usize, piece: Piece<C>) -> Vec<(&'a mut [u8], Vec<u8>)> {
        self.waiting.insert(segment, piece);
        let mut settled = Vec::new();
        while let Some(piece) = self.waiting.remove(&self.next) {
            self.next += 1;
            self.check.append(piece.check, piece.len as u64);
            if self.overflow.is_empty() && piece.bytes.len() <= self.rest.len() {
                let rest = core::mem::take(&mut self.rest);
                let (place, rest) = rest.split_at_mut(piece.bytes.len());
                self.rest = rest;
                settled.push((place, piece.bytes));
            } else {
                self.overflow.push(piece.bytes);
            }
        }
        settled
    }
}

/// More bytes than the encoder makes of `len` bytes. A block takes at most
/// the size of its input and 5 bytes, as a stored block, and a segment has
/// at most 24 of them, with the marker at its end.
const fn bound(len: usize) -> usize {
    len.saturating_add(len / SEGMENT_LEN * 24 * 5 + 24 * 5)
}

/// Compresses `input` on up to `threads` threads into the DEFLATE stream
/// that one encoder writes, after `header`. Returns it with the checksum of
/// `input`; the vector has room for `trailer` more bytes. For an input
/// that [`splits`].
pub(crate) fn compress<C: Check>(
    header: &[u8],
    input: &[u8],
    level: Level,
    threads: NonZeroUsize,
    trailer: usize,
) -> (Vec<u8>, C) {
    // The part of it that stays empty is never touched, so it takes no
    // memory where the system hands out zeroed pages on demand.
    let room = header.len() + bound(input.len()) + trailer;
    compress_into(vec![0; room], header, input, level, threads.get())
}

/// [`compress`] into a zeroed vector, which grows if it is too short.
fn compress_into<C: Check>(
    mut output: Vec<u8>,
    header: &[u8],
    input: &[u8],
    level: Level,
    threads: usize,
) -> (Vec<u8>, C) {
    let room = output.len();
    let (start, rest) = output.split_at_mut(header.len());
    start.copy_from_slice(header);
    let places = Mutex::new(Places {
        next: 0,
        rest,
        waiting: BTreeMap::new(),
        overflow: Vec::new(),
        check: C::default(),
    });
    let segments = input.len().div_ceil(SEGMENT_LEN);
    let next = AtomicUsize::new(0);
    on_threads(threads.min(segments), || {
        let mut deflater = None;
        let mut buffers = Vec::new();
        loop {
            let segment = next.fetch_add(1, Ordering::Relaxed);
            if segment >= segments {
                break;
            }
            let bytes = buffers.pop().unwrap_or_default();
            let piece = compress_segment(input, segment, level, &mut deflater, bytes);
            let settled = lock(&places).settle(segment, piece);
            for (place, mut bytes) in settled {
                place.copy_from_slice(&bytes);
                bytes.clear();
                buffers.push(bytes);
            }
        }
    });
    let places = places.into_inner().unwrap_or_else(|e| e.into_inner());
    let (left, check, overflow) = (places.rest.len(), places.check, places.overflow);
    output.truncate(room - left);
    for bytes in overflow {
        output.extend_from_slice(&bytes);
    }
    (output, check)
}

/// Compresses one segment of `input` into the empty vector `bytes`, with
/// the encoder that the previous segment of this thread left, if any.
fn compress_segment<C: Check>(
    input: &[u8],
    segment: usize,
    level: Level,
    deflater: &mut Option<Deflater>,
    mut bytes: Vec<u8>,
) -> Piece<C> {
    let start = segment * SEGMENT_LEN;
    let data = &input[start..];
    let is_last = data.len() <= SEGMENT_LEN;
    let data = &data[..data.len().min(SEGMENT_LEN)];
    let mut check = C::default();
    check.update(data);

    let dictionary = &input[start.saturating_sub(WINDOW_SIZE)..start];
    let mut encoder = match deflater.take() {
        Some(mut encoder) => {
            encoder.restart(dictionary);
            encoder
        }
        None => Deflater::with_dictionary(level, dictionary),
    };
    encoder.write(data, &mut bytes);
    if is_last {
        encoder.finish(&mut bytes);
    } else {
        encoder.flush(&mut bytes);
        *deflater = Some(encoder);
    }
    Piece {
        bytes,
        check,
        len: data.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checksum::Crc32;
    use crate::deflate::deflate;

    /// Text with some noise in it.
    fn sample(len: usize) -> Vec<u8> {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut out = Vec::with_capacity(len + 24);
        while out.len() < len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            out.extend_from_slice(b"a segment of the input: ");
            out.extend_from_slice(&state.to_le_bytes()[..(state >> 61) as usize]);
        }
        out.truncate(len);
        out
    }

    #[test]
    fn an_output_without_enough_room_grows() {
        let input = sample(3 * SEGMENT_LEN + 5);
        let level = Level::FASTEST;
        let whole = deflate(&input, level);
        // No room at all, for less than one, two or all of the segments.
        for room in [0, 1000, whole.len() * 2 / 3, whole.len() - 1, whole.len()] {
            for threads in [1, 3] {
                let (out, crc): (_, Crc32) =
                    compress_into(vec![0; room + 3], b"abc", &input, level, threads);
                assert!(out[..3] == *b"abc" && out[3..] == whole, "{room} {threads}");
                assert_eq!(crc.value(), Crc32::checksum(&input));
            }
        }
    }

    #[test]
    fn segments_settle_in_any_order() {
        let piece = |byte: u8, len: usize| Piece {
            bytes: vec![byte; len],
            check: (),
            len: 1,
        };
        let mut output = vec![0; 10];
        let mut places = Places {
            next: 0,
            rest: &mut output[..],
            waiting: BTreeMap::new(),
            overflow: Vec::new(),
            check: (),
        };
        let mut copied = Vec::new();
        for (segment, len) in [(2, 3), (1, 2), (0, 1), (4, 1), (3, 5)] {
            for (place, bytes) in places.settle(segment, piece(segment as u8, len)) {
                place.copy_from_slice(&bytes);
                copied.push(bytes[0]);
            }
        }
        // Segment 3 does not fit, and then segment 4 may not either.
        assert_eq!(copied, [0, 1, 2]);
        assert_eq!(places.overflow, [vec![3; 5], vec![4; 1]]);
        assert_eq!(places.rest.len(), 4);
        assert_eq!(output, [0, 1, 1, 2, 2, 2, 0, 0, 0, 0]);
    }

    #[test]
    fn no_input_exceeds_the_bound() {
        // Noise takes the most room: every block is stored.
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let input: Vec<u8> = (0..SEGMENT_LEN + 70_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 32) as u8
            })
            .collect();
        for level in [Level::FASTEST, Level::DEFAULT] {
            for len in [1, 5, 70_000, SEGMENT_LEN, input.len()] {
                let out = deflate(&input[..len], level);
                assert!(out.len() > len && out.len() <= bound(len), "{len}");
            }
        }
    }
}
