//! The headers of streams and meta-blocks.

use super::writer::{Bits, Block, Code, Map, Types};
use super::*;
use crate::brotli::window_size;

#[test]
fn window_sizes_have_the_bits_of_the_rfc() {
    let patterns = [
        (10, "0100001"),
        (11, "0110001"),
        (12, "1000001"),
        (13, "1010001"),
        (14, "1100001"),
        (15, "1110001"),
        (16, "0"),
        (17, "0000001"),
        (18, "0011"),
        (19, "0101"),
        (20, "0111"),
        (21, "1001"),
        (22, "1011"),
        (23, "1101"),
        (24, "1111"),
    ];
    for (window, pattern) in patterns {
        let mut bits = Bits::default();
        let value = u64::from_str_radix(pattern, 2).unwrap();
        bits.put(value, pattern.len() as u32).end();
        check(&bits.bytes, &ok(b""));
        let mut decoder = Decoder::new();
        decoder.decompress(&bits.bytes, &mut []).unwrap();
        assert_eq!(decoder.core.window, window_size(window));
    }
    // The reserved pattern, also as the start of a larger window.
    check(&[0x11], &invalid(FormatError::InvalidWindowBits));
    check(
        &[0x11, 0x19, 0x03],
        &invalid(FormatError::InvalidWindowBits),
    );
}

#[test]
fn metadata_is_skipped() {
    for len in [0, 1, 255, 256, 257, 65_536, 65_537] {
        let mut bits = Bits::stream();
        bits.stored(b"ab").metadata(&vec![7; len]).stored(b"cd");
        bits.metadata(b"").end();
        let expected = ok(b"abcd");
        assert_eq!(
            decompress(&bits.bytes, &DecodeOptions::default()),
            expected,
            "{len}"
        );
        assert_eq!(decode_split(&bits.bytes, &[77], &[1]), expected, "{len}");
    }
    // It is not in the window: the copy takes the bytes in front of it.
    let block = Block::new(4);
    check_behind(
        |bits| {
            *bits = Bits::stream();
            bits.stored(b"abc").metadata(b"xyz");
        },
        &block,
        |block, bits| block.command(bits, b"", 4, 3),
        &ok(b"abcabca"),
    );
    // The last meta-block can be metadata, too.
    let mut bits = Bits::stream();
    bits.pattern("10110").put(1, 2).put(2, 8).raw(b"abc");
    check(&bits.bytes, &ok(b""));
}

#[test]
fn reserved_and_padding_bits_must_be_zero() {
    let mut reserved = Bits::stream();
    reserved.put(0b1110, 4).put(0, 2).align().end();
    check(&reserved.bytes, &invalid(FormatError::ReservedBit));

    let padding = invalid(FormatError::InvalidPadding);
    let mut metadata = Bits::stream();
    metadata.put(0b0110, 4).put(0, 2).put(1, 1).align().end();
    check(&metadata.bytes, &padding);
    let mut stored = Bits::stream();
    stored.length(false, 1).put(1, 1).put(1, 1).raw(b"a").end();
    check(&stored.bytes, &padding);
    // Behind the last meta-block, whether it is empty or not.
    for bit in 0..5 {
        let mut end = Bits::stream();
        end.end().put(1 << bit, 5);
        check(&end.bytes, &padding);
    }
    let block = Block::new(1);
    // The last command ignores its copy, whose extra bits move the end.
    for copy in [2, 10, 14, 22, 38, 70, 134, 198] {
        let mut bits = Bits::stream();
        block.header(&mut bits);
        block.lengths(&mut bits, 1, copy, false);
        block.literals(&mut bits, b"a");
        check(&bits.bytes, &ok(b"a"));
        for bit in 0..bits.unused() {
            let mut bits = bits.clone();
            bits.put(1 << bit, bits.unused());
            check(&bits.bytes, &padding);
        }
    }
}

#[test]
fn lengths_have_no_leading_zeros() {
    let error = invalid(FormatError::InvalidMetaBlockLength);
    for digits in [5, 6] {
        let mut bits = Bits::stream();
        bits.put(0, 1).put(digits - 4, 2);
        bits.put(0xffff, 4 * digits as u32);
        check(&bits.bytes, &error);
    }
    for bytes in [2, 3] {
        let mut bits = Bits::stream();
        bits.put(0b0110, 4).put(bytes, 2);
        bits.put(0xff, 8 * bytes as u32).align();
        check(&bits.bytes, &error);
    }
}

/// A meta-block that makes one byte, whose literal code `describe` writes.
fn with_literal_code(describe: impl Fn(&mut Bits), code: &[(&str, u8)]) {
    for &(pattern, literal) in code {
        let mut bits = Bits::stream();
        let block = Block::new(1);
        bits.length(true, 1).put(0, 3).put(0, 6).put(0, 2).put(0, 2);
        describe(&mut bits);
        Code::new(704, &[(8, 1)]).describe(&mut bits);
        block.distances[0].describe(&mut bits);
        check(&bits.pattern(pattern).bytes, &ok(&[literal]));
    }
}

