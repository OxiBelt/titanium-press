//! `xz::decompress_parallel` gives the data of `xz::decompress`, or its
//! error, for files that keep several threads busy.

#![cfg(feature = "std")]
#![allow(clippy::unwrap_used)]

mod common;

use std::num::NonZeroUsize;

use common::xz::opts;
use common::xz::random::{Rng, random_chunks};
use common::xz::writer::{Block, Chunks, Literal, Match, START, Stream, check_of, stream};
use titanium_press::deflate::DecodeError;
use titanium_press::xz::{Check, DecodeOptions, FormatError, decompress, decompress_parallel};

const CHECKS: [Check; 4] = [Check::None, Check::Crc32, Check::Crc64, Check::Sha256];

/// Checks that any number of threads gives the data of one, or its error,
/// and returns that.
fn compare(file: &[u8], options: DecodeOptions) -> Result<Vec<u8>, DecodeError> {
    let expected = decompress(file, &options);
    let len = |result: &Result<Vec<u8>, _>| result.as_ref().map(Vec::len).map_err(Clone::clone);
    for n in [1, 2, 3, 4, 8] {
        let got = decompress_parallel(file, &options, NonZeroUsize::new(n).unwrap());
        assert_eq!(len(&got), len(&expected), "{n}");
        assert!(got == expected, "{n}: other data");
    }
    expected
}

/// Random chunks with `count` dictionary resets that are far enough apart
/// for a thread to start at each.
fn parts(rng: &mut Rng, count: usize) -> Chunks {
    let mut parts = Chunks::new();
    for _ in 0..count {
        let chunks = random_chunks(rng, 4096, 9, 3000);
        parts.data.extend_from_slice(&chunks.data);
        parts.output.extend_from_slice(&chunks.output);
    }
    parts
}

/// A stream of blocks with 0 to 4 parts each.
fn random_stream(rng: &mut Rng, check: Check, count: usize) -> (Stream, Vec<u8>) {
    let mut blocks = Vec::new();
    for _ in 0..count {
        let count = rng.below(5);
        let mut block = Block::new(&parts(rng, count));
        block.sizes = rng.below(2) == 0;
        blocks.push(block);
    }
    let data: Vec<&[u8]> = blocks.iter().map(|b| &b.chunks.output[..]).collect();
    (stream(check, &blocks), data.concat())
}

#[test]
fn blocks_parts_and_streams_decode_as_on_one_thread() {
    let mut rng = Rng(2);
    for round in 0..12 {
        let (mut file, mut data) = (Vec::new(), Vec::new());
        for _ in 0..1 + round % 3 {
            let check = CHECKS[rng.below(4)];
            let count = rng.below(5);
            let (stream, output) = random_stream(&mut rng, check, count);
            file.extend_from_slice(&stream.bytes);
            file.resize(file.len() + 4 * rng.below(3), 0);
            data.extend_from_slice(&output);
        }
        assert!(compare(&file, opts()) == Ok(data), "{round}");
        let one_stream = DecodeOptions {
            multi_stream: false,
            ..opts()
        };
        let _ = compare(&file, one_stream);
    }
}

/// The filters and SHA-256 go over the whole block, whoever decoded its
/// parts.
#[test]
fn filters_and_checks_go_over_all_parts() {
    let mut rng = Rng(4);
    let delta = (0x03, vec![6]);
    let bcj = |id| (id, vec![]);
    for filters in [
        vec![],
        vec![delta.clone()],
        vec![bcj(0x04)],
        vec![bcj(0x08), delta.clone()],
        vec![delta.clone(), bcj(0x0b), bcj(0x04)],
    ] {
        let mut chunks = parts(&mut rng, 5);
        // Bytes that stand for calls.
        for at in (0..1000).step_by(5) {
            chunks.stored(at == 0, &[0xe8, at as u8, 0, 0, 0]);
        }
        let mut block = Block::new(&chunks);
        block.filters = filters;
        let data = compare(&stream(Check::None, &[block.clone()]).bytes, opts()).unwrap();
        assert_eq!(data == chunks.output, block.filters.is_empty());
        for check in &CHECKS[1..] {
            let mut stream = stream(*check, &[block.clone()]);
            let sum = check_of(*check, &data);
            let at = stream.index - sum.len();
            stream.bytes[at..stream.index].copy_from_slice(&sum);
            let file = [&stream.bytes[..], &stream.bytes].concat();
            assert!(compare(&file, opts()) == Ok(data.repeat(2)), "{check:?}");
            let mut other = file;
            other[at] ^= 1;
            let error = Err(FormatError::CheckMismatch.into());
            assert_eq!(compare(&other, opts()), error);
        }
    }
}

