//! Tests of the writer against a simple decoder.

mod decoder;
mod parser;

use self::decoder::{Kind, decode};
use self::parser::parse;
use super::*;
use crate::brotli::encode::command::SHORT_CODES;
use crate::brotli::window_size;

const WINDOW_BITS: u32 = 24;

fn level(level: u8) -> Level {
    Level::new(level).unwrap()
}

/// Pseudo-random numbers.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() >> 16) as usize % n
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| (self.next() >> 32) as u8).collect()
    }
}

/// Words in an order that repeats some of it, a part with numbers and a
/// part of binary records.
fn mixed(len: usize) -> Vec<u8> {
    let words = [
        "the ",
        "of ",
        "and ",
        "compression ",
        "block ",
        "Prefix ",
        "code, ",
        "tree. ",
        "context ",
        "symbol\n",
        "\u{e4}hnlich ",
        "length ",
        "a ",
        "literal ",
        "distance: ",
        "copy ",
    ];
    let mut random = Random(0x1234_5678_9abc_def1);
    let mut data = Vec::new();
    while data.len() < len / 2 {
        let word = random.below(words.len()).min(random.below(words.len()));
        data.extend_from_slice(words[word].as_bytes());
        if random.below(20) == 0 {
            data.extend_from_slice(random.next().to_string().as_bytes());
        }
    }
    let mut counter = 0u32;
    while data.len() < len {
        counter += random.below(9) as u32;
        data.extend_from_slice(&counter.to_le_bytes());
        data.push(random.below(4) as u8 * 60);
        data.extend_from_slice(&[0, 0, 255]);
    }
    data.truncate(len);
    data
}

/// Writes `data` as one meta-block and checks that it comes back.
fn check(data: &[u8], commands: &[Command], level: Level) -> Vec<u8> {
    let mut out = Vec::new();
    let mut writer = Writer::new();
    writer.stream_header(WINDOW_BITS, &mut out);
    writer.meta_block(data, 0..data.len(), commands, level, true, &mut out);
    let decoded = decode(&out);
    assert_eq!(decoded.window_bits, WINDOW_BITS);
    assert!(decoded.data == data, "{level:?}");
    let block = &decoded.blocks[0];
    assert!(level.get() >= 5 || block.context_free);
    if block.kind == Kind::Compressed {
        assert_eq!(block.commands, commands);
    }
    assert!(out.len() <= data.len() + 7);
    out
}

fn check_levels(data: &[u8], commands: &[Command]) {
    for n in 0..=11 {
        check(data, commands, level(n));
    }
}

#[test]
fn data_comes_back_at_every_level() {
    for len in [1, 2, 3, 5, 17, 100, 1000, 40_000] {
        let data = mixed(len);
        check_levels(&data, &parse(&data, 0));
    }
}

#[test]
fn few_and_many_different_literals_come_back() {
    let all: Vec<u8> = (0..=255).cycle().take(4096).collect();
    let one = Command {
        insert: 4096,
        ..Command::default()
    };
    check_levels(&all, &[one]);
    for symbols in 1..8u8 {
        let mut random = Random(77);
        let data: Vec<u8> = (0..4096)
            .map(|_| random.below(symbols.into()) as u8 * 31)
            .collect();
        check_levels(&data, &[one]);
        check_levels(&data, &parse(&data, 0));
    }
}

#[test]
fn random_data_is_written_as_it_is() {
    let data = Random(99).bytes(70_000);
    let commands = [Command {
        insert: 70_000,
        ..Command::default()
    }];
    for level in [0, 5, 11].map(level) {
        let out = check(&data, &commands, level);
        assert!(out.len() <= data.len() + 7, "{}", out.len());
        let mut out = Vec::new();
        Writer::new().meta_block(&data, 0..70_000, &commands, level, false, &mut out);
        assert!(out.len() <= data.len() + 4);
    }
}

#[test]
fn window_bits_come_back() {
    for bits in 10..=24 {
        let mut out = Vec::new();
        let mut writer = Writer::new();
        writer.stream_header(bits, &mut out);
        writer.finish(&mut out);
        let decoded = decode(&out);
        assert_eq!(decoded.window_bits, bits);
        assert!(decoded.data.is_empty());
    }
}

