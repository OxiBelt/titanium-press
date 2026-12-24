//! xz decoder tests: streams of the `xz` program, every kind of LZMA
//! symbol, the rules of chunks, filters, limits and split invariance.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use common::xz::random::{Rng, random_chunks};
use common::xz::writer::{
    Block, Chunks, Literal, Match, Repeat, Reset, START, Short, Symbol, one, stream,
};
use common::xz::{check_with, decodes, fails, opts};
use common::{drive, text};
use titanium_press::deflate::DecodeError;
use titanium_press::xz::{Check, DecodeOptions, Decoder, FormatError, decompress};

const HELLO_TEXT: &[u8] = b"hello hello hello";

fn hex(digits: &str) -> Vec<u8> {
    let digits: Vec<u8> = digits.bytes().filter(u8::is_ascii_hexdigit).collect();
    let digit = |d: u8| char::from(d).to_digit(16).unwrap() as u8;
    let pairs = digits.chunks(2);
    pairs.map(|d| digit(d[0]) << 4 | digit(d[1])).collect()
}

/// Machine code that calls the same function sixteen times, for the filter
/// with this ID.
fn calls(filter: u8) -> Vec<u8> {
    const TARGET: u32 = 0x12340;
    let mut out = Vec::new();
    for _ in 0..16 {
        let distance = TARGET - out.len() as u32;
        match filter {
            0x04 => {
                out.push(0xe8);
                out.extend((distance - 5).to_le_bytes());
                out.extend([0x90; 3]);
            }
            0x05 => {
                out.extend((0x4800_0001 | distance).to_be_bytes());
                out.extend(0x6000_0000u32.to_be_bytes());
            }
            0x06 => {
                let call = 5 << 37 | u128::from(distance >> 4) << 13;
                out.extend((0x10 | call << 87).to_le_bytes());
            }
            0x07 => {
                out.extend((0xeb00_0000 | (distance - 8) >> 2).to_le_bytes());
                out.extend(0xe1a0_0000u32.to_le_bytes());
            }
            0x08 => {
                let [high, low] = [(distance - 4) >> 12, (distance - 4) >> 1 & 0x7ff];
                out.extend((0xf000 | high as u16).to_le_bytes());
                out.extend((0xf800 | low as u16).to_le_bytes());
                out.extend(0x46c0u16.to_le_bytes());
            }
            0x09 => {
                out.extend((0x4000_0000 | distance >> 2).to_be_bytes());
                out.extend(0x0100_0000u32.to_be_bytes());
            }
            0x0a => {
                out.extend((0x9400_0000 | distance >> 2).to_le_bytes());
                out.extend(0xd503_201fu32.to_le_bytes());
            }
            _ => {
                // auipc and jalr, then jal.
                let high = (distance + 0x800) & 0xffff_f000;
                out.extend((0x97 | high).to_le_bytes());
                out.extend((0x80e7 | distance << 20).to_le_bytes());
                let near = TARGET / 16 - (TARGET - distance) - 8;
                let bits = near >> 12 << 12 | (near >> 11 & 1) << 20 | (near >> 1 & 0x3ff) << 21;
                out.extend((0xef | bits).to_le_bytes());
            }
        }
    }
    out
}

/// Streams of `xz` 5.4.5 for "hello hello hello" with each `--check`, and
/// for no input.
#[test]
fn streams_of_xz_decode() {
    let hello = [
        "fd377a585a000000ff12d9410200210116000000742fe5a3e00010000b5d00341949ee8d
         e94f7e15e000000000011f11479b6c8706729e7a010000000000595a",
        "fd377a585a0000016922de360200210116000000742fe5a3e00010000b5d00341949ee8d
         e94f7e15e00000008088f9e500012311b8e29ff49042990d010000000001595a",
        "fd377a585a000004e6d6b4460200210116000000742fe5a3e00010000b5d00341949ee8d
         e94f7e15e00000004b88e6da4480077600012711bc27f3901fb6f37d010000000004595a",
        "fd377a585a00000ae1fb0ca10200210116000000742fe5a3e00010000b5d00341949ee8d
         e94f7e15e0000000d4e10166a657fc3f93818e86c62b43bf5e8919edd4130d219009a010
         8b130cd900013f11e5bfe812189b4b9a01000000000a595a",
    ];
    for stream in hello {
        decodes(&hex(stream), HELLO_TEXT);
    }
    decodes(
        &hex("fd377a585a000004e6d6b446000000001cdf44211fb6f37d010000000004595a"),
        b"",
    );
}

