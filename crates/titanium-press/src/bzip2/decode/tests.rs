//! Tests of the decoders with streams from a small encoder that can write
//! every field of a block at will.

use super::random;
use super::*;
use crate::bzip2::GROUP;
use crate::bzip2::testing::{Parts, samples, shorten, stream, write_stream};

fn decode(input: &[u8]) -> Result<Vec<u8>, DecodeError> {
    decompress(input, &DecodeOptions::default())
}

/// Decodes with a new streaming decoder, with calls of `piece` bytes of
/// input and `room` bytes of output.
fn decode_split(
    input: &[u8],
    options: DecodeOptions,
    piece: usize,
    room: usize,
) -> Result<(Vec<u8>, usize, Status), DecodeError> {
    let mut decoder = Decoder::with_options(options);
    let result = feed(&mut decoder, input, piece, room);
    if let Err(error) = &result {
        // The error stays, and the end of the stream does not come.
        assert_eq!(decoder.decompress(input, &mut [0; 9]).as_ref(), Err(error));
        assert!(!decoder.is_done());
    }
    result
}

/// The same with this decoder.
fn feed(
    decoder: &mut Decoder,
    input: &[u8],
    piece: usize,
    room: usize,
) -> Result<(Vec<u8>, usize, Status), DecodeError> {
    let mut out = Vec::new();
    let mut buffer = vec![0; room];
    let mut pos = 0;
    loop {
        let end = input.len().min(pos + piece);
        let progress = decoder.decompress(&input[pos..end], &mut buffer)?;
        pos += progress.consumed;
        out.extend_from_slice(&buffer[..progress.produced]);
        assert_eq!(decoder.total_out(), out.len() as u64);
        assert_eq!(decoder.is_done(), progress.status == Status::Done);
        match progress.status {
            Status::NeedsOutput => assert_eq!(progress.produced, room),
            Status::NeedsInput => assert_eq!(pos, end),
            Status::Done if !decoder.accepts_input() => return Ok((out, pos, Status::Done)),
            Status::Done => {}
        }
        if pos == input.len() && progress.status != Status::NeedsOutput {
            return Ok((out, pos, progress.status));
        }
    }
}

/// The decoders agree on `input`, however it is split.
fn check(input: &[u8], wanted: &Result<Vec<u8>, DecodeError>) {
    let options = DecodeOptions::default();
    assert_eq!(&decode(input), wanted);
    for (piece, room) in [(1, 1000), (7, 1), (137, 64), (1 << 20, 1 << 20)] {
        let split = decode_split(input, options, piece, room);
        match (wanted, split) {
            (Ok(data), Ok((out, _, Status::Done))) => assert!(&out == data),
            (Err(DecodeError::Truncated), Ok((_, _, Status::NeedsInput))) => {}
            (Err(wanted), Err(error)) => assert_eq!(&error, wanted),
            (_, split) => panic!("{split:?}"),
        }
    }
}

fn invalid(error: FormatError) -> Result<Vec<u8>, DecodeError> {
    Err(DecodeError::Bzip2(error))
}

#[test]
fn reads_what_bzip2_writes() {
    // `printf 'hello hello hello' | bzip2`, version 1.0.8.
    let hello = [
        0x42, 0x5a, 0x68, 0x39, 0x31, 0x41, 0x59, 0x26, 0x53, 0x59, 0x9e, 0x62, 0x5b, 0xfe, 0x00,
        0x00, 0x02, 0x91, 0x00, 0x40, 0x00, 0x02, 0x44, 0xa0, 0x00, 0x21, 0x14, 0x60, 0x66, 0x82,
        0x91, 0xef, 0x23, 0x47, 0x0b, 0xb9, 0x22, 0x9c, 0x28, 0x48, 0x4f, 0x31, 0x2d, 0xff, 0x00,
    ];
    check(&hello, &Ok(b"hello hello hello".to_vec()));
    let empty = [
        0x42, 0x5a, 0x68, 0x39, 0x17, 0x72, 0x45, 0x38, 0x50, 0x90, 0x00, 0x00, 0x00, 0x00,
    ];
    check(&empty, &Ok(Vec::new()));
}

