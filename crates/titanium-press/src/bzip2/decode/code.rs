//! The Huffman codes of a block.
//!
//! A code is canonical: shorter codes come first, and codes of the same
//! length are in the order of their symbols. So a table indexed by the
//! next [`ROOT`] bits covers the short codes, and for each longer length
//! one comparison tells whether the code has it.

use super::super::{GROUP, MAX_CODE_LEN, MAX_SYMBOLS};
use super::bits::Bits;

/// The index width of the table.
const ROOT: u32 = 10;
/// The bits that hold every code.
const MAX_LEN: u32 = MAX_CODE_LEN as u32;

/// What a code stands for, ready for [`Column::push`].
///
/// | Bits | Meaning |
/// |---|---|
/// | 0..=4 | the length of the code |
/// | 5..=12 | the place in the move-to-front list, 0 for a digit |
/// | 13..=14 | 1 or 2 for the digit of that value, 0 for a place |
/// | 15 | the symbol ends the block, or no code has these bits |
///
/// [`Column::push`]: super::column::Column::push
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Entry(u16);

/// The bit of the last symbol of a block and of [`Entry::INVALID`].
const LAST: u16 = 1 << 15;

impl Entry {
    /// In a table, that the code is longer than [`ROOT`] bits.
    const LONGER: Self = Self(0);
    /// No code starts with these bits.
    pub(super) const INVALID: Self = Self(LAST | 1);

    /// The entry of `symbol` in an alphabet of `symbols`, with a code of
    /// `len` bits.
    const fn new(symbol: usize, symbols: usize, len: u8) -> Self {
        let meaning = if symbol < 2 {
            (symbol as u16 + 1) << 13
        } else if symbol + 1 < symbols {
            (symbol as u16 - 1) << 5
        } else {
            LAST | 1 << 5
        };
        Self(meaning | len as u16)
    }

    /// The bits of the code.
    #[inline]
    pub(super) const fn len(self) -> u32 {
        (self.0 & 31) as u32
    }

    /// The place of the byte in the list; a digit takes the byte in front.
    #[inline]
    pub(super) const fn place(self) -> u32 {
        (self.0 >> 5 & 0xff) as u32
    }

    /// The value of a digit, 1 or 2, or 0 for any other symbol.
    #[inline]
    pub(super) const fn digit(self) -> u32 {
        (self.0 >> 13 & 3) as u32
    }

    /// Whether the symbol ends the block or the code is invalid.
    #[inline]
    pub(super) const fn is_last(self) -> bool {
        self.0 & LAST != 0
    }
}

/// The decoding table of one code.
pub(super) struct Code {
    root: [Entry; 1 << ROOT],
    /// For each length, the first number of [`MAX_LEN`] bits that does not
    /// start with a code of that length or a shorter one.
    limits: [u32; MAX_CODE_LEN + 1],
    /// For each length, what to add to a code to get its index in `entries`.
    offsets: [u32; MAX_CODE_LEN + 1],
    /// The symbols in the order of their codes.
    entries: [Entry; MAX_SYMBOLS],
    /// Whether there are bits enough for all codes.
    valid: bool,
}

impl Code {
    /// The most input that [`Code::group`] reads: [`GROUP`] codes, and a
    /// word that starts before the last two of them end.
    const GROUP_BYTES: usize = 136;

    pub(super) const fn new() -> Self {
        Self {
            root: [Entry::LONGER; 1 << ROOT],
            limits: [0; MAX_CODE_LEN + 1],
            offsets: [0; MAX_CODE_LEN + 1],
            entries: [Entry::INVALID; MAX_SYMBOLS],
            valid: false,
        }
    }

    /// Whether the lengths gave a code. It need not use all bits.
    pub(super) const fn is_valid(&self) -> bool {
        self.valid
    }

