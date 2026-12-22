//! The DEFLATE decoding state machine (RFC 1951).
//!
//! [`Core::run`] decodes into an output slice whose prefix `out[..op]`
//! already holds output of the same stream, so matches reach it directly;
//! older history comes from a [`Window`]. The streaming decoder passes a
//! fresh slice on every call and keeps the window up to date; the one-shot
//! decoder passes one growing buffer and an empty window.
//!
//! Every step either completes or leaves the state untouched, so the input
//! and output can be split anywhere. Input is taken one byte at a time
//! here, only when the step needs more bits, and the fast loop and the
//! code length reader give back the whole bytes they read ahead. So the
//! bits held between calls always belong to the next step, and the bytes
//! after the end of the stream stay unconsumed for a container trailer.

use alloc::boxed::Box;

use super::DecodeError;
use super::fast::{IN_MARGIN, copy_match};
use super::huffman::{
    self, DIST_BITS, DIST_ENOUGH, DIST_TEMPLATES, END_OF_BLOCK, EXCEPTIONAL, Kind, LITERAL,
    LITLEN_BITS, LITLEN_ENOUGH, LITLEN_TEMPLATES, PRECODE_BITS, PRECODE_ENOUGH, PRECODE_TEMPLATES,
    code_bits, mask, peek, total_bits, value,
};
use super::window::Window;

/// The order of the code length code lengths (RFC 1951 3.2.7).
const PRECODE_ORDER: [u8; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// What the decoder reports when it stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Status {
    /// The stream is complete; the bytes after it were not consumed.
    Done,
    /// All input was consumed and the stream needs more.
    NeedsInput,
    /// The output is full and the stream has more output.
    NeedsOutput,
}

/// Where the decoder stands in the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    /// Before a block header.
    Header,
    /// Before the length fields of a stored block.
    StoredLength,
    /// Inside a stored block, with this many bytes left.
    Stored(usize),
    /// Before the counts of a dynamic block.
    DynamicHeader,
    /// Reading the code length code lengths; this many were read.
    Precode(usize),
    /// Reading the code lengths; this many were read.
    Lengths(usize),
    /// Decoding the compressed data of a block.
    Body,
    /// A match that did not fit the output.
    Copy { len: usize, dist: usize },
    /// After the last block.
    Done,
}

/// The decoding tables and code lengths of the current block.
#[derive(Clone)]
pub(super) struct Tables {
    pub(super) litlen: [u32; LITLEN_ENOUGH],
    pub(super) dist: [u32; DIST_ENOUGH],
    precode: [u32; PRECODE_ENOUGH],
    lens: [u8; 288 + 32],
    precode_lens: [u8; 19],
}

/// The decoder state without the history window.
#[derive(Clone)]
pub(crate) struct Core {
    pub(super) state: State,
    /// The current block is the last one.
    last: bool,
    /// Input bits not consumed yet, least significant first.
    pub(super) bits: u64,
    /// The number of valid bits in `bits`; the bits above are zero.
    pub(super) count: u32,
    pub(super) tables: Box<Tables>,
    /// The tables hold the fixed code.
    fixed: bool,
    hlit: usize,
    hdist: usize,
    hclen: usize,
    /// The farthest distance a match may reach.
    pub(super) ceiling: usize,
}

impl core::fmt::Debug for Core {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Core")
            .field("state", &self.state)
            .field("last", &self.last)
            .field("count", &self.count)
            .field("ceiling", &self.ceiling)
            .finish_non_exhaustive()
    }
}

impl Core {
    pub(crate) fn new(ceiling: usize) -> Self {
        Self {
            state: State::Header,
            last: false,
            bits: 0,
            count: 0,
            tables: Box::new(Tables {
                litlen: [0; LITLEN_ENOUGH],
                dist: [0; DIST_ENOUGH],
                precode: [0; PRECODE_ENOUGH],
                lens: [0; 288 + 32],
                precode_lens: [0; 19],
            }),
            fixed: false,
            hlit: 0,
            hdist: 0,
            hclen: 0,
            ceiling,
        }
    }