#[test]
fn blocks_of_every_kind_give_their_data() {
    for (i, data) in samples(3000).into_iter().enumerate() {
        check(&stream(1, &[Parts::new(&data)]), &Ok(data.clone()));
        let rest = &samples(200)[i];
        let blocks = [Parts::new(&data), Parts::new(rest), Parts::new(&data)];
        let whole = [&data[..], rest, &data].concat();
        check(&stream(9, &blocks), &Ok(whole));
    }
}

/// Large enough for many chains.
#[test]
fn long_blocks_give_their_data() {
    for data in samples(40_000) {
        assert!(decode(&stream(1, &[Parts::new(&data)])) == Ok(data));
    }
}

#[test]
fn every_split_gives_the_same() {
    let data = &samples(400)[1];
    let input = stream(1, &[Parts::new(data), Parts::new(b"b")]);
    let input = [&input[..], &stream(9, &[]), &stream(2, &[Parts::new(data)])].concat();
    let wanted = [data, &b"b"[..], data].concat();
    for cut in 0..=input.len() {
        let mut decoder = Decoder::new();
        let mut out = vec![0; wanted.len() + 1];
        let first = decoder.decompress(&input[..cut], &mut out).unwrap();
        assert_eq!(first.consumed, cut);
        let second = decoder
            .decompress(&input[cut..], &mut out[first.produced..])
            .unwrap();
        assert_eq!(
            (second.consumed, second.status),
            (input.len() - cut, Status::Done)
        );
        out.truncate(first.produced + second.produced);
        assert_eq!(out, wanted);
        // The part alone is a stream only if a stream ends there.
        let part = decode(&input[..cut]);
        if first.status == Status::Done {
            assert_eq!(part.unwrap().len(), first.produced);
        } else {
            assert_eq!(part, Err(DecodeError::Truncated));
        }
    }
    for room in 1..20 {
        let (out, _, _) = decode_split(&input, DecodeOptions::default(), 11, room).unwrap();
        assert_eq!(out, wanted);
    }
}

#[test]
fn the_limit_is_exact_and_refuses_the_whole_block() {
    let data = &samples(1000)[2];
    let input = stream(1, &[Parts::new(data), Parts::new(data)]);
    let options = |max| DecodeOptions {
        max_output: Some(max),
        ..DecodeOptions::default()
    };
    let len = 2 * data.len() as u64;
    for max in [len, len + 1, u64::MAX] {
        assert_eq!(decompress(&input, &options(max)).unwrap().len() as u64, len);
        let (out, _, status) = decode_split(&input, options(max), 100, 100).unwrap();
        assert_eq!((out.len() as u64, status), (len, Status::Done));
    }
    for max in [0, 1, len / 2 - 1, len / 2, len - 1] {
        let error = Err(DecodeError::OutputLimit);
        assert_eq!(decompress(&input, &options(max)), error);
        let mut decoder = Decoder::with_options(options(max));
        let mut out = vec![0; 3000];
        assert_eq!(
            decoder.decompress(&input, &mut out).map(|_| ()),
            Err(DecodeError::OutputLimit)
        );
        assert_eq!(decoder.total_out(), if max < len / 2 { 0 } else { len / 2 });
    }
}

#[test]
fn streams_follow_one_another() {
    let data = &samples(500)[1];
    let one = stream(3, &[Parts::new(data)]);
    let two = [&one[..], &one].concat();
    check(&two, &Ok([&data[..], data].concat()));
    let only_one = DecodeOptions {
        multi_stream: false,
        ..DecodeOptions::default()
    };
    assert_eq!(decompress(&one, &only_one).as_ref(), Ok(data));
    assert_eq!(decompress(&two, &only_one), Err(DecodeError::TrailingData));
    let (out, consumed, status) = decode_split(&two, only_one, 1000, 1000).unwrap();
    assert_eq!((&out, consumed, status), (data, one.len(), Status::Done));
    // Whatever is no header is no stream, but the header can be cut.
    for rest in [&b"x"[..], b"BZ0", b"BZh0", b"BZh:", b"\0"] {
        check(&[&one[..], rest].concat(), &Err(DecodeError::TrailingData));
        check(rest, &invalid(FormatError::InvalidHeader));
    }
    for rest in [&b"B"[..], b"BZ", b"BZh", b"BZh1", b"BZh91AY&SY"] {
        check(&[&one[..], rest].concat(), &Err(DecodeError::Truncated));
        check(rest, &Err(DecodeError::Truncated));
    }
    check(b"", &Err(DecodeError::Truncated));
}

