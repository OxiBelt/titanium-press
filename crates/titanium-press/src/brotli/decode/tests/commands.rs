//! The commands of compressed meta-blocks.

use super::writer::{Bits, Block, Code, Map, Types};
use super::*;
use crate::brotli::codes::{command_symbol, copy_code};
use crate::brotli::context;
use crate::brotli::decode::bits::{Held, Reader, Stop};
use crate::brotli::decode::block::{
    Blocks, COMMANDS, DISTANCES, LITERALS, distance, distance_template,
};
use crate::brotli::decode::huffman::total_bits;
use crate::brotli::dictionary::{INDEX_BITS, MAX_TRANSFORMED, TRANSFORMS, word};

/// Appends a copy, byte by byte.
fn copy(out: &mut Vec<u8>, distance: usize, len: usize) {
    for _ in 0..len {
        out.push(out[out.len() - distance]);
    }
}

#[test]
fn the_last_command_has_no_copy() {
    let block = Block::new(5);
    // Its copy length can be anything, and there is no distance.
    for copy in [2, 9, 3000] {
        check_block(
            &block,
            |block, bits| {
                block.lengths(bits, 5, copy, false);
                block.literals(bits, b"hello");
            },
            &ok(b"hello"),
        );
    }
    check_block(
        &block,
        |block, bits| {
            block.command(bits, b"he", 1 + 1, 1);
            block.lengths(bits, 1, 2, true);
            block.literals(bits, b"o");
        },
        &ok(b"heeeo"),
    );
}

#[test]
fn copies_can_overlap() {
    let start = noise(40);
    let mut expected = start.clone();
    let mut copies = Vec::new();
    for distance in 1..=40 {
        for len in [2, 3, distance, 17, 33, 50 + distance] {
            let len = len.max(2);
            copies.push((distance, len));
            copy(&mut expected, distance, len);
            expected.push(distance as u8);
        }
    }
    check_block(
        &Block::new(expected.len()),
        |block, bits| {
            let mut literals = start.clone();
            for &(distance, len) in &copies {
                block.command(bits, &literals, len, distance);
                literals = vec![distance as u8];
            }
            block.lengths(bits, 1, 2, false);
            block.literals(bits, &literals);
        },
        &Ok(expected.clone()),
    );
}

#[test]
fn lengths_have_all_codes_and_extra_bits() {
    let mut lengths = vec![(1, 2)];
    for insert in [0, 1, 5, 6, 9, 25, 49, 97, 321, 577, 1089, 2113] {
        for copy in [2, 9, 10, 13, 21, 37, 69, 133, 325, 581, 1093] {
            lengths.push((insert, copy));
        }
    }
    lengths.extend([(2114, 1094), (6210, 2117), (3, 72_118)]);
    // These have 48 extra bits, behind codes that end at any bit.
    lengths.extend((0..9).map(|i| (22_594 + i, 2118 + i)));
    let mut block = Block::new(lengths.iter().map(|(insert, copy)| insert + copy).sum());
    block.last = false;
    block.literals = vec![Code::new(256, &[(b'z'.into(), 1)])];
    let mut bits = Bits::stream();
    block.header(&mut bits);
    for (insert, copy) in lengths {
        block.lengths(&mut bits, insert, copy, false);
        block.distance(&mut bits, 1);
    }
    bits.metadata(&[0xff; 100]).end();
    let expected = Ok(vec![b'z'; block.len]);
    assert_eq!(decompress(&bits.bytes, &DecodeOptions::default()), expected);
    assert_eq!(decode_split(&bits.bytes, &[1], &[777]), expected);
}

#[test]
fn commands_fit_into_their_meta_block() {
    let error = invalid(FormatError::InvalidLength);
    let block = Block::new(5);
    let insert = |block: &Block, bits: &mut Bits| {
        block.lengths(bits, 6, 2, false);
        block.literals(bits, b"abcdef");
    };
    check_block(&block, insert, &error);
    let copy = |block: &Block, bits: &mut Bits| block.command(bits, b"abc", 3, 1);
    check_block(&block, copy, &error);
    // `time ` fits, ` time ` does not.
    let word =
        |id: usize| move |block: &Block, bits: &mut Bits| block.command(bits, b"", 4, id + 1);
    check_block(&block, word(1024), &ok(b"time "));
    check_block(&block, word(2048), &error);
}

