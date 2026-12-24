use super::sequence::{LAST_LITERALS, MATCH_MARGIN};
use super::*;
use crate::deflate::Status;
use crate::lz4::block::{MAX_CODE, MIN_MATCH};
use crate::lz4::tests::Random;
use crate::lz4::{DecodeOptions, Decoder, decompress};

const SIZES: [BlockSize; 4] = [
    BlockSize::KiB64,
    BlockSize::KiB256,
    BlockSize::MiB1,
    BlockSize::MiB4,
];

fn levels() -> impl Iterator<Item = Level> {
    (1..=Level::BEST.get()).filter_map(Level::new)
}

/// `len` bytes with matches of many lengths and distances, and with parts
/// that have none.
pub(in crate::lz4) fn mixed(len: usize, seed: u64) -> Vec<u8> {
    let mut random = Random(seed);
    let mut data = Vec::with_capacity(len);
    while data.len() < len {
        let shift = random.below(9);
        let mut run = 1 + random.below(1 << shift);
        if data.is_empty() || random.below(4) == 0 {
            let values = [4, 64, 256][random.below(3)];
            data.extend((0..run).map(|_| random.below(values) as u8));
        } else {
            let reach = 1 << random.below(18);
            let distance = 1 + random.below(reach.min(data.len()));
            if random.below(50) == 0 {
                run *= 40;
            }
            for _ in 0..run {
                data.push(data[data.len() - distance]);
            }
        }
    }
    data.truncate(len);
    data
}

/// The sequences of a stored block, as their literals and match lengths.
fn sequences(mut block: &[u8]) -> Vec<(usize, usize)> {
    fn byte(block: &mut &[u8]) -> usize {
        let (first, rest) = block.split_first().unwrap();
        *block = rest;
        usize::from(*first)
    }
    fn length(block: &mut &[u8], code: usize) -> usize {
        let mut len = code;
        if code == MAX_CODE {
            loop {
                let more = byte(block);
                len += more;
                if more < 255 {
                    break;
                }
            }
        }
        len
    }
    let mut found = Vec::new();
    loop {
        let token = byte(&mut block);
        let run = length(&mut block, token >> 4);
        block = &block[run..];
        if block.is_empty() {
            assert_eq!(token & 15, 0);
            found.push((run, 0));
            return found;
        }
        block = &block[2..];
        found.push((run, MIN_MATCH + length(&mut block, token & 15)));
    }
}

/// Checks the length of each block, and that its last bytes are literals.
/// Returns how many blocks are compressed, of how many.
fn check_blocks(stream: &[u8], options: &EncodeOptions, len: usize) -> (usize, usize) {
    let mut at = if options.content_size { 15 } else { 7 };
    let size = BlockSize::from_code(stream[5] >> 4).unwrap().bytes();
    let (mut compressed, mut count) = (0, 0);
    let mut rest = len;
    loop {
        let word = u32::from_le_bytes(stream[at..at + 4].try_into().unwrap());
        at += 4;
        if word == 0 {
            break;
        }
        let stored = (word & !STORED) as usize;
        let block = &stream[at..at + stored];
        at += stored + if options.block_checksums { 4 } else { 0 };
        let full = rest.min(size);
        rest -= full;
        count += 1;
        if word & STORED != 0 {
            assert_eq!(stored, full);
            continue;
        }
        assert!(stored < full);
        compressed += 1;
        let found = sequences(block);
        assert_eq!(
            found.iter().map(|&(run, len)| run + len).sum::<usize>(),
            full
        );
        if let [.., (_, len), (last, 0)] = found[..] {
            assert!(last >= LAST_LITERALS, "{last} literals at the end");
            assert!(last + len >= MATCH_MARGIN, "{last} bytes after {len}");
        }
    }
    at += if options.content_checksum { 4 } else { 0 };
    assert_eq!(at, stream.len());
    assert_eq!(rest, 0);
    (compressed, count)
}

/// Encodes `data` in one piece and in several, and checks the result.
fn check(data: &[u8], options: &EncodeOptions, cuts: &[usize]) -> Vec<u8> {
    let stream = compress(data, options);
    let result = decompress(&stream, &DecodeOptions::default());
    assert!(result.is_ok_and(|result| result == data), "{options:?}");
    check_blocks(&stream, options, data.len());

    let streamed = EncodeOptions {
        content_size: false,
        ..*options
    };
    let mut encoder = Encoder::with_options(streamed);
    let mut output = Vec::new();
    let mut start = 0;
    for &cut in cuts {
        encoder.write(&data[start..cut], &mut output);
        start = cut;
    }
    encoder.write(&data[start..], &mut output);
    assert_eq!(encoder.total_in(), data.len() as u64);
    encoder.finish(&mut output);
    assert!(output == compress(data, &streamed), "{options:?}, {cuts:?}");
    stream
}

#[test]
fn short_inputs_at_every_level() {
    let samples = [mixed(300, 1), vec![0; 300], b"abc".repeat(100)];
    for level in levels() {
        for data in &samples {
            for len in (0..40).chain([64, 100, 255, 299, 300]) {
                check(&data[..len], &level.into(), &[len / 3, len / 2]);
            }
        }
    }
}

