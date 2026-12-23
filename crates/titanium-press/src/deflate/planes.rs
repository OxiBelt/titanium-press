//! Decoding without the history: output in two planes.
//!
//! A decoder that starts in the middle of a stream does not know the
//! window, the 32 KiB of output before it, and so not the bytes that
//! matches copy from there. But it can tell where they come from. A byte
//! of its output is either known or the byte `i` of the window, for some
//! `i`, and 16 bits say which. [`Planes`] keeps them as two outputs of
//! the usual size:
//!
//! | Byte of the output | `low` | `high` |
//! |---|---|---|
//! | known, `v` | `v` | 0 |
//! | byte `i` of the window | `i % 256` | `128 + i / 256` |
//!
//! Both start with the window in this form. Every match is then a copy
//! within the output, and the same copy in both planes, so the decoding
//! loop writes them with its usual copies of bytes ([`super::fast`]).
//! The output may go on in other planes: these start with the last 32 KiB
//! of it instead ([`Planes::follow`]), so they refer to the same window.
//!
//! Once the window is known, a table with an entry for each pair of
//! `low` and `high` gives the bytes ([`History::fill`]). Only the last
//! 32 KiB of a part are needed to know the window of the next part
//! ([`History::follow`]), so the windows of many parts, one after the
//! other, take little time, and then all parts can be filled in at once.
//!
//! What a decoder checks does not depend on the bytes of the window. So
//! it finds in the two planes the errors that it would find with the
//! window, provided that there is a whole window.

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use super::fast::{IN_MARGIN, OUT_MARGIN};
use super::inflate::{Core, State, Status};
use super::window::Window;
use super::{DecodeError, WINDOW_SIZE};

/// The output of a decoder that does not know its window.
pub(super) struct Planes {
    low: Vec<u8>,
    high: Vec<u8>,
    /// The end of the output in both planes, which starts after the
    /// window.
    end: usize,
    /// The length of the output in other planes that came before.
    earlier: usize,
}

impl Planes {
    /// Room for `len` bytes of output.
    pub(super) fn new(len: usize) -> Self {
        let size = WINDOW_SIZE + len;
        let mut planes = Self {
            low: vec![0; size],
            high: vec![0; size],
            end: WINDOW_SIZE,
            earlier: 0,
        };
        planes.forget_window();
        planes
    }

    /// Fills the window with the references to its own bytes.
    fn forget_window(&mut self) {
        let window = self.low.iter_mut().zip(&mut self.high).take(WINDOW_SIZE);
        for (i, (low, high)) in window.enumerate() {
            [*low, *high] = (0x8000 | i as u16).to_le_bytes();
        }
    }

    /// Drops the output, for that of another decoder that does not know
    /// its window.
    pub(super) fn clear(&mut self) {
        self.rewind();
        // Nothing but `follow` ever writes to the window.
        if self.earlier > 0 {
            self.earlier = 0;
            self.forget_window();
        }
    }

    /// Drops the output, but not what is known about the window.
    pub(super) fn rewind(&mut self) {
        self.end = WINDOW_SIZE;
    }

    /// Drops the output, for that which goes on after the one in `before`.
    pub(super) fn follow(&mut self, before: &Self) {
        let last = before.end - WINDOW_SIZE..before.end;
        self.low[..WINDOW_SIZE].copy_from_slice(&before.low[last.clone()]);
        self.high[..WINDOW_SIZE].copy_from_slice(&before.high[last]);
        self.earlier = before.earlier + before.len();
        self.rewind();
    }

    /// The length of the output.
    pub(super) fn len(&self) -> usize {
        self.end - WINDOW_SIZE
    }

    /// Both planes, with the window before the output.
    #[cfg(test)]
    pub(super) fn into_parts(mut self) -> (Vec<u8>, Vec<u8>) {
        self.low.truncate(self.end);
        self.high.truncate(self.end);
        (self.low, self.high)
    }

    /// Whether there is too little room left for the decoding loop.
    pub(super) fn is_full(&self) -> bool {
        self.low.len() - self.end < OUT_MARGIN
    }