#[test]
fn short_codes_refer_to_the_last_distances() {
    let start = noise(40);
    let distances = [
        30, 20, 7, 11, 29, 31, 28, 32, 27, 33, 19, 21, 18, 22, 17, 23,
    ];
    for (code, distance) in distances.into_iter().enumerate() {
        let mut expected = start.clone();
        // Code 0 does not make the distance the last one a second time.
        let before = if code == 0 { 20 } else { 30 };
        for distance in [11, 7, 20, 30, distance, before] {
            copy(&mut expected, distance, 5);
        }
        check_block(
            &Block::new(expected.len()),
            |block, bits| {
                block.command(bits, &start, 5, 11);
                for distance in [7, 20, 30] {
                    block.command(bits, b"", 5, distance);
                }
                block.short(bits, b"", 5, code);
                block.short(bits, b"", 5, 1);
            },
            &Ok(expected.clone()),
        );
    }
}

#[test]
fn a_stream_starts_with_four_last_distances() {
    let start = noise(20);
    for (code, distance) in [4, 11, 15, 16].into_iter().enumerate() {
        let mut expected = start.clone();
        copy(&mut expected, distance, 4);
        check_block(
            &Block::new(24),
            |block, bits| block.short(bits, &start, 4, code),
            &Ok(expected),
        );
    }
    // Command symbols below 128 use the last distance without a code.
    let mut expected = start[..5].to_vec();
    copy(&mut expected, 4, 9);
    check_block(
        &Block::new(14),
        |block, bits| {
            block.lengths(bits, 5, 9, true);
            block.literals(bits, &start[..5]);
        },
        &Ok(expected),
    );
}

#[test]
fn a_meta_block_goes_on_with_the_last_distances() {
    let before = |bits: &mut Bits| {
        *bits = Bits::stream();
        let first = Block {
            last: false,
            ..Block::new(9)
        };
        first.header(bits);
        first.command(bits, b"abcdef", 3, 5);
        bits.stored(b"xyz").metadata(b"0");
    };
    check_behind(
        before,
        &Block::new(6),
        |block, bits| {
            block.short(bits, b"", 3, 0);
            block.short(bits, b"", 3, 1);
        },
        &ok(b"abcdefbcdxyzcdxzcd"),
    );
}

#[test]
fn distances_are_positive() {
    let error = invalid(FormatError::InvalidDistance);
    for (distance, code, valid) in [
        (1, 4, false),
        (2, 4, true),
        (2, 6, false),
        (3, 6, true),
        (2, 8, false),
        (3, 8, false),
        (4, 8, true),
    ] {
        // The code stands for the distance 1 if it is valid.
        let mut out = b"abcdef".to_vec();
        copy(&mut out, distance, 2);
        copy(&mut out, 1, 4);
        check_block(
            &Block::new(12),
            |block, bits| {
                block.command(bits, b"abcdef", 2, distance);
                block.short(bits, b"", 4, code);
            },
            &if valid { Ok(out) } else { error.clone() },
        );
    }
}

#[test]
fn distances_have_direct_and_postfix_codes() {
    let start = noise(1000);
    let distances = [
        1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 24, 31, 32, 33, 60, 100, 119, 120, 121, 122, 200, 301,
        500, 777, 1000,
    ];
    let mut expected = start.clone();
    for distance in distances {
        copy(&mut expected, distance, 3);
    }
    for postfix in 0..4 {
        for direct in [0, 1, 9, 15] {
            check_block(
                &Block::new(expected.len()).with_distances(postfix, direct << postfix),
                |block, bits| {
                    block.command(bits, &start, 3, distances[0]);
                    for &distance in &distances[1..] {
                        block.command(bits, b"", 3, distance);
                    }
                },
                &Ok(expected.clone()),
            );
        }
    }
}

