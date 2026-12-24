//! The second step of a block: from the sorted bytes to the symbols that
//! are Huffman coded.
//!
//! Each byte becomes its place in a list of the byte values, to whose front
//! it then moves. So runs of a byte give zeros, and their lengths are
//! written in digits of value 1 and 2, the least one first. The other
//! places follow behind these two symbols, and the last symbol ends the
//! block.

use alloc::vec::Vec;

use super::runs::same;

/// The symbol of a digit 2; that of a digit 1 is 0.
const RUN_B: u16 = 1;

/// The digits of short runs, each one a symbol, for `length + 1` modulo 16:
/// its bits, the least one first.
const DIGITS: [[u16; 4]; 16] = {
    let mut digits = [[0; 4]; 16];
    let mut value = 0;
    while value < 16 {
        let mut bit = 0;
        while bit < 4 {
            digits[value][bit] = (value >> bit) as u16 & RUN_B;
            bit += 1;
        }
        value += 1;
    }
    digits
};

/// The symbols of a block.
pub(super) struct Symbols {
    /// The symbols are the first `len` ones; the rest is room.
    buffer: Vec<u16>,
    len: usize,
    /// Which byte values there are: a bit for each, the first one on top,
    /// in words of 16.
    pub(super) used: [u16; 16],
    /// The number of different symbols that the block may have: one for each
    /// byte value and two more.
    pub(super) alphabet: usize,
}

impl Symbols {
    pub(super) const fn new() -> Self {
        Self {
            buffer: Vec::new(),
            len: 0,
            used: [0; 16],
            alphabet: 0,
        }
    }

    pub(super) fn as_slice(&self) -> &[u16] {
        &self.buffer[..self.len]
    }

    /// The symbols of a block with these sorted bytes.
    pub(super) fn find(&mut self, last: &[u8]) {
        let mut present = [false; 256];
        for &byte in last {
            present[usize::from(byte)] = true;
        }
        let values = (0..=255).filter(|&byte| present[usize::from(byte)]);
        let values: Vec<u8> = values.collect();
        self.used = [0; 16];
        for byte in &values {
            self.used[usize::from(byte / 16)] |= 0x8000 >> (byte % 16);
        }
        self.alphabet = values.len() + 2;
        let mut list = List::new(&values);

        // Every byte gives at most one symbol. The margin is for whole
        // writes of four.
        let room = last.len() + 1 + DIGITS[0].len();
        if self.buffer.len() < room {
            self.buffer.resize(room, 0);
        }
        let out = &mut self.buffer[..room];
        let mut len = 0;
        let mut pos = 0;
        loop {
            let run = same(&last[pos..], list.front);
            pos += run;
            // The digits of the run are the bits of `run + 1` below its
            // highest one.
            let mut rest = run + 1;
            while rest >= 16 {
                out[len..len + 4].copy_from_slice(&DIGITS[rest % 16]);
                len += 4;
                rest /= 16;
            }
            out[len..len + 4].copy_from_slice(&DIGITS[rest]);
            len += rest.ilog2() as usize;
            let Some(&byte) = last.get(pos) else { break };
            pos += 1;
            out[len] = list.find(byte) + 1;
            len += 1;
        }
        out[len] = self.alphabet as u16 - 1;
        self.len = len + 1;
    }
}

/// The list of the byte values, the last one used in front.
///
/// The others are not kept in order. Each one has the time when it left the
/// front, and its place follows from the number of later ones. Those are
/// counted as bits.
struct List {
    front: u8,
    /// The time of each value.
    times: [u16; 256],
    /// The value of each time that counts.
    values: [u8; TIMES],
    /// A bit for each time that counts.
    bits: [u64; TIMES / 64],
    /// The number of these bits behind each word, a byte for each: there are
    /// at most 255 values that are not in front.
    behind: u64,
    /// The next time.
    now: usize,
}

/// The number of times before they start over: as many as the bits in eight
/// words.
const TIMES: usize = 8 * 64;

impl List {
    /// The list with these values, 1 to 256 of them.
    fn new(values: &[u8]) -> Self {
        let mut list = Self {
            front: values[0],
            times: [0; 256],
            values: [0; TIMES],
            bits: [0; TIMES / 64],
            behind: 0,
            now: 0,
        };
        let others = values[1..].iter().rev();
        for (time, &byte) in others.enumerate() {
            list.values[time] = byte;
        }
        list.start_over(values.len() - 1);
        list
    }

