//! zlib decoder tests: headers, window sizes, preset dictionaries,
//! checksums and split invariance.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use common::{Bits, HELLO, drive, text, zlib_wrap};
use titanium_press::checksum::Adler32;
use titanium_press::deflate::{DecodeError, HistoryPolicy, InflateOptions, Status, WindowTransfer};
use titanium_press::zlib::{Decoder, decompress, decompress_with_dictionary};

fn opts() -> InflateOptions {
    InflateOptions::default()
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// Every streaming configuration decodes `input` like the one-shot
/// decoder, with dictionary `dict`.
fn check_all(input: &[u8], dict: Option<&[u8]>, expected: &Result<Vec<u8>, DecodeError>) {
    let one = match dict {
        Some(d) => decompress_with_dictionary(input, d, &opts()),
        None => decompress(input, &opts()),
    };
    assert_eq!(&one, expected, "one-shot");
    for history in [
        HistoryPolicy::Eager,
        HistoryPolicy::Powers,
        HistoryPolicy::Minimax,
        HistoryPolicy::Terminal,
    ] {
        for transfer in [WindowTransfer::Compact, WindowTransfer::Every] {
            let o = InflateOptions {
                history,
                transfer,
                ..opts()
            };
            for (cuts, outs) in [
                (&[1usize][..], &[1usize][..]),
                (&[2, 3], &[700, 3]),
                (&[input.len()], &[1 << 20]),
            ] {
                let mut d = Decoder::with_options(o);
                if let Some(dict) = dict {
                    d.set_dictionary(dict);
                }
                let r = drive(&mut d, input, cuts, outs);
                assert_eq!(&r, expected, "{history:?} {transfer:?} {cuts:?} {outs:?}");
            }
        }
    }
}

#[test]
fn python_streams_decode() {
    let hello = hex("789ccb48cdc9c957c84090003a2e067d");
    check_all(&hello, None, &Ok(b"hello hello hello".to_vec()));
    // The same stream built by the test helper.
    assert_eq!(
        zlib_wrap(0x78, 2, None, &HELLO, b"hello hello hello"),
        hello
    );
    let big = text(70_000, 1);
    let raw = include_bytes!("data/text-dynamic.deflate");
    let input = zlib_wrap(0x78, 3, None, raw, &big);
    check_all(&input, None, &Ok(big));
}

#[test]
fn header_errors() {
    use DecodeError::*;
    let good = zlib_wrap(0x78, 2, None, &HELLO, b"hello hello hello");
    let mut bad = good.clone();
    bad[1] ^= 1;
    check_all(&bad, None, &Err(InvalidHeaderCheck));
    // CM 7 and CINFO 8, with a valid FCHECK.
    check_all(
        &zlib_wrap(0x77, 2, None, &HELLO, b""),
        None,
        &Err(UnsupportedMethod),
    );
    check_all(
        &zlib_wrap(0x88, 2, None, &HELLO, b""),
        None,
        &Err(InvalidWindowSize),
    );
    check_all(&good[..1], None, &Err(Truncated));
    check_all(&[], None, &Err(Truncated));
}

#[test]
fn trailer_errors_and_trailing_data() {
    let data = b"hello hello hello";
    let good = zlib_wrap(0x78, 2, None, &HELLO, data);
    let mut bad = good.clone();
    let n = bad.len();
    bad[n - 1] ^= 0x80;
    let expected = Adler32::checksum(data);
    check_all(
        &bad,
        None,
        &Err(DecodeError::ChecksumMismatch {
            expected: expected ^ 0x80,
            actual: expected,
        }),
    );
    for end in [n - 4, n - 1] {
        check_all(&good[..end], None, &Err(DecodeError::Truncated));
    }
    let mut more = good.clone();
    more.push(0);
    check_all(&more, None, &Err(DecodeError::TrailingData));
    // The streaming decoder leaves the bytes after the trailer.
    let mut d = Decoder::new();
    let mut out = [0u8; 32];
    let p = d.decompress(&more, &mut out).unwrap();
    assert_eq!((p.consumed, p.status), (n, Status::Done));
    assert!(d.is_done());
    assert_eq!(d.total_out(), data.len() as u64);
    d.reset();
    assert!(!d.is_done());
    let p = d.decompress(&good, &mut out).unwrap();
    assert_eq!((p.consumed, p.produced), (n, data.len()));
}

/// Fixed-code stream: `n` distinct bytes, then a match `dist` back.
fn reach(n: u32, dist: u32) -> (Vec<u8>, Vec<u8>) {
    let mut b = Bits::new();
    let mut data = Vec::new();
    b.header(true, 1);
    for i in 0..n {
        let byte = (i.wrapping_mul(2_654_435_761) >> 24) as u8;
        b.literal(byte);
        data.push(byte);
    }
    b.fixed_match(10, dist);
    for _ in 0..10 {
        data.push(data[data.len() - dist as usize]);
    }
    for i in 0..600 {
        b.literal(i as u8);
        data.push(i as u8);
    }
    b.fixed_match(258, dist.min(n));
    for _ in 0..258 {
        data.push(data[data.len() - dist.min(n) as usize]);
    }
    b.end_of_block();
    (b.finish(), data)
}

#[test]
fn window_size_bounds_the_distances() {
    // CINFO 0: a 256-byte window, smaller than the output.
    let (raw, data) = reach(1000, 256);
    check_all(&zlib_wrap(0x08, 0, None, &raw, &data), None, &Ok(data));
    let (raw, data) = reach(1000, 257);
    let input = zlib_wrap(0x08, 0, None, &raw, &data);
    check_all(&input, None, &Err(DecodeError::DistanceTooFarBack));
    // CINFO 1 admits it.
    check_all(&zlib_wrap(0x18, 0, None, &raw, &data), None, &Ok(data));
    // A window of 32 KiB.
    let (raw, data) = reach(33_000, 32_768);
    check_all(&zlib_wrap(0x78, 0, None, &raw, &data), None, &Ok(data));
}

#[test]
fn preset_dictionary() {
    use DecodeError::*;
    let dict = b"the quick brown fox jumps over the lazy dog; ".repeat(3);
    let input = hex("78f9223430fd43e6a1ab423304abc98ac3c4040078b35f21");
    let expected = b"the lazy dog jumps over the quick brown fox; the quick brown fox! ".repeat(4);
    let id = Adler32::checksum(&dict);
    assert_eq!(id, 0x2234_30fd);
    check_all(&input, Some(&dict), &Ok(expected.clone()));
    check_all(&input, None, &Err(DictionaryRequired { id }));
    let wrong = b"another dictionary";
    check_all(
        &input,
        Some(wrong),
        &Err(DictionaryMismatch {
            expected: id,
            actual: Adler32::checksum(wrong),
        }),
    );
    // A dictionary is ignored by a stream without one.
    let hello = zlib_wrap(0x78, 2, None, &HELLO, b"hello hello hello");
    check_all(&hello, Some(&dict), &Ok(b"hello hello hello".to_vec()));
    let mut d = Decoder::with_dictionary(&dict);
    let mut out = vec![0u8; 1024];
    let p = d.decompress(&input, &mut out).unwrap();
    assert_eq!(&out[..p.produced], &expected[..]);
    // A dictionary longer than the window: only its tail is history, and
    // matches into it are bounded by the window.
    let mut long = vec![b'#'; 40_000];
    long.extend_from_slice(b"abcdefgh");
    let mut b = Bits::new();
    b.header(true, 1)
        .fixed_match(8, 8)
        .fixed_match(3, 32_768)
        .end_of_block();
    let raw = b.finish();
    let data = b"abcdefgh###".to_vec();
    check_all(
        &zlib_wrap(0x78, 0, Some(&long), &raw, &data),
        Some(&long),
        &Ok(data),
    );
    let mut b = Bits::new();
    b.header(true, 1).fixed_match(3, 8).end_of_block();
    let raw = b.finish();
    let input = zlib_wrap(0x08, 0, Some(&long), &raw, b"abc");
    check_all(&input, Some(&long), &Ok(b"abc".to_vec()));
    let mut b = Bits::new();
    b.header(true, 1).fixed_match(3, 257).end_of_block();
    let raw = b.finish();
    let input = zlib_wrap(0x08, 0, Some(&long), &raw, b"###");
    check_all(&input, Some(&long), &Err(DistanceTooFarBack));
}

#[test]
fn output_limit_is_exact() {
    let big = text(70_000, 1);
    let raw = include_bytes!("data/text-dynamic.deflate");
    let input = zlib_wrap(0x78, 3, None, raw, &big);
    let n = big.len() as u64;
    for (max, ok) in [(n, true), (n - 1, false)] {
        let o = InflateOptions {
            max_output: Some(max),
            ..opts()
        };
        let one = decompress(&input, &o);
        let streamed = drive(&mut Decoder::with_options(o), &input, &[1000], &[999]);
        assert_eq!(one.is_ok(), ok);
        assert_eq!(one, streamed);
        if !ok {
            assert_eq!(one, Err(DecodeError::OutputLimit));
        }
    }
}

#[test]
fn every_split_gives_the_same_output() {
    let dict = b"the quick brown fox jumps over the lazy dog; ".repeat(3);
    let input = hex("78f9223430fd43e6a1ab423304abc98ac3c4040078b35f21");
    let expected = decompress_with_dictionary(&input, &dict, &opts()).unwrap();
    for cut in 1..input.len() {
        for out in [1, 2, 5, 1000] {
            let mut d = Decoder::new();
            d.set_dictionary(&dict);
            let r = drive(&mut d, &input, &[cut, input.len()], &[out]);
            assert!(r.as_ref() == Ok(&expected), "cut {cut} out {out}");
        }
    }
}
