//! The sequences section of a block (RFC 8878 section 3.1.1.3.2).

use alloc::vec::Vec;

use super::bits::Backward;
use super::fse::{
    Alphabet, LENGTH_STATES, LITERAL_LENGTHS, LL_TABLE, MATCH_LENGTHS, ML_TABLE, OF_TABLE,
    OFFSET_STATES, OFFSETS, Table,
};
use crate::zstd::FormatError;
use crate::zstd::codes::MIN_MATCH;

/// Literals to copy and the match that follows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sequence {
    pub(crate) literals: u32,
    pub(crate) match_len: u32,
    /// How far back the match is, never 0.
    pub(crate) offset: u32,
}

/// The repeat offsets at the start of a frame (section 3.1.1.5).
pub(crate) const FIRST_OFFSETS: [u32; 3] = [1, 4, 8];

/// How a block gives one of its three tables: the values of
/// Symbol_Compression_Modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Predefined,
    Rle,
    Compressed,
    Repeat,
}

impl Mode {
    /// The lowest two bits of `bits`.
    const fn from_bits(bits: u8) -> Self {
        match bits & 3 {
            0 => Self::Predefined,
            1 => Self::Rle,
            2 => Self::Compressed,
            _ => Self::Repeat,
        }
    }
}

/// The header of a sequences section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Header {
    /// The number of sequences.
    pub(crate) count: usize,
    /// The modes of the tables for literal lengths, offsets and match
    /// lengths; there are none without sequences.
    pub(crate) modes: [Mode; 3],
    /// The bytes of the header.
    pub(crate) len: usize,
}

impl Header {
    /// Reads the header at the start of `section`, which must end after it
    /// if there are no sequences.
    pub(crate) fn read(section: &[u8]) -> Result<Self, FormatError> {
        let (count, len) = match *section {
            [first @ 0..=127, ..] => (usize::from(first), 1),
            [first @ 128..=254, second, ..] => {
                (usize::from(first - 128) << 8 | usize::from(second), 2)
            }
            [255, second, third, ..] => {
                let more = usize::from(second) | usize::from(third) << 8;
                (0x7F00 + more, 3)
            }
            _ => return Err(FormatError::Sequences),
        };
        if count == 0 {
            if len != section.len() {
                return Err(FormatError::Sequences);
            }
            let modes = [Mode::Repeat; 3];
            return Ok(Self { count, modes, len });
        }
        let modes = *section.get(len).ok_or(FormatError::Sequences)?;
        if modes & 3 != 0 {
            return Err(FormatError::Sequences);
        }
        Ok(Self {
            count,
            modes: [6, 4, 2].map(|shift| Mode::from_bits(modes >> shift)),
            len: len + 1,
        })
    }
}

/// The current table of one kind.
#[derive(Clone)]
struct Current<const N: usize> {
    from: From,
    table: Table<N>,
}

/// Where the current table is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum From {
    /// There is none.
    Nowhere,
    /// It is the predefined one.
    Predefined,
    /// It is the one of [`Current`].
    Here,
}

impl<const N: usize> Current<N> {
    const fn new() -> Self {
        Self {
            from: From::Nowhere,
            table: Table::new(),
        }
    }

    /// Reads the table of a block, and returns the bytes that it takes.
    #[inline]
    fn read(
        &mut self,
        mode: Mode,
        input: &[u8],
        alphabet: &Alphabet,
    ) -> Result<usize, FormatError> {
        let len = match mode {
            Mode::Predefined => {
                self.from = From::Predefined;
                return Ok(0);
            }
            Mode::Repeat if self.from == From::Nowhere => return Err(FormatError::MissingTable),
            Mode::Repeat => return Ok(0),
            Mode::Rle => {
                let symbol = *input.first().ok_or(FormatError::Sequences)?;
                self.table.repeat(symbol, alphabet)?;
                1
            }
            Mode::Compressed => self.table.read(input, alphabet)?,
        };
        self.from = From::Here;
        Ok(len)
    }

    /// The current table, which must exist.
    const fn get<'a>(&'a self, predefined: &'a Table<N>) -> &'a Table<N> {
        match self.from {
            From::Predefined => predefined,
            From::Here | From::Nowhere => &self.table,
        }
    }
}

/// The current tables of a frame.
#[derive(Clone)]
pub(crate) struct Tables {
    literal_lengths: Current<LENGTH_STATES>,
    offsets: Current<OFFSET_STATES>,
    match_lengths: Current<LENGTH_STATES>,
}

impl Tables {
    /// No tables: those of a frame without a dictionary.
    pub(crate) const fn new() -> Self {
        Self {
            literal_lengths: Current::new(),
            offsets: Current::new(),
            match_lengths: Current::new(),
        }
    }