#[test]
fn simple_codes_have_up_to_four_symbols() {
    let simple = |symbols: &'static [u8], shape: Option<u64>| {
        move |bits: &mut Bits| {
            bits.put(1, 2).put(symbols.len() as u64 - 1, 2);
            for &symbol in symbols {
                bits.put(symbol.into(), 8);
            }
            if let Some(shape) = shape {
                bits.put(shape, 1);
            }
        }
    };
    with_literal_code(simple(b"z", None), &[("", b'z')]);
    with_literal_code(simple(b"zb", None), &[("0", b'b'), ("1", b'z')]);
    with_literal_code(
        simple(b"zcb", None),
        &[("0", b'z'), ("10", b'b'), ("11", b'c')],
    );
    with_literal_code(
        simple(b"zcba", Some(0)),
        &[("00", b'a'), ("01", b'b'), ("10", b'c'), ("11", b'z')],
    );
    with_literal_code(
        simple(b"zcba", Some(1)),
        &[("0", b'z'), ("10", b'c'), ("110", b'a'), ("111", b'b')],
    );
}

#[test]
fn the_code_of_the_example_in_section_3() {
    let lengths = [3, 3, 3, 3, 3, 2, 4, 4].into_iter().enumerate();
    let lengths: Vec<_> = lengths.map(|(i, len)| (65 + i, len)).collect();
    let codes = [
        ("010", b'A'),
        ("011", b'B'),
        ("100", b'C'),
        ("101", b'D'),
        ("110", b'E'),
        ("00", b'F'),
        ("1110", b'G'),
        ("1111", b'H'),
    ];
    with_literal_code(|bits| Code::new(256, &lengths).describe(bits), &codes);
}

#[test]
fn simple_codes_name_each_symbol_once() {
    let error = invalid(FormatError::InvalidSymbol);
    for symbols in [&[7, 7][..], &[1, 2, 1], &[1, 2, 3, 2]] {
        let mut bits = Bits::stream();
        bits.length(true, 1).put(0, 3).put(0, 6).put(0, 2).put(0, 2);
        bits.put(1, 2).put(symbols.len() as u64 - 1, 2);
        for &symbol in symbols {
            bits.put(symbol, 8);
        }
        check(&bits.put(0, 60).bytes, &error);
    }
    // Numbers beyond the alphabet: that of the commands ends at 703, that of
    // three block types at 4.
    let mut bits = Bits::stream();
    bits.length(true, 1).put(0, 3).put(0, 6).put(0, 2).put(0, 2);
    Code::flat(256).describe(&mut bits);
    bits.put(1, 4).put(704, 10);
    check(&bits.put(0, 60).bytes, &error);
    let mut bits = Bits::stream();
    bits.length(true, 1).number(3).put(1, 4).put(5, 3);
    check(&bits.put(0, 60).bytes, &error);
}

/// Writes the lengths of the codes for the code lengths 1, 2, 3, 4, 0, 5,
/// 17, 6, 16, 7 and on, in this order.
fn length_codes(bits: &mut Bits, lengths: &[u8]) {
    bits.put(0, 2);
    for &len in lengths {
        let (code, n) = [(0, 2), (7, 4), (3, 3), (2, 2), (1, 2), (15, 4)][usize::from(len)];
        bits.put(code, n);
    }
}

#[test]
fn a_repeated_repeat_makes_the_run_longer() {
    let describe = |bits: &mut Bits| {
        // The codes for the lengths 17, 1, 2, 7 and 16 are `0`, `10`, `110`,
        // `1110` and `1111`.
        length_codes(bits, &[2, 3, 0, 0, 0, 0, 1, 0, 4, 4]);
        // The example of section 3.5: 7, 16 and 3, 16 and 2 are 22 lengths.
        bits.pattern("1110");
        bits.pattern("1111").put(3, 2).pattern("1111").put(2, 2);
        // 8 * (10 - 2) + 3 = 67 zeros.
        bits.pattern("0").put(7, 3).pattern("0").put(0, 3);
        // Symbol 89 has one bit and 90 has two, then 10 symbols have seven.
        bits.pattern("10").pattern("110").pattern("1110");
        bits.pattern("1111").put(0, 2).pattern("1111").put(2, 2);
    };
    let codes = [
        ("0", 89),
        ("10", 90),
        ("1100000", 0),
        ("1110101", 21),
        ("1110110", 91),
        ("1111111", 100),
    ];
    with_literal_code(describe, &codes);
}