/// Streams of `xz` 5.4.5 for [`calls`], with options like `--x86
/// --lzma2=dict=4KiB`. The one for RISC-V is from liblzma 5.8.5: that
/// filter is newer.
#[test]
fn branch_filters_of_xz_decode() {
    let streams = [
        "fd377a585a000004e6d6b4460201040021010000da33ad03e0007f000e5d007410006010
         02531631acfc0c00000000004da046e4dc19882500012a80010000007a25386cb1c467fb
         020000000004595a",
        "fd377a585a000004e6d6b44602010500210100007fe0f1c8e0007f000e5d0024004062fa
         34731c5f97bbb4000000000037de838df7fe25b500012a80010000007a25386cb1c467fb
         020000000004595a",
        "fd377a585a000004e6d6b4460201060021010000d192654ee000ff000e5d000800356291
         097c3eb0429a5f0000000000669473ef7e92ae7700012a8002000000948a8d7eb1c467fb
         020000000004595a",
        "fd377a585a000004e6d6b446020107002101000074413985e0007f000e5d006811fc0ea5
         da99934fecb17f00000000002e5d3981c54f3f9f00012a80010000007a25386cb1c467fb
         020000000004595a",
        "fd377a585a000004e6d6b4460201080021010000a1f36f74e0005f000d5d00093c2f6f19
         8023000b348e000000000000f4a1d312c749d0cb00012960984b72291fb6f37d01000000
         0004595a",
        "fd377a585a000004e6d6b4460201090021010000042033bfe0007f000e5d0020000536ec
         aac4f120f0e94c00000000005a1f77a66efe243200012a80010000007a25386cb1c467fb
         020000000004595a",
        "fd377a585a000004e6d6b44602010a0021010000aa52a739e0007f000f5d006811fc0900
         affda70d56eb96ae00000000b001f57f1bafe05a00012b8001000000dff664a7b1c467fb
         020000000004595a",
        "fd377a585a000004e6d6b44602010b00210100000f81fbf2e000bf00175d000b9d3eb017
         7808540de42708741a73c332af495708000000005c9ebd1edea77b9a000133c001000000
         602e1210b1c467fb020000000004595a",
    ];
    for (filter, stream) in (0x04..).zip(streams) {
        decodes(&hex(stream), &calls(filter));
    }
}

/// `xz --delta=dist=4 --lzma2=dict=4KiB`, and `xz --delta=dist=8
/// --x86=start=4096 --delta=dist=1 --lzma2=dict=4KiB`.
#[test]
fn delta_filters_of_xz_decode() {
    let ramp: Vec<u8> = (0..96).map(|i| (i * i / 7 + i % 4 * 50) as u8).collect();
    let stream = hex(
        "fd377a585a000004e6d6b4460201030103210100c63aa50801005f003264970203050607
         08090a0b0d0e0f1011121315161718191a1b1d1e1f2021222325262728292a2b2d2e2f30
         31323335363738393a3b3d3e3f4041424345464748494a4b4d4e4f505152535556575859
         5a5b5d5e5f6061626365666768696a000c53570cd046514c000178608d27d28a1fb6f37d
         010000000004595a",
    );
    decodes(&stream, &ramp);
    let stream = hex(
        "fd377a585a000004e6d6b446050303010704040010000003010021010000000093e7af8c
         e0007f00195d0074161a6d00f850e8bfb6f01efa036cb4eaacc0fa694e68500000000000
         4da046e4dc1988250001418001000000e3da0b0eb1c467fb020000000004595a",
    );
    decodes(&stream, &calls(0x04));
}

#[test]
fn text_files_of_xz_decode() {
    let text = text(20_000, 7);
    decodes(include_bytes!("data/xz/text-default.xz"), &text);
    decodes(include_bytes!("data/xz/text-positions.xz"), &text);
    decodes(include_bytes!("data/xz/text-contexts.xz"), &text);
    decodes(include_bytes!("data/xz/text-blocks.xz"), &text);
}

#[test]
fn every_kind_of_symbol_decodes() {
    let mut rng = Rng(1);
    for (dictionary, size) in [(0, 4096), (1, 6144), (8, 1 << 16), (18, 2 << 20)] {
        for count in [1, 3, 40] {
            let chunks = random_chunks(&mut rng, size, count, 20_000);
            let mut block = Block::new(&chunks);
            block.dictionary = dictionary;
            block.sizes = count == 3;
            let stream = stream(Check::Crc64, &[block]);
            decodes(&stream.bytes, &chunks.output);
        }
    }
}