#[test]
fn distances_follow_the_formula_of_the_rfc() {
    for postfix in 0..4 {
        for direct in (0..16).map(|n| n << postfix) {
            for code in 0..direct + (48 << postfix) {
                let entry = distance_template(16 + code, postfix, direct);
                if code < direct {
                    assert_eq!(distance(entry, 0, postfix), code + 1);
                    continue;
                }
                let code = code - direct;
                let bits = 1 + (code >> (postfix + 1));
                assert_eq!(total_bits(entry), bits);
                let (high, low) = (code >> postfix, code & ((1 << postfix) - 1));
                let offset = ((2 + (high & 1)) << bits) - 4;
                for extra in [0, 1, (1 << bits) - 1] {
                    let expected = ((offset + extra) << postfix) + low + direct + 1;
                    assert_eq!(distance(entry, extra, postfix), expected);
                }
            }
        }
    }
}

#[test]
fn words_are_transformed() {
    for len in [4, 5, 9, 17, 24] {
        let bits = INDEX_BITS[len];
        let mut expected = Vec::new();
        let mut distances = Vec::new();
        for (id, transform) in TRANSFORMS.iter().enumerate() {
            let index = (id * 7) & ((1 << bits) - 1);
            distances.push(expected.len() + 1 + (id << bits) + index);
            let mut out = [0; MAX_TRANSFORMED];
            let n = transform.apply(word(len, index), &mut out);
            expected.extend_from_slice(&out[..n]);
        }
        check_block(
            &Block::new(expected.len()),
            |block, bits| {
                for &distance in &distances {
                    block.command(bits, b"", len, distance);
                }
            },
            &Ok(expected.clone()),
        );
    }
}

#[test]
fn words_do_not_count_as_distances() {
    check_block(
        &Block::new(17),
        |block, bits| {
            block.command(bits, b"abcde", 3, 5);
            block.command(bits, b"", 4, 8 + 102 * 1024 + 1);
            // Without its first four bytes, nothing is left of the word.
            block.command(bits, b"", 4, 14 + 34 * 1024 + 1);
            // One less than the last distance.
            block.short(bits, b"", 3, 4);
        },
        &ok(b"abcdeabc\xc2\xa0timetim"),
    );
}

#[test]
fn only_some_words_exist() {
    let error = invalid(FormatError::InvalidDictionaryWord);
    for (len, distance) in [(3, 1), (25, 1), (4, 121 * 1024 + 1), (24, 121 * 32 + 1)] {
        check_block(
            &Block::new(100),
            |block, bits| block.command(bits, b"", len, distance),
            &error,
        );
    }
}

#[test]
fn distances_reach_the_whole_window() {
    // A window of 10 bits, then 1100 bytes.
    let start = noise(1100);
    for (distance, reaches) in [(1008, true), (1009, false)] {
        let mut expected = start.clone();
        if reaches {
            copy(&mut expected, distance, 4);
        } else {
            expected.extend_from_slice(b"time");
        }
        check_behind(
            |bits| {
                bits.pattern("1000010").stored(&start);
            },
            &Block::new(4),
            |block, bits| block.command(bits, b"", 4, distance),
            &Ok(expected),
        );
    }
    // In front of the start of the stream there is nothing.
    for (distance, expected) in [(3, b"abcabca"), (4, b"abctime")] {
        check_block(
            &Block::new(7),
            |block, bits| block.command(bits, b"abc", 4, distance),
            &ok(expected),
        );
    }
}

#[test]
fn copies_reach_the_window_in_long_streams() {
    let start = noise(1008);
    let copies = [
        (1008, 5000),
        (1007, 2),
        (1, 3),
        (1008, 9999),
        (500, 501),
        (1000, 20_000),
    ];
    let mut expected = start.clone();
    for (distance, len) in copies {
        copy(&mut expected, distance, len);
    }
    check_behind(
        |bits| {
            bits.pattern("1000010").stored(&start);
        },
        &Block::new(expected.len() - start.len()),
        |block, bits| {
            for (distance, len) in copies {
                block.command(bits, b"", len, distance);
            }
        },
        &Ok(expected),
    );
}

