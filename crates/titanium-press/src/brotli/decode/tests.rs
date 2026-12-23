//! Tests of the decoder on streams that are written by hand.

mod commands;
mod headers;
mod random;
mod writer;

use self::writer::{Bits, Block};
use super::bits::{Held, Reader};
use super::*;
use crate::brotli::FormatError;

/// Decodes in pieces of the sizes `ins` and `outs`, cycled, and checks the
/// contract of every call.
fn decode_split(input: &[u8], ins: &[usize], outs: &[usize]) -> Result<Vec<u8>, DecodeError> {
    let mut decoder = Decoder::new();
    let mut out = Vec::new();
    let (mut at, mut end) = (0, 0);
    for i in 0.. {
        if at == end {
            end = input.len().min(end + ins[i % ins.len()]);
        }
        let mut buffer = vec![0; outs[i % outs.len()]];
        let result = decoder.decompress(&input[at..end], &mut buffer);
        let progress = match result {
            Ok(progress) => progress,
            Err(error) => {
                let again = decoder.decompress(&input[at..end], &mut buffer);
                assert_eq!(again, Err(error.clone()));
                return Err(error);
            }
        };
        out.extend_from_slice(&buffer[..progress.produced]);
        at += progress.consumed;
        assert_eq!(decoder.total_out(), out.len() as u64);
        assert_eq!(decoder.is_done(), progress.status == Status::Done);
        // The window holds what a copy can reach, and never twice as much.
        assert!(decoder.window.capacity() < 2 * out.len().max(1));
        match progress.status {
            Status::Done if at < input.len() => return Err(DecodeError::TrailingData),
            Status::Done => return Ok(out),
            Status::NeedsInput => {
                assert_eq!(at, end);
                if at == input.len() {
                    return Err(DecodeError::Truncated);
                }
            }
            Status::NeedsOutput => assert_eq!(progress.produced, buffer.len()),
        }
    }
    unreachable!()
}

/// Checks what `input` decodes to, at once and in pieces.
fn check(input: &[u8], expected: &Result<Vec<u8>, DecodeError>) {
    let whole = decompress(input, &DecodeOptions::default());
    assert_eq!(&whole, expected, "one-shot");
    for (ins, outs) in [
        (&[1usize][..], &[1usize][..]),
        (&[1 << 20], &[1 << 16]),
        (&[1 << 20], &[1, 2, 40]),
        (&[3, 50, 7], &[5, 0, 1000]),
    ] {
        let split = decode_split(input, ins, outs);
        assert_eq!(&split, expected, "{ins:?} {outs:?}");
    }
}

/// Bytes without a pattern.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 1u32;
    let mut next = || {
        state = state.wrapping_mul(0x0019_660d).wrapping_add(0x3c6e_f35f);
        (state >> 24) as u8
    };
    (0..len).map(|_| next()).collect()
}

fn ok(data: &[u8]) -> Result<Vec<u8>, DecodeError> {
    Ok(data.to_vec())
}

fn invalid(error: FormatError) -> Result<Vec<u8>, DecodeError> {
    Err(DecodeError::Brotli(error))
}

/// Checks a meta-block, whose commands `body` writes, as the last one of a
/// stream, and in front of so many other bytes that the fast loop decodes
/// it. `before` writes what comes in front of it, from the header of the
/// stream on.
fn check_behind(
    before: impl Fn(&mut Bits),
    block: &Block,
    body: impl Fn(&Block, &mut Bits),
    expected: &Result<Vec<u8>, DecodeError>,
) {
    for last in [true, false] {
        let block = Block {
            last,
            ..block.clone()
        };
        let mut bits = Bits::default();
        before(&mut bits);
        block.header(&mut bits);
        body(&block, &mut bits);
        if !last {
            bits.metadata(&[0xff; 100]).end();
        }
        check(&bits.bytes, expected);
    }
}

fn check_block(
    block: &Block,
    body: impl Fn(&Block, &mut Bits),
    expected: &Result<Vec<u8>, DecodeError>,
) {
    let before = |bits: &mut Bits| *bits = Bits::stream();
    check_behind(before, block, body, expected);
}

/// The encoder of RFC 7932 section 11.1.
fn store(data: &[u8]) -> Vec<u8> {
    if data.is_empty() {
        return vec![6];
    }
    let mut out = vec![12];
    let mut chunks = data.chunks(65_536).peekable();
    while let Some(chunk) = chunks.next() {
        let r = chunk.len() - 1;
        if chunks.peek().is_some() {
            out.extend_from_slice(&[248, 255, 15]);
        } else {
            out.extend_from_slice(&[(r as u8 & 31) << 3, (r >> 5) as u8, 8 + (r >> 13) as u8]);
        }
        out.extend_from_slice(chunk);
    }
    out.push(3);
    out
}