#[test]
fn chunks_continue_the_state() {
    let mut chunks = Chunks::new();
    chunks.lzma(START, &[Literal(b'a'), Literal(b'b'), Match(2, 5)]);
    // The state, the distances and the models go on, also over a stored
    // chunk. The literal is decoded with the byte at the last distance.
    chunks.lzma(Reset::Nothing, &[Literal(b'x'), Repeat(0, 3), Match(1, 2)]);
    chunks.stored(false, b"stored");
    chunks.lzma(Reset::Nothing, &[Literal(b'y'), Repeat(1, 4), Short]);
    chunks.lzma(Reset::State, &[Literal(b'z'), Match(20, 9)]);
    chunks.lzma(Reset::Properties(0, 3, 1), &[Match(3, 9), Literal(b'!')]);
    decodes(&one(&chunks).bytes, &chunks.output);
    // The largest chunk.
    let mut chunks = Chunks::new();
    let run = [Literal(7)]
        .into_iter()
        .chain([Match(1, 273)].repeat(7681))
        .chain([Match(1, 238)])
        .collect::<Vec<_>>();
    chunks.lzma(START, &run);
    assert_eq!(chunks.output.len(), 1 << 21);
    decodes(&one(&chunks).bytes, &chunks.output);
}

#[test]
fn matches_reach_to_the_start_of_the_dictionary() {
    let far = FormatError::DistanceTooFarBack;
    let block = |symbols: &[Symbol]| {
        let mut chunks = Chunks::new();
        chunks.lzma(START, symbols);
        chunks
    };
    for symbols in [
        &[Match(1, 2)][..],
        &[Short],
        &[Repeat(0, 2)],
        &[Repeat(3, 2)],
        &[Literal(1), Match(2, 2)],
        &[Literal(1), Literal(2), Match(3, 2)],
        // The end marker of LZMA, which LZMA2 does not have.
        &[Literal(1), Match(0, 2)],
    ] {
        fails(&one(&block(symbols)).bytes, far.clone());
    }
    for symbols in [
        &[Literal(1), Match(1, 2)][..],
        &[Literal(1), Short],
        &[Literal(1), Repeat(3, 2)],
        &[Literal(1), Literal(2), Match(2, 200)],
    ] {
        let chunks = block(symbols);
        decodes(&one(&chunks).bytes, &chunks.output);
    }
    // The dictionary starts anew after a reset.
    for (distance, valid) in [(1, true), (2, true), (3, false)] {
        for stored in [false, true] {
            let mut chunks = block(&[Literal(1), Literal(2)]);
            if stored {
                chunks.stored(true, &[3, 4]);
                chunks.lzma(Reset::Properties(3, 0, 2), &[Match(distance, 9)]);
            } else {
                let symbols = [Literal(3), Literal(4), Match(distance, 9)];
                chunks.lzma(START, &symbols);
            }
            match valid {
                true => decodes(&one(&chunks).bytes, &chunks.output),
                false => fails(&one(&chunks).bytes, far.clone()),
            }
        }
    }
}

#[test]
fn matches_reach_as_far_as_the_dictionary_size() {
    let mut rng = Rng(5);
    for (dictionary, size) in [(0, 4096), (8, 1 << 16), (9, 3 << 15)] {
        for before in [size - 1, size, size + 1, 3 * size + 77, 9 * size + 4095] {
            let noise: Vec<u8> = (0..before).map(|_| rng.below(256) as u8).collect();
            let mut chunks = Chunks::new();
            for (i, part) in noise.chunks(1 << 16).enumerate() {
                chunks.stored(i == 0, part);
            }
            let farthest = size.min(before) as u32;
            for (distance, valid) in [(farthest, true), (farthest + 1, false)] {
                let mut chunks = chunks.clone();
                let symbols = [Match(distance, 273), Literal(1), Repeat(0, 100)];
                chunks.lzma(Reset::Properties(3, 0, 2), &symbols);
                let mut block = Block::new(&chunks);
                block.dictionary = dictionary;
                let stream = stream(Check::Crc32, &[block]);
                match valid {
                    true => decodes(&stream.bytes, &chunks.output),
                    false => fails(&stream.bytes, FormatError::DistanceTooFarBack),
                }
            }
        }
    }
}