    /// Restarts at the beginning of a stream; keeps the tables.
    pub(crate) fn reset(&mut self, ceiling: usize) {
        self.state = State::Header;
        self.last = false;
        self.bits = 0;
        self.count = 0;
        self.ceiling = ceiling;
    }

    pub(crate) fn is_done(&self) -> bool {
        self.state == State::Done
    }

    /// Whether the decoder is before a block.
    #[cfg(feature = "std")]
    pub(super) fn is_between_blocks(&self) -> bool {
        self.state == State::Header
    }

    /// Whether the decoder is before a block that starts at a byte of the
    /// input, with nothing left in the bit buffer.
    #[cfg(feature = "std")]
    pub(super) fn is_aligned(&self) -> bool {
        self.state == State::Header && self.count == 0
    }

    /// Inside a stored block, takes up to `max` of its bytes straight
    /// from the input, for the caller to append to the output. Empty
    /// outside a stored block, and while bytes of the block are still in
    /// the bit buffer ([`Core::run`] copies those).
    pub(crate) fn take_stored<'a>(
        &mut self,
        input: &'a [u8],
        ip: &mut usize,
        max: usize,
    ) -> &'a [u8] {
        let State::Stored(left) = self.state else {
            return &[];
        };
        if self.count >= 8 {
            return &[];
        }
        let n = left.min(max).min(input.len() - *ip);
        let taken = &input[*ip..*ip + n];
        *ip += n;
        self.state = State::Stored(left - n);
        taken
    }

    /// Takes input bytes until `n` bits are available; false if the input
    /// runs out first.
    #[inline]
    fn need(&mut self, n: u32, input: &[u8], ip: &mut usize) -> bool {
        while self.count < n {
            let Some(&byte) = input.get(*ip) else {
                return false;
            };
            self.bits |= u64::from(byte) << self.count;
            self.count += 8;
            *ip += 1;
        }
        true
    }

    #[inline]
    fn consume(&mut self, n: u32) {
        self.bits >>= n;
        self.count -= n;
    }

    /// Decodes until the stream ends, the input runs out or the output is
    /// full. `out[..*op]` is earlier output of this stream.
    pub(crate) fn run(
        &mut self,
        input: &[u8],
        ip: &mut usize,
        out: &mut [u8],
        op: &mut usize,
        window: &Window,
    ) -> Result<Status, DecodeError> {
        loop {
            if let Some(status) = self.step(input, ip, out, op, window)? {
                return Ok(status);
            }
        }
    }

    /// One step of [`Core::run`]: a part of a block header or as much of
    /// the data of a block as possible. A step that reaches the end of a
    /// block goes no further. Returns the status to stop with, if any.
    #[inline(always)]
    pub(super) fn step(
        &mut self,
        input: &[u8],
        ip: &mut usize,
        out: &mut [u8],
        op: &mut usize,
        window: &Window,
    ) -> Result<Option<Status>, DecodeError> {
        match self.state {
            State::Header => {
                if !self.need(3, input, ip) {
                    return Ok(Some(Status::NeedsInput));
                }
                let header = self.bits & 7;
                self.consume(3);
                self.last = header & 1 != 0;
                self.state = match header >> 1 {
                    0 => {
                        let pad = self.count % 8;
                        self.consume(pad);
                        State::StoredLength
                    }
                    1 => {
                        self.load_fixed();
                        State::Body
                    }
                    2 => State::DynamicHeader,
                    _ => return Err(DecodeError::InvalidBlockType),
                };
            }
            State::StoredLength => {
                if !self.need(32, input, ip) {
                    return Ok(Some(Status::NeedsInput));
                }
                let len = self.bits & 0xffff;
                let nlen = (self.bits >> 16) & 0xffff;
                if len != !nlen & 0xffff {
                    return Err(DecodeError::StoredLengthMismatch);
                }
                self.consume(32);
                self.state = State::Stored(len as usize);
            }
            State::Stored(left) => {
                if left == 0 {
                    self.end_block(ip);
                    return Ok(None);
                }
                if *op == out.len() {
                    return Ok(Some(Status::NeedsOutput));
                }
                let mut left = left;
                // Whole bytes still in the bit buffer come first.
                while left > 0 && self.count >= 8 && *op < out.len() {
                    out[*op] = self.bits as u8;
                    self.consume(8);
                    *op += 1;
                    left -= 1;
                }
                let n = left.min(out.len() - *op).min(input.len() - *ip);
                out[*op..*op + n].copy_from_slice(&input[*ip..*ip + n]);
                *op += n;
                *ip += n;
                left -= n;
                self.state = State::Stored(left);
                if left > 0 {
                    return Ok(Some(if *op == out.len() {
                        Status::NeedsOutput
                    } else {
                        Status::NeedsInput
                    }));
                }
            }
            State::DynamicHeader => {
                if !self.need(14, input, ip) {
                    return Ok(Some(Status::NeedsInput));
                }
                let v = self.bits as usize;
                self.hlit = 257 + (v & 31);
                self.hdist = 1 + ((v >> 5) & 31);
                self.hclen = 4 + ((v >> 10) & 15);
                if self.hlit > 286 || self.hdist > 30 {
                    return Err(DecodeError::TooManySymbols);
                }
                self.consume(14);
                self.tables.precode_lens = [0; 19];
                self.state = State::Precode(0);
            }
            State::Precode(i) => {
                if i == self.hclen {
                    let t = &mut *self.tables;
                    huffman::build(
                        &mut t.precode,
                        &t.precode_lens,
                        PRECODE_BITS,
                        &PRECODE_TEMPLATES,
                        Kind::Precode,
                    )?;
                    self.state = State::Lengths(0);
                    return Ok(None);
                }
                if !self.need(3, input, ip) {
                    return Ok(Some(Status::NeedsInput));
                }
                let sym = usize::from(PRECODE_ORDER[i]);
                self.tables.precode_lens[sym] = (self.bits & 7) as u8;
                self.consume(3);
                self.state = State::Precode(i + 1);
            }
            State::Lengths(i) => {
                if input.len() - *ip >= 8 && i < self.hlit + self.hdist {
                    self.fast_lengths(i, input, ip)?;
                    return Ok(None);
                }
                if !self.read_length(i, input, ip)? {
                    return Ok(Some(Status::NeedsInput));
                }
            }
            State::Body => {
                if input.len() - *ip >= IN_MARGIN {
                    if self.fast_any(input, ip, out, op, window)? {
                        self.end_block(ip);
                        return Ok(None);
                    }
                    if self.state != State::Body {
                        // A match that did not fit.
                        return Ok(None);
                    }
                }
                return self.slow_step(input, ip, out, op, window);
            }
            State::Copy { len, dist } => {
                let room = out.len() - *op;
                if room == 0 {
                    return Ok(Some(Status::NeedsOutput));
                }
                let n = len.min(room);
                copy_any(out, *op, dist, n, window);
                *op += n;
                if n < len {
                    self.state = State::Copy { len: len - n, dist };
                    return Ok(Some(Status::NeedsOutput));
                }
                self.state = State::Body;
            }
            State::Done => return Ok(Some(Status::Done)),
        }
        Ok(None)
    }

    /// Ends a block; after the last one, drops the padding bits and gives
    /// back the whole bytes read ahead.
    pub(super) fn end_block(&mut self, ip: &mut usize) {
        if !self.last {
            self.state = State::Header;
            return;
        }
        let back = ((self.count / 8) as usize).min(*ip);
        *ip -= back;
        self.bits = 0;
        self.count = 0;
        self.state = State::Done;
    }

    /// Prepares the fixed code tables.
    fn load_fixed(&mut self) {
        if self.fixed {
            return;
        }
        let t = &mut *self.tables;
        let litlen = huffman::fixed_litlen_lengths();
        // The fixed codes are complete: building them cannot fail.
        let built = huffman::build(
            &mut t.litlen,
            &litlen,
            LITLEN_BITS,
            &LITLEN_TEMPLATES,
            Kind::Symbols,
        )
        .and_then(|_| {
            huffman::build(
                &mut t.dist,
                &[5; 32],
                DIST_BITS,
                &DIST_TEMPLATES,
                Kind::Symbols,
            )
        });
        self.fixed = built.is_ok();
    }

    /// Reads code length instructions from the `i`th length on while at
    /// least eight input bytes remain, refilling the bit buffer eight
    /// bytes at a time; gives back the whole bytes it read ahead.
    fn fast_lengths(&mut self, i: usize, input: &[u8], ip: &mut usize) -> Result<(), DecodeError> {
        let total = self.hlit + self.hdist;
        let t = &mut *self.tables;
        let (mut bits, mut count) = (self.bits, self.count);
        let (mut i, mut at) = (i, *ip);
        let first = at;
        let result = 'refill: loop {
            if i == total || input.len() - at < 8 {
                break Ok(());
            }
            let mut word = [0u8; 8];
            word.copy_from_slice(&input[at..at + 8]);
            bits |= u64::from_le_bytes(word) << count;
            at += ((63 - count) >> 3) as usize;
            count |= 56;
            // An instruction takes at most 7 + 7 bits: four fit.
            for _ in 0..4 {
                let entry = t.precode[(bits & mask(PRECODE_BITS)) as usize];
                let n = total_bits(entry);
                let extra = ((bits & mask(n)) >> code_bits(entry)) as usize;
                bits >>= n;
                count -= n;
                let sym = value(entry) as u8;
                if sym < 16 {
                    t.lens[i] = sym;
                    i += 1;
                } else {
                    let (fill, run) = match sym {
                        16 if i == 0 => break 'refill Err(DecodeError::InvalidRepeat),
                        16 => (t.lens[i - 1], 3 + extra),
                        17 => (0, 3 + extra),
                        _ => (0, 11 + extra),
                    };
                    if i + run > total {
                        break 'refill Err(DecodeError::InvalidRepeat);
                    }
                    t.lens[i..i + run].fill(fill);
                    i += run;
                }
                if i == total {
                    break 'refill Ok(());
                }
            }
        };
        let back = ((count >> 3) as usize).min(at - first);
        at -= back;
        count -= (back as u32) << 3;
        self.bits = bits & mask(count);
        self.count = count;
        *ip = at;
        self.state = State::Lengths(i);
        result
    }

    /// Reads one code length instruction; false if more input is needed.
    fn read_length(&mut self, i: usize, input: &[u8], ip: &mut usize) -> Result<bool, DecodeError> {
        let total = self.hlit + self.hdist;
        if i == total {
            self.load_dynamic()?;
            self.state = State::Body;
            return Ok(true);
        }
        let entry = loop {
            let precode = &self.tables.precode;
            match peek(precode, PRECODE_BITS, self.bits, self.count) {
                Some((e, _)) if total_bits(e) <= self.count => break e,
                _ => {
                    if !self.need(self.count + 8, input, ip) {
                        return Ok(false);
                    }
                }
            }
        };
        let saved = self.bits;
        self.consume(total_bits(entry));
        let sym = value(entry) as u8;
        let extra = ((saved & mask(total_bits(entry))) >> code_bits(entry)) as usize;
        let lens = &mut self.tables.lens;
        let (fill, n) = match sym {
            0..=15 => (sym, 1),
            16 => {
                if i == 0 {
                    return Err(DecodeError::InvalidRepeat);
                }
                (lens[i - 1], 3 + extra)
            }
            17 => (0, 3 + extra),
            _ => (0, 11 + extra),
        };
        if i + n > total {
            return Err(DecodeError::InvalidRepeat);
        }
        lens[i..i + n].fill(fill);
        self.state = State::Lengths(i + n);
        Ok(true)
    }

    /// Builds the tables of a dynamic block from its code lengths.
    fn load_dynamic(&mut self) -> Result<(), DecodeError> {
        let t = &mut *self.tables;
        let (litlen, dist) = t.lens[..self.hlit + self.hdist].split_at(self.hlit);
        if litlen[256] == 0 {
            return Err(DecodeError::MissingEndOfBlock);
        }
        self.fixed = false;
        huffman::build(
            &mut t.litlen,
            litlen,
            LITLEN_BITS,
            &LITLEN_TEMPLATES,
            Kind::Symbols,
        )?;
        huffman::build(&mut t.dist, dist, DIST_BITS, &DIST_TEMPLATES, Kind::Symbols)?;
        Ok(())
    }

    /// Decodes one literal, match or end of block, taking input one byte
    /// at a time. Returns the status to stop with, if any.
    fn slow_step(
        &mut self,
        input: &[u8],
        ip: &mut usize,
        out: &mut [u8],
        op: &mut usize,
        window: &Window,
    ) -> Result<Option<Status>, DecodeError> {
        loop {
            let t = &*self.tables;
            let Some((entry, pre)) = peek(&t.litlen, LITLEN_BITS, self.bits, self.count) else {
                if !self.need(self.count + 8, input, ip) {
                    return Ok(Some(Status::NeedsInput));
                }
                continue;
            };
            if entry & LITERAL != 0 {
                if *op == out.len() {
                    return Ok(Some(Status::NeedsOutput));
                }
                out[*op] = value(entry) as u8;
                *op += 1;
                self.consume(pre + code_bits(entry));
                return Ok(None);
            }
            if entry & EXCEPTIONAL != 0 {
                if entry & END_OF_BLOCK != 0 {
                    self.consume(pre + code_bits(entry));
                    self.end_block(ip);
                    return Ok(None);
                }
                return Err(DecodeError::InvalidLiteralLength);
            }
            let len_bits = pre + total_bits(entry);
            if self.count < len_bits {
                if !self.need(self.count + 8, input, ip) {
                    return Ok(Some(Status::NeedsInput));
                }
                continue;
            }
            let len = value(entry) as usize
                + ((self.bits & mask(len_bits)) >> (pre + code_bits(entry))) as usize;
            let rest = self.bits >> len_bits;
            let avail = self.count - len_bits;
            let Some((d, dpre)) = peek(&t.dist, DIST_BITS, rest, avail) else {
                if !self.need(self.count + 8, input, ip) {
                    return Ok(Some(Status::NeedsInput));
                }
                continue;
            };
            if d & EXCEPTIONAL != 0 {
                return Err(DecodeError::InvalidDistance);
            }
            let dist_bits = dpre + total_bits(d);
            if avail < dist_bits {
                if !self.need(self.count + 8, input, ip) {
                    return Ok(Some(Status::NeedsInput));
                }
                continue;
            }
            let dist =
                value(d) as usize + ((rest & mask(dist_bits)) >> (dpre + code_bits(d))) as usize;
            if dist > self.ceiling || dist > *op + window.len() {
                return Err(DecodeError::DistanceTooFarBack);
            }
            self.consume(len_bits + dist_bits);
            self.state = State::Copy { len, dist };
            return Ok(None);
        }
    }
}

/// Copies a match whose source may start in the window.
pub(super) fn copy_any(out: &mut [u8], op: usize, dist: usize, len: usize, window: &Window) {
    if dist <= op {
        copy_match(out, op, dist, len);
        return;
    }
    let back = dist - op;
    let from_window = back.min(len);
    window.copy_back(back, &mut out[op..op + from_window]);
    if len > from_window {
        copy_match(out, op + from_window, dist, len - from_window);
    }
}
