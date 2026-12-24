//! The chunk headers of LZMA2.
//!
//! LZMA2 divides the data of a block into chunks of LZMA data or stored
//! bytes. The control byte that starts each says which it is and what it
//! resets: the dictionary, the LZMA state and the properties lc, lp and pb.

use crate::xz::FormatError;

/// The control byte after the last chunk.
pub(super) const END: u8 = 0;

/// What a chunk must reset before LZMA data can be decoded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Missing {
    /// The dictionary, at the start of a block.
    #[default]
    Dictionary,
    /// The properties, and with them the state.
    Properties,
    Nothing,
}

impl Missing {
    /// What is missing after a chunk with this control byte, which is an
    /// error if the chunk itself needs what it does not reset.
    pub(super) fn after(self, control: u8) -> Result<Self, FormatError> {
        match (control, self) {
            (END, _) => Ok(self),
            (0x01, _) => Ok(Self::Properties),
            (0xe0.., _) => Ok(Self::Nothing),
            (0x02, Self::Properties | Self::Nothing) => Ok(self),
            (0xc0.., Self::Properties | Self::Nothing) => Ok(Self::Nothing),
            (0x80.., Self::Nothing) => Ok(Self::Nothing),
            _ => Err(FormatError::InvalidChunk),
        }
    }
}

/// A chunk, as its header describes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Chunk {
    /// The size of the output: up to 2 MiB, of a stored chunk 64 KiB.
    pub(super) size: usize,
    pub(super) kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Stored,
    Lzma {
        /// The size of the LZMA data, up to 64 KiB.
        packed: usize,
        reset: bool,
        /// New properties, which come with a reset.
        properties: Option<u8>,
    },
}

/// Whether the chunk with this control byte starts a new dictionary.
pub(super) fn resets_dictionary(control: u8) -> bool {
    control == 0x01 || control >= 0xe0
}

/// How many bytes of header follow the control byte.
pub(super) fn header_len(control: u8) -> usize {
    match control {
        END => 0,
        0x01..0x80 => 2,
        0x80..0xc0 => 4,
        0xc0.. => 5,
    }
}

impl Chunk {
    /// Reads the header after a control byte that [`Missing::after`]
    /// accepts. `None` if `header` is not [`header_len`] bytes long.
    pub(super) fn parse(control: u8, header: &[u8]) -> Option<Self> {
        let number = |high, low| usize::from(u16::from_be_bytes([high, low]));
        let (size, packed, properties) = match *header {
            [s1, s0] => {
                return Some(Self {
                    size: number(s1, s0) + 1,
                    kind: Kind::Stored,
                });
            }
            [s1, s0, p1, p0] => (number(s1, s0), number(p1, p0), None),
            [s1, s0, p1, p0, properties] => (number(s1, s0), number(p1, p0), Some(properties)),
            _ => return None,
        };
        Some(Self {
            size: (usize::from(control & 0x1f) << 16 | size) + 1,
            kind: Kind::Lzma {
                packed: packed + 1,
                reset: control >= 0xa0,
                properties,
            },
        })
    }
}
