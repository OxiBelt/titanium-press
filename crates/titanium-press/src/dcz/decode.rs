//! The dcz header and the Zstandard frames after it.

#[cfg(feature = "std")]
use alloc::vec::Vec;

use crate::deflate::{DecodeError, Progress, Status};
use crate::dictionary::{Dictionary, DictionaryError, HeaderReader};
use crate::{Format, zstd};

use super::DecodeOptions;

/// Verifies the dictionary before planning or starting any workers.
#[cfg(feature = "std")]
pub(super) fn parallel(
    input: &[u8],
    dictionary: &Dictionary,
    options: DecodeOptions,
    threads: core::num::NonZeroUsize,
) -> Result<Vec<u8>, DecodeError> {
    // The generic parallel accumulator needs room to double. Use
    // incremental allocation for unusually high limits on 32-bit hosts.
    if usize::BITS == 32 && options.max_output.is_none_or(|n| n >= 1 << 30) {
        return super::decompress_with(input, dictionary, &options);
    }
    dictionary.validate(Format::Dcz)?;
    let body = crate::dictionary::body(input, Format::Dcz, dictionary)?;
    let bytes = dictionary.bytes();
    let options = options.native(bytes.len());
    zstd::decode::decompress_dcz_parallel(body, &options, threads, bytes)
}

/// An incremental dcz decoder for a single dictionary.
///
/// The decoder checks the complete dcz header before decoding a block.
/// Each Zstandard frame starts with the same raw dictionary. Skippable
/// frames may precede or follow data frames but cannot replace them.
/// A second dcz header is an error, including between data frames.
pub struct Decoder {
    dictionary: Dictionary,
    header: HeaderReader,
    header_error: Option<DecodeError>,
    inner: zstd::Decoder,
}

impl core::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Decoder")
            .field("header_done", &self.header.is_done())
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

impl Decoder {
    /// Starts a stream with `dictionary` and the caller's limits.
    ///
    /// # Errors
    ///
    /// A [`DictionaryError`] if dcz does not allow this dictionary.
    pub fn new(dictionary: Dictionary, options: DecodeOptions) -> Result<Self, DictionaryError> {
        dictionary.validate(Format::Dcz)?;
        let options = options.native(dictionary.bytes().len());
        Ok(Self {
            dictionary,
            header: HeaderReader::default(),
            header_error: None,
            inner: zstd::Decoder::with_options(options),
        })
    }