/// Every error of the format, from the field that has it.
#[test]
fn invalid_fields_are_errors() {
    let data = b"some data for a block, some other data";
    let good = Parts::new(data);
    let last = good.symbols.len() - 1;
    let bad = |change: &dyn Fn(&mut Parts), error| {
        let mut parts = good.clone();
        change(&mut parts);
        check(&stream(1, &[parts]), &invalid(error));
    };
    check(&stream(1, core::slice::from_ref(&good)), &Ok(data.to_vec()));
    bad(&|p| p.start ^= 1, FormatError::InvalidBlockHeader);
    bad(&|p| p.values.clear(), FormatError::NoSymbols);
    for count in [0, 1, 7] {
        bad(&|p| p.table_count = count, FormatError::InvalidTableCount);
    }
    bad(&|p| p.selectors.clear(), FormatError::InvalidSelector);
    bad(&|p| p.selectors.push(2), FormatError::InvalidSelector);
    // Fifty symbols and no more selectors.
    let digits = vec![0; 60];
    bad(
        &|p| {
            p.symbols
                .splice(0..0, digits.iter().copied())
                .for_each(drop)
        },
        FormatError::BlockTooLong,
    );
    let places = vec![3; 60];
    bad(
        &|p| {
            p.symbols
                .splice(0..0, places.iter().copied())
                .for_each(drop)
        },
        FormatError::InvalidSelector,
    );
    for len in [0, 21] {
        bad(&|p| p.tables[1][5] = len, FormatError::InvalidCodeLength);
        bad(&|p| p.tables[0][0] = len, FormatError::InvalidCodeLength);
    }
    bad(&|p| p.tables[0].fill(3), FormatError::InvalidCodeLengths);
    bad(
        &|p| p.origin = shorten(data).len(),
        FormatError::InvalidOrigin,
    );
    bad(&|p| p.origin = 0xff_ffff, FormatError::InvalidOrigin);
    // No data at all: there is no row to start with.
    bad(
        &|p| p.symbols.drain(..last).for_each(drop),
        FormatError::InvalidOrigin,
    );
}

#[test]
fn unused_codes_can_be_anything() {
    let data = b"some data for a block, some other data";
    let mut parts = Parts::new(data);
    // The second table has more codes than there are bits, but no group
    // uses it.
    parts.tables[1].fill(1);
    check(&stream(1, &[parts.clone()]), &Ok(data.to_vec()));
    // Selectors after the last group, more than are kept.
    parts.selectors.resize(20_000, 0);
    check(&stream(1, &[parts]), &Ok(data.to_vec()));
}

#[test]
fn codes_that_do_not_exist_are_errors() {
    let mut parts = Parts::new(b"abcabcabcd");
    // Codes of 9 bits for the six symbols: most numbers are no code. The
    // symbols are written with the codes of another table.
    parts.tables[0] = vec![9; 7];
    parts.tables[0].truncate(parts.values.len() + 2);
    let good = stream(1, &[parts.clone()]);
    check(&good, &Ok(b"abcabcabcd".to_vec()));
    let mut other = good.clone();
    let len = other.len();
    // The codes end 80 bits and the padding before the end.
    other[len - 14] |= 0xff;
    other[len - 13] |= 0xff;
    check(&other, &invalid(FormatError::InvalidCode));
}

#[test]
fn a_block_has_the_length_of_its_stream_at_most() {
    // Every byte differs from the one before, so nothing gets shorter.
    let data: Vec<u8> = (0..100_001u32)
        .map(|i| (i % 2 * (1 + i / 2 % 200)) as u8)
        .collect();
    let fits = Parts::new(&data[..100_000]);
    let long = Parts::new(&data);
    let error = invalid(FormatError::BlockTooLong);
    assert!(decode(&stream(1, core::slice::from_ref(&fits))).as_deref() == Ok(&data[..100_000]));
    assert_eq!(decode(&stream(1, core::slice::from_ref(&long))), error);
    assert!(decode(&stream(2, core::slice::from_ref(&long))).as_deref() == Ok(&data[..]));
    let split = decode_split(&stream(1, &[long]), DecodeOptions::default(), 50, 1000);
    assert_eq!(split, Err(DecodeError::Bzip2(FormatError::BlockTooLong)));
    // A number of repeated bytes with ever more digits.
    let mut parts = fits;
    for digits in [18, 19, 20, 24, 40, 64, 1000] {
        parts.symbols = vec![1; digits];
        parts.symbols.push(parts.values.len() + 1);
        parts.selectors = vec![0; parts.symbols.len().div_ceil(GROUP)];
        let result = decode(&stream(9, &[parts.clone()]));
        if digits == 18 {
            // Shorter than the block, so only the data is wrong.
            assert!(matches!(result, Err(DecodeError::ChecksumMismatch { .. })));
        } else {
            assert_eq!(result, error, "{digits}");
        }
    }
}