    /// Makes the table of the code with these lengths, each from 1 to
    /// [`MAX_CODE_LEN`]. The last symbol ends the block.
    pub(super) fn set(&mut self, lengths: &[u8]) {
        let mut counts = [0u32; MAX_CODE_LEN + 1];
        for &len in lengths {
            counts[usize::from(len)] += 1;
        }
        // The first code of each length, as a number of MAX_LEN bits, and
        // the index of its symbol.
        let (mut code, mut index) = (0u32, 0u32);
        let mut places = [0u32; MAX_CODE_LEN + 1];
        for len in 1..=MAX_CODE_LEN {
            let width = MAX_LEN - len as u32;
            self.offsets[len] = index.wrapping_sub(code >> width);
            places[len] = index;
            index += counts[len];
            code += counts[len] << width;
            self.limits[len] = code;
        }
        self.valid = code <= 1 << MAX_LEN;
        if !self.valid {
            return;
        }
        for (symbol, &len) in lengths.iter().enumerate() {
            let place = &mut places[usize::from(len)];
            self.entries[*place as usize] = Entry::new(symbol, lengths.len(), len);
            *place += 1;
        }
        let mut filled = 0;
        for &entry in &self.entries[..lengths.len()] {
            if entry.len() > ROOT {
                break;
            }
            let end = filled + (1 << (ROOT - entry.len()));
            self.root[filled..end].fill(entry);
            filled = end;
        }
        self.root[filled..].fill(Entry::LONGER);
    }

    /// The code that starts with these [`MAX_CODE_LEN`] bits.
    #[inline]
    pub(super) fn entry(&self, bits: u32) -> Entry {
        let entry = self.root[(bits >> (MAX_LEN - ROOT)) as usize & ((1 << ROOT) - 1)];
        if entry == Entry::LONGER {
            self.longer(bits)
        } else {
            entry
        }
    }

    /// The same for a code that is longer than [`ROOT`] bits.
    #[cold]
    fn longer(&self, bits: u32) -> Entry {
        for len in ROOT as usize + 1..=MAX_CODE_LEN {
            if bits < self.limits[len] {
                let code = bits >> (MAX_LEN - len as u32);
                let index = code.wrapping_add(self.offsets[len]);
                return self.entries[index as usize % MAX_SYMBOLS];
            }
        }
        Entry::INVALID
    }

    /// Reads a whole group of codes. If the input may end before that, or
    /// one of the codes [is the last one](Entry::is_last), it returns
    /// `false` and reads nothing.
    #[inline]
    pub(super) fn group(&self, bits: &mut Bits<'_>, entries: &mut [Entry; GROUP]) -> bool {
        let Some(chunk) = bits.input[bits.pos..].first_chunk::<{ Self::GROUP_BYTES }>() else {
            return false;
        };
        let (mut word, mut count) = (bits.word, bits.count);
        let mut pos = 0;
        let mut all = 0;
        for pair in entries.as_chunks_mut::<2>().0 {
            // At least 56 bits, and at most 40 are used. The last word
            // starts after at most 48 codes and 63 bits, so it fits.
            let mut next = [0; 8];
            let at = pos & 127;
            next.copy_from_slice(&chunk[at..at + 8]);
            word |= u64::from_be_bytes(next) >> count;
            pos += (63 - count) as usize / 8;
            count |= 56;
            for slot in pair {
                let entry = self.entry((word >> (64 - MAX_LEN)) as u32);
                *slot = entry;
                all |= entry.0;
                word <<= entry.len();
                count -= entry.len();
            }
        }
        if all & LAST != 0 {
            return false;
        }
        bits.pos += pos;
        bits.count = count;
        bits.word = word & !(u64::MAX >> count);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bzip2::decode::bits::Left;

    /// The codes of `lengths` by the definition: numbers that go up with
    /// the length, then with the symbol.
    fn codes(lengths: &[u8]) -> Vec<u32> {
        let mut codes = vec![0; lengths.len()];
        let mut code = 0;
        for len in 1..=20 {
            code <<= 1;
            for (symbol, _) in lengths.iter().enumerate().filter(|&(_, &l)| l == len) {
                codes[symbol] = code;
                code += 1;
            }
        }
        codes
    }

    fn code(lengths: &[u8]) -> Code {
        let mut code = Code::new();
        // What an earlier table left does not matter.
        code.set(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 12]);
        code.set(lengths);
        code
    }

    impl Entry {
        /// The symbol, or 300 for the last one.
        fn symbol(self) -> usize {
            match (self.is_last(), self.digit()) {
                (true, _) => 300,
                (false, 0) => self.place() as usize + 1,
                (false, digit) => digit as usize - 1,
            }
        }
    }

