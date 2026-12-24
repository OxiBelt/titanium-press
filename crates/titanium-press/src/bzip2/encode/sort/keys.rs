//! The text as bits that compare like its bytes, and where its stars are.
//!
//! Every byte value that occurs gets a code of 1 to [`MAX_LEN`] bits, short
//! if it is frequent, with two properties: no code is the start of another
//! one, and a code sorts after the codes of all smaller values. Two coded
//! texts then compare bit by bit like the texts do byte by byte, because the
//! codes of their first different bytes differ in a bit that both have.
//!
//! This is worth the work since 64 bits are compared at once: that is 10 to
//! 30 bytes of most data in the code and 8 without it.

use alloc::vec::Vec;

use super::at_least;

/// The longest code. Four codes and a part of a byte fit in 64 bits.
pub(super) const MAX_LEN: u32 = 14;
/// The bytes that are coded once more after the end of the text, so that
/// 72 bits can be read from every place. A code has one bit at least.
const PAD: usize = 80;

/// How often every byte value occurs.
pub(super) fn histogram(text: &[u8]) -> [u32; 256] {
    // Four tables, since a run of a byte would wait for its counter.
    let mut parts = [[0u32; 256]; 4];
    let (chunks, rest) = text.as_chunks::<4>();
    for chunk in chunks {
        for (part, &byte) in parts.iter_mut().zip(chunk) {
            part[usize::from(byte)] += 1;
        }
    }
    for &byte in rest {
        parts[0][usize::from(byte)] += 1;
    }
    core::array::from_fn(|byte| parts.iter().map(|part| part[byte]).sum())
}

/// The code of a text.
pub(super) struct Code {
    /// For each byte value its code in the high bits and the length of it in
    /// the low six.
    codes: [u32; 256],
    /// The length of the coded text in bits.
    pub(super) total: usize,
}

impl Code {
    /// The code for a text with these `counts`, of which two or more are not
    /// 0.
    ///
    /// The values are cut in two parts again and again, each time as near as
    /// possible to the middle of their counts. The codes of the lower part go
    /// on with a 0, the others with a 1.
    pub(super) fn new(counts: &[u32; 256]) -> Self {
        let mut codes = [0; 256];
        let mut total = 0;
        let mut values = [0u8; 256];
        // The count of all values before each one.
        let mut sums = [0u32; 257];
        let mut used = 0;
        for (value, &count) in (0..=u8::MAX).zip(counts) {
            if count > 0 {
                values[used] = value;
                sums[used + 1] = sums[used] + count;
                used += 1;
            }
        }
        // Parts with the common start of their codes and its length. There is
        // one for each length and the next one to cut at most.
        let mut parts = [(0, 0, 0u32, 0); MAX_LEN as usize + 1];
        parts[0].1 = used;
        let mut open = 1;
        while open > 0 {
            open -= 1;
            let (from, to, code, len) = parts[open];
            let weight = sums[to] - sums[from];
            if to - from == 1 {
                codes[usize::from(values[from])] = code | len;
                total += (weight * len) as usize;
                continue;
            }
            let middle = sums[from] + weight / 2;
            let mut cut = from + sums[from..to].partition_point(|&sum| sum < middle);
            if cut > from && middle - sums[cut - 1] < sums[cut] - middle {
                cut -= 1;
            }
            // No part may be empty or have more values than there are codes.
            let most = 1 << (MAX_LEN - len - 1);
            let low = (from + 1).max(to.saturating_sub(most));
            cut = cut.clamp(low, (to - 1).min(from + most));
            parts[open] = (cut, to, code | 1 << (31 - len), len + 1);
            parts[open + 1] = (from, cut, code, len + 1);
            open += 2;
        }
        Self { codes, total }
    }

    /// The code of a byte in the high bits of a word, and its length.
    #[inline(always)]
    pub(super) fn get(&self, byte: u8) -> (u64, u32) {
        let code = self.codes[usize::from(byte)];
        (u64::from(code & !63) << 32, code & 63)
    }
}

