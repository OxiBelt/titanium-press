//! Raw dictionaries shared by the two RFC 9842 content codings.
//!
//! Keep one immutable handle per resource. Preparing it for encoding builds
//! a separate, bounded index that can also be shared by multiple workers.
//! Neither step needs an I/O runtime. Both take CPU time proportional to
//! the input, so prepare before submitting queries to a pool.
//!
//! Inspect a header to select a resource, then replay it to the decoder.
//!
//! ```
//! use titanium_press::{Format, dcz, dictionary::{Dictionary, Header}};
//!
//! let raw = b"reference material";
//! let dict = Dictionary::new(raw)?;
//! let wire = dcz::compress(b"more reference material", raw)?;
//! assert_eq!(Header::parse(&wire[..12])?, None);
//! let header = Header::parse(&wire)?.unwrap();
//! header.verify(Format::Dcz, &dict)?;
//! let data = dcz::decompress_with(&wire, &dict, &Default::default())?;
//! assert_eq!(data, b"more reference material");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use crate::checksum::Sha256;
#[cfg(not(target_has_atomic = "ptr"))]
use alloc::rc::Rc as Shared;
#[cfg(target_has_atomic = "ptr")]
use alloc::sync::Arc as Shared;
use alloc::{vec, vec::Vec};
use core::fmt;

mod header;
pub use header::Header;
pub(crate) use header::body;
pub(crate) use header::{DCB, DCZ, HeaderReader};

/// A second doubling can exceed the platform limit even when the
/// requested length fits. Above half that limit grow by exact steps.
pub(crate) fn resize_decoded(
    out: &mut Vec<u8>,
    size: usize,
) -> Result<(), crate::deflate::DecodeError> {
    if size > out.capacity() && out.capacity() > isize::MAX as usize / 2 {
        out.try_reserve_exact(size - out.len())
            .map_err(|_| crate::deflate::DecodeError::OutputLimit)?;
    }
    out.resize(size, 0);
    Ok(())
}

/// Reserve the whole bound only when ordinary vector doubling could
/// overflow the allocation limit. Small streams grow on demand.
pub(crate) fn encoded_buffer(bound: usize, hint: usize) -> Result<Vec<u8>, DictionaryError> {
    let mut out = Vec::new();
    let capacity = if bound > isize::MAX as usize / 2 {
        bound
    } else {
        hint
    };
    out.try_reserve_exact(capacity)
        .map_err(|_| DictionaryError::Capacity)?;
    Ok(out)
}

/// Largest supported raw dictionary in bytes.
pub const MAX_SIZE: usize = 128 << 20;

/// Limits for accepting an external resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DictionaryOptions {
    /// Reject longer inputs before hashing or copying. Defaults to 16 MiB.
    pub max_size: usize,
}

impl Default for DictionaryOptions {
    fn default() -> Self {
        Self { max_size: 16 << 20 }
    }
}

/// A dictionary or its use is invalid.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DictionaryError {
    /// Empty dictionary or fewer than eight bytes for Zstandard.
    TooShort,
    /// The dictionary exceeds the selected limit or 128 MiB.
    TooLarge,
    /// The encoded output bound or a required reservation is too large.
    Capacity,
    /// A window cannot be expressed within the requested limit.
    Window,
    /// The magic or content coding does not match.
    InvalidHeader,
    /// The SHA-256 digest differs from the supplied resource.
    Mismatch,
    /// A second transport header appeared inside a Zstandard stream.
    RepeatedHeader,
}

impl fmt::Display for DictionaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooShort => "dictionary is too short",
            Self::TooLarge => "dictionary exceeds its size limit",
            Self::InvalidHeader => "invalid dictionary compression header",
            Self::Mismatch => "dictionary digest mismatch",
            Self::RepeatedHeader => "repeated dictionary compression header",
            Self::Capacity => "cannot reserve encoded resource capacity",
            Self::Window => "invalid dictionary compression window",
        })
    }
}
impl core::error::Error for DictionaryError {}

/// An immutable raw resource and the SHA-256 of all its bytes.
///
/// Clones share storage. Debug output omits the contents and digest.
#[derive(Clone)]
pub struct Dictionary {
    bytes: Shared<[u8]>,
    digest: [u8; 32],
}