#[test]
fn the_dictionary_of_a_block_holds_for_its_parts() {
    let literals: Vec<_> = (0..9000).map(|i| Literal((i * 7 + i / 13) as u8)).collect();
    for (distance, valid) in [(4096, true), (4097, false)] {
        let mut chunks = Chunks::new();
        chunks.lzma(START, &literals);
        chunks.lzma(START, &[&literals[..], &[Match(distance, 20)]].concat());
        // Its dictionary has 4 KiB.
        let file = stream(Check::Crc64, &[Block::new(&chunks)]).bytes;
        let error = FormatError::DistanceTooFarBack;
        let expected = if valid {
            Ok(chunks.output)
        } else {
            Err(error.into())
        };
        assert!(compare(&file, opts()) == expected, "{distance}");
    }
    let mut chunks = Chunks::new();
    chunks.lzma(START, &literals).lzma(START, &literals);
    let file = stream(Check::Crc32, &[Block::new(&chunks), Block::new(&chunks)]).bytes;
    for (max, valid) in [(4095, false), (4096, true)] {
        let options = DecodeOptions {
            max_dictionary: Some(max),
            ..opts()
        };
        assert_eq!(compare(&file, options).is_ok(), valid);
    }
}

#[test]
fn damaged_and_truncated_files_give_the_error_of_one_thread() {
    let mut rng = Rng(6);
    let (one, _) = random_stream(&mut rng, Check::Crc64, 3);
    let (two, _) = random_stream(&mut rng, Check::Crc32, 4);
    let file = [&one.bytes[..], &[0; 4], &two.bytes].concat();
    let second = one.bytes.len() + 4;
    // At the places that matter, next to them and in between.
    let mut places: Vec<usize> = (0..file.len()).step_by(997).collect();
    for (start, stream) in [(0, &one), (second, &two)] {
        let edges = [0, stream.index, stream.footer, stream.bytes.len() - 1];
        for edge in stream.blocks.iter().chain(&edges) {
            places.extend([0, 1, 5, 14, 17].map(|after| start + edge + after));
            places.push((start + edge).saturating_sub(1));
        }
    }
    for at in places {
        let at = at.min(file.len() - 1);
        let _ = compare(&file[..at], opts());
        let mut other = file.clone();
        other[at] ^= 1 << rng.below(8);
        let _ = compare(&other, opts());
    }
}

#[test]
fn the_output_limit_is_exact_at_every_edge() {
    let mut rng = Rng(8);
    let mut blocks = Vec::new();
    let mut edges = vec![0];
    for count in [1, 3, 0, 2, 1] {
        let chunks = parts(&mut rng, count);
        edges.push(edges[edges.len() - 1] + chunks.output.len());
        blocks.push(Block::new(&chunks));
    }
    let bytes = stream(Check::Crc64, &blocks).bytes;
    let file = bytes.repeat(2);
    let len = edges[edges.len() - 1];
    for stream in 0..2 {
        for edge in &edges {
            for limit in [edge + 1, *edge, edge.saturating_sub(1)] {
                let limit = stream * len + limit;
                let options = DecodeOptions {
                    max_output: Some(limit as u64),
                    ..opts()
                };
                let got = compare(&file, options).map(|data| data.len());
                let enough = limit >= 2 * len;
                assert_eq!(
                    got,
                    if enough {
                        Ok(2 * len)
                    } else {
                        Err(DecodeError::OutputLimit)
                    }
                );
            }
        }
    }
}

/// Headers can claim any size. The data decides, and it takes no memory
/// before that.
#[test]
fn claims_of_huge_sizes_give_the_error_of_one_thread() {
    let mut rng = Rng(10);
    let good = Block::new(&parts(&mut rng, 3));
    // Chunks of 2 MiB: 8 GiB from data that could hold so much, and 128 GiB
    // from data that could not.
    for (size, count) in [(300_u16, 1 << 12), (5, 1 << 16)] {
        let mut block = good.clone();
        for _ in 0..count {
            let data = &mut block.chunks.data;
            data.extend_from_slice(&[0xff, 0xff, 0xff]);
            data.extend_from_slice(&(size - 1).to_be_bytes());
            data.push(0x5d);
            data.resize(data.len() + usize::from(size), 1);
        }
        block.claimed = count << 21;
        let stream = stream(Check::Crc64, &[good.clone(), block]);
        let error = Err(FormatError::InvalidData.into());
        assert_eq!(compare(&stream.bytes, opts()), error);
        for limit in [1000, 1 << 20, 1 << 40] {
            let options = DecodeOptions {
                max_output: Some(limit),
                ..opts()
            };
            assert!(compare(&stream.bytes, options).is_err());
        }
    }
}