/// Writes the coded text to `packed` and finds the stars.
///
/// `text` begins at a star, which counts as the one after the end here and
/// has the number 0. The other stars have numbers from there to the start of
/// the text, so that a later star has a smaller number. For each of them
/// `places` and `spots` get the byte and the bit where it begins. The result
/// is the number of stars, at most half of the length.
pub(super) fn scan(
    text: &[u8],
    code: &Code,
    packed: &mut Vec<u8>,
    places: &mut [u32],
    spots: &mut [u32],
) -> usize {
    let len = text.len();
    let pad = |i: usize| code.get(text[i % len]);
    let mut at = code.total + (0..PAD).map(|i| pad(i).1 as usize).sum::<usize>();
    let packed = at_least(packed, at / 8 + 17);
    // The first 64 bits of the coded text from `at` on. They are written so
    // often that each write goes on where the last one began.
    let mut window = 0;
    let mut store = |window: u64, at: usize| {
        packed[at / 8..at / 8 + 8].copy_from_slice(&(window >> (at % 8)).to_be_bytes());
    };
    for i in (0..PAD).rev() {
        let (code, bits) = pad(i);
        window = window >> bits | code;
        at -= bits as usize;
        store(window, at);
    }

    let mut at = at as u32;
    let mut place = len as u32;
    let mut count = 0;
    // The rotation that starts at `place`.
    let mut next = u32::from(text[0]);
    let mut small = 1;
    let mut step = |byte: u8| {
        let this = u32::from(byte);
        // If the bytes are equal, both rotations are of the same kind.
        let this_small = u32::from(this < next + small);
        places[count] = place;
        spots[count] = at;
        count += (small & !this_small) as usize;
        place -= 1;
        next = this;
        small = this_small;
        let (code, bits) = code.get(byte);
        window = window >> bits | code;
        at -= bits;
        (window, at as usize)
    };
    let (rest, chunks) = text.as_rchunks::<4>();
    for &[a, b, c, d] in chunks.iter().rev() {
        step(d);
        step(c);
        step(b);
        let (window, at) = step(a);
        store(window, at);
    }
    for &byte in rest.iter().rev() {
        let (window, at) = step(byte);
        store(window, at);
    }
    count
}

/// A coded text and its stars.
pub(super) struct Coded<'a> {
    pub(super) bits: &'a [u8],
    /// The length of the text in bits.
    pub(super) end: usize,
    /// The bit where each star starts, from the last star to the first.
    pub(super) spots: &'a [u32],
}

impl Coded<'_> {
    /// The bits that [`Self::ahead`] returns.
    pub(super) const WORD: u32 = 57;

    /// The first 64 bits of the rotation that starts at the bit `spot`.
    #[inline(always)]
    pub(super) fn first(&self, spot: u32) -> u64 {
        let at = spot as usize;
        match self
            .bits
            .get(at / 8..at / 8 + 9)
            .and_then(<[u8]>::first_chunk::<9>)
        {
            Some([word @ .., last]) => {
                u64::from_be_bytes(*word) << (at % 8) | u64::from(*last) >> (8 - at % 8)
            }
            None => 0,
        }
    }

    /// The next bits of a star after its first `depth` ones, which are fewer
    /// than the text has. Up to seven of the lowest bits are 0 instead.
    #[inline(always)]
    pub(super) fn ahead(&self, star: usize, depth: usize) -> u64 {
        let at = self.spots[star] as usize + depth;
        let at = if at >= self.end { at - self.end } else { at };
        match self
            .bits
            .get(at / 8..at / 8 + 8)
            .and_then(<[u8]>::first_chunk::<8>)
        {
            Some(word) => u64::from_be_bytes(*word) << (at % 8),
            None => 0,
        }
    }

    /// The number of bits from a star to the one that comes `skip` stars
    /// later, which are fewer than all stars.
    #[inline(always)]
    pub(super) fn distance(&self, star: usize, skip: usize) -> usize {
        let from = self.spots[star] as usize;
        match star.checked_sub(skip) {
            Some(later) => self.spots[later] as usize - from,
            None => self.spots[star + self.spots.len() - skip] as usize + self.end - from,
        }
    }
}
