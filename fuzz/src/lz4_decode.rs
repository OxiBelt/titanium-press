//! `lz4_decode`: the LZ4 frame decoders over any bytes.

use std::num::NonZeroUsize;

use titanium_press::checksum::Xxh32;
use titanium_press::lz4::{self, DecodeOptions};

use crate::input::Input;
use crate::stream::{MAX_OUTPUT, MAX_STREAM, check_agree, check_limit_boundary, decode_split};

/// Decodes the rest of the input as LZ4 frames, one-shot, on 2 to 4 threads
/// and with a [`lz4::Decoder`] over fuzzed input pieces and output slices,
/// and checks that all give the same output or the same error, within the
/// output limit. Decoded data must decode the same at an output limit of
/// exactly its length and fail one byte below it.
///
/// Input: the multi-frame bit, whether to [`repair`] the checksums, four
/// bytes for the output limit, which is at most [`MAX_OUTPUT`], the input
/// piece and output slice sizes (8-bit length-prefixed fields), then the
/// stream.
pub fn lz4_decode(data: &[u8]) {
    let mut input = Input::new(data);
    let multi_frame = !input.bool();
    let repaired = !input.bool();
    let limit = u64::from(input.u32()).wrapping_sub(1).min(MAX_OUTPUT);
    let in_sizes = input.short_field();
    let out_sizes = input.short_field();
    let mut stream = input.rest().to_vec();
    if stream.len() > MAX_STREAM {
        return;
    }
    if repaired {
        repair(&mut stream);
    }
    let decode = |max_output| {
        let options = DecodeOptions {
            max_output,
            multi_frame,
        };
        let one_shot = lz4::decompress(&stream, &options);
        let threads = NonZeroUsize::MIN.saturating_add(1 + in_sizes.len() % 3);
        assert!(lz4::decompress_parallel(&stream, &options, threads) == one_shot);
        let mut decoder = lz4::Decoder::with_options(options);
        let streaming = decode_split(&mut decoder, &stream, in_sizes, out_sizes, max_output);
        check_agree(&one_shot, &streaming, max_output);
        one_shot
    };
    if let Ok(decoded) = decode(Some(limit)) {
        check_limit_boundary(&decoded, decode);
    }
}

/// Makes the checksums of the headers and blocks right as far as the frames
/// can be followed, and takes those of the content out of the headers.
/// Otherwise the decoders would hardly get past a changed header.
pub(crate) fn repair(stream: &mut [u8]) {
    let word = |stream: &[u8], at: usize| {
        let bytes = stream.get(at..at + 4)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    let mut at = 0;
    while let Some(magic) = word(stream, at) {
        at += 4;
        if magic & !15 == 0x184D_2A50 {
            let Some(len) = word(stream, at) else { return };
            at = at.saturating_add(4).saturating_add(len as usize);
            if at > stream.len() {
                return;
            }
            continue;
        }
        if magic != 0x184D_2204 || stream.len() - at < 3 {
            return;
        }
        stream[at] = 0x40 | stream[at] & 0b0011_1000;
        stream[at + 1] = 0x40 | stream[at + 1] & 0x30;
        let flg = stream[at];
        let end = at + if flg & 8 == 0 { 2 } else { 10 };
        if end >= stream.len() {
            return;
        }
        stream[end] = (Xxh32::checksum(&stream[at..end]) >> 8) as u8;
        at = end + 1;
        loop {
            let Some(size) = word(stream, at) else { return };
            at += 4;
            if size == 0 {
                break;
            }
            let end = at + (size & !(1 << 31)) as usize;
            if end > stream.len() {
                return;
            }
            if flg & 16 != 0 {
                let checksum = Xxh32::checksum(&stream[at..end]).to_le_bytes();
                let Some(place) = stream.get_mut(end..end + 4) else {
                    return;
                };
                place.copy_from_slice(&checksum);
                at = end + 4;
            } else {
                at = end;
            }
        }
    }
}
