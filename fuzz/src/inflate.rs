//! `inflate`: the raw DEFLATE decoders over any bytes.

use titanium_press::deflate::{self, InflateOptions, Inflater};

use crate::input::Input;
use crate::stream::{
    MAX_REENCODE, MAX_STREAM, check_agree, check_limit_boundary, decode_split, inflate_options,
    level,
};

/// Decodes the rest of the input as raw DEFLATE with
/// [`deflate::inflate`] and with an [`Inflater`] whose options, input
/// pieces and output slices come from the input, and checks that both
/// give the same output or the same error, within the output limit.
/// Decoded data must decode the same at an output limit of exactly its
/// length, fail one byte below it, and round-trip through
/// [`deflate::deflate`] at a level from the input.
///
/// Input: options (see `stream::inflate_options`), the input piece sizes
/// and output slice sizes (8-bit length-prefixed fields), the level byte,
/// then the stream.
pub fn inflate(data: &[u8]) {
    let mut input = Input::new(data);
    let options = inflate_options(&mut input, data.len());
    let in_sizes = input.short_field();
    let out_sizes = input.short_field();
    let level = level(&mut input);
    let stream = input.rest();
    if stream.len() > MAX_STREAM {
        return;
    }
    let decode = |options: InflateOptions| {
        let one_shot = deflate::inflate(stream, &options);
        let mut inflater = Inflater::with_options(options);
        let streaming = decode_split(
            &mut inflater,
            stream,
            in_sizes,
            out_sizes,
            options.max_output,
        );
        check_agree(&one_shot, &streaming, options.max_output);
        one_shot
    };
    let Ok(decoded) = decode(options) else {
        return;
    };
    check_limit_boundary(&decoded, |max_output| {
        decode(InflateOptions {
            max_output,
            ..options
        })
    });
    if decoded.len() <= MAX_REENCODE {
        let encoded = deflate::deflate(&decoded, level);
        let again = deflate::inflate(&encoded, &InflateOptions::default());
        assert!(again.as_deref() == Ok(&decoded[..]), "{level:?}");
    }
}
