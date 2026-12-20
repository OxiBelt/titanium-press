//! The fast decoding loop and the match copies.
//!
//! The loop runs while at least [`IN_MARGIN`] input bytes and
//! [`OUT_MARGIN`] output bytes remain, so that it can refill the bit
//! buffer eight bytes at a time and copy matches in 16-byte chunks that
//! may write past the end of the match, from the output or from the
//! window, without checking either end per symbol. The same loop in its
//! exact mode decodes the last output bytes of a buffer: it still
//! refills eight bytes at a time but decodes one symbol per refill and
//! copies exactly. Near the end of the input the state machine decodes
//! one symbol at a time instead.

use super::DecodeError;
use super::huffman::{
    DIST_BITS, END_OF_BLOCK, EXCEPTIONAL, LITERAL, LITLEN_BITS, SUBTABLE, code_bits, mask,
    total_bits, value,
};
use super::inflate::{Core, State, copy_any};
use super::window::Window;

/// Input bytes the loop needs: two refills of eight bytes, the first of
/// which advances by at most seven.
pub(super) const IN_MARGIN: usize = 15;
/// Output bytes the loop needs: two literals, a match of 258 bytes and the
/// overrun of its last chunk.
pub(crate) const OUT_MARGIN: usize = 2 + 258 + 16 + 4;

/// The backend of the decoding loop now ([`crate::accel`]).
pub(crate) fn backend() -> crate::accel::Backend {
    crate::accel::select::<()>(&[]).map_or(crate::accel::Backend::PORTABLE, |(b, ())| b)
}

/// Loads eight little-endian bytes.
#[inline(always)]
fn load_u64(input: &[u8], at: usize) -> u64 {
    let mut word = [0u8; 8];
    word.copy_from_slice(&input[at..at + 8]);
    u64::from_le_bytes(word)
}

impl Core {
    /// Decodes literals and matches while the margins allow. Returns
    /// whether it stopped at the end of the block.
    ///
    /// With `EXACT`, the loop needs only the input margin: it decodes one
    /// symbol per refill and copies matches exactly until the output is
    /// full, leaving a match that does not fit in [`State::Copy`]. It
    /// decodes the end of a buffer too short for the fast loop, such as
    /// the last [`OUT_MARGIN`] bytes of every streaming call.
    pub(super) fn fast<const EXACT: bool>(
        &mut self,
        input: &[u8],
        ip: &mut usize,
        out: &mut [u8],
        op: &mut usize,
        window: &Window,
    ) -> Result<bool, DecodeError> {
        let litlen = &self.tables.litlen;
        let dists = &self.tables.dist;
        let ceiling = self.ceiling;
        let history = window.len();
        let mut bits = self.bits;
        let mut count = self.count;
        let mut i = *ip;
        let mut o = *op;
        let first = i;
        let out_len = out.len();
        let margin = if EXACT { 1 } else { OUT_MARGIN };
        let mut rest = None;

        // Refills to at least 56 bits. The bytes above `count` are the
        // next input bytes, which the following refill ORs in again
        // unchanged.
        macro_rules! refill {
            () => {
                bits |= load_u64(input, i) << count;
                i += ((63 - count) >> 3) as usize;
                count |= 56;
            };
        }
        macro_rules! consume {
            ($n:expr) => {
                let n = $n;
                bits >>= n;
                count -= n;
            };
        }

        let result = loop {
            if input.len() - i < IN_MARGIN || out_len - o < margin {
                break Ok(false);
            }
            refill!();
            let mut entry = litlen[(bits & mask(LITLEN_BITS)) as usize];
            if entry & LITERAL != 0 {
                consume!(total_bits(entry));
                out[o] = value(entry) as u8;
                o += 1;
                if EXACT {
                    continue;
                }
                entry = litlen[(bits & mask(LITLEN_BITS)) as usize];
                if entry & LITERAL != 0 {
                    consume!(total_bits(entry));
                    out[o] = value(entry) as u8;
                    o += 1;
                    entry = litlen[(bits & mask(LITLEN_BITS)) as usize];
                    if entry & LITERAL != 0 {
                        consume!(total_bits(entry));
                        out[o] = value(entry) as u8;
                        o += 1;
                        continue;
                    }
                }
                // The peeked entry stays valid: a refill only adds bits
                // above the valid ones.
                refill!();
            }
            if entry & EXCEPTIONAL != 0 {
                if entry & SUBTABLE != 0 {
                    consume!(LITLEN_BITS);
                    let start = value(entry) as usize;
                    entry = litlen[start + (bits & mask(code_bits(entry))) as usize];
                    if entry & LITERAL != 0 {
                        consume!(total_bits(entry));
                        out[o] = value(entry) as u8;
                        o += 1;
                        continue;
                    }
                }
                if entry & END_OF_BLOCK != 0 {
                    consume!(code_bits(entry));
                    break Ok(true);
                }
                if entry & EXCEPTIONAL != 0 {
                    break Err(DecodeError::InvalidLiteralLength);
                }
            }
            // A length: its code and extra bits in one shift.
            let saved = bits;
            consume!(total_bits(entry));
            let len = value(entry) as usize
                + ((saved & mask(total_bits(entry))) >> code_bits(entry)) as usize;

            let mut d = dists[(bits & mask(DIST_BITS)) as usize];
            if d & EXCEPTIONAL != 0 {
                if d & SUBTABLE == 0 {
                    break Err(DecodeError::InvalidDistance);
                }
                consume!(DIST_BITS);
                let start = value(d) as usize;
                d = dists[start + (bits & mask(code_bits(d))) as usize];
                if d & EXCEPTIONAL != 0 {
                    break Err(DecodeError::InvalidDistance);
                }
            }
            let saved = bits;
            consume!(total_bits(d));
            let dist = value(d) as usize + ((saved & mask(total_bits(d))) >> code_bits(d)) as usize;

            if EXACT {
                if dist > ceiling || dist > o + history {
                    break Err(DecodeError::DistanceTooFarBack);
                }
                let n = len.min(out_len - o);
                copy_any(out, o, dist, n, window);
                o += n;
                if n < len {
                    rest = Some(State::Copy { len: len - n, dist });
                    break Ok(false);
                }
                continue;
            }
            if dist <= o {
                if dist > ceiling {
                    break Err(DecodeError::DistanceTooFarBack);
                }
                copy_chunked(out, o, dist, len);
            } else {
                if dist > ceiling || dist - o > history {
                    break Err(DecodeError::DistanceTooFarBack);
                }
                copy_from_window(out, o, dist, len, window);
            }
            o += len;
        };

        // Give back the whole bytes read ahead in this run; they are the
        // most recent bits.
        let back = ((count >> 3) as usize).min(i - first);
        i -= back;
        count -= (back as u32) << 3;
        bits &= mask(count);
        self.bits = bits;
        self.count = count;
        if let Some(state) = rest {
            self.state = state;
        }
        *ip = i;
        *op = o;
        result
    }
}