#[test]
fn a_repeat_without_a_length_repeats_8() {
    // Only 16 has a code, which takes no bits. The runs are 3 + 2 = 5,
    // 4 * (5 - 2) + 5 = 17, 65 and at last 256 lengths.
    let describe = |bits: &mut Bits| {
        length_codes(
            bits,
            &[0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        );
        bits.put(2, 2).put(2, 2).put(2, 2).put(1, 2);
    };
    let codes = [("00000000", 0), ("01100010", b'b'), ("11111111", 255)];
    with_literal_code(describe, &codes);
}

/// Checks that the description of a literal code is an error as soon as it
/// is read.
fn check_literal_code(describe: impl Fn(&mut Bits)) {
    let mut bits = Bits::stream();
    bits.length(true, 1).put(0, 13);
    describe(&mut bits);
    check(&bits.bytes, &invalid(FormatError::InvalidCodeLengths));
}

#[test]
fn the_codes_for_code_lengths_are_complete() {
    // None, too few and too many.
    check_literal_code(|bits| length_codes(bits, &[0; 18]));
    let mut lengths = [0; 18];
    (lengths[0], lengths[5]) = (1, 2);
    check_literal_code(|bits| length_codes(bits, &lengths));
    check_literal_code(|bits| length_codes(bits, &[1, 2, 1]));
}

/// Writes code lengths and repeats of them, with their extra bits.
fn put_lengths(bits: &mut Bits, symbols: &[(usize, u64, u32)]) {
    let code = Code::flat_lengths();
    code.describe_lengths(bits);
    for &(symbol, extra, n) in symbols {
        code.put(bits, symbol);
        bits.put(extra, n);
    }
}

#[test]
fn code_lengths_make_a_complete_code() {
    // Too many.
    check_literal_code(|bits| put_lengths(bits, &[(1, 0, 0), (2, 0, 0), (1, 0, 0)]));
    check_literal_code(|bits| put_lengths(bits, &[(3, 0, 0), (16, 0, 2), (2, 0, 0), (1, 0, 0)]));
    // Too few: only zeros follow.
    check_literal_code(|bits| {
        put_lengths(bits, &[(1, 0, 0)]);
        bits.raw(&[0; 250]);
    });
    // Runs of zeros and of other lengths that are longer than the alphabet.
    check_literal_code(|bits| put_lengths(bits, &[(17, 7, 3); 3]));
    check_literal_code(|bits| {
        let mut lengths = [(16, 3, 2); 6];
        lengths[0] = (15, 0, 0);
        put_lengths(bits, &lengths);
    });
    // Five lengths that make a code, but there are four symbols for two
    // block types.
    let mut bits = Bits::stream();
    bits.length(true, 1).number(2);
    put_lengths(&mut bits, &[(1, 0, 0), (3, 0, 0), (16, 0, 2)]);
    check(&bits.bytes, &invalid(FormatError::InvalidCodeLengths));
}

/// A meta-block with two literal codes: one that makes `a` and one that
/// makes `b`, without any bits.
fn two_codes(len: usize, modes: &[u8], map: Map) -> Block {
    let mut block = Block::new(len);
    block.modes = modes.to_vec();
    if modes.len() > 1 {
        block.types[0] = Some(Types {
            types: modes.len(),
            first: 1,
        });
    }
    block.maps[0] = Some(map);
    block.literals = vec![
        Code::new(256, &[(b'a'.into(), 1)]),
        Code::new(256, &[(b'b'.into(), 1)]),
    ];
    block
}

#[test]
fn context_maps_choose_the_codes() {
    // Behind `a` (0x61) in mode 0 is context 33, behind `b` 34 and at the
    // start 0.
    let mut map = [0; 64];
    map[33] = 1;
    let block = two_codes(5, &[0], Map::plain(2, &map));
    let body = |block: &Block, bits: &mut Bits| block.lengths(bits, 5, 2, false);
    check_block(&block, body, &ok(b"ababa"));
    // The same map with a run of 33 zeros, 1, and a run of 30.
    let runs = Map {
        codes: 2,
        runs: 6,
        symbols: vec![(5, 1), (7, 0), (4, 14)],
        positions: false,
    };
    let block = two_codes(5, &[0], runs.clone());
    check_block(&block, body, &ok(b"ababa"));
    // As positions in a list: 0 while the code stays the same, else 1.
    let mut positions = [0; 64];
    (positions[33], positions[34]) = (1, 1);
    let block = two_codes(
        5,
        &[0],
        Map {
            positions: true,
            ..Map::plain(2, &positions)
        },
    );
    check_block(&block, body, &ok(b"ababa"));
    // A run past the end.
    let mut longer = runs;
    longer.symbols[2].1 += 1;
    let mut bits = Bits::stream();
    two_codes(5, &[0], longer).header(&mut bits);
    check(&bits.bytes, &invalid(FormatError::InvalidContextMap));
}

#[test]
fn positions_move_to_the_front() {
    let mut map = [3, 0, 3, 3, 1, 255, 255, 0, 2];
    header::from_positions(&mut map);
    // The list is 3, 0, 1, 2, then 2, 3, 0, 1, then 1, 2, 3, 0 and so on.
    assert_eq!(map, [3, 3, 2, 1, 2, 255, 254, 254, 2]);
}
