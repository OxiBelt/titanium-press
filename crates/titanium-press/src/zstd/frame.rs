//! The headers of frames and blocks (RFC 8878 sections 3.1.1.1, 3.1.1.2 and
//! 3.1.2).

use alloc::vec::Vec;

use super::FormatError;

/// The most bytes that a block decodes to.
pub(crate) const BLOCK_MAX: usize = 128 << 10;

/// The bytes of a block header.
pub(crate) const BLOCK_HEADER: usize = 3;

/// The most bytes of a frame header that [`Frame::write_header`] writes.
#[cfg(feature = "std")]
pub(crate) const FRAME_HEADER: usize = 14;

/// The magic number of a frame.
pub(crate) const MAGIC: u32 = 0xFD2F_B528;
/// The magic number of a skippable frame, without its lowest four bits.
const MAGIC_SKIPPABLE: u32 = 0x184D_2A50;

/// The bytes of the magic number and the length of a skippable frame.
const SKIPPABLE_HEADER: usize = 8;

/// What a frame header says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Frame {
    /// How far back matches may reach.
    pub(crate) window: u64,
    /// The size of the content, if it is given.
    pub(crate) content_size: Option<u64>,
    /// Whether a checksum of the content follows the last block.
    pub(crate) checksum: bool,
    /// The identifier of the dictionary, or 0 if it is not given.
    pub(crate) dictionary: u32,
}

impl Frame {
    /// The most bytes of a block and of what it decodes to.
    pub(crate) fn block_max(&self) -> usize {
        self.window.min(BLOCK_MAX as u64) as usize
    }

    /// Appends the header of such a frame. The window has to be a power of
    /// two from 1 KiB on, and there is no dictionary. If the whole content
    /// fits in the window, a decoder gets just a window of that size.
    pub(crate) fn write_header(&self, out: &mut Vec<u8>) {
        debug_assert!(self.window.is_power_of_two() && self.dictionary == 0);
        out.extend_from_slice(&MAGIC.to_le_bytes());
        let window = ((self.window.ilog2() - 10) << 3) as u8;
        let checksum = u8::from(self.checksum) << 2;
        let Some(size) = self.content_size else {
            out.extend_from_slice(&[checksum, window]);
            return;
        };
        let single_segment = size <= self.window;
        let (flag, len) = match size {
            0..256 if single_segment => (0, 1),
            256..0x1_0100 => (1, 2),
            0..0x1_0000_0000 => (2, 4),
            _ => (3, 8),
        };
        out.push(flag << 6 | u8::from(single_segment) << 5 | checksum);
        if !single_segment {
            out.push(window);
        }
        // Two bytes start at the first value that one byte cannot hold.
        let field = if len == 2 { size - 256 } else { size };
        out.extend_from_slice(&field.to_le_bytes()[..len]);
    }
}

/// A frame header of either kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Header {
    Frame(Frame),
    /// The bytes to skip after the header.
    Skippable(u32),
}

/// The result of [`read_header`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Parsed {
    /// The header and its length.
    Header(Header, usize),
    /// The header is longer than the input. This many bytes are needed to
    /// try again.
    Needs(usize),
}

/// Reads the header at the start of `input`.
pub(crate) fn read_header(input: &[u8]) -> Result<Parsed, FormatError> {
    let mut magic = MAGIC.to_le_bytes();
    if input.first().is_some_and(|first| *first != magic[0]) {
        magic = MAGIC_SKIPPABLE.to_le_bytes();
        magic[0] |= input[0] & 15;
    }
    let have = input.len().min(4);
    if input[..have] != magic[..have] {
        return Err(FormatError::MagicNumber);
    }
    let Some(&descriptor) = input.get(4) else {
        return Ok(Parsed::Needs(5));
    };
    if magic != MAGIC.to_le_bytes() {
        let Some(len) = input[4..].first_chunk() else {
            return Ok(Parsed::Needs(SKIPPABLE_HEADER));
        };
        let len = u32::from_le_bytes(*len);
        return Ok(Parsed::Header(Header::Skippable(len), SKIPPABLE_HEADER));
    }

    // Section 3.1.1.1.1. Bit 4 has no meaning.
    if descriptor & 8 != 0 {
        return Err(FormatError::ReservedBit);
    }
    let single_segment = descriptor & 0x20 != 0;
    let dictionary_len = [0, 1, 2, 4][usize::from(descriptor & 3)];
    let size_len = match descriptor >> 6 {
        0 => usize::from(single_segment),
        flag => 1 << flag,
    };
    let len = 5 + usize::from(!single_segment) + dictionary_len + size_len;
    let Some(mut fields) = input.get(5..len) else {
        return Ok(Parsed::Needs(len));
    };
    let mut field = |len: usize| {
        let (field, rest) = fields.split_at(len);
        fields = rest;
        let mut bytes = [0; 8];
        bytes[..len].copy_from_slice(field);
        u64::from_le_bytes(bytes)
    };
    let mut window = 0;
    if !single_segment {
        let window_descriptor = field(1);
        let base = 1 << (10 + (window_descriptor >> 3));
        window = base + base / 8 * (window_descriptor & 7);
    }
    let dictionary = field(dictionary_len) as u32;
    let content_size = (size_len != 0).then(|| {
        let size = field(size_len);
        // Two bytes start at the first value that one byte cannot hold.
        if size_len == 2 { size + 256 } else { size }
    });
    if let Some(size) = content_size.filter(|_| single_segment) {
        window = size;
    }
    let frame = Frame {
        window,
        content_size,
        checksum: descriptor & 4 != 0,
        dictionary,
    };
    Ok(Parsed::Header(Header::Frame(frame), len))
}

/// The kinds of blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockKind {
    /// The content as it is.
    Raw,
    /// One byte, repeated.
    Rle,
    Compressed,
}