#[test]
fn wrong_checksums_are_errors_and_give_no_data() {
    let data = &samples(300)[1];
    let good = Parts::new(data);
    let mut wrong = good.clone();
    wrong.checksum ^= 0x100;
    let mismatch = |expected, actual| Err(DecodeError::ChecksumMismatch { expected, actual });
    check(
        &stream(1, &[good.clone(), wrong.clone()]),
        &mismatch(wrong.checksum, good.checksum),
    );
    let mut decoder = Decoder::new();
    let input = stream(1, &[good.clone(), wrong]);
    assert!(decoder.decompress(&input, &mut [0; 1000]).is_err());
    assert_eq!(decoder.total_out(), data.len() as u64);
    // The last bit of the checksum of the stream.
    let mut input = write_stream(1, core::slice::from_ref(&good));
    let bit = input.count as usize - 1;
    input.bytes[bit / 8] ^= 0x80 >> (bit % 8);
    check(&input.bytes, &mismatch(good.checksum ^ 1, good.checksum));
}

#[test]
fn a_text_that_ends_before_its_last_count_is_an_error() {
    for (text, data) in [
        (&b"abbbb"[..], &b"abbbb"[..]),
        (b"aaaa\x03bbbb", b"aaaaaaabbbb"),
    ] {
        let input = stream(1, &[Parts::of_text(text, Crc::checksum(data))]);
        check(&input, &invalid(FormatError::MissingRunLength));
        // The limit comes first.
        let options = DecodeOptions {
            max_output: Some(data.len() as u64 - 1),
            ..DecodeOptions::default()
        };
        assert_eq!(decompress(&input, &options), Err(DecodeError::OutputLimit));
        let split = decode_split(&input, options, 5, 5);
        assert_eq!(split, Err(DecodeError::OutputLimit));
    }
    // Counts that the encoders do not write.
    let data = vec![b'z'; 4 + 255];
    let input = stream(1, &[Parts::of_text(b"zzzz\xff", Crc::checksum(&data))]);
    check(&input, &Ok(data));
}

#[test]
fn randomised_blocks_are_restored() {
    let data = &samples(2000)[1];
    let mut text = shorten(data);
    random::restore(&mut text);
    let mut parts = Parts::of_text(&text, Crc::checksum(data));
    parts.is_randomised = true;
    check(
        &stream(1, &[parts, Parts::new(b"next")]),
        &Ok([&data[..], b"next"].concat()),
    );
}

#[test]
fn a_reset_decoder_is_a_new_one() {
    let data = &samples(500)[3];
    let input = stream(9, &[Parts::new(data)]);
    let mut decoder = Decoder::new();
    for cut in [0, 1, 4, 60, 100, input.len()] {
        decoder.decompress(&input[..cut], &mut [0; 100]).unwrap();
        decoder.reset();
        assert_eq!(decoder.total_out(), 0);
        let (out, _, status) = feed(&mut decoder, &input, 77, 333).unwrap();
        assert_eq!((&out, status), (data, Status::Done));
        decoder.reset();
        assert!(decoder.decompress(b"no", &mut []).is_err());
        decoder.reset();
    }
    assert!(format!("{decoder:?}").starts_with("Decoder"));
}

/// A change of a single bit can be in a field that does not matter, such as
/// the length of a code that is not used. It never makes other data, and
/// never makes the decoders differ.
#[test]
fn damaged_streams_give_no_other_data() {
    let data = &samples(60)[1];
    let input = stream(1, &[Parts::new(data)]);
    let mut errors = 0;
    for bit in 0..8 * input.len() {
        let mut damaged = input.clone();
        damaged[bit / 8] ^= 0x80 >> (bit % 8);
        let result = decode(&damaged);
        check(&damaged, &result);
        match result {
            Ok(out) => assert_eq!(&out, data),
            Err(_) => errors += 1,
        }
    }
    assert!(errors > 7 * input.len(), "{errors}");
}