#[test]
fn no_match_starts_in_the_last_bytes_of_a_block() {
    // The second time, the match for the first part ends where the one for
    // the rest of it may start or not: 9 to 13 bytes before the end.
    let first = &b"ABCDEFGHIJ"[..];
    for rest in 4..=8 {
        let rest = &b"klmnopqr"[..rest];
        let parts = [
            &[0; 200][..],
            first,
            b"!?HIJ",
            rest,
            b"#",
            first,
            rest,
            b"12345",
        ];
        for level in levels() {
            check(&parts.concat(), &level.into(), &[]);
        }
    }
    // Many blocks of words, which overlap a lot.
    let mut random = Random(13);
    let words: Vec<Vec<u8>> = (0..60)
        .map(|_| {
            let len = 2 + random.below(9);
            (0..len).map(|_| b'a' + random.below(6) as u8).collect()
        })
        .collect();
    for _ in 0..400 {
        let mut data = Vec::new();
        for _ in 0..20 + random.below(60) {
            data.extend_from_slice(&words[random.below(words.len())]);
        }
        for level in [1, 3, 5, 12].map(|level| Level::new(level).unwrap()) {
            check(&data, &level.into(), &[]);
        }
    }
}

#[test]
fn every_block_size_and_link() {
    let data = mixed((1 << 20) + (3 << 16) + 77, 2);
    // One level of each kind.
    let kinds = levels().filter(|level| level.get() <= 3 || *level == Level::BEST);
    for (i, level) in kinds.enumerate() {
        for (j, block_size) in SIZES.into_iter().enumerate() {
            for linked_blocks in [false, true] {
                // Each length and flag with some of the others.
                let len = [data.len(), 1 << 20, (1 << 20) + 1, 3 << 16][(i + j) % 4];
                let options = EncodeOptions {
                    level,
                    block_size,
                    linked_blocks,
                    block_checksums: (i + j) % 2 == 0,
                    content_checksum: i % 3 == 0,
                    content_size: j % 2 == 0,
                };
                let cuts = [1000, 65_536, 65_537, 190_000].map(|cut| cut.min(len));
                check(&data[..len], &options, &cuts);
            }
        }
    }
}

#[test]
fn a_block_of_several_segments() {
    let data = mixed((5 << 20) + 12_345, 3);
    for (level, linked_blocks) in [(Level::DEFAULT, true), (Level::BEST, false)] {
        let options = EncodeOptions {
            linked_blocks,
            ..level.into()
        };
        check(&data, &options, &[1 << 20, (4 << 20) - 1, (4 << 20) + 1]);
    }
}

#[test]
fn data_without_matches_is_stored() {
    let mut random = Random(4);
    let data: Vec<u8> = (0..200_000).map(|_| random.below(256) as u8).collect();
    for level in levels() {
        let options = EncodeOptions {
            block_size: BlockSize::KiB64,
            ..level.into()
        };
        let stream = check(&data, &options, &[]);
        assert_eq!(check_blocks(&stream, &options, data.len()), (0, 4));
        assert_eq!(stream.len(), 15 + data.len() + 4 * 8 + 4);
    }
}

#[test]
fn long_repeats_take_few_bytes() {
    for period in [1, 2, 3, 4, 5, 7, 8, 9, 100] {
        let mut random = Random(period);
        let once: Vec<u8> = (0..period).map(|_| random.below(256) as u8).collect();
        let data = once.repeat(300_000 / once.len());
        for level in levels() {
            let len = check(&data, &level.into(), &[]).len();
            assert!(len < 1_400, "{len} at {level:?} for a period of {period}");
        }
    }
}

#[test]
fn a_flush_makes_all_input_decodable() {
    let data = mixed(300_000, 5);
    for level in levels() {
        for linked_blocks in [false, true] {
            let mut encoder = Encoder::with_options(EncodeOptions {
                linked_blocks,
                content_checksum: true,
                ..level.into()
            });
            let mut decoder = Decoder::new();
            let mut result = vec![0; data.len()];
            let mut done = 0;
            for part in data.chunks(70_001) {
                let mut output = Vec::new();
                encoder.write(part, &mut output);
                assert!(output.is_empty());
                encoder.flush(&mut output);
                // Without new input, it adds nothing.
                let len = output.len();
                encoder.flush(&mut output);
                assert_eq!(output.len(), len);
                let progress = decoder.decompress(&output, &mut result[done..]).unwrap();
                assert_eq!(progress.consumed, output.len());
                assert_eq!(progress.produced, part.len());
                done += part.len();
            }
            assert!(result == data);
            let mut output = Vec::new();
            encoder.finish(&mut output);
            let progress = decoder.decompress(&output, &mut []).unwrap();
            assert_eq!(progress.status, Status::Done);
        }
    }
}

#[test]
fn levels_get_smaller() {
    let data = mixed(1 << 20, 6);
    let sizes: Vec<_> = levels()
        .map(|level| compress(&data, &level.into()).len())
        .collect();
    assert!(sizes.is_sorted_by(|a, b| a >= b), "{sizes:?}");
}

#[test]
fn level_numbers() {
    assert_eq!(Level::new(0), None);
    assert_eq!(Level::new(Level::BEST.get() + 1), None);
    assert_eq!(Level::default(), Level::DEFAULT);
    assert_eq!(levels().next(), Some(Level::FASTEST));
}
