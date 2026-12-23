//! The input of the decoder, read bit by bit.

use super::huffman::{Table, code_bits, total_bits};
use crate::brotli::FormatError;

/// Why a step of the decoder is not complete. The step then left the state
/// of the decoder as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    /// The step needs more input than there is; all of it is taken.
    Input,
    /// The step makes output and there is no room for it.
    Output,
    /// The stream is malformed.
    Invalid(FormatError),
}

impl From<FormatError> for Stop {
    fn from(error: FormatError) -> Self {
        Self::Invalid(error)
    }
}

/// The bits that a call leaves for the next one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Held {
    /// The bits, least significant first; those above `count` are zero.
    bits: u64,
    count: u32,
}

/// Reads bits from the input of one call, after those of the call before.
///
/// It may take more bytes than a step needs. [`Reader::give_back`] returns
/// them, so that the bytes behind the end of the stream are not consumed.
#[derive(Clone, Copy, Debug)]
pub(super) struct Reader<'a> {
    pub(super) input: &'a [u8],
    /// The bytes of `input` taken so far.
    pub(super) at: usize,
    /// `at` when the call started.
    start: usize,
    /// Bits taken but not used yet, least significant first. Those above
    /// `count` are zero, or those of the next input bytes.
    pub(super) bits: u64,
    pub(super) count: u32,
}

/// The low `n` bits set, for `n < 64`.
#[inline(always)]
pub(super) const fn mask(n: u32) -> u64 {
    (1 << n) - 1
}

impl<'a> Reader<'a> {
    /// The most bits that one step can ask for.
    pub(super) const MAX_BITS: u32 = 56;

    /// A reader of `input` from the byte `at` on.
    pub(super) const fn new(input: &'a [u8], at: usize, held: Held) -> Self {
        Self {
            input,
            at,
            start: at,
            bits: held.bits,
            count: held.count,
        }
    }

    /// The input bytes not taken yet.
    #[inline(always)]
    pub(super) const fn remaining(&self) -> usize {
        self.input.len() - self.at
    }

    /// Returns the whole bytes taken in this call that no step has used.
    pub(super) fn give_back(&mut self) {
        let bytes = ((self.count / 8) as usize).min(self.at - self.start);
        self.at -= bytes;
        self.count -= 8 * bytes as u32;
    }

    /// Takes up to `n` whole bytes, behind a step that ended at a byte of the
    /// input.
    pub(super) fn bytes(&mut self, n: usize) -> &'a [u8] {
        self.give_back();
        debug_assert_eq!(self.count, 0, "the step used the bits of earlier calls");
        // Those of the bytes that are taken here.
        self.bits = 0;
        let start = self.at;
        self.at += n.min(self.remaining());
        &self.input[start..self.at]
    }

    /// The bits for the next call.
    pub(super) const fn held(&self) -> Held {
        Held {
            bits: self.bits & mask(self.count),
            count: self.count,
        }
    }

    /// Takes eight bytes at once, of which it counts as many as fit. Then
    /// there are at least [`Reader::MAX_BITS`] bits.
    #[inline(always)]
    pub(super) fn refill(&mut self) {
        let mut word = [0; 8];
        word.copy_from_slice(&self.input[self.at..self.at + 8]);
        self.bits |= u64::from_le_bytes(word) << self.count;
        self.at += ((63 - self.count) >> 3) as usize;
        self.count |= Self::MAX_BITS;
    }

    /// Refills if there are eight bytes. Returns whether there are.
    #[inline(always)]
    pub(super) fn try_refill(&mut self) -> bool {
        let Some(word) = self.input[self.at..].first_chunk() else {
            return false;
        };
        self.bits |= u64::from_le_bytes(*word) << self.count;
        self.at += ((63 - self.count) >> 3) as usize;
        self.count |= Self::MAX_BITS;
        true
    }

    /// Takes input until there are `n` bits, at most
    /// [`Reader::MAX_BITS`].
    #[inline(always)]
    pub(super) fn need(&mut self, n: u32) -> Result<(), Stop> {
        if self.count < n {
            self.take_bytes(n)
        } else {
            Ok(())
        }
    }

    fn take_bytes(&mut self, n: u32) -> Result<(), Stop> {
        if self.remaining() >= 8 {
            self.refill();
            return Ok(());
        }
        while self.count < n {
            let byte = self.input.get(self.at).ok_or(Stop::Input)?;
            self.bits |= u64::from(*byte) << self.count;
            self.count += 8;
            self.at += 1;
        }
        Ok(())
    }

    /// Uses up `n` bits that are there.
    #[inline(always)]
    pub(super) fn consume(&mut self, n: u32) {
        self.bits >>= n;
        self.count -= n;
    }

    /// Reads a number of `n` bits.
    #[inline(always)]
    pub(super) fn take(&mut self, n: u32) -> Result<u32, Stop> {
        self.need(n)?;
        let value = (self.bits & mask(n)) as u32;
        self.consume(n);
        Ok(value)
    }

    /// Reads a code of `table` and its extra bits: returns the entry and the
    /// value of the extra bits.
    #[inline(always)]
    pub(super) fn code(&mut self, table: Table<'_>) -> Result<(u32, u32), Stop> {
        loop {
            // An entry that takes more bits than there are may be a wrong
            // one, since the bits behind them are not known yet.
            let (entry, before) = table.find(self.bits);
            let len = before + code_bits(entry);
            let total = before + total_bits(entry);
            if total <= self.count {
                let extra = (self.bits & mask(total)) >> len;
                self.consume(total);
                return Ok((entry, extra as u32));
            }
            self.need(self.count + 1)?;
        }
    }

    /// Runs a step that needs at most [`Reader::MAX_BITS`] bits. If it
    /// stops, nothing is used up, and all input is taken where it needs
    /// more.
    #[inline(always)]
    pub(super) fn attempt<T>(
        &mut self,
        step: impl FnOnce(&mut Self) -> Result<T, Stop>,
    ) -> Result<T, Stop> {
        let before = *self;
        let result = step(self);
        if let Err(stop) = &result {
            *self = before;
            if *stop == Stop::Input {
                // It fails: there is less input than the step needs.
                let _ = self.need(Self::MAX_BITS);
            }
        }
        result
    }

    /// Drops the bits up to the next byte of the input, which must be zero.
    pub(super) fn align(&mut self) -> Result<(), FormatError> {
        let n = self.count % 8;
        if self.bits & mask(n) != 0 {
            return Err(FormatError::InvalidPadding);
        }
        self.consume(n);
        Ok(())
    }
}