#[test]
fn metadata_is_skipped_and_ends_at_a_byte() {
    for len in [0, 1, 2, 255, 256, 257, 65_536, 65_537] {
        let payload = vec![0xff; len];
        let mut out = Vec::new();
        let mut writer = Writer::new();
        writer.stream_header(16, &mut out);
        writer.metadata(&payload, &mut out);
        assert!(out.ends_with(&payload));
        let single = Command {
            insert: 3,
            ..Command::default()
        };
        writer.meta_block(b"abc", 0..3, &[single], level(3), false, &mut out);
        writer.finish(&mut out);
        let decoded = decode(&out);
        assert_eq!(decoded.data, b"abc");
        assert_eq!(decoded.blocks[0].kind, Kind::Metadata);
    }
}

#[test]
fn a_writer_leaves_nothing_behind() {
    let (long, short) = (mixed(30_000), mixed(300));
    let (long_commands, short_commands) = (parse(&long, 0), parse(&short, 0));
    for level in (0..=11).map(level) {
        let (mut used, mut new) = (Writer::new(), Writer::new());
        used.meta_block(
            &long,
            0..long.len(),
            &long_commands,
            level,
            true,
            &mut Vec::new(),
        );
        let (mut a, mut b) = (Vec::new(), Vec::new());
        used.meta_block(&short, 0..short.len(), &short_commands, level, true, &mut a);
        new.meta_block(&short, 0..short.len(), &short_commands, level, true, &mut b);
        assert_eq!(a, b);
    }
}

#[test]
fn every_command_symbol_and_long_distances_come_back() {
    let zeros = vec![0; 1 << 24];
    let mut commands = vec![Command {
        insert: 1,
        copy: 2,
        output: 2,
        distance: SHORT_CODES,
    }];
    let mut len = 3;
    // The lengths at the start of every code.
    for lengths in &LENGTHS {
        let (insert, copy) = (lengths.insert, lengths.copy);
        let reach = (len + insert).min(window_size(WINDOW_BITS) as u32);
        let distance = match commands.len() % 3 {
            0 => 0,
            1 => reach + SHORT_CODES - 1,
            _ => 5,
        };
        len += insert + copy;
        commands.push(Command {
            insert,
            copy,
            output: copy,
            distance,
        });
    }
    // A very long copy and a long insert make up the rest.
    let insert = 30_000;
    let copy = zeros.len() as u32 - len - insert;
    commands.push(Command {
        insert: 0,
        copy,
        output: copy,
        distance: 0,
    });
    commands.push(Command {
        insert,
        ..Command::default()
    });
    for level in [1, 5].map(level) {
        check(&zeros, &commands, level);
    }
}

#[test]
fn meta_blocks_follow_each_other() {
    let data = mixed(60_000);
    let mut out = Vec::new();
    let mut writer = Writer::new();
    writer.stream_header(WINDOW_BITS, &mut out);
    let mut random = Random(5);
    let mut at = 0;
    let mut kinds = Vec::new();
    while at < data.len() {
        let end = data.len().min(at + 1 + random.below(9000));
        let level = level(random.below(12) as u8);
        // The distances of the last meta-block are not known here.
        let commands = parse(&data[..end], at);
        writer.meta_block(&data, at..end, &commands, level, false, &mut out);
        if random.below(4) == 0 {
            writer.metadata(&data[..random.below(3)], &mut out);
        }
        kinds.push(commands);
        at = end;
    }
    writer.finish(&mut out);
    let decoded = decode(&out);
    assert!(decoded.data == data);
    let written = decoded.blocks.iter().filter(|b| !b.range.is_empty());
    for (block, commands) in written.zip(&kinds) {
        assert!(block.kind == Kind::Raw || block.commands == *commands);
    }
}

#[test]
fn blocks_and_contexts_are_used_where_they_help() {
    let data = mixed(60_000);
    let commands = parse(&data, 0);
    let mut sizes = Vec::new();
    for n in [3, 4, 5, 9, 11] {
        let out = check(&data, &commands, level(n));
        let block = &decode(&out).blocks[0];
        assert_eq!(block.types[0] > 1, n >= 4, "level {n}");
        assert_eq!(block.trees[0] > block.types[0], n >= 5, "level {n}");
        sizes.push(out.len());
    }
    assert!(sizes.is_sorted_by(|a, b| a >= b), "{sizes:?}");
}

