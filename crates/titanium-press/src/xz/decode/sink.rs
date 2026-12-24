//! Where the decoded data goes: into one vector or through the caller's
//! slices. Both also undo the filters and sum up the integrity check.

use alloc::vec::Vec;
use core::ops::DerefMut;

use super::lzma::{COPY_ROOM, Window};
use crate::checksum::{Crc32, Crc64, Sha256};
use crate::xz::filter::{Chain, Pieces};
use crate::xz::header::BlockHeader;
use crate::xz::{Check, FormatError};

/// The size of the first window of the streaming decoder, and the least
/// that it goes around in. With `--cfg fuzzing` it is smaller than any
/// dictionary, so that the short outputs of a fuzzer go around as well.
const MIN_WINDOW: usize = if cfg!(fuzzing) { 1 << 10 } else { 1 << 16 };

/// The most data that goes through the filters at once.
const MAX_PIECE: usize = 1 << 16;

/// Takes the output of LZMA2, block by block.
pub(super) trait Sink {
    /// Starts a block, with an empty dictionary.
    fn start(&mut self, header: BlockHeader, check: Check);

    /// Empties the dictionary.
    fn reset(&mut self);

    /// Makes room for some of the next `want` bytes, at least one. Returns
    /// the window and for how many bytes it has room, or `None` if the
    /// caller must first take the output.
    fn room(&mut self, want: usize) -> Result<Option<(Window<'_>, usize)>, FormatError>;

    /// Takes the next `size` bytes, which are now in that window.
    fn take(&mut self, size: usize);

    /// Ends the block. Returns whether all its data is with the caller; if
    /// not, the decoder asks again.
    fn finish(&mut self) -> bool;

    /// Whether the finished block has this integrity check.
    fn matches(&self, check: &[u8]) -> bool;
}

/// The integrity check of a block as the data goes by.
#[derive(Clone, Debug, Default)]
pub(super) enum Sum {
    #[default]
    None,
    Crc32(Crc32),
    Crc64(Crc64),
    Sha256(Sha256),
}

impl Sum {
    pub(super) fn new(check: Check) -> Self {
        match check {
            Check::None => Self::None,
            Check::Crc32 => Self::Crc32(Crc32::new()),
            Check::Crc64 => Self::Crc64(Crc64::new()),
            Check::Sha256 => Self::Sha256(Sha256::new()),
        }
    }

    pub(super) fn update(&mut self, data: &[u8]) {
        match self {
            Self::None => {}
            Self::Crc32(crc) => crc.update(data),
            Self::Crc64(crc) => crc.update(data),
            Self::Sha256(hash) => hash.update(data),
        }
    }

    /// Adds `len` bytes of which only the sum is known. SHA-256 cannot do
    /// that.
    #[cfg(feature = "std")]
    pub(super) fn append(&mut self, next: &Self, len: u64) {
        match (self, next) {
            (Self::Crc32(crc), Self::Crc32(next)) => crc.append(*next, len),
            (Self::Crc64(crc), Self::Crc64(next)) => crc.append(*next, len),
            _ => {}
        }
    }

    pub(super) fn matches(&self, check: &[u8]) -> bool {
        match self {
            Self::None => check.is_empty(),
            Self::Crc32(crc) => check == crc.value().to_le_bytes(),
            Self::Crc64(crc) => check == crc.value().to_le_bytes(),
            Self::Sha256(hash) => check == hash.value(),
        }
    }
}

/// What [`Whole`] collects the output in.
pub(super) trait Buffer: DerefMut<Target = [u8]> {
    /// Makes it at least `len` bytes long, with zeros. Returns whether it
    /// is.
    fn reach(&mut self, len: usize) -> bool;
}

impl Buffer for Vec<u8> {
    fn reach(&mut self, len: usize) -> bool {
        if self.len() < len {
            self.resize(len, 0);
        }
        true
    }
}

/// The place for a part of the output whose size is known.
#[cfg(feature = "std")]
impl Buffer for &mut [u8] {
    fn reach(&mut self, len: usize) -> bool {
        len <= self.len()
    }
}

/// Collects the output in one piece, which is also the dictionary.
#[derive(Debug, Default)]
pub(super) struct Whole<B = Vec<u8>> {
    /// The output, then zeroed room.
    out: B,
    len: usize,
    /// Where the block starts, and where its dictionary does.
    block: usize,
    start: usize,
    dictionary: usize,
    filters: Chain,
    sum: Sum,
}

impl Whole {
    pub(super) fn into_output(mut self) -> Vec<u8> {
        self.out.truncate(self.len);
        self.out
    }
}

#[cfg(feature = "std")]
impl<'o> Whole<&'o mut [u8]> {
    pub(super) fn new(out: &'o mut [u8]) -> Self {
        Self {
            out,
            ..Self::default()
        }
    }

