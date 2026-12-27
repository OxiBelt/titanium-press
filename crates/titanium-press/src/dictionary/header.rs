//! RFC 9842 headers.

use super::{Dictionary, DictionaryError};
use crate::Format;
use crate::deflate::DecodeError;
#[cfg(test)]
use alloc::vec::Vec;

pub(crate) const DCZ: &[u8; 8] = b"\x5e\x2a\x4d\x18\x20\x00\x00\x00";
pub(crate) const DCB: &[u8; 4] = b"\xffDCB";

/// A parsed dictionary identifier. Parsing does not authenticate the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// The content coding, either `dcz` or `dcb`.
    pub format: Format,
    /// SHA-256 of the entire raw resource.
    pub digest: [u8; 32],
    /// The offset of the compressed payload.
    pub header_len: usize,
}

impl Header {
    /// Inspects the start of a stream without consuming it.
    ///
    /// Returns `Ok(None)` for a possible incomplete prefix. Supply the
    /// original stream, including this header, to the selected decoder.
    pub fn parse(input: &[u8]) -> Result<Option<Self>, DecodeError> {
        for (format, magic) in [(Format::Dcz, DCZ.as_slice()), (Format::Dcb, DCB.as_slice())] {
            if let Some(body) = input.strip_prefix(magic) {
                return Ok(body.first_chunk().map(|digest| Self {
                    format,
                    digest: *digest,
                    header_len: magic.len() + 32,
                }));
            }
            if magic.starts_with(input) {
                return Ok(None);
            }
        }
        Err(DictionaryError::InvalidHeader.into())
    }

    /// Checks the coding, dictionary size and identifier.
    pub fn verify(&self, format: Format, dictionary: &Dictionary) -> Result<(), DictionaryError> {
        dictionary.validate(format)?;
        if self.format != format {
            return Err(DictionaryError::InvalidHeader);
        }
        if self.digest != dictionary.digest() {
            return Err(DictionaryError::Mismatch);
        }
        Ok(())
    }
}

impl Dictionary {
    /// Checks the minimum size for the requested transport coding.
    pub fn validate(&self, format: Format) -> Result<(), DictionaryError> {
        match format {
            Format::Dcz if self.bytes().len() < 8 => Err(DictionaryError::TooShort),
            Format::Dcb | Format::Dcz => Ok(()),
            _ => Err(DictionaryError::InvalidHeader),
        }
    }

    #[cfg(test)]
    pub(crate) fn write_header(&self, format: Format, out: &mut Vec<u8>) {
        out.extend_from_slice(if format == Format::Dcz { DCZ } else { DCB });
        out.extend_from_slice(&self.digest());
    }
}

/// Only callers that already have the whole stream use this entry point.
#[cfg(all(test, feature = "std"))]
pub(crate) fn body<'a>(
    input: &'a [u8],
    format: Format,
    dictionary: &Dictionary,
) -> Result<&'a [u8], DecodeError> {
    let header = Header::parse(input)?.ok_or(DecodeError::Truncated)?;
    header.verify(format, dictionary)?;
    Ok(&input[header.header_len..])
}

#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct HeaderReader {
    filled: usize,
    done: bool,
}

#[cfg(test)]
impl HeaderReader {
    pub(crate) fn is_done(&self) -> bool {
        self.done
    }

    pub(crate) fn consume(
        &mut self,
        input: &[u8],
        format: Format,
        dictionary: &Dictionary,
    ) -> Result<usize, DecodeError> {
        let magic: &[u8] = if format == Format::Dcz { DCZ } else { DCB };
        let expected = magic.iter().chain(&dictionary.digest).skip(self.filled);
        let mut consumed = 0;
        for (given, want) in input.iter().zip(expected) {
            if given != want {
                return Err(if self.filled < magic.len() {
                    DictionaryError::InvalidHeader
                } else {
                    DictionaryError::Mismatch
                }
                .into());
            }
            self.filled += 1;
            consumed += 1;
        }
        self.done = self.filled == magic.len() + 32;
        Ok(consumed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_prefix() {
        let dict = Dictionary::new(b"dictionary").unwrap();
        for format in [Format::Dcz, Format::Dcb] {
            let mut bytes = Vec::new();
            dict.write_header(format, &mut bytes);
            let len = bytes.len();
            assert_eq!(Format::detect(&bytes), Some(format));
            let mut reader = HeaderReader::default();
            for i in 0..len {
                assert!(!reader.is_done());
                assert_eq!(Header::parse(&bytes[..i]), Ok(None));
                assert_eq!(reader.consume(&bytes[i..=i], format, &dict), Ok(1));
            }
            assert!(reader.is_done());
            bytes.extend_from_slice(b"body");
            let h = Header::parse(&bytes).unwrap().unwrap();
            assert_eq!(h.header_len, len);
            assert_eq!(h.verify(format, &dict), Ok(()));
            #[cfg(feature = "std")]
            assert_eq!(body(&bytes, format, &dict), Ok(b"body".as_slice()));
            bytes[len - 1] ^= 1;
            assert_eq!(
                Header::parse(&bytes)
                    .unwrap()
                    .unwrap()
                    .verify(format, &dict),
                Err(DictionaryError::Mismatch)
            );
        }
        assert!(Header::parse(b"bad").is_err());
    }
}