    /// Forgets all tables.
    pub(crate) const fn clear(&mut self) {
        self.literal_lengths.from = From::Nowhere;
        self.offsets.from = From::Nowhere;
        self.match_lengths.from = From::Nowhere;
    }

    /// Reads the tables of a block, which follow the header of the section.
    /// Returns the bytes that they take.
    pub(crate) fn read(&mut self, modes: [Mode; 3], input: &[u8]) -> Result<usize, FormatError> {
        let [ll, of, ml] = modes;
        let mut len = self.literal_lengths.read(ll, input, &LITERAL_LENGTHS)?;
        len += self.offsets.read(of, &input[len..], &OFFSETS)?;
        len += self.match_lengths.read(ml, &input[len..], &MATCH_LENGTHS)?;
        Ok(len)
    }

    /// Reads the tables of a dictionary, which come in another order.
    pub(crate) fn read_dictionary(&mut self, input: &[u8]) -> Result<usize, FormatError> {
        let mode = Mode::Compressed;
        let mut len = self.offsets.read(mode, input, &OFFSETS)?;
        len += self
            .match_lengths
            .read(mode, &input[len..], &MATCH_LENGTHS)?;
        len += self
            .literal_lengths
            .read(mode, &input[len..], &LITERAL_LENGTHS)?;
        Ok(len)
    }

    /// Reads the table of number `kind`, in the order of [`Header::modes`],
    /// that a block gives, from what follows the header of the section.
    #[cfg(feature = "std")]
    pub(crate) fn read_one(
        &mut self,
        kind: usize,
        modes: [Mode; 3],
        input: &[u8],
    ) -> Result<(), FormatError> {
        // A mode that takes no bytes stands for the tables that the block
        // does not give.
        let modes = modes.map(|mode| match mode {
            Mode::Repeat => Mode::Predefined,
            mode => mode,
        });
        let mut all = Self::new();
        all.read(modes, input)?;
        match kind {
            0 => self.literal_lengths = all.literal_lengths,
            1 => self.offsets = all.offsets,
            _ => self.match_lengths = all.match_lengths,
        }
        Ok(())
    }

    /// Starts to decode the sequences of `stream` with the current tables.
    pub(crate) fn start<'a>(
        &'a self,
        stream: &'a [u8],
        offsets: [u32; 3],
    ) -> Result<Reader<'a>, FormatError> {
        let mut bits = Backward::new(stream)?;
        let ll_table = self.literal_lengths.get(&LL_TABLE);
        let of_table = self.offsets.get(&OF_TABLE);
        let ml_table = self.match_lengths.get(&ML_TABLE);
        let ll_state = bits.read(ll_table.log) as usize;
        let of_state = bits.read(of_table.log) as usize;
        let ml_state = bits.read(ml_table.log) as usize;
        Ok(Reader {
            bits,
            ll_table,
            of_table,
            ml_table,
            ll_state,
            of_state,
            ml_state,
            offsets,
        })
    }

    /// Decodes `count` sequences from `stream` into `sequences`, which held
    /// those of an earlier block. Updates the repeat offsets. Returns the
    /// total of the literal lengths and that of the match lengths.
    pub(crate) fn decode(
        &self,
        stream: &[u8],
        count: usize,
        offsets: &mut [u32; 3],
        sequences: &mut Vec<Sequence>,
    ) -> Result<(u64, u64), FormatError> {
        let mut reader = self.start(stream, *offsets)?;
        sequences.clear();
        sequences.reserve(count);
        let (mut literals, mut matches) = (0_u64, 0_u64);
        let mut valid = true;
        for left in (0..count).rev() {
            let sequence = reader.next(left == 0);
            valid &= sequence.offset != 0;
            literals += u64::from(sequence.literals);
            matches += u64::from(sequence.match_len);
            sequences.push(sequence);
        }
        if !valid {
            return Err(FormatError::Offset);
        }
        *offsets = reader.finish()?;
        Ok((literals, matches))
    }

    /// [`Tables::decode`] with offsets that may be [`UNKNOWN_OFFSETS`], and
    /// so may those of the sequences, which it appends.
    #[cfg(feature = "std")]
    pub(crate) fn decode_unknown(
        &self,
        stream: &[u8],
        count: usize,
        offsets: &mut [u32; 3],
        sequences: &mut Vec<Sequence>,
    ) -> Result<(u64, u64), FormatError> {
        let mut reader = self.start(stream, *offsets)?;
        sequences.reserve(count);
        let (mut literals, mut matches) = (0_u64, 0_u64);
        let mut valid = true;
        for left in (0..count).rev() {
            let (value, literal_len, match_len) = reader.values(left == 0);
            let offset = resolve(&mut reader.offsets, value, literal_len);
            valid &= offset != 0 && value < VALUES;
            literals += u64::from(literal_len);
            matches += u64::from(match_len);
            sequences.push(Sequence {
                literals: literal_len,
                match_len,
                offset,
            });
        }
        if !valid {
            return Err(FormatError::Offset);
        }
        *offsets = reader.finish()?;
        Ok((literals, matches))
    }
}