    /// Lengths of a complete code with codes of up to 20 bits.
    fn steep() -> Vec<u8> {
        (1..=19).chain([20, 20]).rev().collect()
    }

    #[test]
    fn every_code_gives_its_symbol() {
        let flat = vec![8; 256];
        let mixed: Vec<u8> = (0..258).map(|i| if i % 3 == 0 { 7 } else { 11 }).collect();
        for lengths in [steep(), flat, mixed, vec![1, 2, 2], vec![2, 2, 2]] {
            let table = code(&lengths);
            assert!(table.is_valid());
            let last = lengths.len() - 1;
            for (symbol, bits) in codes(&lengths).into_iter().enumerate() {
                let len = u32::from(lengths[symbol]);
                let bits = bits << (20 - len);
                for rest in [0, (1 << (20 - len)) - 1] {
                    let entry = table.entry(bits | rest);
                    let symbol = if symbol == last { 300 } else { symbol };
                    assert_eq!((entry.symbol(), entry.len()), (symbol, len));
                }
            }
        }
    }

    #[test]
    fn unused_bits_are_invalid() {
        let table = code(&[2, 2, 2]);
        assert_eq!(table.entry(0b11 << 18), Entry::INVALID);
        let table = code(&[1, 12, 12]);
        assert_eq!(table.entry(0b1000_0000_0010 << 8), Entry::INVALID);
        assert!(Entry::INVALID.is_last());
    }

    #[test]
    fn too_many_codes_are_not_a_code() {
        assert!(!code(&[1, 1, 20]).is_valid());
        assert!(!code(&[1; 258]).is_valid());
        assert!(code(&[1, 2, 2]).is_valid());
    }

    /// Fifty codes as a group and one by one give the same.
    #[test]
    fn a_group_is_its_codes() {
        let lengths = steep();
        let table = code(&lengths);
        let codes = codes(&lengths);
        let mut wanted = Vec::new();
        let (mut stream, mut word, mut count) = (Vec::new(), 0u64, 0);
        for i in 0..GROUP {
            // All symbols but the last one, the longest ones first.
            let symbol = i * i % (lengths.len() - 1);
            let len = u32::from(lengths[symbol]);
            wanted.push(symbol);
            word = word << len | u64::from(codes[symbol]);
            count += len;
            while count >= 8 {
                count -= 8;
                stream.push((word >> count) as u8);
            }
        }
        stream.push((word << (8 - count)) as u8);
        let len = stream.len();
        stream.resize(len + 200, 0x5a);
        let mut bits = Bits::new(&stream, Left::default());
        let mut entries = [Entry::INVALID; GROUP];
        assert!(table.group(&mut bits, &mut entries));
        let symbols: Vec<usize> = entries.iter().map(|e| e.symbol()).collect();
        assert_eq!(symbols, wanted);
        let mut slow = Bits::new(&stream, Left::default());
        for &symbol in &wanted {
            let entry = table.entry(slow.peek(20).unwrap() as u32);
            assert_eq!(entry.symbol(), symbol);
            slow.skip(entry.len());
        }
        for _ in 0..20 {
            assert_eq!(bits.take(56).unwrap(), slow.take(56).unwrap());
        }
        // Too little input for any fifty codes.
        let mut bits = Bits::new(&stream[..135], Left::default());
        assert!(!table.group(&mut bits, &mut entries));
        assert_eq!(bits.consumed(), 0);
    }

    #[test]
    fn a_group_stops_at_the_end_of_the_block() {
        // The last symbol has the code 11.
        let table = code(&[1, 2, 2]);
        let mut stream = [0; 200];
        stream[6] = 0b0000_0011;
        let mut bits = Bits::new(&stream, Left::default());
        let mut entries = [Entry::INVALID; GROUP];
        assert!(table.group(&mut bits, &mut entries));
        assert!(!table.group(&mut Bits::new(&stream[1..], Left::default()), &mut entries));
        stream[0] = 0b1000_0000;
        let mut bits = Bits::new(&stream, Left::default());
        assert!(table.group(&mut bits, &mut entries));
        assert!(!table.group(&mut bits, &mut entries) || entries[0].symbol() == 1);
    }
}
