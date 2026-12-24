//! xz decoder tests: the rules of the container, several streams and
//! padding, truncated and damaged streams.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use common::drive;
use common::xz::writer::{
    Block, Chunks, Literal, Match, Repeat, Reset, START, check_of, number, stream,
};
use common::xz::{check_with, decodes, fails, opts};
use titanium_press::deflate::{DecodeError, Status};
use titanium_press::xz::{Check, DecodeOptions, Decoder, FormatError, decompress};

const HELLO_TEXT: &[u8] = b"hello hello hello";

const CHECKS: [Check; 4] = [Check::None, Check::Crc32, Check::Crc64, Check::Sha256];

#[test]
fn stream_headers_are_checked() {
    let hello = stream(Check::Crc32, &[Block::stored(HELLO_TEXT)]);
    decodes(&hello.bytes, HELLO_TEXT);
    for at in 0..6 {
        let mut other = hello.bytes.clone();
        other[at] ^= 0x20;
        fails(&other, FormatError::NotXz);
        // The first bytes are enough to tell.
        fails(&other[..=at], FormatError::NotXz);
    }
    fails(b"hello", FormatError::NotXz);
    fails(&hello.with(6, &[1]), FormatError::ReservedFlags);
    fails(&hello.with(7, &[0x11]), FormatError::ReservedFlags);
    for id in [2, 3, 5, 9, 11, 15] {
        fails(&hello.with(7, &[id]), FormatError::UnsupportedCheck(id));
    }
    let mut other = hello.bytes.clone();
    other[8] ^= 1;
    let expected = u32::from_le_bytes([other[8], other[9], other[10], other[11]]);
    let actual = expected ^ 1;
    fails(
        &other,
        FormatError::HeaderChecksumMismatch { expected, actual },
    );
}

#[test]
fn block_headers_are_checked() {
    let mut block = Block::stored(HELLO_TEXT);
    let plain = stream(Check::Crc32, &[block.clone()]);
    let at = plain.blocks[0];
    // The size, flags, ID, property size, dictionary size and padding.
    assert_eq!(plain.bytes[at..at + 8], [2, 0, 0x21, 1, 0, 0, 0, 0]);
    let invalid = FormatError::InvalidBlockHeader;
    for flag in [0x04, 0x08, 0x10, 0x20] {
        fails(&plain.with(at + 1, &[flag]), FormatError::ReservedFlags);
    }
    for (offset, bytes, error) in [
        // Padding, a filter without its properties, numbers that are longer
        // than they need to be or than the header, reserved IDs.
        (5, &[1][..], invalid.clone()),
        (7, &[1], invalid.clone()),
        (3, &[5], invalid.clone()),
        (2, &[0xa1, 0x00, 1, 0], invalid.clone()),
        (2, &[0x80; 6], invalid.clone()),
        (3, &[0], FormatError::InvalidFilters),
        (3, &[2], FormatError::InvalidFilters),
        (4, &[41], FormatError::InvalidFilters),
        (2, &[0x03, 1, 0], FormatError::InvalidFilters),
        (2, &[0x04, 0], FormatError::InvalidFilters),
        (2, &[0x20], FormatError::UnsupportedFilter(0x20)),
        (2, &[0x0c], FormatError::UnsupportedFilter(0x0c)),
        (2, &[0xff, 0x01, 0], FormatError::UnsupportedFilter(0xff)),
        // Two filters, but only one is there.
        (1, &[1], FormatError::InvalidFilters),
    ] {
        fails(&plain.with(at + offset, bytes), error);
    }
    // Every dictionary size byte that is valid.
    for byte in 0..=40 {
        decodes(&plain.with(at + 4, &[byte]), HELLO_TEXT);
    }
    // More filters: LZMA2 must be the last one, and only that.
    for (filters, error) in [
        (vec![(0x21, vec![0])], FormatError::InvalidFilters),
        (vec![(0x03, vec![])], FormatError::InvalidFilters),
        (vec![(0x03, vec![0, 0])], FormatError::InvalidFilters),
        (vec![(0x04, vec![0])], FormatError::InvalidFilters),
        (vec![(0x05, vec![2, 0, 0, 0])], FormatError::InvalidFilters),
        (vec![(0x06, vec![8, 0, 0, 0])], FormatError::InvalidFilters),
        (vec![(0x0b, vec![1, 0, 0, 0])], FormatError::InvalidFilters),
        (
            vec![(0x03, vec![0]), (0x7f, vec![])],
            FormatError::UnsupportedFilter(0x7f),
        ),
    ] {
        block.filters = filters;
        fails(&stream(Check::None, &[block.clone()]).bytes, error);
    }
    // The largest compressed size keeps the block with this header and the
    // check within 2^63 - 4 bytes. IDs from 2^62 on are reserved.
    block.filters = vec![(0x03, vec![0; 17])];
    let long = stream(Check::Sha256, &[block]);
    assert_eq!(long.bytes[at], 6);
    let most = (1 << 63) - 4 - 28 - 32;
    let last_id = (1 << 62) - 1;
    for (size, id, error) in [
        (most, 0x21, FormatError::BlockSizeMismatch),
        (most + 1, 0x21, invalid.clone()),
        ((1 << 63) - 1, 0x21, invalid.clone()),
        (most, last_id, FormatError::UnsupportedFilter(last_id)),
        (most, last_id + 1, invalid.clone()),
    ] {
        let mut fields = vec![0x40];
        number(&mut fields, size);
        number(&mut fields, id);
        fields.extend_from_slice(&[1, 0]);
        fields.resize(23, 0);
        fails(&long.with(at + 1, &fields), error);
    }
    let mut other = plain.bytes.clone();
    other[at + 8] ^= 1;
    let expected =
        u32::from_le_bytes([other[at + 8], other[at + 9], other[at + 10], other[at + 11]]);
    let actual = expected ^ 1;
    fails(
        &other,
        FormatError::HeaderChecksumMismatch { expected, actual },
    );
}

