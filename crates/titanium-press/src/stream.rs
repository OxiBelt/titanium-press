//! The streaming API shared by every format: [`Decode`] and [`Encode`].
//!
//! The streaming decoders and encoders do no I/O: the caller passes
//! slices and vectors. These traits let code handle any of them, whatever
//! the format. Their methods are the types' own methods of the same
//! names. The traits are sealed: only the types of this crate implement
//! them.
//!
//! | Format | [`Decode`] | [`Encode`] |
//! |---|---|---|
//! | raw DEFLATE | [`deflate::Inflater`] | [`deflate::Deflater`] |
//! | zlib | [`zlib::Decoder`] | [`zlib::Encoder`] |
//! | gzip | [`gzip::Decoder`] | [`gzip::Encoder`] |
//! | Zstandard | [`zstd::Decoder`] | [`zstd::Encoder`] |
//! | Dictionary-compressed Zstandard | [`dcz::Decoder`] | [`dcz::Encoder`] |
//! | Dictionary-compressed Brotli | [`dcb::Decoder`] | [`dcb::Encoder`] |
//! | Brotli | [`brotli::Decoder`] | [`brotli::Encoder`] |
//! | xz | [`xz::Decoder`] | [`xz::Encoder`] |
//! | bzip2 | [`bzip2::Decoder`] | [`bzip2::Encoder`] |
//! | LZ4 frames | [`lz4::Decoder`] | [`lz4::Encoder`] |
//!
//! With the `tokio` feature, so do the decoders and encoders of a
//! `pool::ContextPool`, for raw DEFLATE, zlib, gzip, dcz and dcb.
//!
//! ```
//! use titanium_press::deflate::Level;
//! use titanium_press::stream::Encode;
//! use titanium_press::{gzip, zlib};
//!
//! fn encode<E: Encode>(mut encoder: E, parts: &[&[u8]]) -> Vec<u8> {
//!     let mut out = Vec::new();
//!     for part in parts {
//!         encoder.write(part, &mut out);
//!     }
//!     encoder.finish(&mut out);
//!     out
//! }
//!
//! let parts = [&b"hello, "[..], b"world"];
//! let level = Level::DEFAULT;
//! let stream = encode(gzip::Encoder::new(level), &parts);
//! assert_eq!(stream, gzip::compress(b"hello, world", level));
//! let stream = encode(zlib::Encoder::new(level), &parts);
//! assert_eq!(stream, zlib::compress(b"hello, world", level));
//! ```

use alloc::vec::Vec;

use crate::deflate::{self, DecodeError, Progress};
#[cfg(feature = "tokio")]
use crate::pool;
use crate::{brotli, bzip2, dcb, dcz, gzip, lz4, xz, zlib, zstd};

mod sealed {
    /// Keeps the traits to the types of this crate.
    pub trait Sealed {}
}

use sealed::Sealed;

/// A streaming decoder.
///
/// Any split of the input and output gives the same decoded bytes and the
/// same final result.
pub trait Decode: Sealed {
    /// Decodes from `input` into `output`.
    ///
    /// The call returns when the stream ends
    /// ([`Status::Done`](deflate::Status::Done)), when it needs more input
    /// ([`Status::NeedsInput`](deflate::Status::NeedsInput), with all of
    /// `input` consumed) or when `output` is full and more is to come
    /// ([`Status::NeedsOutput`](deflate::Status::NeedsOutput)). In the
    /// last case the decoder may hold output that needs no more input,
    /// even if it consumed all of `input`.
    ///
    /// # Errors
    ///
    /// A [`DecodeError`] for malformed input or an exceeded output limit.
    /// Every later call returns it again.
    fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError>;

    /// Whether the input so far ends with a complete stream.
    fn is_done(&self) -> bool;

    /// Whether the decoder reads on if more input follows. It is `false`
    /// once the stream has ended for good: the decoder then consumes
    /// nothing. A decoder that reads several gzip members, Zstandard frames
    /// or bzip2 streams accepts input even when
    /// [`is_done`](Decode::is_done) is `true`, because another one may
    /// follow.
    fn accepts_input(&self) -> bool {
        !self.is_done()
    }

    /// The bytes decoded so far.
    fn total_out(&self) -> u64;
}

/// A streaming encoder.
///
/// The output does not depend on how the input is split between calls,
/// except for the calls of [`flush`](Encode::flush).
pub trait Encode: Sealed {
    /// Compresses `input`, appending the bytes completed so far to
    /// `output`. Some input may stay buffered until a later call.
    fn write(&mut self, input: &[u8], output: &mut Vec<u8>);

    /// Appends what a decoder needs to decode all input so far. It costs
    /// a few bytes each time, and compression where it is frequent.
    fn flush(&mut self, output: &mut Vec<u8>);

    /// Ends the stream, appending the rest of it to `output`.
    fn finish(self, output: &mut Vec<u8>)
    where
        Self: Sized;

    /// The number of input bytes written so far.
    fn total_in(&self) -> u64;
}

/// Implements [`Decode`] with the type's own methods; the names in
/// brackets are those that replace a default of the trait.
macro_rules! decode {
    ($type:ty, [$($own:ident)?]) => {
        impl Sealed for $type {}

        impl Decode for $type {
            fn decompress(
                &mut self,
                input: &[u8],
                output: &mut [u8],
            ) -> Result<Progress, DecodeError> {
                self.decompress(input, output)
            }

            fn is_done(&self) -> bool {
                self.is_done()
            }

            $(fn $own(&self) -> bool {
                self.$own()
            })?

            fn total_out(&self) -> u64 {
                self.total_out()
            }
        }
    };
}