#[test]
fn chunks_end_where_their_data_ends() {
    let symbols = [Literal(b'a'), Literal(b'b'), Match(1, 40), Literal(b'c')];
    let mut packer = Chunks::new();
    let packed = packer.pack(START, &symbols);
    let size = packer.output.len();
    let chunk = |size: usize, packed: &[u8]| {
        let mut chunks = Chunks::new();
        chunks.lzma_data(START, size, packed);
        chunks.output.clone_from(&packer.output);
        one(&chunks).bytes
    };
    decodes(&chunk(size, &packed), &packer.output);
    let longer = [&packed[..], &[0]].concat();
    let mut marked = packed.clone();
    marked[0] = 1;
    for bytes in [
        chunk(size, &longer),
        chunk(size, &packed[..packed.len() - 1]),
        chunk(size, &marked),
        chunk(size, &packed[..4]),
        // The literal is missing, a match does not end with the chunk, and
        // more symbols than there are.
        chunk(size - 1, &packed),
        chunk(size - 2, &packed),
        chunk(size + 500, &packed),
    ] {
        fails(&bytes, FormatError::InvalidData);
    }
}

#[test]
fn chunks_reset_what_they_need() {
    let packed = Chunks::new().pack(START, &[Literal(1)]);
    let lzma = |reset| {
        move |chunks: &mut Chunks, packed: &[u8]| {
            chunks.lzma_data(reset, 1, packed);
        }
    };
    let nothing = lzma(Reset::Nothing);
    let state = lzma(Reset::State);
    let properties = lzma(Reset::Properties(3, 0, 2));
    let mut chunks = Chunks::new();
    chunks.stored(false, b"a");
    fails(&one(&chunks).bytes, FormatError::InvalidChunk);
    for first in [None, Some(true)] {
        for (chunk, valid) in [
            (&nothing as &dyn Fn(&mut Chunks, &[u8]), false),
            (&state, false),
            (&properties, first.is_some()),
        ] {
            let mut chunks = Chunks::new();
            if let Some(reset) = first {
                chunks.stored(reset, b"a");
            }
            chunk(&mut chunks, &packed);
            chunks.output.push(1);
            match valid {
                true => decodes(&one(&chunks).bytes, &chunks.output),
                false => fails(&one(&chunks).bytes, FormatError::InvalidChunk),
            }
        }
    }
    // Reserved control bytes.
    for control in [0x03, 0x04, 0x40, 0x7f] {
        let mut chunks = Chunks::of(b"abc");
        chunks.data.extend([control, 0, 0, 0]);
        fails(&one(&chunks).bytes, FormatError::InvalidChunk);
    }
    // The largest properties byte is 224, and lc + lp is at most 4.
    for (properties, valid) in [((8, 4, 4), false), ((4, 1, 0), false), ((0, 4, 4), true)] {
        let (lc, lp, pb) = properties;
        let packed = Chunks::new().pack(START, &[Literal(0)]);
        let mut chunks = Chunks::new();
        chunks.lzma_data(Reset::Dictionary(lc, lp, pb), 1, &packed);
        chunks.output.push(0);
        match valid {
            true => decodes(&one(&chunks).bytes, &chunks.output),
            false => fails(&one(&chunks).bytes, FormatError::InvalidChunk),
        }
    }
    let mut chunks = Chunks::new();
    chunks.lzma(START, &[Literal(0)]);
    let stream = one(&chunks);
    let at = stream.blocks[0] + 12 + 5;
    assert_eq!(stream.bytes[at], 93);
    fails(&stream.with(at, &[225]), FormatError::InvalidChunk);
}

