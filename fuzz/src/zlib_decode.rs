//! `zlib_decode`: the zlib decoders over any bytes.

use titanium_press::deflate::{DecodeError, InflateOptions};
use titanium_press::zlib;

use crate::input::Input;
use crate::stream::{
    MAX_REENCODE, MAX_STREAM, check_agree, check_limit_boundary, decode_split, inflate_options,
    level,
};

/// Decodes the rest of the input as a zlib stream, with an optional
/// preset dictionary from the input, one-shot and with a
/// [`zlib::Decoder`] over fuzzed input pieces and output slices, and
/// checks that both give the same output or the same error, within the
/// output limit. Decoded data must decode the same at an output limit of
/// exactly its length, fail one byte below it, and round-trip through a
/// [`zlib::Encoder`] with the same dictionary.
///
/// Input: options (see `stream::inflate_options`), a byte whose low bit
/// selects a dictionary, then the dictionary (16-bit length-prefixed
/// field), the input piece and output slice sizes (8-bit length-prefixed
/// fields), the level byte, then the stream.
pub fn zlib_decode(data: &[u8]) {
    let mut input = Input::new(data);
    let options = inflate_options(&mut input, data.len());
    let dictionary = if input.bool() {
        Some(input.field())
    } else {
        None
    };
    let in_sizes = input.short_field();
    let out_sizes = input.short_field();
    let level = level(&mut input);
    let stream = input.rest();
    if stream.len() > MAX_STREAM {
        return;
    }
    let one_shot = |stream: &[u8], options: &InflateOptions| match dictionary {
        Some(dict) => zlib::decompress_with_dictionary(stream, dict, options),
        None => zlib::decompress(stream, options),
    };
    let decode = |options: InflateOptions| {
        let whole = one_shot(stream, &options);
        let mut decoder = zlib::Decoder::with_options(options);
        if let Some(dict) = dictionary {
            decoder.set_dictionary(dict);
        }
        let streaming = decode_split(
            &mut decoder,
            stream,
            in_sizes,
            out_sizes,
            options.max_output,
        );
        check_agree(&whole, &streaming, options.max_output);
        whole
    };
    let decoded = match decode(options) {
        Ok(decoded) => decoded,
        Err(DecodeError::DictionaryMismatch { actual, .. }) => {
            let dict = dictionary.unwrap();
            assert_eq!(actual, titanium_press::checksum::Adler32::checksum(dict));
            return;
        }
        Err(_) => return,
    };
    check_limit_boundary(&decoded, |max_output| {
        decode(InflateOptions {
            max_output,
            ..options
        })
    });
    if decoded.len() <= MAX_REENCODE {
        let mut encoder = match dictionary {
            Some(dict) => zlib::Encoder::with_dictionary(level, dict),
            None => zlib::Encoder::new(level),
        };
        let mut encoded = Vec::new();
        encoder.write(&decoded, &mut encoded);
        encoder.finish(&mut encoded);
        if dictionary.is_none() {
            assert!(encoded == zlib::compress(&decoded, level), "{level:?}");
        }
        let again = one_shot(&encoded, &InflateOptions::default());
        assert!(again.as_deref() == Ok(&decoded[..]), "{level:?}");
    }
}