decode!(deflate::Inflater, []);
decode!(zlib::Decoder, []);
decode!(gzip::Decoder, [accepts_input]);
decode!(zstd::Decoder, [accepts_input]);
decode!(brotli::Decoder, []);
decode!(dcb::Decoder, []);
decode!(dcz::Decoder, [accepts_input]);
decode!(xz::Decoder, [accepts_input]);
decode!(bzip2::Decoder, [accepts_input]);
decode!(lz4::Decoder, [accepts_input]);
#[cfg(feature = "tokio")]
decode!(pool::ContextDecoder, [accepts_input]);

/// Implements [`Encode`] with the type's own methods.
macro_rules! encode {
    ($type:ty) => {
        impl Sealed for $type {}

        impl Encode for $type {
            fn write(&mut self, input: &[u8], output: &mut Vec<u8>) {
                self.write(input, output);
            }

            fn flush(&mut self, output: &mut Vec<u8>) {
                self.flush(output);
            }

            fn finish(self, output: &mut Vec<u8>) {
                self.finish(output);
            }

            fn total_in(&self) -> u64 {
                self.total_in()
            }
        }
    };
}

encode!(deflate::Deflater);
encode!(zlib::Encoder);
encode!(gzip::Encoder);
encode!(zstd::Encoder);
encode!(brotli::Encoder);
encode!(dcb::Encoder);
encode!(dcz::Encoder);
encode!(xz::Encoder);
encode!(bzip2::Encoder);
encode!(lz4::Encoder);
#[cfg(feature = "tokio")]
encode!(pool::ContextEncoder);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deflate::{InflateOptions, Level, Status};

    fn encode<E: Encode>(mut encoder: E, parts: [&[u8]; 2]) -> Vec<u8> {
        let mut out = Vec::new();
        encoder.write(parts[0], &mut out);
        encoder.flush(&mut out);
        encoder.write(parts[1], &mut out);
        assert_eq!(encoder.total_in(), (parts[0].len() + parts[1].len()) as u64);
        encoder.finish(&mut out);
        out
    }

    /// Decodes a stream and more input after it; returns the data and the
    /// input consumed.
    fn decode<D: Decode>(mut decoder: D, input: &[u8]) -> (Vec<u8>, usize) {
        assert!(!decoder.is_done() && decoder.accepts_input());
        let mut out = vec![0; 64];
        let p = decoder.decompress(input, &mut out).unwrap();
        assert_eq!(p.status, Status::Done);
        assert!(decoder.is_done() && !decoder.accepts_input());
        assert_eq!(decoder.total_out(), p.produced as u64);
        out.truncate(p.produced);
        (out, p.consumed)
    }

    #[test]
    fn every_format_round_trips_through_the_traits() {
        fn check<E: Encode, D: Decode>(encoder: E, decoder: D) {
            let mut stream = encode(encoder, [b"hello, ", b"world"]);
            let len = stream.len();
            stream.extend_from_slice(b"rest");
            assert_eq!(decode(decoder, &stream), (b"hello, world".to_vec(), len));
        }
        let level = Level::DEFAULT;
        let options = InflateOptions::default();
        check(deflate::Deflater::new(level), deflate::Inflater::new());
        check(zlib::Encoder::new(level), zlib::Decoder::new());
        let one_member = gzip::GzipOptions {
            multi_member: false,
            ..gzip::GzipOptions::default()
        };
        check(
            gzip::Encoder::new(level),
            gzip::Decoder::with_gzip_options(options, one_member),
        );
        let one_frame = zstd::DecodeOptions {
            multi_frame: false,
            ..zstd::DecodeOptions::default()
        };
        check(
            zstd::Encoder::new(zstd::Level::DEFAULT),
            zstd::Decoder::with_options(one_frame),
        );
        let level = brotli::Level::DEFAULT;
        check(brotli::Encoder::new(level), brotli::Decoder::new());
        let one_frame = lz4::DecodeOptions {
            multi_frame: false,
            ..lz4::DecodeOptions::default()
        };
        check(
            lz4::Encoder::new(lz4::Level::DEFAULT),
            lz4::Decoder::with_options(one_frame),
        );
    }

    #[test]
    fn a_bzip2_encoder_flushes_by_ending_the_stream() {
        let level = bzip2::Level::DEFAULT;
        let parts = [&b"hello, "[..], b"world"];
        let stream = encode(bzip2::Encoder::new(level), parts);
        let streams = parts.map(|part| bzip2::compress(part, level));
        assert_eq!(stream, streams.concat());
        let options = bzip2::DecodeOptions::default();
        let data = bzip2::decompress(&stream, &options);
        assert_eq!(data.unwrap(), b"hello, world");
    }

    #[test]
    fn an_xz_decoder_decodes_through_the_trait() {
        // An empty stream, as the `xz` program writes it.
        let stream = b"\xfd7zXZ\0\0\x04\xe6\xd6\xb4\x46\0\0\0\0\x1c\xdf\x44\x21\
            \x1f\xb6\xf3\x7d\x01\0\0\0\0\x04YZ";
        let options = xz::DecodeOptions {
            multi_stream: false,
            ..xz::DecodeOptions::default()
        };
        let input = [stream, &b"rest"[..]].concat();
        let decoder = xz::Decoder::with_options(options);
        assert_eq!(decode(decoder, &input), (Vec::new(), stream.len()));
    }

    #[test]
    fn a_gzip_decoder_accepts_more_members() {
        let stream = gzip::compress(b"one", Level::DEFAULT);
        let mut decoder = gzip::Decoder::new();
        let mut out = [0; 8];
        for _ in 0..2 {
            decoder.decompress(&stream, &mut out).unwrap();
            assert!(Decode::is_done(&decoder) && Decode::accepts_input(&decoder));
        }
        assert_eq!(Decode::total_out(&decoder), 6);
    }
}