    /// The output and the sum of the last block, if the output is complete.
    pub(super) fn into_full(self) -> Option<(&'o mut [u8], Sum)> {
        (self.len == self.out.len()).then_some((self.out, self.sum))
    }
}

impl<B: Buffer> Sink for Whole<B> {
    fn start(&mut self, header: BlockHeader, check: Check) {
        self.block = self.len;
        self.start = self.len;
        self.dictionary = header.dictionary as usize;
        self.filters = header.filters;
        self.sum = Sum::new(check);
    }

    fn reset(&mut self) {
        self.start = self.len;
    }

    fn room(&mut self, want: usize) -> Result<Option<(Window<'_>, usize)>, FormatError> {
        // A chunk header may claim up to 2 MiB that its data does not hold.
        // More room is only made once that data is there.
        if !self.out.reach(self.len + want) {
            return Ok(None);
        }
        let window = Window {
            buffer: &mut self.out[self.start..],
            position: self.len - self.start,
            period: 0,
            dictionary: self.dictionary,
        };
        Ok(Some((window, want)))
    }

    fn take(&mut self, size: usize) {
        let data = &self.out[self.len..][..size];
        self.len += size;
        // The dictionary needs the data as it is, so filters wait for the
        // end of the block.
        if self.filters.is_empty() {
            self.sum.update(data);
        }
    }

    fn finish(&mut self) -> bool {
        if !self.filters.is_empty() {
            let block = &mut self.out[self.block..self.len];
            self.filters.undo(block);
            self.sum.update(block);
        }
        true
    }

    fn matches(&self, check: &[u8]) -> bool {
        self.sum.matches(check)
    }
}

/// What the streaming decoder keeps of a block between its calls.
#[derive(Debug, Default)]
pub(super) struct Kept {
    /// The latest output of LZMA2, a ring once it has grown to its full
    /// size. It grows with the data and not with what a header claims.
    window: Vec<u8>,
    position: usize,
    /// Whether the ring has gone around since the last dictionary reset.
    around: bool,
    dictionary: u32,
    /// The data between LZMA2 and the caller if there are other filters.
    filters: Option<Pieces>,
    finished: bool,
    sum: Sum,
}

impl Kept {
    /// How far the ring goes before it starts over: see [`Window::period`].
    fn period(&self) -> usize {
        let least = (self.dictionary as usize).max(MIN_WINDOW);
        least.saturating_add(COPY_ROOM + 15) & !15
    }

    /// Makes room behind the position and returns how much there is.
    fn make_room(&mut self) -> Result<usize, FormatError> {
        let period = self.period();
        let full = period.saturating_add(COPY_ROOM);
        if self.position == full {
            // These bytes are then in both places, so a match that starts
            // before the end of the period can read on behind it.
            self.window.copy_within(period..full, 0);
            self.position = COPY_ROOM;
            self.around = true;
        } else if self.position == self.window.len() {
            let len = (2 * self.position).clamp(MIN_WINDOW, full);
            self.window
                .try_reserve_exact(len - self.position)
                .map_err(|_| FormatError::DictionaryTooLarge(self.dictionary))?;
            self.window.resize(len, 0);
        }
        Ok(self.window.len().min(full) - self.position)
    }

    /// The same state for another stream; the memory stays.
    pub(super) fn reset(&mut self) {
        *self = Self {
            window: core::mem::take(&mut self.window),
            ..Self::default()
        };
    }
}

/// Passes the output on through a slice of the caller.
#[derive(Debug)]
pub(super) struct Slice<'a> {
    pub(super) kept: &'a mut Kept,
    pub(super) output: &'a mut [u8],
    /// How much of `output` is filled.
    pub(super) produced: usize,
}

impl Slice<'_> {
    /// Passes on what the filters have done, and returns whether that was
    /// all of it.
    pub(super) fn flush(&mut self) -> bool {
        let Some(filters) = &mut self.kept.filters else {
            return true;
        };
        let room = &mut self.output[self.produced..];
        let ready = filters.ready();
        let count = ready.len().min(room.len());
        room[..count].copy_from_slice(&ready[..count]);
        self.kept.sum.update(&ready[..count]);
        self.produced += count;
        filters.take(count);
        filters.ready().is_empty()
    }
}

