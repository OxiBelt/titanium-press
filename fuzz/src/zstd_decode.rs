//! `zstd_decode`: the Zstandard decoders over any bytes.

use titanium_press::deflate::{DecodeError, Progress};
use titanium_press::zstd::{self, DecodeOptions, Dictionary};

use crate::input::Input;
use crate::stream::{
    Decode, MAX_OUTPUT, MAX_STREAM, check_agree, check_limit_boundary, decode_split,
};

/// The longest stream that is decoded without an output limit: four bytes
/// can be a block that decodes to 128 KiB.
const MAX_UNLIMITED: usize = 64;

impl Decode for zstd::Decoder {
    fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        zstd::Decoder::decompress(self, input, output)
    }
    fn total_out(&self) -> u64 {
        zstd::Decoder::total_out(self)
    }
    fn is_done(&self) -> bool {
        zstd::Decoder::is_done(self)
    }
}

/// Decodes the rest of the input as Zstandard frames, one-shot and with a
/// [`zstd::Decoder`] over fuzzed input pieces and output slices, and checks
/// that both give the same output or the same error, within the output
/// limit. Decoded data must decode the same at an output limit of exactly
/// its length, and fail one byte below it. A decoder that was used before
/// must do the same after a reset.
///
/// Input: the output limit, the window limit, the bit that turns off
/// further frames, the kind of dictionary (none, only content, or with
/// tables if it has the magic number) and the dictionary (16-bit
/// length-prefixed), the input piece and output slice sizes (8-bit
/// length-prefixed), then the frames.
pub fn zstd_decode(data: &[u8]) {
    let mut input = Input::new(data);
    let options = DecodeOptions {
        max_output: match input.choose(4) {
            0 if data.len() <= MAX_UNLIMITED => None,
            1 => Some(u64::from(input.byte())),
            2 => Some(u64::from(input.u16())),
            _ => Some(MAX_OUTPUT),
        },
        max_window: 1 << (10 + input.choose(18)),
        multi_frame: !input.bool(),
    };
    let dictionary = match input.choose(4) {
        2 => Some(Dictionary::raw(input.field())),
        3 => match Dictionary::new(input.field()) {
            Ok(dictionary) => Some(dictionary),
            Err(_) => return,
        },
        _ => None,
    };
    let in_sizes = input.short_field();
    let out_sizes = input.short_field();
    let stream = input.rest();
    if stream.len() > MAX_STREAM {
        return;
    }
    let decode = |options: DecodeOptions| {
        let (one_shot, mut decoder) = match &dictionary {
            Some(dictionary) => (
                zstd::decompress_with_dictionary(stream, &options, dictionary),
                zstd::Decoder::with_dictionary(options, dictionary.clone()),
            ),
            None => (
                zstd::decompress(stream, &options),
                zstd::Decoder::with_options(options),
            ),
        };
        for _ in 0..2 {
            let streaming = decode_split(
                &mut decoder,
                stream,
                in_sizes,
                out_sizes,
                options.max_output,
            );
            check_agree(&one_shot, &streaming, options.max_output);
            decoder.reset();
        }
        one_shot
    };
    if let Ok(decoded) = decode(options) {
        check_limit_boundary(&decoded, |max_output| {
            decode(DecodeOptions {
                max_output,
                ..options
            })
        });
    }
}