#[test]
fn bits_are_packed_like_the_example_in_section_1() {
    let bytes = [0b1001_0110, 0b1100_0101, 0b1110_0010];
    let mut reader = Reader::new(&bytes, 0, Held::default());
    // Two numbers, two codes with the first bit lowest, and a number.
    let values = [3, 4, 3, 2, 12].map(|n| reader.take(n).unwrap());
    assert_eq!(values, [6, 2, 0b011, 0b01, 3628]);
    assert_eq!(reader.remaining(), 0);
}

#[test]
fn stored_streams_decode() {
    let data = noise(200_000);
    for len in [0, 1, 2, 31, 32, 33, 65_535, 65_536, 65_537, 200_000] {
        let stream = store(&data[..len]);
        let expected = ok(&data[..len]);
        assert_eq!(
            decompress(&stream, &DecodeOptions::default()),
            expected,
            "{len}"
        );
        assert_eq!(decode_split(&stream, &[999], &[1234]), expected, "{len}");
    }
    check(&store(&data[..100]), &ok(&data[..100]));
}

#[test]
fn the_output_limit_is_exact() {
    let block = Block::new(300);
    let mut bits = Bits::stream();
    block.header(&mut bits);
    block.command(&mut bits, b"abc", 290, 2);
    // Behind 294 bytes, this is a word of six bytes.
    block.command(&mut bits, b"x", 6, 300);
    let stream = bits.bytes;
    let data = decompress(&stream, &DecodeOptions::default()).unwrap();
    assert_eq!(data.len(), 300);
    for max in 0..=301 {
        let options = DecodeOptions {
            max_output: Some(max),
        };
        let expected = if max < 300 {
            Err(DecodeError::OutputLimit)
        } else {
            ok(&data)
        };
        assert_eq!(decompress(&stream, &options), expected, "{max}");
        // The error comes at once, also where the output just has this size.
        let mut out = [0; 400];
        for len in [400, max as usize] {
            let mut decoder = Decoder::with_options(options);
            let result = decoder.decompress(&stream, &mut out[..len]);
            let result = result.map(|progress| out[..progress.produced].to_vec());
            assert_eq!(result, expected, "{max}");
        }
        // A stream that ends in front of a byte that would be too much.
        let cut = &stream[..stream.len() - 2];
        let result = decompress(cut, &options);
        assert!(matches!(
            result,
            Err(DecodeError::OutputLimit | DecodeError::Truncated)
        ));
    }
    // Without the byte that a literal or a stored byte needs, the stream is
    // truncated whatever the limit is.
    let mut stored = Bits::stream();
    stored.stored(b"abcd");
    let len = stored.bytes.len();
    for max in 0..=4 {
        let options = DecodeOptions {
            max_output: Some(max),
        };
        let cut = &stored.bytes[..len - 4 + max as usize];
        assert_eq!(decompress(cut, &options), Err(DecodeError::Truncated));
    }
}

#[test]
fn truncated_and_longer_streams_are_errors() {
    let block = Block::new(40);
    let mut bits = Bits::stream();
    block.header(&mut bits);
    block.command(&mut bits, b"hello ", 20, 6);
    block.command(&mut bits, b"!", 13, 3);
    let mut stream = bits.bytes;
    for len in 0..stream.len() {
        let cut = &stream[..len];
        let expected = Err(DecodeError::Truncated);
        assert_eq!(decompress(cut, &DecodeOptions::default()), expected);
        assert_eq!(decode_split(cut, &[len.max(1)], &[64]), expected);
        assert_eq!(decode_split(cut, &[1, 2], &[7]), expected);
    }
    stream.push(0);
    check(&stream, &Err(DecodeError::TrailingData));
}

#[test]
fn a_reset_decoder_starts_over() {
    let block = Block::new(5);
    let mut bits = Bits::stream();
    block.header(&mut bits);
    let header = bits.bytes.len();
    // The distance is beyond the start of the stream, not in the output of
    // the stream before.
    block.command(&mut bits, b"a", 4, 2);
    let good = bits.bytes;
    let expected = decompress(&good, &DecodeOptions::default()).unwrap();
    assert_eq!(expected, b"atime");
    let mut decoder = Decoder::new();
    let mut out = [0; 64];
    // Everywhere in the header, and behind an error.
    for cut in (0..header).chain([good.len()]) {
        decoder.decompress(&good[..cut], &mut out).unwrap();
        decoder.reset();
        let progress = decoder.decompress(&good, &mut out).unwrap();
        assert_eq!(progress.status, Status::Done);
        assert_eq!(out[..progress.produced], expected);
        decoder.reset();
        assert_eq!((decoder.is_done(), decoder.total_out()), (false, 0));
    }
    assert!(decoder.decompress(&[0x11], &mut out).is_err());
    assert!(decoder.decompress(&good, &mut out).is_err());
    decoder.reset();
    assert!(decoder.decompress(&good, &mut out).is_ok());
}