    /// Decodes with `core` up to the end of a block and returns whether it
    /// got there.
    ///
    /// Otherwise it stops close to the end of the input or of the room for
    /// output, where the decoding loop cannot go on. [`Core::run`] can,
    /// from the state in `core`, once the output so far is filled in.
    pub(super) fn decode_block(
        &mut self,
        core: &mut Core,
        input: &[u8],
        ip: &mut usize,
    ) -> Result<bool, DecodeError> {
        loop {
            if core.state == State::Body {
                if input.len() - *ip < IN_MARGIN || self.is_full() {
                    return Ok(false);
                }
                if core.fast_planes(input, ip, &mut self.low, &mut self.high, &mut self.end)? {
                    core.end_block(ip);
                    return Ok(true);
                }
                continue;
            }
            // The other steps write only the data of stored blocks.
            let start = self.end;
            let status = core.step(input, ip, &mut self.low, &mut self.end, &Window::EMPTY)?;
            self.high[start..self.end].fill(0);
            match status {
                Some(status) => return Ok(status == Status::Done),
                None if core.state == State::Header || core.is_done() => return Ok(true),
                None => {}
            }
        }
    }
}

/// The window before a part of the output, as the table that turns the two
/// planes of a byte into the byte.
#[derive(Clone)]
pub(super) struct History {
    /// The byte `v` at `v`, and the byte `i` of the window at
    /// `0x8000 | i`. No output refers to the entries between them.
    table: Box<[u8; 1 << 16]>,
    /// The length of the window: less than 32 KiB, at its end, if there
    /// is less output before the part.
    len: usize,
}

impl History {
    /// The history before all output.
    pub(super) fn new() -> Self {
        let table: Box<[u8]> = vec![0; 1 << 16].into_boxed_slice();
        let mut table: Box<[u8; 1 << 16]> =
            table.try_into().unwrap_or_else(|_| Box::new([0; 1 << 16]));
        for (byte, v) in table.iter_mut().zip(0..=255) {
            *byte = v;
        }
        Self { table, len: 0 }
    }

    /// The window.
    pub(super) fn window(&self) -> &[u8] {
        &self.table[self.table.len() - self.len..]
    }

    /// Moves on past `output`.
    pub(super) fn push(&mut self, output: &[u8]) {
        let window = &mut self.table[WINDOW_SIZE..];
        let new = &output[output.len().saturating_sub(WINDOW_SIZE)..];
        window.copy_within(new.len().., 0);
        window[WINDOW_SIZE - new.len()..].copy_from_slice(new);
        self.len = (self.len + new.len()).min(WINDOW_SIZE);
    }

    /// Sets the window to the one after `planes`, which refer to the
    /// window `before`.
    pub(super) fn follow(&mut self, before: &Self, planes: &Planes) {
        let last = planes.end - WINDOW_SIZE..planes.end;
        before.look_up(
            &planes.low[last.clone()],
            &planes.high[last],
            &mut self.table[WINDOW_SIZE..],
        );
        self.len = (before.len + planes.earlier + planes.len()).min(WINDOW_SIZE);
    }

    /// Writes the output in `planes`, which refer to this window, to
    /// `out`: as much as fits, from its byte `at` on.
    pub(super) fn fill(&self, planes: &Planes, at: usize, out: &mut [u8]) {
        let start = WINDOW_SIZE + at;
        let output = start..start + out.len();
        self.look_up(&planes.low[output.clone()], &planes.high[output], out);
    }

    /// Looks up every byte of `out` from its two planes.
    fn look_up(&self, low: &[u8], high: &[u8], out: &mut [u8]) {
        let table = &*self.table;
        let (outs, out_rest) = out.as_chunks_mut::<16>();
        let (lows, low_rest) = low.as_chunks::<16>();
        let (highs, high_rest) = high.as_chunks::<16>();
        for ((out, low), high) in outs.iter_mut().zip(lows).zip(highs) {
            // Often there are only known bytes.
            if u128::from_ne_bytes(*high) == 0 {
                *out = *low;
                continue;
            }
            let mut at = [0u16; 16];
            for (at, (&low, &high)) in at.iter_mut().zip(low.iter().zip(high)) {
                *at = u16::from_le_bytes([low, high]);
            }
            for (out, at) in out.iter_mut().zip(at) {
                *out = table[usize::from(at)];
            }
        }
        for (out, (&low, &high)) in out_rest.iter_mut().zip(low_rest.iter().zip(high_rest)) {
            *out = table[usize::from(u16::from_le_bytes([low, high]))];
        }
    }
}

#[cfg(test)]
mod tests;
