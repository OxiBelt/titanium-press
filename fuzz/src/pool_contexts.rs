//! `pool_contexts`: encoders and decoders that are used for one stream after
//! another.

use titanium_press::deflate::{Deflater, Inflater};
use titanium_press::pool::{ContextPool, Decoding, Encoding};
use titanium_press::stream::{Decode, Encode};
use titanium_press::{Format, dcb, dcz, gzip, zlib};

use crate::input::Input;
use crate::split;
use crate::stream::{MAX_STREAM, inflate_options, level};

/// The most streams of a run.
const MAX_STREAMS: usize = 16;
/// The most bytes that a run compresses.
const MAX_DATA: usize = 1 << 16;

/// Encodes `pieces`, with a flush after those that `flushes` names, and
/// drops the encoder there if it is not to `finish`.
fn encode<E: Encode>(mut encoder: E, pieces: &[&[u8]], flushes: u8, finish: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, piece) in pieces.iter().enumerate() {
        encoder.write(piece, &mut out);
        if flushes >> (i % 8) & 1 != 0 {
            encoder.flush(&mut out);
        }
    }
    assert_eq!(
        encoder.total_in(),
        pieces.iter().map(|p| p.len() as u64).sum::<u64>()
    );
    if finish {
        encoder.finish(&mut out);
    }
    out
}

/// Decodes `pieces` with both decoders into buffers of the sizes `rooms`,
/// cycled, and checks that they do the same in every call. Stops after
/// `most` calls.
fn decode<A: Decode, B: Decode>(
    mut used: A,
    mut new: B,
    pieces: &[&[u8]],
    rooms: &[u8],
    most: usize,
) {
    let mut calls = 0;
    for piece in pieces {
        let mut rest = *piece;
        loop {
            if calls == most {
                return;
            }
            let room = match rooms {
                [] => 1 << 14,
                rooms => usize::from(rooms[calls % rooms.len()]) + 1,
            };
            calls += 1;
            let (mut a, mut b) = (vec![0; room], vec![0; room]);
            let result = used.decompress(rest, &mut a);
            assert_eq!(result, new.decompress(rest, &mut b));
            assert!(a == b, "other output");
            assert_eq!(used.is_done(), new.is_done());
            assert_eq!(used.accepts_input(), new.accepts_input());
            assert_eq!(used.total_out(), new.total_out());
            let Ok(progress) = result else {
                return;
            };
            rest = &rest[progress.consumed..];
            if progress.produced < room {
                // The piece is used up, or the stream has ended.
                break;
            }
        }
    }
}

/// Encodes and decodes several streams with the contexts of one
/// `ContextPool`, some of them only in part, and checks that each context
/// does what a new encoder or decoder does in every call.
///
/// Input: the most contexts that the pool keeps (byte modulo 3), then for
/// each stream the container (byte modulo 5), a byte whose low bit selects
/// decoding and whose next bit drops the context before the end, and the
/// sizes of the input pieces (8-bit length-prefixed). For dcz and dcb
/// an 8-bit length-prefixed dictionary follows, then the flush mask or
/// output sizes and a 16-bit length-prefixed payload. For the other
/// formats, encoding takes a level byte, the flush bits, a repeat count
/// (byte modulo 4) and the data (16-bit length-prefixed). To decode,
/// options (see
/// `stream::inflate_options`), the sizes of the output buffers (8-bit
/// length-prefixed) and the stream (16-bit length-prefixed) follow.
pub fn pool_contexts(data: &[u8]) {
    let mut input = Input::new(data);
    let contexts = ContextPool::new(input.choose(3));
    let mut left = MAX_DATA;
    for _ in 0..MAX_STREAMS {
        if input.is_empty() {
            break;
        }
        let container = input.choose(5);
        let mode = input.byte();
        let partial = mode & 2 != 0;
        let sizes = input.short_field();
        if container >= 3 {
            let bytes = input.short_field();
            let max_output = Some(MAX_DATA as u64);
            macro_rules! check {
                ($codec:ident, $format:ident, $encoder:ident, $decoder:ident, $options:expr) => {{
                    let dict = crate::dictionary::dictionary(bytes, Format::$format);
                    if mode & 1 == 0 {
                        let flushes = input.byte();
                        let data = input.field();
                        let data = &data[..left.min(data.len())];
                        left -= data.len();
                        let pieces = split(data, sizes);
                        let dict = dict.prepare();
                        let options = $codec::EncodeOptions::default();
                        let used = contexts.$encoder(dict.clone(), options).unwrap();
                        let new = $codec::Encoder::new(dict, options).unwrap();
                        assert!(
                            encode(used, &pieces, flushes, !partial)
                                == encode(new, &pieces, flushes, !partial)
                        );
                    } else {
                        let rooms = input.short_field();
                        let pieces = split(input.field(), sizes);
                        let options = $options;
                        let used = contexts.$decoder(dict.clone(), options).unwrap();
                        let new = $codec::Decoder::new(dict, options).unwrap();
                        decode(used, new, &pieces, rooms, if partial { 3 } else { 4096 });
                    }
                }};
            }
            match container {
                3 => check!(
                    dcz,
                    Dcz,
                    dcz_encoder,
                    dcz_decoder,
                    dcz::DecodeOptions {
                        max_output,
                        ..Default::default()
                    }
                ),
                _ => check!(
                    dcb,
                    Dcb,
                    dcb_encoder,
                    dcb_decoder,
                    dcb::DecodeOptions { max_output }
                ),
            }
            continue;
        }
        if mode & 1 == 0 {
            let level = level(&mut input);
            let flushes = input.byte();
            let repeat = input.choose(4) + 1;
            let mut data = input.field().repeat(repeat);
            data.truncate(left);
            left -= data.len();
            let pieces = split(&data, sizes);
            let (encoding, new) = match container {
                0 => (
                    Encoding::Deflate(level),
                    encode(Deflater::new(level), &pieces, flushes, !partial),
                ),
                1 => (
                    Encoding::Zlib(level),
                    encode(zlib::Encoder::new(level), &pieces, flushes, !partial),
                ),
                _ => (
                    Encoding::Gzip(level),
                    encode(gzip::Encoder::new(level), &pieces, flushes, !partial),
                ),
            };
            let used = encode(contexts.encoder(encoding), &pieces, flushes, !partial);
            assert!(used == new, "{encoding:?}: other bytes");
        } else {
            let options = inflate_options(&mut input, data.len());
            let rooms = input.short_field();
            let stream = input.field();
            let stream = &stream[..stream.len().min(MAX_STREAM)];
            let pieces = split(stream, sizes);
            // Small rooms take many calls.
            let most = if partial { 3 } else { 1 << 12 };
            match container {
                0 => decode(
                    contexts.decoder(Decoding::Deflate(options)),
                    Inflater::with_options(options),
                    &pieces,
                    rooms,
                    most,
                ),
                1 => decode(
                    contexts.decoder(Decoding::Zlib(options)),
                    zlib::Decoder::with_options(options),
                    &pieces,
                    rooms,
                    most,
                ),
                _ => decode(
                    contexts.decoder(Decoding::Gzip(options)),
                    gzip::Decoder::with_options(options),
                    &pieces,
                    rooms,
                    most,
                ),
            }
        }
    }
}
