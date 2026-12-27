//! Dictionary-compressed Brotli encoding (RFC 9842 section 4).

use alloc::vec::Vec;
#[cfg(feature = "std")]
use core::num::NonZeroUsize;

use super::EncodeOptions;
use crate::brotli;
use crate::dictionary::{DictionaryError, PreparedDictionary};

/// Streaming encoder for one dcb stream.
///
/// The encoder shares the immutable dictionary and its match index. Even
/// after filling the window it can still refer to the entire dictionary.
/// Each copy from the dictionary stops at its end. A single call and
/// multiple writes produce identical bytes unless interrupted by a flush.
///
/// The window and stripe lengths are those of the Brotli level. Segments
/// are 128 KiB so a pool can check cancellation between bounded passes.
pub struct Encoder {
    inner: brotli::Encoder,
    dictionary: PreparedDictionary,
}

impl core::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Encoder")
            .field("inner", &self.inner)
            .finish()
    }
}

impl Encoder {
    /// Starts a dcb stream. Every nonempty prepared dictionary is valid.
    pub fn new(
        dictionary: PreparedDictionary,
        options: EncodeOptions,
    ) -> Result<Self, DictionaryError> {
        Ok(Self {
            inner: brotli::Encoder::for_dcb(options.level),
            dictionary,
        })
    }

    /// Accepts input and appends completed bytes to `output`.
    pub fn write(&mut self, input: &[u8], output: &mut Vec<u8>) {
        self.write_checked(input, output, &|| false);
    }

    /// Emits all pending input on a byte boundary, preserving the window.
    pub fn flush(&mut self, output: &mut Vec<u8>) {
        self.inner.flush_with_prefix(output, Some(&self.dictionary));
    }

    /// Appends the remaining bytes and ends this stream.
    pub fn finish(mut self, output: &mut Vec<u8>) {
        self.finish_checked(output, &|| false);
    }

    /// The number of input bytes accepted, including buffered input.
    #[must_use]
    pub const fn total_in(&self) -> u64 {
        self.inner.total_in()
    }

    #[cfg(feature = "tokio")]
    pub(crate) fn recycle(self) -> Vec<u8> {
        self.inner.recycle()
    }

    #[cfg(feature = "tokio")]
    pub(crate) fn reuse(&mut self, buffer: Vec<u8>) {
        self.inner.reuse(buffer);
    }

    pub(crate) fn write_checked(
        &mut self,
        input: &[u8],
        output: &mut Vec<u8>,
        cancel: &dyn Fn() -> bool,
    ) -> bool {
        self.inner
            .write_checked(input, output, Some(&self.dictionary), cancel)
    }

    pub(crate) fn finish_checked(
        &mut self,
        output: &mut Vec<u8>,
        cancel: &dyn Fn() -> bool,
    ) -> bool {
        self.inner
            .finish_checked(output, Some(&self.dictionary), cancel)
    }
}

