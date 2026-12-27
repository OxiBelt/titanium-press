//! Header validation before invoking the shared Brotli state machine.
use super::DecodeOptions;
use crate::deflate::{DecodeError, Progress, Status};
use crate::dictionary::{Dictionary, DictionaryError, HeaderReader};
use crate::{Format, brotli};
#[cfg(feature = "std")]
use alloc::vec::Vec;

/// Incremental Shared Brotli decoder with a verified raw prefix.
#[derive(Debug)]
pub struct Decoder {
    dictionary: Dictionary,
    header: HeaderReader,
    error: Option<DecodeError>,
    inner: brotli::Decoder,
}
impl Decoder {
    #[cfg(feature = "tokio")]
    pub(crate) fn recycle(self) -> Vec<u8> {
        self.inner.recycle()
    }
    #[cfg(feature = "tokio")]
    pub(crate) fn reuse(&mut self, buffer: Vec<u8>) {
        self.inner.reuse(buffer);
    }

    /// Starts a new resource and checks the dictionary configuration.
    pub fn new(dictionary: Dictionary, options: DecodeOptions) -> Result<Self, DictionaryError> {
        dictionary.validate(Format::Dcb)?;
        let mut inner = brotli::Decoder::with_options(options.native());
        inner.set_prefix(dictionary.clone());
        Ok(Self {
            dictionary,
            header: HeaderReader::default(),
            error: None,
            inner,
        })
    }

    /// Decodes a chunk. The first error persists until reset.
    pub fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        let n = self
            .header
            .consume(input, Format::Dcb, &self.dictionary)
            .inspect_err(|e| self.error = Some(e.clone()))?;
        if !self.header.is_done() {
            return Ok(Progress {
                consumed: n,
                produced: 0,
                status: Status::NeedsInput,
            });
        }
        let mut p = self.inner.decompress(&input[n..], output)?;
        p.consumed += n;
        Ok(p)
    }
    /// Whether the resource has ended.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.inner.is_done()
    }
    /// Number of decoded bytes.
    #[must_use]
    pub fn total_out(&self) -> u64 {
        self.inner.total_out()
    }
    /// Restarts with the same prefix and limits.
    pub fn reset(&mut self) {
        self.inner.reset();
        self.header = HeaderReader::default();
        self.error = None;
    }
}

#[cfg(feature = "std")]
pub(super) fn parallel(
    input: &[u8],
    dictionary: &Dictionary,
    options: DecodeOptions,
    threads: core::num::NonZeroUsize,
) -> Result<Vec<u8>, DecodeError> {
    let body = crate::dictionary::body(input, Format::Dcb, dictionary)?;
    brotli::decode::parallel_with_prefix(body, &options.native(), threads, Some(dictionary))
}
