//! The zlib stream writer: a 2-byte header, an optional preset dictionary
//! identifier, the DEFLATE stream and the Adler-32 of the data (RFC 1950).

use alloc::vec::Vec;
#[cfg(feature = "std")]
use core::num::NonZeroUsize;

use crate::checksum::Adler32;
#[cfg(feature = "std")]
use crate::deflate::parallel;
use crate::deflate::{Deflater, Level};

/// A streaming zlib encoder.
///
/// The header goes out with the first output; [`Encoder::finish`] ends
/// the DEFLATE stream and appends the Adler-32 checksum.
///
/// ```
/// use titanium_press::deflate::Level;
/// use titanium_press::zlib::{Encoder, compress};
///
/// let mut out = Vec::new();
/// let mut encoder = Encoder::new(Level::DEFAULT);
/// encoder.write(b"hello, ", &mut out);
/// encoder.write(b"world", &mut out);
/// encoder.finish(&mut out);
/// assert_eq!(out[..2], [0x78, 0x9c]);
/// assert_eq!(out, compress(b"hello, world", Level::DEFAULT));
/// ```
#[derive(Clone, Debug)]
pub struct Encoder {
    deflater: Deflater,
    adler: Adler32,
    /// The header bytes not yet written.
    header: Option<Header>,
}

/// A zlib header: CMF, FLG and the optional DICTID.
#[derive(Clone, Copy, Debug)]
struct Header {
    bytes: [u8; 6],
    len: usize,
}

impl Header {
    fn new(level: Level, dictionary_id: Option<u32>) -> Self {
        // CM 8 (DEFLATE), CINFO 7 (32 KiB window).
        let cmf: u8 = 0x78;
        // FLEVEL as zlib sets it.
        let flevel: u8 = match level.get() {
            0 | 1 => 0,
            2..=5 => 1,
            6 => 2,
            _ => 3,
        };
        let fdict = u8::from(dictionary_id.is_some());
        let mut flg = flevel << 6 | fdict << 5;
        let check = (u16::from(cmf) << 8 | u16::from(flg)) % 31;
        if check != 0 {
            flg += (31 - check) as u8;
        }
        let mut bytes = [cmf, flg, 0, 0, 0, 0];
        let mut len = 2;
        if let Some(id) = dictionary_id {
            bytes[2..].copy_from_slice(&id.to_be_bytes());
            len = 6;
        }
        Self { bytes, len }
    }
}

impl Encoder {
    /// An encoder at `level`.
    #[must_use]
    pub fn new(level: Level) -> Self {
        Self::with_deflater(Deflater::new(level), level)
    }

    /// The same with a new or reset `deflater` at `level`.
    pub(crate) fn with_deflater(deflater: Deflater, level: Level) -> Self {
        Self {
            deflater,
            adler: Adler32::new(),
            header: Some(Header::new(level, None)),
        }
    }

    /// The DEFLATE encoder, for another stream.
    #[cfg(feature = "tokio")]
    pub(crate) fn into_deflater(self) -> Deflater {
        self.deflater
    }

    /// An encoder at `level` with the preset dictionary `dictionary`: the
    /// header sets FDICT and carries the dictionary's Adler-32 (DICTID),
    /// and matches may refer into the dictionary, which the decoder must
    /// supply.
    #[must_use]
    pub fn with_dictionary(level: Level, dictionary: &[u8]) -> Self {
        let id = Adler32::checksum(dictionary);
        Self {
            deflater: Deflater::with_dictionary(level, dictionary),
            adler: Adler32::new(),
            header: Some(Header::new(level, Some(id))),
        }
    }

    fn write_header(&mut self, output: &mut Vec<u8>) {
        if let Some(header) = self.header.take() {
            output.extend_from_slice(&header.bytes[..header.len]);
        }
    }

    /// Compresses `input`, appending the bytes completed so far to
    /// `output`.
    pub fn write(&mut self, input: &[u8], output: &mut Vec<u8>) {
        self.write_header(output);
        self.adler.update(input);
        self.deflater.write(input, output);
    }

    /// Emits all input so far and ends `output` on a byte boundary with a
    /// DEFLATE sync flush.
    pub fn flush(&mut self, output: &mut Vec<u8>) {
        self.write_header(output);
        self.deflater.flush(output);
    }

    /// Ends the stream: the final DEFLATE block and the Adler-32 checksum.
    pub fn finish(mut self, output: &mut Vec<u8>) {
        self.end(output);
    }