#[test]
fn codes_have_up_to_15_bits() {
    let symbol = |i: usize| 16 * i + 3;
    let lengths: Vec<_> = (0..16).map(|i| (symbol(i), 15.min(i as u8 + 1))).collect();
    let literals: Vec<_> = (0..200).map(|i| symbol(i * 7 % 16) as u8).collect();
    // The tables have another form if there are many.
    for codes in [1, 5, 20] {
        let mut block = Block::new(literals.len());
        block.literals = vec![Code::new(256, &lengths); codes];
        if codes > 1 {
            let map: Vec<_> = (0..64).map(|i| i % codes).collect();
            block.maps[0] = Some(Map::plain(codes, &map));
        }
        check_block(
            &block,
            |block, bits| {
                block.lengths(bits, literals.len(), 2, false);
                block.literals(bits, &literals);
            },
            &ok(&literals),
        );
    }
}

#[test]
fn literal_contexts_follow_the_mode() {
    // The code for a context has two literals.
    let codes: Vec<_> = (0..128usize)
        .map(|i| Code::new(256, &[((i * 37 + 11) % 256, 1), ((i * 101 + 64) % 256, 1)]))
        .collect();
    let choices = noise(300);
    // One type; two with their own codes; two that share codes.
    for modes in [&[0][..], &[1], &[2], &[3], &[2, 3], &[1, 2], &[0, 2]] {
        let shared = modes == [0, 2];
        let mut block = Block::new(3 * choices.len());
        block.modes = modes.to_vec();
        let count = if shared { 64 } else { 64 * modes.len() };
        block.literals = codes[..count].to_vec();
        let map: Vec<_> = (0..64 * modes.len()).map(|i| i % count).collect();
        block.maps[0] = Some(Map::plain(count, &map));
        if modes.len() > 1 {
            block.types[LITERALS] = Some(Types {
                types: 2,
                first: 41,
            });
        }
        let body = |block: &Block, bits: &mut Bits, out: &mut Vec<u8>| {
            for i in 0..3 {
                block.lengths(bits, 100, 200, false);
                for (j, choice) in choices[100 * i..][..100].iter().enumerate() {
                    let n = 100 * i + j;
                    if modes.len() > 1 && n % 41 == 0 && n > 0 {
                        block.switch(bits, LITERALS, 1, 41);
                    }
                    let kind = n / 41 % modes.len();
                    let [lasts, seconds] = &context::LITERAL[usize::from(modes[kind])];
                    let (second, last) = (out[out.len() - 2], out[out.len() - 1]);
                    let context = lasts[usize::from(last)] | seconds[usize::from(second)];
                    let code = &block.literals[map[64 * kind + usize::from(context)]];
                    let used = code.0.iter().enumerate().filter(|(_, len)| **len > 0);
                    let literal = used.map(|(i, _)| i).nth(usize::from(choice & 1)).unwrap();
                    code.put(bits, literal);
                    out.push(literal as u8);
                }
                block.distance(bits, 77);
                copy(out, 77, 200);
            }
        };
        // The bytes in front of the meta-block count, too.
        let mut expected = noise(80);
        body(&block, &mut Bits::default(), &mut expected);
        check_behind(
            |bits| {
                *bits = Bits::stream();
                bits.stored(&expected[..80]).metadata(b"--");
            },
            &block,
            |block, bits| body(block, bits, &mut expected[..80].to_vec()),
            &Ok(expected.clone()),
        );
    }
}