    /// Moves `byte`, which is in the list but not in front, to the front and
    /// returns the place that it had.
    #[inline(always)]
    fn find(&mut self, byte: u8) -> u16 {
        const ONES: u64 = u64::MAX / 255;
        if self.now == TIMES {
            self.renumber();
        }
        let time = usize::from(self.times[usize::from(byte)]) % TIMES;
        let (word, bit) = (time / 64, time % 64);
        let bits = self.bits[word];
        let later = (bits >> bit >> 1).count_ones() + (self.behind >> (8 * word) & 0xff) as u32;
        self.bits[word] = bits & !(1 << bit);

        let last = core::mem::replace(&mut self.front, byte);
        let now = self.now % TIMES;
        self.times[usize::from(last)] = now as u16;
        self.values[now] = last;
        self.bits[now / 64] |= 1 << (now % 64);
        // A bit has moved: one more is behind its old word and all others
        // up to the new one.
        self.behind += ONES << (8 * word) & ((1 << (8 * (now / 64))) - 1);
        self.now += 1;
        1 + later as u16
    }

    /// Gives the values the lowest times that keep their order.
    #[cold]
    fn renumber(&mut self) {
        let mut count = 0;
        for (word, mut bits) in self.bits.into_iter().enumerate() {
            while bits != 0 {
                let time = 64 * word + bits.trailing_zeros() as usize;
                self.values[count] = self.values[time];
                count += 1;
                bits &= bits - 1;
            }
        }
        self.start_over(count);
    }

    /// Makes the places of the first `count` of `values` their times.
    fn start_over(&mut self, count: usize) {
        for (time, &byte) in self.values[..count].iter().enumerate() {
            self.times[usize::from(byte)] = time as u16;
        }
        self.behind = 0;
        for (word, bits) in self.bits.iter_mut().enumerate() {
            let rest = count.saturating_sub(64 * word);
            let behind = rest.saturating_sub(64);
            *bits = ((1_u128 << (rest - behind)) - 1) as u64;
            self.behind |= (behind as u64) << (8 * word);
        }
        self.now = count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The symbols from the definition.
    fn symbols(last: &[u8]) -> Vec<u16> {
        let mut list: Vec<u8> = (0..=255).filter(|byte| last.contains(byte)).collect();
        let end = list.len() as u16 + 1;
        let (mut symbols, mut zeros) = (Vec::new(), 0);
        for &byte in last.iter().chain([&0]) {
            let place = list.iter().position(|&b| b == byte).unwrap_or(0);
            if place == 0 && symbols.len() + zeros < last.len() {
                zeros += 1;
                continue;
            }
            // Digits 1 and 2, the least one first.
            while zeros > 0 {
                let digit = 2 - zeros % 2;
                symbols.push(digit as u16 - 1);
                zeros = (zeros - digit) / 2;
            }
            symbols.push(place as u16 + 1);
            list.remove(place);
            list.insert(0, byte);
        }
        *symbols.last_mut().unwrap() = end;
        symbols
    }

    fn check(last: &[u8]) {
        let mut found = Symbols::new();
        // The memory of another block does not matter.
        found.find(&[3; 500]);
        found.find(last);
        assert!(found.as_slice() == symbols(last), "{}", last.len());
        for byte in 0..=255 {
            let used = found.used[usize::from(byte / 16)] >> (15 - byte % 16) & 1;
            assert_eq!(used == 1, last.contains(&byte));
        }
    }

    #[test]
    fn a_run_in_digits() {
        // 1, 2, 11, 21, 12, 22, 111 ..., the least digit first.
        for (len, digits) in [
            (1, &[0][..]),
            (2, &[1]),
            (3, &[0, 0]),
            (4, &[1, 0]),
            (5, &[0, 1]),
            (6, &[1, 1]),
            (7, &[0, 0, 0]),
            (15, &[0, 0, 0, 0]),
            (30, &[1, 1, 1, 1]),
            (31, &[0, 0, 0, 0, 0]),
            (
                900_000,
                &[1, 0, 0, 0, 0, 1, 0, 1, 1, 1, 0, 1, 1, 1, 0, 1, 1, 0, 1],
            ),
        ] {
            let mut found = Symbols::new();
            found.find(&vec![5; len]);
            let (end, digits_found) = found.as_slice().split_last().unwrap();
            let value = digits.iter().rev().fold(0, |n, digit| 2 * n + digit + 1);
            assert_eq!(value, len as u32, "a wrong test");
            assert!(
                digits_found
                    .iter()
                    .zip(digits)
                    .all(|(a, b)| u32::from(*a) == *b)
            );
            assert_eq!((digits_found.len(), *end), (digits.len(), 2));
        }
    }

    #[test]
    fn every_place_in_the_list() {
        for values in [1, 2, 7, 8, 9, 15, 16, 17, 18, 100, 256] {
            // The values take turns, then come back after 1, 2, 3 ... others.
            let mut last: Vec<u8> = (0..3 * values).map(|i| (i % values) as u8).collect();
            for back in 1..values {
                last.push(last[last.len() - back]);
                last.push(last[last.len() - 1]);
            }
            check(&last);
        }
    }

    #[test]
    fn times_start_over_in_a_long_block() {
        let mut state = 1_u32;
        let last: Vec<u8> = (0..150_000)
            .map(|_| {
                state = state.wrapping_mul(0x915f_77f5).wrapping_add(1);
                (state >> 24) as u8
            })
            .collect();
        check(&last);
    }
}