#[cfg(feature = "std")]
pub(super) fn parallel(
    input: &[u8],
    dictionary: &PreparedDictionary,
    options: EncodeOptions,
    threads: NonZeroUsize,
) -> Result<Vec<u8>, DictionaryError> {
    let bound = options.output_bound(input.len(), dictionary)?;
    let mut output = crate::dictionary::encoded_buffer(bound, 0)?;
    dictionary.write_header(crate::Format::Dcb, &mut output);
    brotli::encode::compress_prefixed(input, options.level, dictionary, threads, &mut output);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dcb::{Level, compress_with};

    fn sample() -> Vec<u8> {
        let mut state = 1_u32;
        (0..4096)
            .map(|_| {
                state = state.wrapping_mul(0x915f_77f5).wrapping_add(1);
                (state >> 24) as u8
            })
            .collect()
    }

    #[test]
    fn large_input_bound() {
        let dictionary = PreparedDictionary::new(b"resource").unwrap();
        let options = EncodeOptions::default();
        let size = options.output_bound((1 << 31) - (256 << 10), &dictionary);
        if usize::BITS == 32 {
            assert_eq!(size, Err(DictionaryError::Capacity));
        } else {
            assert!(size.unwrap() > 0x7fff_ffff);
        }
        assert_eq!(
            options.output_bound(isize::MAX as usize, &dictionary),
            Err(DictionaryError::Capacity)
        );
    }

    #[test]
    fn every_level_uses_the_prefix() {
        let data = sample();
        let dictionary = PreparedDictionary::new(&data).unwrap();
        for n in 0..=11 {
            let options = EncodeOptions {
                level: Level::new(n).unwrap(),
            };
            let stream = compress_with(&data, &dictionary, &options).unwrap();
            assert_eq!(&stream[..4], b"\xffDCB");
            assert_eq!(stream[4..36], dictionary.digest());
            assert_eq!(crate::dcb::decompress(&stream, &data).unwrap(), data);
            assert!(stream.len() < 100, "level {n}, {} bytes", stream.len());
            let mut encoder = Encoder::new(dictionary.clone(), options).unwrap();
            let mut split = Vec::new();
            for chunk in data.chunks(31) {
                encoder.write(chunk, &mut split);
            }
            assert_eq!(encoder.total_in(), data.len() as u64);
            encoder.finish(&mut split);
            assert_eq!(split, stream);
        }
    }

    #[test]
    fn both_sides_of_a_flush_use_the_prefix() {
        let data = sample();
        let dictionary = PreparedDictionary::new(&data).unwrap();
        let mut encoder = Encoder::new(dictionary, EncodeOptions::default()).unwrap();
        let mut out = Vec::new();
        encoder.write(&data[..2048], &mut out);
        encoder.flush(&mut out);
        encoder.write(&data[2048..], &mut out);
        encoder.finish(&mut out);
        assert!(out.len() < 200);
        assert_eq!(crate::dcb::decompress(&out, &data).unwrap(), data);
    }

    #[test]
    fn a_header_only_once_even_for_empty_flushes() {
        let dictionary = PreparedDictionary::new(b"X").unwrap();
        let mut out = vec![1, 2];
        let mut encoder = Encoder::new(dictionary.clone(), EncodeOptions::default()).unwrap();
        encoder.flush(&mut out);
        encoder.flush(&mut out);
        encoder.finish(&mut out);
        assert_eq!(&out[..6], b"\x01\x02\xffDCB");
        assert_eq!(out[6..38], dictionary.digest());
        assert!(out.len() < 48);
        let decoded = brotli::decompress(&out[38..], &brotli::DecodeOptions::default()).unwrap();
        assert!(decoded.is_empty());
    }

    #[cfg(feature = "std")]
    #[test]
    fn segments_share_the_prefix_in_parallel() {
        let data = sample();
        let dictionary = PreparedDictionary::new(&data).unwrap();
        let input = data.repeat(100);
        let threads = NonZeroUsize::new(2).unwrap();
        for level in [Level::FASTEST, Level::DEFAULT] {
            let options = EncodeOptions { level };
            let serial = compress_with(&input, &dictionary, &options).unwrap();
            let output = parallel(&input, &dictionary, options, threads).unwrap();
            assert!(output == serial);
        }
    }

    #[cfg(feature = "tokio")]
    #[test]
    fn cancellation_during_finish_and_recycling() {
        use core::cell::Cell;

        let data = sample();
        let dictionary = PreparedDictionary::new(&data).unwrap();
        let options = EncodeOptions { level: Level::BEST };
        let mut encoder = Encoder::new(dictionary, options).unwrap();
        let mut output = Vec::new();
        assert!(encoder.write_checked(&data, &mut output, &|| false));
        let checks = Cell::new(0);
        let stop = || checks.replace(checks.get() + 1) == 3;
        assert!(!encoder.finish_checked(&mut output, &stop));
        assert_eq!(checks.get(), 4);
        let buffer = encoder.recycle();
        assert!(buffer.is_empty() && buffer.capacity() >= data.len());
        let dictionary = PreparedDictionary::new(b"different").unwrap();
        let mut encoder = Encoder::new(dictionary.clone(), options).unwrap();
        encoder.reuse(buffer);
        output.clear();
        assert!(encoder.finish_checked(&mut output, &|| false));
        assert_eq!(output, compress_with(b"", &dictionary, &options).unwrap());
    }
}
