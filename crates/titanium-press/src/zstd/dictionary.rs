//! Dictionaries (RFC 8878 section 5).

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::FormatError;
use super::decode::block::Start;
use super::decode::literals::Code;
use super::decode::sequences::Tables;

/// The magic number of a dictionary that has tables.
const MAGIC: u32 = 0xEC30_A437;

/// A dictionary for decoding: content that matches may refer to as if it
/// were in front of the frame, and tables that the first blocks may use.
///
/// A frame that was compressed with a dictionary needs the same one again.
#[derive(Clone)]
pub struct Dictionary {
    id: u32,
    content: Vec<u8>,
    /// The tables and repeat offsets, unless there is only content.
    start: Option<Box<Start>>,
}

impl core::fmt::Debug for Dictionary {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Dictionary")
            .field("id", &self.id)
            .field("content", &self.content.len())
            .field("tables", &self.start.is_some())
            .finish()
    }
}

impl Dictionary {
    /// Reads a dictionary, such as one that `zstd --train` makes. `bytes`
    /// that do not start with the magic number of one are only content.
    ///
    /// # Errors
    ///
    /// [`FormatError::Dictionary`] if the magic number is there, but what
    /// follows is malformed.
    pub fn new(bytes: &[u8]) -> Result<Self, FormatError> {
        let Some((magic, rest)) = bytes.split_first_chunk() else {
            return Ok(Self::raw(bytes));
        };
        if u32::from_le_bytes(*magic) != MAGIC {
            return Ok(Self::raw(bytes));
        }
        Self::with_tables(rest).ok_or(FormatError::Dictionary)
    }

    /// A dictionary of only content, whatever it starts with. It has the
    /// identifier 0.
    #[must_use]
    pub fn raw(content: &[u8]) -> Self {
        Self {
            id: 0,
            content: content.to_vec(),
            start: None,
        }
    }

    /// Reads what follows the magic number.
    fn with_tables(bytes: &[u8]) -> Option<Self> {
        let (id, mut rest) = bytes.split_first_chunk()?;
        let mut start = Box::new(Start {
            code: Code::new(),
            tables: Tables::new(),
            offsets: [0; 3],
        });
        let len = start.code.table.read(rest).ok()?;
        start.code.known = true;
        rest = &rest[len..];
        let len = start.tables.read_dictionary(rest).ok()?;
        rest = &rest[len..];
        for offset in &mut start.offsets {
            let (bytes, after) = rest.split_first_chunk()?;
            *offset = u32::from_le_bytes(*bytes);
            rest = after;
        }
        let within = |&offset: &u32| offset != 0 && offset as usize <= rest.len();
        if !start.offsets.iter().all(within) {
            return None;
        }
        Some(Self {
            id: u32::from_le_bytes(*id),
            content: rest.to_vec(),
            start: Some(start),
        })
    }

    /// The identifier, which frames may name. It is 0 if there is none.
    #[must_use]
    pub const fn id(&self) -> u32 {
        self.id
    }

    /// The content that matches may refer to.
    #[must_use]
    pub fn content(&self) -> &[u8] {
        &self.content
    }

    /// What the first block starts with, if there are tables.
    pub(super) fn start(&self) -> Option<&Start> {
        self.start.as_deref()
    }
}
