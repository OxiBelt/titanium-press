//! `brotli_decode`: the Brotli decoders over any bytes.

use titanium_press::brotli::{DecodeOptions, Decoder, decompress};
use titanium_press::deflate::DecodeError;

use crate::input::Input;
use crate::stream::{MAX_OUTPUT, MAX_STREAM, check_agree, check_limit_boundary, decode_split};

/// Decodes the rest of the input as a Brotli stream with
/// [`decompress`] and with a [`Decoder`] whose input pieces and output
/// slices come from the input, and checks that both give the same output or
/// the same error, within the output limit. The decoder has already taken a
/// part of the same stream and was reset. Any result but
/// [`DecodeError::OutputLimit`] is the same at the highest limit. Decoded
/// data must decode the same at an output limit of exactly its length, and
/// fail one byte below it.
///
/// Input: how to limit the output, which is always limited because a few
/// bytes of Brotli can stand for megabytes; how many bytes the decoder takes
/// before its reset (16 bits); the input piece sizes and output slice sizes
/// (8-bit length-prefixed fields); then the stream.
pub fn brotli_decode(data: &[u8]) {
    let mut input = Input::new(data);
    let max_output = match input.choose(4) {
        1 => u64::from(input.byte()),
        2 => u64::from(input.u16()),
        _ => MAX_OUTPUT,
    };
    let used = usize::from(input.u16());
    let in_sizes = input.short_field();
    let out_sizes = input.short_field();
    let stream = input.rest();
    if stream.len() > MAX_STREAM {
        return;
    }
    let decode = |max_output| {
        let options = DecodeOptions { max_output };
        let one_shot = decompress(stream, &options);
        let mut decoder = Decoder::with_options(options);
        // What comes of it does not matter.
        let _ = decoder.decompress(&stream[..used.min(stream.len())], &mut [0; 512]);
        decoder.reset();
        let streaming = decode_split(&mut decoder, stream, in_sizes, out_sizes, max_output);
        check_agree(&one_shot, &streaming, max_output);
        one_shot
    };
    let result = decode(Some(max_output));
    if result != Err(DecodeError::OutputLimit) && max_output < MAX_OUTPUT {
        assert!(
            decode(Some(MAX_OUTPUT)) == result,
            "the limit changes the result"
        );
    }
    if let Ok(decoded) = result {
        check_limit_boundary(&decoded, decode);
    }
}