impl Sink for Slice<'_> {
    fn start(&mut self, header: BlockHeader, check: Check) {
        let kept = &mut *self.kept;
        kept.dictionary = header.dictionary;
        kept.filters = (!header.filters.is_empty()).then(|| Pieces::new(header.filters));
        kept.finished = false;
        kept.sum = Sum::new(check);
        self.reset();
    }

    fn reset(&mut self) {
        self.kept.position = 0;
        self.kept.around = false;
    }

    fn room(&mut self, want: usize) -> Result<Option<(Window<'_>, usize)>, FormatError> {
        let all = self.flush();
        let mut size = want.min(self.output.len() - self.produced);
        if !all || size == 0 {
            return Ok(None);
        }
        if self.kept.filters.is_some() {
            size = size.min(MAX_PIECE);
        }
        size = size.min(self.kept.make_room()?);
        let kept = &mut *self.kept;
        let window = Window {
            position: kept.position,
            period: if kept.around { kept.period() } else { 0 },
            dictionary: kept.dictionary as usize,
            buffer: &mut kept.window,
        };
        Ok(Some((window, size)))
    }

    fn take(&mut self, size: usize) {
        let kept = &mut *self.kept;
        let data = &kept.window[kept.position..][..size];
        kept.position += size;
        if let Some(filters) = &mut kept.filters {
            filters.push(data, false);
            self.flush();
        } else {
            kept.sum.update(data);
            self.output[self.produced..][..size].copy_from_slice(data);
            self.produced += size;
        }
    }

    fn finish(&mut self) -> bool {
        if let Some(filters) = &mut self.kept.filters
            && !self.kept.finished
        {
            filters.push(&[], true);
            self.kept.finished = true;
        }
        self.flush()
    }

    fn matches(&self, check: &[u8]) -> bool {
        self.kept.sum.matches(check)
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::super::DecodeOptions;
    use super::super::machine::Machine;
    use super::*;
    use crate::xz::filter::Filter;

    /// See [`Window::period`]. Only the largest dictionary is not a multiple
    /// of 16 itself.
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn the_ring_is_longer_than_the_dictionary() {
        for dictionary in [4096, 6144, 1 << 16, 3 << 20, u32::MAX] {
            let period = Kept {
                dictionary,
                ..Kept::default()
            }
            .period();
            assert_eq!(period % 16, 0);
            let more = period - (dictionary as usize).max(MIN_WINDOW);
            assert!((COPY_ROOM..COPY_ROOM + 16).contains(&more), "{more}");
        }
    }

    #[test]
    fn the_streaming_decoder_holds_no_more_than_it_needs() {
        let mut filters = Chain::default();
        filters.push(Filter::delta(0));
        let header = BlockHeader {
            packed: None,
            size: None,
            dictionary: 3 << 17,
            filters,
        };
        let mut output = vec![0; 1 << 20];
        let mut sink = Slice {
            kept: &mut Kept::default(),
            output: &mut output,
            produced: 0,
        };
        sink.start(header, Check::None);
        let mut size = 0;
        while let Some((window, room)) = sink.room(usize::MAX).unwrap() {
            // Twice as much as there is, up to the dictionary and the room
            // for two matches. The filters get a piece at a time.
            let most = (2 * size).clamp(MIN_WINDOW, (3 << 17) + 2 * COPY_ROOM);
            assert!(window.buffer.len() <= most && room <= MAX_PIECE);
            sink.take(room);
            size += room;
        }
        assert_eq!((size, sink.produced), (1 << 20, 1 << 20));
    }

    #[test]
    fn a_chunk_gets_no_more_room_than_its_data_can_fill() {
        // Five bytes of LZMA data that claim to decode to 2 MiB.
        let input = [
            0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x00, 0xff, 0x12, 0xd9, 0x41, 0x02, 0x00,
            0x21, 0x01, 0x12, 0x00, 0x00, 0x00, 0x23, 0xb8, 0x87, 0x2c, 0xff, 0xff, 0xff, 0x00,
            0x04, 0x5d, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let mut sink: Whole = Whole::default();
        let result = Machine::new(DecodeOptions::default()).run(&mut &input[..], &mut sink);
        assert_eq!(result, Err(FormatError::InvalidData.into()));
        assert!(sink.out.len() < 1 << 16);
    }
}