#[test]
fn block_switches_choose_the_literals() {
    let mut block = Block::new(14);
    block.types[LITERALS] = Some(Types { types: 3, first: 2 });
    block.modes = vec![0; 3];
    let map: Vec<_> = (0..192).map(|i| i / 64).collect();
    block.maps[0] = Some(Map::plain(3, &map));
    block.literals = b"abc"
        .map(|byte| Code::new(256, &[(byte.into(), 1)]))
        .to_vec();
    // 0 is the type before the last one, 1 the next one, and the others are
    // those of the types from 0 on.
    let switches = [
        (0, 1),
        (0, 1),
        (1, 1),
        (1, 1),
        (1, 1),
        (4, 2),
        (3, 1),
        (3, 3),
        (0, 1),
    ];
    check_block(
        &block,
        |block, bits| {
            block.lengths(bits, 14, 2, false);
            for (symbol, count) in switches {
                block.switch(bits, LITERALS, symbol, count);
            }
        },
        &ok(b"aababcaccbbbbb"),
    );
}

#[test]
fn block_switches_choose_the_commands() {
    let mut block = Block::new(16);
    block.types[COMMANDS] = Some(Types { types: 2, first: 1 });
    // One and two literals, then two and three bytes to copy.
    let code = |insert, copy| Code::new(704, &[(command_symbol(insert, copy, false), 1)]);
    block.commands = vec![code(1, 0), code(2, 1)];
    check_block(
        &block,
        |block, bits| {
            block.literals(bits, b"a");
            block.distance(bits, 1);
            block.switch(bits, COMMANDS, 1, 2);
            block.literals(bits, b"bc");
            block.distance(bits, 2);
            block.literals(bits, b"de");
            block.distance(bits, 2);
            block.switch(bits, COMMANDS, 1, 1);
            block.literals(bits, b"f");
            block.distance(bits, 1);
        },
        &ok(b"aaabcbcbdededfff"),
    );
}

#[test]
fn block_switches_choose_the_distances() {
    let mut block = Block::new(27).with_distances(0, 4);
    block.types[DISTANCES] = Some(Types { types: 2, first: 1 });
    block.maps[1] = Some(Map::plain(2, &[0, 0, 0, 0, 1, 1, 1, 1]));
    // The codes for the distances 1 and 3.
    let alphabet = 16 + 4 + 48;
    block.distances = vec![
        Code::new(alphabet, &[(16, 1)]),
        Code::new(alphabet, &[(18, 1)]),
    ];
    check_block(
        &block,
        |block, bits| {
            block.lengths(bits, 3, 4, false);
            block.literals(bits, b"abc");
            // This one has no code for the distance.
            block.lengths(bits, 1, 3, true);
            block.literals(bits, b"d");
            block.lengths(bits, 3, 4, false);
            block.literals(bits, b"xyz");
            block.switch(bits, DISTANCES, 1, 2);
            block.lengths(bits, 2, 4, false);
            block.literals(bits, b"uv");
            block.lengths(bits, 1, 2, false);
            block.literals(bits, b"w");
            block.switch(bits, DISTANCES, 0, 1);
        },
        &ok(b"abcccccddddxyzxyzxuvxuvxwww"),
    );
}