#[test]
fn blocks_never_make_a_meta_block_larger() {
    for seed in 500..900_u64 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let (symbols, shifted) = (2 + random.below(10), 1 + random.below(6));
        // The literals of the second half are a little different.
        let data: Vec<u8> = (0..1024)
            .map(|i| {
                let literal = random.below(symbols).min(random.below(symbols));
                let shift = i >= 512 && random.below(8) < shifted;
                (literal + usize::from(shift)) as u8 % 16
            })
            .collect();
        let command = [Command {
            insert: 1024,
            ..Command::default()
        }];
        // Level 3 has the same prefix codes, but no blocks.
        let [plain, blocks] = [3, 4].map(|number| {
            let mut out = Vec::new();
            let mut writer = Writer::new();
            writer.meta_block(&data, 0..1024, &command, level(number), false, &mut out);
            8 * out.len() as u64 + u64::from(writer.bits.bit_offset())
        });
        assert!(blocks <= plain, "{seed}: {blocks} {plain}");
    }
}

#[test]
fn as_many_types_as_possible_come_back() {
    // Each part has two literals that no other part has together.
    const PART: usize = 1024;
    let mut random = Random(3);
    let mut data = Vec::new();
    for part in 0..300usize {
        let pair = [part as u8, (part * 7 + part / 256 + 1) as u8];
        data.extend((0..PART).map(|_| pair[random.below(2)]));
    }
    let command = Command {
        insert: data.len() as u32,
        ..Command::default()
    };
    let out = check(&data, &[command], level(5));
    assert_eq!(decode(&out).blocks[0].types[0], 256);
}

#[test]
fn words_of_the_dictionary_come_back() {
    // The first word with four letters, alone and with a space behind it.
    // The distance goes on behind the bytes written so far.
    let word = |output, before: u32, transform: u32| Command {
        insert: 0,
        copy: 4,
        output,
        distance: before + (transform << 10) + SHORT_CODES,
    };
    let commands = [word(4, 0, 0), word(5, 4, 1), word(4, 9, 0)];
    check_levels(b"timetime time", &commands);
}

#[test]
fn the_longest_distances_come_back() {
    let window = window_size(WINDOW_BITS);
    let mut data = vec![0; window + 300];
    data[..100].copy_from_slice(&mixed(100));
    data.copy_within(..100, window);
    let copy = |insert, copy, distance: usize| Command {
        insert,
        copy,
        output: copy,
        distance: distance as u32 + SHORT_CODES - 1,
    };
    let start = window - 1;
    let first = [copy(101, start as u32 - 101, 1)];
    let second = [copy(1, 100, window), copy(0, 200, window - 1)];
    let mut out = Vec::new();
    let mut writer = Writer::new();
    writer.stream_header(WINDOW_BITS, &mut out);
    let level = level(5);
    writer.meta_block(&data, 0..start, &first, level, false, &mut out);
    writer.meta_block(&data, start..data.len(), &second, level, true, &mut out);
    let decoded = decode(&out);
    assert!(decoded.data == data);
    assert_eq!(decoded.blocks[1].commands, second);
}

#[test]
fn as_many_prefix_codes_as_possible_come_back() {
    // In each part, the distances of each context are others, and the first
    // context does not occur in the first part.
    let mut random = Random(9);
    let mut data = random.bytes(70_000);
    let start = data.len();
    let mut commands = Vec::new();
    for part in 0..90 {
        let distances: [[usize; 3]; 4] = core::array::from_fn(|_| {
            core::array::from_fn(|_| 1 << random.below(16) | 1 << random.below(12))
        });
        let inserts: [usize; 3] = core::array::from_fn(|_| random.below(6));
        for _ in 0..600 {
            let insert = inserts[random.below(3)];
            data.extend((0..insert).map(|_| random.next() as u8 & 63));
            let context = random.below(4).max(usize::from(part == 0));
            let distance = distances[context][random.below(3)];
            let copy = context + 2;
            for _ in 0..copy {
                data.push(data[data.len() - distance]);
            }
            commands.push(Command {
                insert: insert as u32,
                copy: copy as u32,
                output: copy as u32,
                distance: distance as u32 + SHORT_CODES - 1,
            });
        }
    }
    let literals = [Command {
        insert: start as u32,
        ..Command::default()
    }];
    for level in [4, 9].map(level) {
        let mut out = Vec::new();
        let mut writer = Writer::new();
        writer.stream_header(WINDOW_BITS, &mut out);
        writer.meta_block(&data, 0..start, &literals, level, false, &mut out);
        writer.meta_block(&data, start..data.len(), &commands, level, true, &mut out);
        let decoded = decode(&out);
        assert!(decoded.data == data);
        assert_eq!(decoded.blocks[1].trees[1], 256);
    }
}