#[test]
fn the_output_limit_is_exact() {
    let mut rng = Rng(9);
    let mut filtered = Block::new(&random_chunks(&mut rng, 4096, 5, 3000));
    filtered.filters = vec![(0x03, vec![0]), (0x04, vec![])];
    let chunks = random_chunks(&mut rng, 4096, 12, 3000);
    let blocks = [
        Block::new(&chunks),
        Block::stored(b""),
        filtered,
        Block::stored(b"more"),
    ];
    let bytes = stream(Check::None, &blocks).bytes;
    let data = decompress(&bytes, &opts()).unwrap();
    let limit = |max| DecodeOptions {
        max_output: Some(max as u64),
        ..opts()
    };
    check_with(&bytes, limit(data.len()), &Ok(data.clone()));
    check_with(&bytes, limit(data.len() + 1), &Ok(data.clone()));
    let first = chunks.output.len();
    for max in [
        0,
        1,
        2,
        100,
        5000,
        first - 1,
        first,
        data.len() - 5,
        data.len() - 1,
    ] {
        check_with(&bytes, limit(max), &Err(DecodeError::OutputLimit));
    }
    for max in 0..300 {
        let got = decompress(&bytes, &limit(max));
        assert_eq!(got, Err(DecodeError::OutputLimit));
        let got = drive(&mut Decoder::with_options(limit(max)), &bytes, &[99], &[17]);
        assert_eq!(got, Err(DecodeError::OutputLimit));
    }
    // The limit is over all streams.
    let two = [&bytes[..], &bytes].concat();
    let error = Err(DecodeError::OutputLimit);
    check_with(&two, limit(2 * data.len() - 1), &error);
    // It comes before errors in the data after it, and not before those in
    // the data ahead of it.
    let mut chunks = Chunks::new();
    chunks.stored(true, b"abcd");
    chunks.lzma(Reset::Properties(3, 0, 2), &[Literal(1), Match(9, 2)]);
    let bytes = one(&chunks).bytes;
    check_with(&bytes, limit(4), &error);
    check_with(&bytes, limit(5), &error);
    let far = Err(FormatError::DistanceTooFarBack.into());
    check_with(&bytes, limit(6), &far);
    let empty = stream(Check::Crc32, &[Block::stored(b"")]).bytes;
    check_with(&empty, limit(0), &Ok(Vec::new()));
}

#[test]
fn filters_do_not_depend_on_the_split() {
    let mut rng = Rng(3);
    let mut chunks = Chunks::new();
    let opcodes = [
        0xe8, 0xe9, 0, 0xff, 0x48, 1, 0xeb, 0xf0, 0xf8, 0x40, 0x7f, 0x94, 0x90, 0x17, 0x31, 0xef,
    ];
    for part in 0..5 {
        let code: Vec<u8> = (0..1 + 5000 * part)
            .map(|_| match rng.below(4) {
                0 => rng.below(256) as u8,
                _ => opcodes[rng.below(opcodes.len())],
            })
            .collect();
        chunks.stored(part == 0, &code);
    }
    let mut block = Block::new(&chunks);
    for filter in 0x04..=0x0b {
        for start in [&[][..], &[0x30, 0xff, 0xff, 0xff]] {
            for others in [
                &[][..],
                &[(0x03, vec![3])],
                &[(0x03, vec![255]), (0x04, vec![])],
            ] {
                block.filters = others.to_vec();
                block.filters.push((filter, start.to_vec()));
                let bytes = stream(Check::None, &[block.clone()]).bytes;
                let data = decompress(&bytes, &opts()).unwrap();
                assert_eq!(data.len(), chunks.output.len());
                assert!(data != chunks.output, "{filter} changed nothing");
                decodes(&bytes, &data);
            }
        }
    }
}

#[test]
fn errors_stay_and_reset_clears_them() {
    let mut rng = Rng(77);
    let chunks = random_chunks(&mut rng, 1 << 16, 20, 20_000);
    let mut block = Block::new(&chunks);
    block.dictionary = 8;
    let good = stream(Check::Sha256, &[block]).bytes;
    let mut bad = good.clone();
    bad[60] ^= 4;
    let mut decoder = Decoder::new();
    let mut out = vec![0; 1 << 20];
    for _ in 0..3 {
        let error = decoder.decompress(&bad, &mut out).unwrap_err();
        assert_eq!(decoder.decompress(&good, &mut out), Err(error.clone()));
        assert_eq!(decoder.decompress(&[], &mut []), Err(error));
        assert!(!decoder.is_done());
        decoder.reset();
        assert_eq!(decoder.total_out(), 0);
        let got = drive(&mut decoder, &good, &[1000], &[1000]);
        assert!(got.as_deref() == Ok(&chunks.output));
        assert_eq!(decoder.total_out(), chunks.output.len() as u64);
        decoder.reset();
        // In the middle of a stream.
        decoder.decompress(&good[..500], &mut out).unwrap();
        decoder.reset();
    }
    assert!(format!("{decoder:?}").contains("StreamHeader"));
}

#[test]
fn errors_have_messages() {
    let error = DecodeError::from(FormatError::UnsupportedFilter(0x4000));
    assert_eq!(error.to_string(), "unsupported xz filter 0x4000");
    let error = DecodeError::from(FormatError::UnsupportedCheck(7));
    assert_eq!(error.to_string(), "unsupported xz integrity check 7");
}