#[test]
fn block_sizes_must_be_right() {
    let mut chunks = Chunks::new();
    chunks.lzma(START, &[Literal(b'a'), Match(1, 8)]);
    chunks.stored(false, b"bc");
    let mut block = Block::new(&chunks);
    block.sizes = true;
    let stream = stream(Check::Sha256, &[block]);
    decodes(&stream.bytes, &chunks.output);
    let at = stream.blocks[0];
    let [packed, size] = [stream.bytes[at + 2], stream.bytes[at + 3]];
    assert_eq!(usize::from(size), chunks.output.len());
    for (packed, size) in [
        (packed - 1, size),
        (packed + 1, size),
        (1, size),
        (packed, size - 1),
        (packed, size + 1),
        (packed, 0),
        (127, 127),
    ] {
        fails(
            &stream.with(at + 2, &[packed, size]),
            FormatError::BlockSizeMismatch,
        );
    }
    fails(
        &stream.with(at + 2, &[0, size]),
        FormatError::InvalidBlockHeader,
    );
    // A chunk that leaves no room for the end marker is not decoded.
    chunks.lzma_data(Reset::Properties(3, 0, 2), 1, &[1; 5]);
    chunks.output.push(0);
    let mut block = Block::new(&chunks);
    block.sizes = true;
    let stream = common::xz::writer::stream(Check::Sha256, &[block]);
    let packed = stream.bytes[at + 2];
    fails(&stream.bytes, FormatError::InvalidData);
    let less = stream.with(at + 2, &[packed - 1]);
    fails(&less, FormatError::BlockSizeMismatch);
}

#[test]
fn damaged_checks_and_padding_are_found() {
    for check in CHECKS {
        for len in 1..=4 {
            let data = &HELLO_TEXT[..len];
            let stream = stream(check, &[Block::stored(data)]);
            decodes(&stream.bytes, data);
            let sum = check_of(check, data).len();
            let start = stream.index - sum;
            for at in start..stream.index {
                let mut other = stream.bytes.clone();
                other[at] ^= 0x80;
                fails(&other, FormatError::CheckMismatch);
            }
            // The chunk has a header of three bytes, and an end marker.
            for at in start - (len + 4).wrapping_neg() % 4..start {
                let mut other = stream.bytes.clone();
                other[at] = 1;
                fails(&other, FormatError::InvalidPadding);
            }
        }
    }
}

