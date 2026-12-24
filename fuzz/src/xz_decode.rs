//! `xz_decode`: the xz decoders over any bytes and over files that are
//! right except where the input says otherwise.

mod file;
mod seeds;
// From the tests of the crate, which use more of it.
#[allow(dead_code)]
#[path = "../../crates/titanium-press/tests/common/xz/writer.rs"]
mod writer;

use std::num::NonZeroUsize;

use titanium_press::deflate::{DecodeError, Progress, Status};
use titanium_press::xz::{self, DecodeOptions};

use self::file::{Expected, File, dictionary_size};
pub(crate) use self::seeds::seeds;
use crate::input::Input;
use crate::stream::{
    Decode, MAX_OUTPUT, MAX_STREAM, check_agree, check_limit_boundary, decode_split,
};

/// The longest file that is decoded without an output limit. The format
/// expands data up to about 7100 times.
const MAX_UNLIMITED: usize = 256;

/// Decodes an xz file with [`xz::decompress`], on up to four threads with
/// [`xz::decompress_parallel`] and with an [`xz::Decoder`] over fuzzed
/// input pieces and output slices, once new and once reset, and checks that
/// all of them give the same data or the same error, within the output
/// limit. A file that decodes must do so with a limit of exactly its length
/// and fail one byte below it.
///
/// The file is the rest of the input or what the rest describes. Mutations
/// of a file hardly get past the CRC-32 of each of its headers. A described
/// file has right ones, and a right index and checks. So the inputs get to
/// the chunks, the LZMA symbols and the filters, and all but the filters
/// are also compared with what the file was made of.
///
/// With `--cfg fuzzing`, as `cargo fuzz` builds it, the library hands out
/// far smaller jobs to the threads, and the window of the streaming decoder
/// goes around after 5 KiB of output already.
///
/// Input: a byte whose lowest bit stops after the first stream, the
/// dictionary limit (byte: 0 for none, otherwise a dictionary size modulo
/// 41, less one byte from 128 on), the output limit (byte modulo 4: 0 for
/// none if the input is short, 1 for one byte and 2 for two that give it,
/// otherwise the most), the number of threads (byte modulo 4, plus one), the
/// input piece and output slice sizes (8-bit length-prefixed fields), a
/// byte whose lowest bit says that a description follows, then the file or
/// the description (see `file::file`).
pub fn xz_decode(data: &[u8]) {
    let mut input = Input::new(data);
    let options = DecodeOptions {
        multi_stream: !input.bool(),
        max_dictionary: match input.byte() {
            0 => None,
            byte => Some(dictionary_size(byte % 41) - u32::from(byte >= 128)),
        },
        max_output: match input.choose(4) {
            0 if data.len() <= MAX_UNLIMITED => None,
            1 => Some(u64::from(input.byte())),
            2 => Some(u64::from(input.u16())),
            _ => Some(MAX_OUTPUT),
        },
    };
    let threads = NonZeroUsize::MIN.saturating_add(input.choose(4));
    let in_sizes = input.short_field();
    let out_sizes = input.short_field();
    let file = if input.bool() {
        file::file(&mut input)
    } else {
        File::unknown(input.rest())
    };
    let bytes = &file.bytes[..];
    if bytes.len() > MAX_STREAM {
        return;
    }
    let decode = |options: DecodeOptions| {
        let one = xz::decompress(bytes, &options);
        let several = xz::decompress_parallel(bytes, &options, threads);
        assert!(
            several == one,
            "{threads} threads: {:?} instead of {:?}",
            several.map(|data| data.len()),
            one.map(|data| data.len())
        );
        let mut decoder = Pair::new(options);
        for (ins, outs) in [(in_sizes, out_sizes), (out_sizes, in_sizes)] {
            let streaming = decode_split(&mut decoder, bytes, ins, outs, options.max_output);
            check_agree(&one, &streaming, options.max_output);
            decoder.reset();
        }
        one
    };
    let result = decode(options);
    let fits = |data: &[u8]| {
        options
            .max_output
            .is_none_or(|max| data.len() as u64 <= max)
            && options
                .max_dictionary
                .is_none_or(|max| file.dictionary <= max)
            && (options.multi_stream || file.one_stream)
    };
    match (&file.expected, &result) {
        (Expected::Data(data), Ok(got)) => assert!(got == data && fits(data), "other data"),
        (Expected::Data(data), Err(error)) => assert!(!fits(data), "{error:?} for a valid file"),
        (Expected::Error, Ok(_)) => panic!("no error for a damaged file"),
        _ => {}
    }
    if let Ok(data) = result {
        check_limit_boundary(&data, |max_output| {
            decode(DecodeOptions {
                max_output,
                ..options
            })
        });
    }
}

/// A decoder, and another one that gets the same input and always has room
/// for all output. When the first asks for more input, it must be as far as
/// the other: it has neither output nor an error left to report.
struct Pair {
    decoder: xz::Decoder,
    other: xz::Decoder,
    room: Vec<u8>,
}

impl Pair {
    fn new(options: DecodeOptions) -> Self {
        Self {
            decoder: xz::Decoder::with_options(options),
            other: xz::Decoder::with_options(options),
            room: vec![0; 1 << 16],
        }
    }

    fn reset(&mut self) {
        self.decoder.reset();
        self.other.reset();
    }
}

impl Decode for Pair {
    fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        let progress = self.decoder.decompress(input, output)?;
        let mut taken = &input[..progress.consumed];
        let result = loop {
            match self.other.decompress(taken, &mut self.room) {
                Ok(p) if p.status == Status::NeedsOutput => taken = &taken[p.consumed..],
                result => break result.map(|p| p.status),
            }
        };
        if progress.status != Status::NeedsOutput {
            assert_eq!(result, Ok(progress.status));
            assert_eq!(self.total_out(), self.other.total_out());
        }
        Ok(progress)
    }

    fn total_out(&self) -> u64 {
        self.decoder.total_out()
    }

    fn is_done(&self) -> bool {
        self.decoder.is_done()
    }
}