/// Stand for the three repeat offsets before the first block that a thread
/// decodes, which it does not know. A block can ask for an offset that is
/// one less, so each has numbers below it that belong to it: 2^28, more than
/// a thread decodes sequences at a time.
#[cfg(feature = "std")]
pub(crate) const UNKNOWN_OFFSETS: [u32; 3] = [0x9000_0000, 0xA000_0000, 0xB000_0000];

/// The values for offsets from here on are refused where offsets may be
/// unknown.
#[cfg(feature = "std")]
const VALUES: u32 = 1 << 31;

/// The offset that `offset` stands for, which may come from one of
/// [`UNKNOWN_OFFSETS`], once these are known. It is 0 if there is none.
#[cfg(feature = "std")]
#[inline(always)]
pub(crate) fn known_offset(offset: u32, known: [u32; 3]) -> u32 {
    if offset <= VALUES {
        return offset;
    }
    let index = (offset - VALUES - 1) as usize >> 28;
    match (UNKNOWN_OFFSETS.get(index), known.get(index)) {
        (Some(unknown), Some(known)) => known.saturating_sub(unknown - offset),
        _ => 0,
    }
}

/// The offset that `value` stands for in a sequence with this number of
/// literals, given the last three offsets, the most recent one first, which
/// it updates (section 3.1.1.5). It is 0 for a repeat offset that is.
#[inline(always)]
pub(super) fn resolve(offsets: &mut [u32; 3], value: u32, literals: u32) -> u32 {
    let [first, second, third] = *offsets;
    if value > 3 {
        *offsets = [value - 3, first, second];
        return value - 3;
    }
    match value + u32::from(literals == 0) {
        1 => first,
        2 => {
            *offsets = [second, first, third];
            second
        }
        3 => {
            *offsets = [third, first, second];
            third
        }
        _ => {
            let offset = first.wrapping_sub(1);
            *offsets = [offset, first, second];
            offset
        }
    }
}

/// Decodes the sequences of a block one after the other.
pub(crate) struct Reader<'a> {
    pub(super) bits: Backward<'a>,
    pub(super) ll_table: &'a Table<LENGTH_STATES>,
    pub(super) of_table: &'a Table<OFFSET_STATES>,
    pub(super) ml_table: &'a Table<LENGTH_STATES>,
    pub(super) ll_state: usize,
    pub(super) of_state: usize,
    pub(super) ml_state: usize,
    pub(super) offsets: [u32; 3],
}

impl Reader<'_> {
    /// The next sequence. No bits for the next states follow the last one.
    /// The offset is 0 if it is a repeat offset that is.
    #[inline(always)]
    pub(crate) fn next(&mut self, last: bool) -> Sequence {
        let (value, literals, match_len) = self.values(last);
        let offset = resolve(&mut self.offsets, value, literals);
        Sequence {
            literals,
            match_len,
            offset,
        }
    }

    /// The next sequence as it is stored: the value for the offset, the
    /// number of literals and the length of the match.
    #[inline(always)]
    fn values(&mut self, last: bool) -> (u32, u32, u32) {
        let bits = &mut self.bits;
        let ll = self.ll_table.cell(self.ll_state);
        let of = self.of_table.cell(self.of_state);
        let ml = self.ml_table.cell(self.ml_state);
        let extra = ll.extra() + of.extra() + ml.extra();
        // At most 31 extra bits and 26 for the next states, or both apart
        // if the extra bits are more.
        bits.refill();
        let value = of.base() + bits.read(of.extra()) as u32;
        if extra > 31 {
            bits.refill();
        }
        let match_len = ml.base() + bits.read(ml.extra()) as u32;
        let literals = ll.base() + bits.read(ll.extra()) as u32;
        if !last {
            if extra > 31 {
                bits.refill();
            }
            self.ll_state = ll.next() + bits.read(ll.bits()) as usize;
            self.ml_state = ml.next() + bits.read(ml.bits()) as usize;
            self.of_state = of.next() + bits.read(of.bits()) as usize;
        }
        (value, literals, match_len)
    }

    /// Checks that the stream ends after the last sequence, and returns the
    /// repeat offsets for the next block.
    pub(crate) fn finish(self) -> Result<[u32; 3], FormatError> {
        if self.bits.is_done() {
            Ok(self.offsets)
        } else {
            Err(FormatError::BitStream)
        }
    }
}