#[test]
fn the_index_must_list_the_blocks() {
    let blocks = [
        Block::stored(b"one"),
        Block::stored(b"three"),
        Block::stored(b""),
    ];
    let stream = stream(Check::Crc32, &blocks);
    decodes(&stream.bytes, b"onethree");
    let at = stream.index;
    let index = &stream.bytes[at..stream.footer - 4];
    assert_eq!(index, [0, 3, 23, 3, 25, 5, 17, 0]);
    let mismatch = FormatError::IndexMismatch;
    let invalid = FormatError::InvalidIndex;
    for (offset, bytes, error) in [
        // The count, a size, and records that would do in another order.
        (1, &[2][..], mismatch.clone()),
        (1, &[4], mismatch.clone()),
        (1, &[0], mismatch.clone()),
        (2, &[24], mismatch.clone()),
        (3, &[2], mismatch.clone()),
        (2, &[25, 5, 23, 3], mismatch.clone()),
        (2, &[4], invalid.clone()),
        (3, &[0x83, 0x00], invalid.clone()),
    ] {
        fails(&stream.with(at + offset, bytes), error);
    }
    // The largest size of a block. It takes the place of a claim that is as
    // long, so that the rest of the index stays as it is.
    let mut long = blocks[0].clone();
    long.claimed = 1 << 62;
    let long = common::xz::writer::stream(Check::Crc32, &[long]);
    for (size, error) in [
        ((1 << 63) - 4, mismatch.clone()),
        ((1 << 63) - 3, invalid.clone()),
    ] {
        let mut record = Vec::new();
        number(&mut record, size);
        number(&mut record, 3);
        fails(&long.with(long.index + 2, &record), error);
    }
    // The padding.
    let single = common::xz::writer::stream(Check::Crc32, &blocks[..2]);
    let padding = single.footer - 5;
    assert_eq!(single.bytes[padding], 0);
    fails(&single.with(padding, &[1]), invalid);
    let mut other = stream.bytes.clone();
    other[stream.footer - 1] ^= 1;
    let error = decompress(&other, &opts()).unwrap_err();
    assert!(matches!(
        error,
        DecodeError::Xz(FormatError::HeaderChecksumMismatch { .. })
    ));
    fails(&other, error);
}

#[test]
fn footers_are_checked() {
    let stream = stream(Check::Crc32, &[Block::stored(HELLO_TEXT)]);
    let at = stream.footer;
    let invalid = FormatError::InvalidFooter;
    for (offset, bytes) in [
        // The size of the index, the flags and the magic bytes.
        (4, &[0][..]),
        (4, &[2]),
        (7, &[1]),
        (8, &[1]),
        (9, &[0]),
        (9, &[4]),
        (9, &[0x11]),
        (10, b"y"),
        (11, b"X"),
    ] {
        fails(&stream.with(at + offset, bytes), invalid.clone());
    }
    let mut other = stream.bytes;
    other[at] ^= 1;
    let error = decompress(&other, &opts()).unwrap_err();
    assert!(matches!(
        error,
        DecodeError::Xz(FormatError::HeaderChecksumMismatch { .. })
    ));
}

/// Small streams that have a bit of everything.
fn small_streams() -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut chunks = Chunks::new();
    chunks.lzma(START, &[Literal(b'a'), Literal(b'b'), Match(2, 20)]);
    chunks.stored(false, b"stored");
    chunks.lzma(Reset::Nothing, &[Literal(b'x'), Repeat(0, 9)]);
    let mut sized = Block::new(&chunks);
    sized.sizes = true;
    let blocks = [Block::new(&chunks), Block::stored(b""), sized];
    let data = [&chunks.output[..], &chunks.output].concat();
    CHECKS[1..]
        .iter()
        .map(|&check| (stream(check, &blocks).bytes, data.clone()))
        .chain([(stream(Check::Crc32, &[]).bytes, Vec::new())])
        .collect()
}

#[test]
fn truncated_streams_are_reported() {
    for (stream, data) in small_streams() {
        decodes(&stream, &data);
        for len in 0..stream.len() {
            let cut = &stream[..len];
            assert_eq!(
                decompress(cut, &opts()),
                Err(DecodeError::Truncated),
                "{len}"
            );
            let got = drive(&mut Decoder::new(), cut, &[5], &[7]);
            assert_eq!(got, Err(DecodeError::Truncated), "{len}");
        }
    }
}

#[test]
fn a_changed_bit_gives_no_other_data() {
    for (stream, data) in small_streams() {
        for bit in 0..8 * stream.len() {
            let mut other = stream.clone();
            other[bit / 8] ^= 1 << (bit % 8);
            let got = decompress(&other, &opts());
            // Not every bit matters: for short data several properties give
            // the same.
            assert!(got.is_err() || got.as_ref() == Ok(&data), "bit {bit}");
            let streaming = drive(&mut Decoder::new(), &other, &[3], &[10]);
            assert_eq!(streaming, got, "bit {bit}");
        }
    }
}

#[test]
fn several_streams_and_padding_decode_as_one() {
    let a = stream(Check::Crc64, &[Block::stored(b"one ")]).bytes;
    let b = stream(Check::None, &[]).bytes;
    let c = stream(Check::Sha256, &[Block::stored(b"two")]).bytes;
    let join = |parts: &[&[u8]]| parts.concat();
    let zeros = [0; 12];
    decodes(&join(&[&a, &b, &c]), b"one two");
    decodes(
        &join(&[&a, &zeros[..4], &b, &zeros, &c, &zeros[..8]]),
        b"one two",
    );
    // Padding that is not a multiple of four bytes.
    for len in [1, 2, 3, 5, 7] {
        fails(&join(&[&a, &zeros[..len]]), DecodeError::Truncated);
        fails(&join(&[&a, &zeros[..len], &c]), FormatError::InvalidPadding);
    }
    fails(&join(&[&zeros[..4], &a]), FormatError::NotXz);
    // Something else after a stream, or only the start of another one.
    fails(&join(&[&a, b"x"]), DecodeError::TrailingData);
    fails(
        &join(&[&a, &zeros[..4], b"\xfd7zip"]),
        DecodeError::TrailingData,
    );
    fails(&join(&[&a, &c[..3]]), DecodeError::Truncated);
    fails(&join(&[&a, &c[..40]]), DecodeError::Truncated);
}

