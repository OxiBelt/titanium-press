//! The bit readers of the decoder.
//!
//! The description of an FSE distribution is read forwards ([`Forward`]).
//! The streams of symbols are read backwards ([`Backward`]): from the last
//! byte of the stream, whose highest 1 bit only marks the end, down to the
//! lowest bit of the first byte.

use crate::zstd::FormatError;

/// Loads eight little-endian bytes.
#[inline(always)]
pub(super) fn load_u64(bytes: &[u8], at: usize) -> u64 {
    match bytes[at..].first_chunk() {
        Some(word) => u64::from_le_bytes(*word),
        None => 0,
    }
}

/// Reads bits from the lowest one of the first byte on. After the end of
/// the input it reads zeros; [`Forward::finish`] finds that out.
pub(super) struct Forward<'a> {
    input: &'a [u8],
    /// The bits read so far.
    pos: usize,
}

impl<'a> Forward<'a> {
    pub(super) const fn new(input: &'a [u8]) -> Self {
        Self { input, pos: 0 }
    }

    /// The next 24 bits or more, without moving past them.
    pub(super) fn peek(&self) -> u32 {
        let mut word = [0; 4];
        let rest = self.input.get(self.pos >> 3..).unwrap_or_default();
        let len = rest.len().min(4);
        word[..len].copy_from_slice(&rest[..len]);
        u32::from_le_bytes(word) >> (self.pos & 7)
    }

    pub(super) const fn skip(&mut self, bits: u32) {
        self.pos += bits as usize;
    }

    /// The number of whole bytes that hold the bits read so far, if the
    /// input has that many.
    pub(super) fn finish(self) -> Option<usize> {
        let len = self.pos.div_ceil(8);
        (len <= self.input.len()).then_some(len)
    }
}

/// Reads bits from the end of a stream down to its start.
///
/// The highest bits of `word` are the next ones, except for the first
/// `used` of them. [`Backward::refill`] leaves at least 57 bits, or all
/// that the stream still has. Reading more gives any bits, and
/// [`Backward::is_overrun`] tells.
#[derive(Clone, Copy)]
pub(super) struct Backward<'a> {
    stream: &'a [u8],
    /// Where `word` starts in the stream.
    at: usize,
    word: u64,
    used: u32,
}

impl<'a> Backward<'a> {
    /// Starts after the 1 bit that ends `stream`.
    pub(super) fn new(stream: &'a [u8]) -> Result<Self, FormatError> {
        let last = *stream.last().ok_or(FormatError::BitStream)?;
        if last == 0 {
            return Err(FormatError::BitStream);
        }
        // The zeros above the 1 bit, and that bit.
        let used = last.leading_zeros() + 1;
        Ok(if let Some(word) = stream.last_chunk() {
            Self {
                stream,
                at: stream.len() - 8,
                word: u64::from_le_bytes(*word),
                used,
            }
        } else {
            // The stream moves to the upper end of the word.
            let mut word = [0; 8];
            word[8 - stream.len()..].copy_from_slice(stream);
            Self {
                stream,
                at: 0,
                word: u64::from_le_bytes(word),
                used,
            }
        })
    }

    /// Whether the stream has at least the eight bytes of a word.
    pub(super) const fn is_whole(&self) -> bool {
        self.stream.len() >= 8
    }

