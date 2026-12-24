//! The input as bits, the most significant one of each byte first.

use super::Stop;

/// The bits that a call leaves for the next one.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::bzip2) struct Left {
    word: u64,
    count: u32,
}

#[cfg(feature = "std")]
impl Left {
    /// The bits from the one with the number `bit` on in its byte, and the
    /// position of the next byte, to start in the middle of `input`.
    pub(in crate::bzip2) fn at(input: &[u8], bit: u64) -> (Self, usize) {
        let (pos, used) = ((bit / 8) as usize, (bit % 8) as u32);
        if used == 0 {
            return (Self::default(), pos);
        }
        let left = Self {
            word: u64::from(input[pos]) << (56 + used),
            count: 8 - used,
        };
        (left, pos + 1)
    }
}

/// Reads the bits of a slice, after those that an earlier slice left.
#[derive(Debug)]
pub(in crate::bzip2) struct Bits<'a> {
    pub(super) input: &'a [u8],
    /// The bytes of `input` that were moved to `word`.
    pub(super) pos: usize,
    /// The next bits, from the most significant one on; zeros follow them.
    pub(super) word: u64,
    /// The bits in `word`, at most 63.
    pub(super) count: u32,
}

impl<'a> Bits<'a> {
    /// The most bits that [`Bits::peek`] gives.
    const MAX_PEEK: u32 = 56;

    pub(in crate::bzip2) fn new(input: &'a [u8], left: Left) -> Self {
        Self {
            input,
            pos: 0,
            word: left.word,
            count: left.count,
        }
    }

    /// The bits that were taken from the input but not used.
    pub(in crate::bzip2) fn left(&self) -> Left {
        Left {
            word: self.word,
            count: self.count,
        }
    }

    /// The bytes that were taken from the input.
    pub(in crate::bzip2) fn consumed(&self) -> usize {
        self.pos
    }

    /// The number of the next bit from the start of the slice on, if it is
    /// not one of those that an earlier slice left.
    #[cfg(feature = "std")]
    pub(in crate::bzip2) fn position(&self) -> u64 {
        8 * self.pos as u64 - u64::from(self.count)
    }

    /// The next `count` bits, at most 56, which stay the next ones.
    #[inline]
    pub(in crate::bzip2) fn peek(&mut self, count: u32) -> Result<u64, Stop> {
        debug_assert!((1..=Self::MAX_PEEK).contains(&count));
        while self.count < count {
            let Some(&byte) = self.input.get(self.pos) else {
                return Err(Stop::Input);
            };
            self.pos += 1;
            self.word |= u64::from(byte) << (56 - self.count);
            self.count += 8;
        }
        Ok(self.word >> (64 - count))
    }

    /// Moves past `count` bits that [`Bits::peek`] has shown.
    #[inline]
    pub(in crate::bzip2) fn skip(&mut self, count: u32) {
        debug_assert!(count <= self.count);
        self.word <<= count;
        self.count -= count;
    }

    /// The next `count` bits, at most 56.
    #[inline]
    pub(in crate::bzip2) fn take(&mut self, count: u32) -> Result<u64, Stop> {
        let bits = self.peek(count)?;
        self.skip(count);
        Ok(bits)
    }

    /// Moves to the next byte of the input, past fewer than 8 bits.
    pub(in crate::bzip2) fn align(&mut self) {
        self.skip(self.count % 8);
    }
}