/// The most sequences of a block that decodes to `size` bytes.
pub(crate) const fn most(size: usize) -> usize {
    size / MIN_MATCH as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_offsets_of_the_rfc() {
        // RFC 8878 table 18: the value, the number of literals and the last
        // three offsets after it. The last two rows differ from the table,
        // which contradicts the text there: it has 1 instead of the value 3
        // and 3333 as the last offset.
        let rows = [
            (1114, 11, [1111, 1, 4]),
            (1, 22, [1111, 1, 4]),
            (2225, 22, [2222, 1111, 1]),
            (1114, 111, [1111, 2222, 1111]),
            (3336, 33, [3333, 1111, 2222]),
            (2, 22, [1111, 3333, 2222]),
            (3, 33, [2222, 1111, 3333]),
            (3, 0, [2221, 2222, 1111]),
            (1, 0, [2222, 2221, 1111]),
        ];
        let mut offsets = FIRST_OFFSETS;
        for (value, literals, after) in rows {
            assert_eq!(resolve(&mut offsets, value, literals), after[0]);
            assert_eq!(offsets, after);
        }
        // Without literals, 2 is the third one, which moves to the front.
        assert_eq!(resolve(&mut offsets, 2, 0), 1111);
        assert_eq!(offsets, [1111, 2222, 2221]);
        // One less than the first one can be nothing.
        offsets = FIRST_OFFSETS;
        assert_eq!(resolve(&mut offsets, 3, 0), 0);
    }

    #[cfg(feature = "std")]
    #[test]
    fn unknown_offsets_become_known() {
        // Any values, with offsets that are known only afterwards.
        let start = [70_u32, 9, 3];
        for values in 0..4_u32.pow(5) {
            let (mut offsets, mut unknown) = (start, UNKNOWN_OFFSETS);
            for step in 0..5 {
                let digit = values >> (2 * step) & 3;
                let (value, literals) = [(1, 1), (3, 0), (2, 0), (40, 1)][digit as usize];
                let offset = resolve(&mut offsets, value, literals);
                let other = resolve(&mut unknown, value, literals);
                if offset == 0 {
                    assert_eq!(known_offset(other, start), 0);
                    break;
                }
                assert_eq!(known_offset(other, start), offset);
                assert_eq!(unknown.map(|offset| known_offset(offset, start)), offsets);
            }
        }
        // Far below an unknown one is none.
        assert_eq!(known_offset(UNKNOWN_OFFSETS[1] - 8, start), 1);
        assert_eq!(known_offset(UNKNOWN_OFFSETS[1] - 9, start), 0);
        assert_eq!(known_offset(UNKNOWN_OFFSETS[0] + 1, start), 0);
        assert_eq!(known_offset(u32::MAX, start), 0);
        assert_eq!(known_offset(VALUES - 1, start), VALUES - 1);
    }

    #[test]
    fn headers() {
        let read = Header::read;
        let wrong = Err(FormatError::Sequences);
        let none = [Mode::Repeat; 3];
        let empty = |len| Header {
            count: 0,
            modes: none,
            len,
        };
        assert_eq!(read(&[0]), Ok(empty(1)));
        assert_eq!(read(&[128, 0]), Ok(empty(2)));
        // Nothing may follow if there are no sequences.
        assert_eq!(read(&[0, 0]), wrong);
        assert_eq!(read(&[128, 0, 0]), wrong);
        assert_eq!(read(&[]), wrong);
        // The three lengths of the count, and all modes.
        let counts: [(&[u8], usize); 4] = [
            (&[127], 127),
            (&[129, 2], 258),
            (&[254, 255], 0x7eff),
            (&[255, 1, 2], 0x7f00 + 0x201),
        ];
        for (bytes, count) in counts {
            let header = [bytes, &[0b0001_1000]].concat();
            let modes = [Mode::Predefined, Mode::Rle, Mode::Compressed];
            let len = header.len();
            assert_eq!(read(&header), Ok(Header { count, modes, len }));
            for have in 1..len {
                assert_eq!(read(&header[..have]), wrong);
            }
        }
        // The lowest two bits of the modes are reserved.
        assert_eq!(read(&[1, 1]), wrong);
        assert_eq!(read(&[1, 2]), wrong);
        assert_eq!(
            read(&[1, 0b1100_0000]).map(|h| h.modes[0]),
            Ok(Mode::Repeat)
        );
    }
}