    pub(super) const fn stream(&self) -> &'a [u8] {
        self.stream
    }

    pub(super) const fn at(&self) -> usize {
        self.at
    }

    pub(super) const fn word(&self) -> u64 {
        self.word
    }

    pub(super) const fn used(&self) -> u32 {
        self.used
    }

    /// Goes to the word at `at`, `used` bits of which are used up.
    pub(super) fn move_to(&mut self, at: usize, used: u32) {
        self.at = at;
        self.used = used;
        self.word = load_u64(self.stream, at);
    }

    /// The next `count` bits, at most 56.
    #[inline(always)]
    pub(super) const fn peek(&self, count: u32) -> u64 {
        self.word.wrapping_shl(self.used) >> 1 >> (63 - count)
    }

    #[inline(always)]
    pub(super) const fn skip(&mut self, count: u32) {
        self.used += count;
    }

    /// Reads `count` bits, at most 56. There must be that many since the
    /// last refill, or none left in the stream.
    #[inline(always)]
    pub(super) const fn read(&mut self, count: u32) -> u64 {
        let bits = self.peek(count);
        self.skip(count);
        bits
    }

    /// Loads the next bytes in place of those that are used up.
    #[inline(always)]
    pub(super) fn refill(&mut self) {
        let bytes = (self.used >> 3) as usize;
        if bytes <= self.at {
            self.at -= bytes;
            self.used &= 7;
        } else {
            self.used -= (self.at as u32) << 3;
            self.at = 0;
        }
        // All of a stream of less than eight bytes is in the first word.
        let rest = self.stream.get(self.at..).unwrap_or_default();
        if let Some(word) = rest.first_chunk() {
            self.word = u64::from_le_bytes(*word);
        }
    }

    /// The bits that are left, or less than 0 if too many were read.
    fn left(&self) -> isize {
        let unread = 64 - self.used as isize;
        // A short stream is at the upper end of the word.
        let missing = 8usize.saturating_sub(self.stream.len());
        (self.at << 3) as isize + unread - (missing << 3) as isize
    }

    /// Whether more bits were read than there were.
    pub(super) fn is_overrun(&self) -> bool {
        self.left() < 0
    }

    /// Whether exactly all bits were read.
    pub(super) fn is_done(&self) -> bool {
        self.left() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_reads_zeros_after_the_end() {
        let mut bits = Forward::new(&[0b1010_0101, 0xff]);
        assert_eq!(bits.peek() & 15, 5);
        bits.skip(12);
        assert_eq!(bits.peek(), 15);
        bits.skip(4);
        assert_eq!(bits.peek(), 0);
        let mut more = Forward::new(&[1, 2]);
        more.skip(9);
        assert_eq!(more.finish(), Some(2));
        assert_eq!(bits.finish(), Some(2));
        let mut over = Forward::new(&[1, 2]);
        over.skip(17);
        assert_eq!(over.peek(), 0);
        assert_eq!(over.finish(), None);
    }

    #[test]
    fn backward_reads_every_bit_once() {
        let bytes: Vec<u8> = (0..40u32).map(|i| (i * 73 + 41) as u8 | 1).collect();
        for len in 1..bytes.len() {
            let stream = &bytes[..len];
            // The bits from the last one down, after the marker.
            let marker = stream[len - 1].leading_zeros() as usize + 1;
            let expected: Vec<u8> = (0..len * 8)
                .rev()
                .map(|bit| stream[bit / 8] >> (bit % 8) & 1)
                .skip(marker)
                .collect();
            for width in [1, 3, 7, 11, 26, 56] {
                let mut reader = Backward::new(stream).unwrap();
                let mut at = 0;
                while at < expected.len() {
                    assert!(!reader.is_done() && !reader.is_overrun());
                    reader.refill();
                    let take = width.min(expected.len() - at);
                    let value = expected[at..at + take]
                        .iter()
                        .fold(0, |value, &bit| value << 1 | u64::from(bit));
                    assert_eq!(reader.read(take as u32), value, "{len} {width} {at}");
                    at += take;
                }
                assert!(reader.is_done() && !reader.is_overrun());
                reader.refill();
                assert!(reader.is_done());
                reader.skip(5);
                assert!(reader.is_overrun() && !reader.is_done());
            }
        }
    }

    #[test]
    fn a_stream_has_to_end_with_a_marker() {
        for stream in [&[][..], &[0], &[1, 2, 0], &[0; 9]] {
            assert_eq!(Backward::new(stream).err(), Some(FormatError::BitStream));
        }
        // The marker alone: an empty stream.
        assert!(Backward::new(&[1]).unwrap().is_done());
    }
}
