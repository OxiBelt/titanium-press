//! The literals section of a block (RFC 8878 section 3.1.1.3.1).

use alloc::vec::Vec;

use super::execute::SLACK;
use super::huffman::HuffmanTable;
use crate::zstd::FormatError;

/// How the literals are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Raw,
    /// One byte, repeated.
    Rle,
    /// Compressed with the Huffman code that the section starts with.
    Compressed,
    /// Compressed with the current Huffman code.
    Treeless,
}

/// The header of a literals section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Header {
    pub(crate) kind: Kind,
    /// Whether there are four streams, not one.
    four: bool,
    /// The number of literals.
    pub(crate) size: usize,
    /// The bytes of the section after the header.
    pub(crate) payload: usize,
    /// The bytes of the header.
    pub(crate) len: usize,
}

impl Header {
    /// Reads the header at the start of `block`.
    pub(crate) fn read(block: &[u8]) -> Result<Self, FormatError> {
        // The longest header has five bytes.
        let mut bytes = [0; 8];
        let have = block.len().min(5);
        bytes[..have].copy_from_slice(&block[..have]);
        let bits = u64::from_le_bytes(bytes);
        let field = |at: u32, width: u32| (bits >> at) as usize & ((1 << width) - 1);

        let format = field(2, 2);
        let mut four = false;
        let (kind, size, payload, len) = match field(0, 2) {
            kind @ (0 | 1) => {
                let (size, len) = match format {
                    1 => (field(4, 12), 2),
                    3 => (field(4, 20), 3),
                    _ => (field(3, 5), 1),
                };
                if kind == 0 {
                    (Kind::Raw, size, size, len)
                } else {
                    (Kind::Rle, size, 1, len)
                }
            }
            kind => {
                four = format != 0;
                let (width, len) = match format {
                    2 => (14, 4),
                    3 => (18, 5),
                    _ => (10, 3),
                };
                let kind = if kind == 2 {
                    Kind::Compressed
                } else {
                    Kind::Treeless
                };
                (kind, field(4, width), field(4 + width, width), len)
            }
        };
        if len > block.len() {
            return Err(FormatError::Literals);
        }
        Ok(Self {
            kind,
            four,
            size,
            payload,
            len,
        })
    }

    /// Splits the section from the rest of `block`: the payload and all
    /// that follows it.
    pub(crate) fn split<'a>(&self, block: &'a [u8]) -> Result<(&'a [u8], &'a [u8]), FormatError> {
        block
            .get(self.len..)
            .and_then(|rest| rest.split_at_checked(self.payload))
            .ok_or(FormatError::Literals)
    }
}

/// The current Huffman code of a frame.
#[derive(Clone)]
pub(crate) struct Code {
    pub(crate) table: HuffmanTable,
    /// Whether there is one.
    pub(crate) known: bool,
}

impl Code {
    /// No code: that of a frame without a dictionary.
    pub(crate) const fn new() -> Self {
        Self {
            table: HuffmanTable::new(),
            known: false,
        }
    }

    /// Decodes literals into the start of `out`, which gets [`SLACK`] after
    /// them.
    pub(crate) fn decode(
        &mut self,
        header: &Header,
        payload: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), FormatError> {
        if out.len() < header.size + SLACK {
            out.resize(header.size + SLACK, 0);
        }
        self.decode_to(header, payload, &mut out[..header.size])
    }

    /// Decodes literals to `out`, which has their size.
    pub(crate) fn decode_to(
        &mut self,
        header: &Header,
        mut payload: &[u8],
        out: &mut [u8],
    ) -> Result<(), FormatError> {
        match header.kind {
            Kind::Raw => {
                out.copy_from_slice(payload);
                return Ok(());
            }
            Kind::Rle => {
                out.fill(payload[0]);
                return Ok(());
            }
            Kind::Compressed => {
                self.known = false;
                let len = self.table.read(payload)?;
                self.known = true;
                payload = &payload[len..];
            }
            Kind::Treeless if self.known => {}
            Kind::Treeless => return Err(FormatError::MissingTable),
        }
        if !header.four {
            return self.table.decode(payload, out);
        }
        // The sizes of the first three streams.
        let Some((jump, streams)) = payload.split_first_chunk::<6>() else {
            return Err(FormatError::Literals);
        };
        let len = |at: usize| usize::from(u16::from_le_bytes([jump[at], jump[at + 1]]));
        let (a, b, c) = (len(0), len(2), len(4));
        let d = streams
            .len()
            .checked_sub(a + b + c)
            .ok_or(FormatError::Literals)?;
        self.table.decode_four(streams, [a, b, c, d], out)
    }
}