/// A block header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Block {
    pub(crate) last: bool,
    pub(crate) kind: BlockKind,
    /// The bytes of the content, or of the compressed block.
    pub(crate) size: usize,
}

impl Block {
    /// Reads the header of a block of a frame whose blocks have `max` bytes
    /// at most.
    pub(crate) fn read(header: [u8; BLOCK_HEADER], max: usize) -> Result<Self, FormatError> {
        let [first, second, third] = header;
        let bits = u32::from_le_bytes([first, second, third, 0]);
        let kind = match bits >> 1 & 3 {
            0 => BlockKind::Raw,
            1 => BlockKind::Rle,
            2 => BlockKind::Compressed,
            _ => return Err(FormatError::BlockType),
        };
        let size = (bits >> 3) as usize;
        if size > max {
            return Err(FormatError::BlockTooLarge);
        }
        Ok(Self {
            last: bits & 1 != 0,
            kind,
            size,
        })
    }

    /// The bytes that follow the header.
    pub(crate) const fn payload(&self) -> usize {
        match self.kind {
            BlockKind::Rle => 1,
            BlockKind::Raw | BlockKind::Compressed => self.size,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(input: &[u8]) -> (Frame, usize) {
        match read_header(input) {
            Ok(Parsed::Header(Header::Frame(frame), len)) => (frame, len),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn written_headers_are_read_back() {
        let sizes = [0, 1, 255, 256, 0x1_00FF, 0x1_0100, 1 << 19, (1 << 19) + 1];
        let large = [(1 << 32) - 1, 1 << 32, u64::MAX];
        for size in sizes.into_iter().chain(large).map(Some).chain([None]) {
            for (window, checksum) in [(1 << 10, false), (1 << 19, true), (1 << 41, false)] {
                let frame = Frame {
                    window,
                    content_size: size,
                    checksum,
                    dictionary: 0,
                };
                let mut out = Vec::new();
                frame.write_header(&mut out);
                let read = Frame {
                    window: size.unwrap_or(u64::MAX).min(window),
                    ..frame
                };
                let header = Parsed::Header(Header::Frame(read), out.len());
                assert_eq!(read_header(&out), Ok(header), "{size:?} {window}");
            }
        }
    }

    #[test]
    fn frame_headers() {
        let magic = MAGIC.to_le_bytes();
        let header = |rest: &[u8]| [&magic[..], rest].concat();
        // Only a window: 1 KiB, and the largest one.
        let (first, len) = frame(&header(&[0, 0, 9]));
        assert_eq!((first.window, first.content_size, len), (1024, None, 6));
        assert!(!first.checksum && first.dictionary == 0);
        let (largest, _) = frame(&header(&[0x14, 0xff]));
        assert_eq!(largest.window, (1 << 41) + 7 * (1 << 38));
        assert!(largest.checksum);
        assert_eq!(largest.block_max(), BLOCK_MAX);
        // A single segment, with each length of the size.
        let sizes: [(&[u8], u64); 4] = [
            (&[0x20, 200], 200),
            (&[0x60, 1, 2], 0x201 + 256),
            (&[0xa0, 1, 2, 3, 4], 0x0403_0201),
            (&[0xe0, 1, 2, 3, 4, 5, 6, 7, 8], 0x0807_0605_0403_0201),
        ];
        for (rest, size) in sizes {
            let input = header(rest);
            let (single, len) = frame(&input);
            assert_eq!((single.window, len), (size, input.len()));
            assert_eq!(single.content_size, Some(size));
            // Any shorter input asks for more, and gets there.
            for have in 0..len {
                let Ok(Parsed::Needs(need)) = read_header(&input[..have]) else {
                    panic!("{have}");
                };
                assert!(have < need && need <= len);
            }
        }
        // All fields.
        let (all, len) = frame(&header(&[0x43, 0x0b, 9, 8, 7, 6, 1, 0]));
        assert_eq!((all.window, len), (2048 + 3 * 256, 12));
        assert_eq!((all.dictionary, all.content_size), (0x0607_0809, Some(257)));
        assert_eq!(all.block_max(), 2048 + 3 * 256);
        assert_eq!(read_header(&header(&[8])), Err(FormatError::ReservedBit));
    }

    #[test]
    fn magic_numbers() {
        for low in 0x50..=0x5f {
            let input = [low, 0x2a, 0x4d, 0x18, 1, 2, 0, 0];
            let header = Parsed::Header(Header::Skippable(513), 8);
            assert_eq!(read_header(&input), Ok(header));
            for have in 1..8 {
                let parsed = read_header(&input[..have]);
                assert!(matches!(parsed, Ok(Parsed::Needs(_))), "{have}");
            }
        }
        // Wrong as early as possible.
        for wrong in [
            &[0x27][..],
            &[0x28, 0xb4],
            &[0x60],
            &[0x50, 0x2a, 0x4d, 0x19],
        ] {
            assert_eq!(read_header(wrong), Err(FormatError::MagicNumber));
        }
    }

    #[test]
    fn block_headers() {
        let read = |bits: u32, max| {
            let [first, second, third, _] = bits.to_le_bytes();
            Block::read([first, second, third], max)
        };
        let block = read(100 << 3 | 5, 100).unwrap();
        assert!(block.last && block.kind == BlockKind::Compressed);
        assert_eq!((block.size, block.payload()), (100, 100));
        let block = read(100 << 3 | 2, 100).unwrap();
        assert!(!block.last && block.kind == BlockKind::Rle);
        assert_eq!((block.size, block.payload()), (100, 1));
        assert_eq!(read(101 << 3, 100), Err(FormatError::BlockTooLarge));
        assert_eq!(read(6, 100), Err(FormatError::BlockType));
    }
}