#[test]
fn a_single_stream_can_be_asked_for() {
    let a = stream(Check::Crc64, &[Block::stored(b"one")]).bytes;
    let one_stream = DecodeOptions {
        multi_stream: false,
        ..opts()
    };
    check_with(&a, one_stream, &Ok(b"one".to_vec()));
    for rest in [&a[..], &[0], &[0; 4], b"x"] {
        let input = [&a[..], rest].concat();
        check_with(&input, one_stream, &Err(DecodeError::TrailingData));
        let mut decoder = Decoder::with_options(one_stream);
        let mut out = [0; 10];
        assert!(decoder.accepts_input());
        let p = decoder.decompress(&input, &mut out).unwrap();
        assert_eq!(
            (p.consumed, p.produced, p.status),
            (a.len(), 3, Status::Done)
        );
        assert!(decoder.is_done() && !decoder.accepts_input());
        let p = decoder.decompress(rest, &mut out).unwrap();
        assert_eq!((p.consumed, p.produced, p.status), (0, 0, Status::Done));
    }
}

#[test]
fn the_decoder_is_done_after_streams_and_whole_padding() {
    let a = stream(Check::Crc32, &[Block::stored(b"one")]).bytes;
    let mut decoder = Decoder::new();
    let mut out = [0; 10];
    for round in 1..=2 {
        for (at, byte) in a.iter().enumerate() {
            let p = decoder.decompress(&[*byte], &mut out).unwrap();
            assert_eq!(p.consumed, 1);
            assert_eq!(decoder.is_done(), at == a.len() - 1);
            assert_eq!(decoder.is_done(), p.status == Status::Done);
        }
        assert_eq!(decoder.total_out(), 3 * round);
        for count in 1..=8 {
            let p = decoder.decompress(&[0], &mut []).unwrap();
            assert_eq!(decoder.is_done(), count % 4 == 0);
            assert_eq!(decoder.is_done(), p.status == Status::Done);
            assert!(decoder.accepts_input());
        }
    }
}

#[test]
fn large_dictionaries_can_be_refused() {
    let mut block = Block::stored(HELLO_TEXT);
    let max = |size| DecodeOptions {
        max_dictionary: Some(size),
        ..opts()
    };
    for (byte, size) in [(0, 4096), (1, 6144), (22, 8 << 20), (40, u32::MAX)] {
        block.dictionary = byte;
        let bytes = stream(Check::Crc64, &[Block::stored(b"a"), block.clone()]).bytes;
        let data = [b"a", HELLO_TEXT].concat();
        check_with(&bytes, max(size), &Ok(data));
        let error = FormatError::DictionaryTooLarge(size);
        check_with(&bytes, max(size - 1), &Err(error.into()));
    }
}

#[test]
fn filtered_output_that_has_no_room_needs_no_input() {
    // An x86 filter, and a stored chunk of six bytes without the last one.
    let input = [
        0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x00, 0xff, 0x12, 0xd9, 0x41, 0x02, 0x01, 0x04,
        0x00, 0x21, 0x01, 0x00, 0x00, 0xda, 0x33, 0xad, 0x03, 0x01, 0x00, 0x05, 0xe8, 0x01, 0x02,
        0x03, 0x00,
    ];
    let mut decoder = Decoder::new();
    let mut out = [0; 100];
    let p = decoder.decompress(&input, &mut out[..1]).unwrap();
    assert_eq!((p.consumed, p.produced), (input.len(), 1));
    assert_eq!(p.status, Status::NeedsOutput);
    let p = decoder.decompress(&[], &mut out).unwrap();
    assert_eq!((p.produced, p.status), (4, Status::NeedsInput));
}

#[test]
fn a_decoder_with_an_error_is_not_done() {
    let one = stream(Check::None, &[]);
    let mut decoder = Decoder::new();
    let input = [&one.bytes[..], &[0, 1]].concat();
    let error = Err(FormatError::InvalidPadding.into());
    assert_eq!(decoder.decompress(&input, &mut []), error);
    assert!(!decoder.is_done());
}