#[test]
fn blocks_have_the_layout_of_the_example_in_section_2() {
    let mut expected = Vec::new();
    for (literals, len, distance) in [("abx", 2, 2), ("", 4, 4), ("xy", 3, 3), ("a", 5, 4)] {
        expected.extend_from_slice(literals.as_bytes());
        copy(&mut expected, distance, len);
    }
    let mut block = Block::new(expected.len()).with_distances(0, 4);
    block.types = [2, 2, 1].map(|first| Some(Types { types: 2, first }));
    block.modes = vec![0; 2];
    let map: Vec<_> = (0..128).map(|i| i / 64).collect();
    block.maps = [&map[..], &[0, 0, 0, 0, 1, 1, 1, 1]].map(|map| Some(Map::plain(2, map)));
    // Each type has two symbols of its own, with the codes 0 and 1.
    let code = |alphabet, a, b| Code::new(alphabet, &[(a, 1), (b, 1)]);
    let literals = [code(256, 97, 98), code(256, 120, 121)];
    let distances = [code(68, 16, 17), code(68, 18, 19)];
    let command = |insert, copy: u32| command_symbol(insert, copy_code(copy), false);
    let commands = [
        code(704, command(0, 4), command(3, 2)),
        code(704, command(1, 5), command(2, 3)),
    ];
    block.literals = literals.to_vec();
    block.commands = commands.to_vec();
    block.distances = distances.to_vec();
    check_block(
        &block,
        |block, bits| {
            commands[0].put(bits, command(3, 2));
            literals[0].put(bits, b'a'.into());
            literals[0].put(bits, b'b'.into());
            block.switch(bits, LITERALS, 2 + 1, 3);
            literals[1].put(bits, b'x'.into());
            distances[0].put(bits, 15 + 2);
            commands[0].put(bits, command(0, 4));
            block.switch(bits, DISTANCES, 2 + 1, 3);
            distances[1].put(bits, 15 + 4);
            block.switch(bits, COMMANDS, 2 + 1, 2);
            commands[1].put(bits, command(2, 3));
            literals[1].put(bits, b'x'.into());
            literals[1].put(bits, b'y'.into());
            distances[1].put(bits, 15 + 3);
            commands[1].put(bits, command(1, 5));
            block.switch(bits, LITERALS, 2, 1);
            literals[0].put(bits, b'a'.into());
            distances[1].put(bits, 15 + 4);
        },
        &Ok(expected),
    );
}

#[test]
fn the_copy_length_is_the_context_of_the_distance() {
    let mut block = Block::new(5 + 2 + 3 + 4 + 5 + 6).with_distances(0, 4);
    block.maps[1] = Some(Map::plain(4, &[0, 1, 2, 3]));
    let alphabet = 16 + 4 + 48;
    block.distances = (16..20).map(|i| Code::new(alphabet, &[(i, 1)])).collect();
    let mut expected = b"abcde".to_vec();
    for (len, distance) in [(2, 1), (3, 2), (4, 3), (5, 4), (6, 4)] {
        copy(&mut expected, distance, len);
    }
    check_block(
        &block,
        |block, bits| {
            block.lengths(bits, 5, 2, false);
            block.literals(bits, b"abcde");
            for len in 3..=6 {
                block.lengths(bits, 0, len, false);
            }
        },
        &Ok(expected),
    );
}

#[test]
fn a_single_block_type_ends_after_16_mib() {
    let mut blocks = Blocks::new(1);
    assert_eq!(blocks.left, 1 << 24);
    let mut reader = Reader::new(&[0; 8], Held::default());
    let error = Err(Stop::Invalid(FormatError::MissingBlockType));
    assert_eq!(blocks.switch(&mut reader, &[]), error);
}

#[test]
fn raw_prefix_continues_into_history_and_shifts_static_words() {
    use crate::dictionary::Dictionary;
    let dict = Dictionary::new(b"0123XY").unwrap();
    for last in [true, false] {
        let mut bits = Bits::stream();
        let mut block = Block::new(17);
        block.last = last;
        block.header(&mut bits);
        block.command(&mut bits, b"abc", 10, 5);
        block.command(&mut bits, b"", 4, 13 + dict.bytes().len() + 1);
        if !last {
            bits.metadata(&[0; 100]).end();
        }
        let mut stream = Vec::new();
        dict.write_header(crate::Format::Dcb, &mut stream);
        stream.extend_from_slice(&bits.bytes);
        let expected = b"abcXYabcXYabctime";
        assert_eq!(
            crate::dcb::decompress(&stream, dict.bytes()).unwrap(),
            expected
        );
        for size in [1, 2, 4, 13, 32] {
            let mut decoder = crate::dcb::Decoder::new(dict.clone(), Default::default()).unwrap();
            let mut output = Vec::new();
            let mut at = 0;
            loop {
                let mut buf = vec![0; size];
                let p = decoder.decompress(&stream[at..], &mut buf).unwrap();
                at += p.consumed;
                output.extend_from_slice(&buf[..p.produced]);
                if p.status == Status::Done {
                    break;
                }
                assert_eq!(p.status, Status::NeedsOutput);
            }
            assert_eq!(output, expected);
        }
    }
}
