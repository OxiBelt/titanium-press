//! Tests of the writer against a simple decoder.

mod decoder;
mod parser;

use self::decoder::{Kind, decode};
use self::parser::parse;
use super::*;
use crate::brotli::encode::command::SHORT_CODES;
use crate::brotli::window_size;

const WINDOW_BITS: u32 = 24;

fn options(level: u8, contexts: bool) -> Options {
    Options {
        level: Level::new(level).unwrap(),
        contexts,
    }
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
fn check(data: &[u8], commands: &[Command], options: &Options) -> Vec<u8> {
    let mut out = Vec::new();
    let mut writer = Writer::new();
    writer.stream_header(WINDOW_BITS, &mut out);
    writer.meta_block(data, 0..data.len(), commands, options, true, &mut out);
    let decoded = decode(&out);
    assert_eq!(decoded.window_bits, WINDOW_BITS);
    assert!(decoded.data == data, "{options:?}");
    let block = &decoded.blocks[0];
    assert!(options.contexts || block.context_free);
    if block.kind == Kind::Compressed {
        assert_eq!(block.commands, commands);
    }
    assert!(out.len() <= data.len() + 7);
    out
}

fn check_levels(data: &[u8], commands: &[Command]) {
    for level in 0..=11 {
        for contexts in [false, true] {
            check(data, commands, &options(level, contexts));
        }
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
    for level in [0, 5, 11] {
        let out = check(&data, &commands, &options(level, true));
        assert!(out.len() <= data.len() + 7, "{}", out.len());
        let mut out = Vec::new();
        Writer::new().meta_block(
            &data,
            0..70_000,
            &commands,
            &options(level, true),
            false,
            &mut out,
        );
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
        writer.meta_block(b"abc", 0..3, &[single], &options(3, false), false, &mut out);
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
    for level in 0..=11 {
        let options = options(level, true);
        let (mut used, mut new) = (Writer::new(), Writer::new());
        used.meta_block(
            &long,
            0..long.len(),
            &long_commands,
            &options,
            true,
            &mut Vec::new(),
        );
        let (mut a, mut b) = (Vec::new(), Vec::new());
        used.meta_block(
            &short,
            0..short.len(),
            &short_commands,
            &options,
            true,
            &mut a,
        );
        new.meta_block(
            &short,
            0..short.len(),
            &short_commands,
            &options,
            true,
            &mut b,
        );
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
    for level in [1, 5] {
        check(&zeros, &commands, &options(level, true));
    }
}