/// Copies a match whose source starts in the window (`dist > op`), in
/// chunks that may write up to 16 bytes past its end, like
/// [`copy_chunked`]. The chunks read only history of the current stream
/// ([`Window::cells_back`]): where a chunk would run past it, the rest
/// of the window part is copied exactly, and where the source wraps
/// around the end of the ring, the whole copy is exact.
#[inline(always)]
fn copy_from_window(out: &mut [u8], op: usize, dist: usize, len: usize, window: &Window) {
    let back = dist - op;
    let from_window = back.min(len);
    let src = window.cells_back(back);
    if src.len() < from_window {
        copy_any(out, op, dist, len, window);
        return;
    }
    let mut done = 0;
    while done < from_window {
        if done + 16 > src.len() {
            out[op + done..op + from_window].copy_from_slice(&src[done..from_window]);
            break;
        }
        out[op + done..op + done + 16].copy_from_slice(&src[done..done + 16]);
        done += 16;
    }
    if len > from_window {
        // The rest starts at the beginning of `out`, `dist` bytes back.
        copy_chunked(out, op + back, dist, len - back);
    }
}

/// Copies a match within `out` exactly (`dist <= op`): the source may
/// overlap the destination, which repeats the last `dist` bytes.
pub(super) fn copy_match(out: &mut [u8], op: usize, dist: usize, len: usize) {
    let src = op - dist;
    if dist >= len {
        out.copy_within(src..src + len, op);
    } else if dist == 1 {
        let byte = out[src];
        out[op..op + len].fill(byte);
    } else {
        // The bytes from `src` repeat with period `dist`, so each copy
        // can take twice as much as the previous one.
        let mut done = 0;
        while done < len {
            let n = (dist + done).min(len - done);
            out.copy_within(src..src + n, op + done);
            done += n;
        }
    }
}

/// Copies a match within `out` (`dist <= op`) in chunks that may write up
/// to 16 bytes past its end, which later output overwrites.
#[inline(always)]
fn copy_chunked(out: &mut [u8], op: usize, dist: usize, len: usize) {
    let end = op + len;
    let mut s = op - dist;
    let mut d = op;
    if dist >= 16 {
        loop {
            out.copy_within(s..s + 16, d);
            s += 16;
            d += 16;
            if d >= end {
                break;
            }
        }
    } else if dist >= 8 {
        loop {
            out.copy_within(s..s + 8, d);
            s += 8;
            d += 8;
            if d >= end {
                break;
            }
        }
    } else if dist == 1 {
        let byte = out[s];
        out[d..d + len].fill(byte);
    } else {
        // Repeat the pattern of `dist` bytes over 16 bytes, then store it
        // with a stride of the largest multiple of `dist` up to 16.
        let mut pattern = [0u8; 16];
        pattern[..dist].copy_from_slice(&out[s..s + dist]);
        let mut have = dist;
        while have < 16 {
            let n = have.min(16 - have);
            pattern.copy_within(..n, have);
            have += n;
        }
        let stride = 16 - 16 % dist;
        loop {
            out[d..d + 16].copy_from_slice(&pattern);
            d += stride;
            if d >= end {
                break;
            }
        }
    }
}