    /// [`Encoder::finish`] for an encoder whose DEFLATE encoder is used
    /// again.
    pub(crate) fn end(&mut self, output: &mut Vec<u8>) {
        self.write_header(output);
        self.deflater.end(output);
        output.extend_from_slice(&self.adler.value().to_be_bytes());
    }

    /// The number of input bytes written so far.
    #[must_use]
    pub const fn total_in(&self) -> u64 {
        self.deflater.total_in()
    }
}

/// Compresses `input` into a zlib stream in one call.
#[must_use]
pub fn compress(input: &[u8], level: Level) -> Vec<u8> {
    let mut output = Vec::with_capacity(input.len() / 2 + 64);
    let mut encoder = Encoder::new(level);
    encoder.write(input, &mut output);
    encoder.finish(&mut output);
    output
}

/// Compresses `input` into a zlib stream in one call on up to `threads`
/// threads, one of which is the calling one.
///
/// The result is the same as that of [`compress`]. See
/// [`deflate_parallel`](crate::deflate::deflate_parallel) for how many
/// threads an input can use.
///
/// ```
/// use std::num::NonZeroUsize;
/// use titanium_press::deflate::Level;
/// use titanium_press::zlib::{compress, compress_parallel};
///
/// let input = b"hello, hello ".repeat(200_000);
/// let threads = NonZeroUsize::new(3).unwrap();
/// let output = compress_parallel(&input, Level::DEFAULT, threads);
/// assert!(output == compress(&input, Level::DEFAULT));
/// ```
#[cfg(feature = "std")]
#[must_use]
pub fn compress_parallel(input: &[u8], level: Level, threads: NonZeroUsize) -> Vec<u8> {
    if !parallel::splits(input.len(), level, threads) {
        return compress(input, level);
    }
    let header = Header::new(level, None);
    let header = &header.bytes[..header.len];
    let (mut output, adler): (_, Adler32) = parallel::compress(header, input, level, threads, 4);
    output.extend_from_slice(&adler.value().to_be_bytes());
    output.shrink_to_fit();
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_check_and_level_flags() {
        let expected = [
            [0x78, 0x01],
            [0x78, 0x01],
            [0x78, 0x5e],
            [0x78, 0x5e],
            [0x78, 0x5e],
            [0x78, 0x5e],
            [0x78, 0x9c],
            [0x78, 0xda],
            [0x78, 0xda],
            [0x78, 0xda],
        ];
        for (n, bytes) in (0..=9).zip(expected) {
            let level = Level::new(n).unwrap();
            let out = compress(b"", level);
            assert_eq!(out[..2], bytes, "level {n}");
            assert_eq!((u16::from(out[0]) << 8 | u16::from(out[1])) % 31, 0);
            assert_eq!(out[1] & 0x20, 0);
        }
    }

    #[test]
    fn empty_stream() {
        let out = compress(b"", Level::DEFAULT);
        assert_eq!(out, [0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01]);
        let mut streamed = Vec::new();
        Encoder::new(Level::DEFAULT).finish(&mut streamed);
        assert_eq!(streamed, out);
    }

    #[test]
    fn dictionary_header() {
        let dictionary = b"hello world";
        let mut out = Vec::new();
        let mut encoder = Encoder::with_dictionary(Level::DEFAULT, dictionary);
        encoder.write(b"hello world, hello", &mut out);
        encoder.finish(&mut out);
        assert_eq!(out[..2], [0x78, 0xbb]);
        assert_eq!((u16::from(out[0]) << 8 | u16::from(out[1])) % 31, 0);
        assert_ne!(out[1] & 0x20, 0);
        let id = Adler32::checksum(dictionary);
        assert_eq!(out[2..6], id.to_be_bytes());
        let adler = Adler32::checksum(b"hello world, hello");
        assert_eq!(out[out.len() - 4..], adler.to_be_bytes());
    }

    #[test]
    fn streaming_matches_one_shot() {
        let input: Vec<u8> = (0..100_000u32)
            .map(|i| (i.wrapping_mul(i) >> 7) as u8)
            .collect();
        for n in [0, 1, 6, 9] {
            let level = Level::new(n).unwrap();
            let mut out = Vec::new();
            let mut encoder = Encoder::new(level);
            for chunk in input.chunks(777) {
                encoder.write(chunk, &mut out);
            }
            assert_eq!(encoder.total_in(), input.len() as u64);
            encoder.finish(&mut out);
            assert_eq!(out, compress(&input, level));
        }
    }
}