    /// Decodes from `input` into `output`. [`Status::Done`] means a complete
    /// stream so far. More input starts another Zstandard frame.
    ///
    /// # Errors
    ///
    /// A [`DecodeError`] for a wrong header, an invalid frame or an exceeded
    /// limit. Every later call returns the same error until [`Self::reset`].
    /// An incomplete stream gives [`Status::NeedsInput`].
    pub fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        if let Some(error) = &self.header_error {
            return Err(error.clone());
        }
        let mut consumed = 0;
        if !self.header.is_done() {
            consumed = self
                .header
                .consume(input, Format::Dcz, &self.dictionary)
                .inspect_err(|error| {
                    self.header_error = Some(error.clone());
                })?;
            if !self.header.is_done() {
                return Ok(Progress {
                    consumed,
                    produced: 0,
                    status: Status::NeedsInput,
                });
            }
        }
        let mut progress =
            self.inner
                .decompress_dcz(&input[consumed..], output, self.dictionary.bytes())?;
        progress.consumed += consumed;
        Ok(progress)
    }

    /// Whether the stream so far is complete and all output was taken.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.inner.is_done()
    }

    /// Always true because more frames may follow.
    #[must_use]
    pub const fn accepts_input(&self) -> bool {
        true
    }

    /// How many bytes the caller received across all frames.
    #[must_use]
    pub fn total_out(&self) -> u64 {
        self.inner.total_out()
    }

    /// Starts over at the dcz header, keeping the options, dictionary and
    /// allocated memory.
    pub fn reset(&mut self) {
        self.header = HeaderReader::default();
        self.header_error = None;
        self.inner.reset();
    }

    #[cfg(feature = "tokio")]
    pub(crate) fn reuse(&mut self, memory: Vec<u8>) {
        self.inner.reuse(memory);
    }

    #[cfg(feature = "tokio")]
    pub(crate) fn recycle(self) -> Vec<u8> {
        self.inner.recycle()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dictionary::DCZ;

    // A match of eight bytes at offset four, from the raw dictionary
    // into the frame. No literal and an initial repeat offset.
    const FRAME: &[u8] = b"\x28\xB5\x2F\xFD\x20\x08\x3D\0\0\0\x01\x54\0\0\x05\x01";
    const SKIP: &[u8] = b"\x50\x2A\x4D\x18\x03\0\0\0abc";

    #[cfg(feature = "std")]
    #[test]
    fn single_frame_and_frame_jobs_use_the_same_history() -> Result<(), DecodeError> {
        use core::num::NonZeroUsize;

        let dictionary = Dictionary::new(b"0123abcd")?;
        let header = [DCZ.as_slice(), &dictionary.digest()].concat();
        // Four full raw blocks after a dictionary match, large enough
        // for workers within a frame and for one job per frame.
        let size = (4 << 17) + 8_u32;
        let mut frame = b"\x28\xB5\x2F\xFD\xA0".to_vec();
        frame.extend(size.to_le_bytes());
        frame.push(FRAME[6] & !1);
        frame.extend_from_slice(&FRAME[7..]);
        for last in [0, 0, 0, 1] {
            frame.extend([last, 0, 16]);
            frame.resize(frame.len() + (1 << 17), 7);
        }
        let mut expected = b"abcdabcd".to_vec();
        expected.resize(size as usize, 7);
        let limits = DecodeOptions::default();
        for n in [1, 2, 5] {
            let threads = NonZeroUsize::new(n).unwrap_or(NonZeroUsize::MIN);
            let decode = |body: &[&[u8]], options| {
                let input = [header.as_slice(), &body.concat()].concat();
                parallel(&input, &dictionary, options, threads)
            };
            assert!(decode(&[&frame], limits).as_ref() == Ok(&expected));
            let pair = [&frame[..], SKIP, &frame];
            assert!(decode(&pair, limits) == Ok(expected.repeat(2)));
            let small = DecodeOptions {
                max_output: Some(2 * u64::from(size) - 1),
                ..limits
            };
            assert_eq!(decode(&pair, small), Err(DecodeError::OutputLimit));
            let small = DecodeOptions {
                max_window: u64::from(size) - 1,
                ..limits
            };
            assert_eq!(
                decode(&pair, small),
                Err(zstd::FormatError::WindowTooLarge.into())
            );
            let error = DictionaryError::RepeatedHeader;
            assert_eq!(
                decode(&[&frame, &header, &frame], limits),
                Err(error.into())
            );
            assert_eq!(decode(&[SKIP], limits), Err(DecodeError::Truncated));
        }
        Ok(())
    }

    #[test]
    fn raw_history_and_split_headers() -> Result<(), DecodeError> {
        // Starts like a trained dictionary.
        let dictionary = Dictionary::new(b"\x37\xA4\x30\xECabcd")?;
        let header = [DCZ.as_slice(), &dictionary.digest()].concat();
        let mut decoder = Decoder::new(dictionary, DecodeOptions::default())?;
        let mut output = [0; 16];
        for &byte in header.iter().chain(SKIP) {
            let progress = decoder.decompress(&[byte], &mut output)?;
            assert_eq!(progress.status, Status::NeedsInput);
            assert_eq!((progress.consumed, progress.produced), (1, 0));
            assert!(!decoder.is_done());
        }
        let input = [FRAME, SKIP, FRAME, SKIP].concat();
        let progress = decoder.decompress(&input, &mut [])?;
        assert_eq!(progress.status, Status::NeedsOutput);
        assert_eq!(decoder.total_out(), 0);
        let rest = &input[progress.consumed..];
        let progress = decoder.decompress(rest, &mut output)?;
        assert_eq!(progress.consumed, rest.len());
        assert_eq!(progress.status, Status::Done);
        assert_eq!(decoder.total_out(), 16);
        assert_eq!(&output, b"abcdabcdabcdabcd");
        assert!(decoder.is_done() && decoder.accepts_input());
        decoder.decompress(&header[..7], &mut output)?;
        let repeated = Err(DictionaryError::RepeatedHeader.into());
        assert_eq!(decoder.decompress(&header[7..], &mut output), repeated);
        assert_eq!(decoder.decompress(FRAME, &mut output), repeated);
        decoder.reset();
        assert_eq!(decoder.total_out(), 0);
        assert!(!decoder.is_done());
        decoder.decompress(&header, &mut output)?;
        let named = b"\x28\xB5\x2F\xFD\x21\x07\x05\x29\0\0hello";
        let error = DecodeError::DictionaryMismatch {
            expected: 7,
            actual: 0,
        };
        assert_eq!(decoder.decompress(named, &mut output), Err(error));
        Ok(())
    }
}
