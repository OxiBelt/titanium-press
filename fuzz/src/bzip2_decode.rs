//! `bzip2_decode`: the bzip2 decoders over any bytes.

use titanium_press::bzip2::{self, DecodeOptions, Decoder};
use titanium_press::deflate::{DecodeError, Progress};

use crate::input::Input;
use crate::stream::{Decode, MAX_OUTPUT, check_agree, check_limit_boundary, decode_split};

/// Longer streams are not decoded.
const MAX_STREAM: usize = 1 << 16;

/// The most checksums that are put right.
const MAX_REPAIRS: usize = 8;

impl Decode for Decoder {
    fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        Decoder::decompress(self, input, output)
    }
    fn total_out(&self) -> u64 {
        Decoder::total_out(self)
    }
    fn is_done(&self) -> bool {
        Decoder::is_done(self)
    }
}

/// Decodes the rest of the input as a bzip2 stream, one-shot and with a
/// [`Decoder`] over fuzzed input pieces and output slices, and checks that
/// both give the same output or the same error, within the output limit.
/// Decoded data must decode the same at an output limit of exactly its
/// length and fail one byte below it. A decoder that was used and reset
/// must give the same.
///
/// A change of the stream mostly makes a checksum wrong. Then the harness
/// puts the right one in its place, so that the decoders get to the data and
/// to what follows it.
///
/// Input: a byte whose bit 0 stops the decoders after the first stream,
/// bit 1 leaves wrong checksums and bit 2 leaves the size of the blocks,
/// which are otherwise the smallest, an output limit (byte modulo 4: 1 and 2
/// for a limit in the next one or two bytes, otherwise the most), the input
/// piece and output slice sizes (8-bit length-prefixed fields), then the
/// stream.
pub fn bzip2_decode(data: &[u8]) {
    let mut input = Input::new(data);
    let mode = input.byte();
    let options = DecodeOptions {
        max_output: Some(match input.choose(4) {
            1 => input.byte().into(),
            2 => input.u16().into(),
            _ => MAX_OUTPUT,
        }),
        multi_stream: mode & 1 == 0,
    };
    let in_sizes = input.short_field();
    let out_sizes = input.short_field();
    let mut stream = input.rest().to_vec();
    if stream.len() > MAX_STREAM {
        return;
    }
    if mode & 4 == 0 {
        small_blocks(&mut stream);
    }
    if mode & 2 == 0 {
        repair(&mut stream, options);
    }

    let mut decoder = Decoder::with_options(options);
    let decode = |options: DecodeOptions, decoder: &mut Decoder| {
        let one_shot = bzip2::decompress(&stream, &options);
        let max_output = options.max_output;
        let streaming = decode_split(decoder, &stream, in_sizes, out_sizes, max_output);
        check_agree(&one_shot, &streaming, max_output);
        one_shot
    };
    let first = decode(options, &mut decoder);
    decoder.reset();
    assert!(decode(options, &mut decoder) == first);
    if let Ok(data) = first {
        check_limit_boundary(&data, |max_output| {
            let options = DecodeOptions {
                max_output,
                ..options
            };
            decode(options, &mut Decoder::with_options(options))
        });
    }
}

/// Makes the blocks of the first stream the smallest ones, which decode in
/// a ninth of the time of the largest.
pub(crate) fn small_blocks(stream: &mut [u8]) {
    if let Some(level @ b'2'..=b'9') = stream.get_mut(3) {
        *level = b'1';
    }
}

/// Puts the right checksums into `stream`, as many as are wrong.
pub(crate) fn repair(stream: &mut [u8], options: DecodeOptions) {
    let mut from = 0;
    for _ in 0..MAX_REPAIRS {
        let Err(DecodeError::ChecksumMismatch { expected, actual }) =
            bzip2::decompress(stream, &options)
        else {
            break;
        };
        // The checksum can start at any bit.
        let word = |bit: usize| {
            let bytes = stream[bit / 8..].iter().copied().chain([0; 8]).take(8);
            bytes.fold(0, |word, byte| word << 8 | u64::from(byte)) << (bit % 8)
        };
        let bits = 8 * stream.len();
        let Some(at) = (from..bits).find(|&bit| (word(bit) >> 32) as u32 == expected) else {
            break;
        };
        let wrong = u64::from(expected ^ actual) << 32 >> (at % 8);
        for (byte, wrong) in stream[at / 8..].iter_mut().zip(wrong.to_be_bytes()) {
            *byte ^= wrong;
        }
        from = at;
    }
}