impl fmt::Debug for Dictionary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dictionary")
            .field("len", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

impl Dictionary {
    /// Copies and hashes a nonempty resource of at most 16 MiB.
    pub fn new(bytes: &[u8]) -> Result<Self, DictionaryError> {
        Self::with_options(bytes, DictionaryOptions::default())
    }

    /// Copies and hashes a nonempty resource within both size limits.
    pub fn with_options(bytes: &[u8], options: DictionaryOptions) -> Result<Self, DictionaryError> {
        if bytes.is_empty() {
            return Err(DictionaryError::TooShort);
        }
        if bytes.len() > MAX_SIZE.min(options.max_size) {
            return Err(DictionaryError::TooLarge);
        }
        Ok(Self {
            bytes: Shared::from(bytes),
            digest: Sha256::checksum(bytes),
        })
    }

    /// The exact bytes used for compression and hashing.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The dictionary identifier on the wire.
    #[must_use]
    pub const fn digest(&self) -> [u8; 32] {
        self.digest
    }

    /// Builds an encoder index of at most 16 MiB, shared by clones.
    #[must_use]
    pub fn prepare(&self) -> PreparedDictionary {
        let bytes = self.bytes();
        // Four candidate offsets per row. Sample uniformly across the
        // resource when it is larger than the index. Keep recent matches
        // first, which usually gives a cheaper distance.
        let rows = bytes.len().div_ceil(4).next_power_of_two().min(1 << 20);
        let mut table = vec![[0; 4]; rows];
        let step = bytes.len().div_ceil(4 * rows);
        for (pos, word) in bytes.windows(4).enumerate().step_by(step) {
            let row = &mut table[bucket(word, rows)];
            row.rotate_right(1);
            row[0] = pos as u32 + 1;
        }
        PreparedDictionary {
            dictionary: self.clone(),
            index: Shared::new(table),
        }
    }
}

fn bucket(word: &[u8], rows: usize) -> usize {
    let [a, b, c, d, ..] = *word else { return 0 };
    let hash = u32::from_le_bytes([a, b, c, d]).wrapping_mul(0x9e37_79b1);
    ((u64::from(hash) * rows as u64) >> 32) as usize
}

/// An immutable encoding index and its underlying dictionary.
#[derive(Clone)]
pub struct PreparedDictionary {
    dictionary: Dictionary,
    index: Shared<Vec<[u32; 4]>>,
}

impl fmt::Debug for PreparedDictionary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedDictionary")
            .field("dictionary", &self.dictionary)
            .field("index_bytes", &self.index_bytes())
            .finish()
    }
}

impl core::ops::Deref for PreparedDictionary {
    type Target = Dictionary;
    fn deref(&self) -> &Dictionary {
        &self.dictionary
    }
}

impl PreparedDictionary {
    /// Copies, hashes and prepares a dictionary with the default size limit.
    pub fn new(bytes: &[u8]) -> Result<Self, DictionaryError> {
        Ok(Dictionary::new(bytes)?.prepare())
    }

    /// Returns the handle used for decoding.
    #[must_use]
    pub const fn dictionary(&self) -> &Dictionary {
        &self.dictionary
    }

    /// Space occupied by the match index, excluding the resource.
    #[must_use]
    pub fn index_bytes(&self) -> usize {
        size_of_val(self.index.as_slice())
    }

    /// Positions with the same first four bytes, most recent first.
    pub(crate) fn candidates<'a>(&'a self, input: &[u8]) -> impl Iterator<Item = usize> + 'a {
        let key = input.first_chunk::<4>().copied();
        self.index[bucket(input, self.index.len())]
            .into_iter()
            .filter_map(|p| p.checked_sub(1).map(|i| i as usize))
            .filter(move |&p| self.bytes()[p..].first_chunk::<4>().copied() == key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn limits_and_sharing() {
        assert_eq!(Dictionary::new(&[]).unwrap_err(), DictionaryError::TooShort);
        let options = DictionaryOptions { max_size: 3 };
        assert_eq!(
            Dictionary::with_options(b"abcd", options).unwrap_err(),
            DictionaryError::TooLarge
        );
        let d = Dictionary::new(b"abcdabcd").unwrap();
        let prepared = d.prepare();
        assert_eq!(prepared.digest(), Sha256::checksum(d.bytes()));
        assert!(Shared::ptr_eq(&prepared.bytes, &d.bytes));
        assert_eq!(prepared.candidates(b"abcd!").collect::<Vec<_>>(), [4, 0]);
        assert_eq!(prepared.candidates(b"abc").next(), None);
        assert!(!format!("{prepared:?}").contains("abcdabcd"));
    }
}
