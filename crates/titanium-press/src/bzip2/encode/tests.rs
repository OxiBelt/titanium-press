//! Tests of whole streams, with a decoder that follows the description of the
//! format one step after the other.

use std::collections::HashMap;

use super::*;
use crate::bzip2::crc::Crc;
use crate::bzip2::{BLOCK_START, BLOCK_UNIT, GROUP};

/// Reads bits, the most significant one of each byte first.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn bits(&mut self, count: usize) -> u64 {
        (0..count).fold(0, |bits, _| {
            let bit = self.data[self.pos / 8] >> (7 - self.pos % 8) & 1;
            self.pos += 1;
            bits << 1 | u64::from(bit)
        })
    }
}

/// Decodes one stream and returns its data, the lengths of the texts of its
/// blocks and its own length.
fn decode(data: &[u8]) -> (Vec<u8>, Vec<usize>, usize) {
    let mut reader = Reader { data, pos: 0 };
    assert_eq!(reader.bits(24), 0x42_5a68);
    let limit = BLOCK_UNIT * (reader.bits(8) as usize - 0x30);
    let (mut out, mut blocks, mut stream_crc) = (Vec::new(), Vec::new(), 0);
    loop {
        let start = reader.bits(48);
        let crc = reader.bits(32) as u32;
        if start != BLOCK_START {
            assert_eq!(start, STREAM_END);
            assert_eq!(crc, stream_crc);
            let end = reader.pos.div_ceil(8);
            assert_eq!(reader.bits(8 * end - reader.pos), 0, "not padded");
            return (out, blocks, end);
        }
        let text = decode_block(&mut reader);
        assert!(!text.is_empty() && text.len() <= limit);
        let before = out.len();
        decode_runs(&text, &mut out);
        blocks.push(text.len());
        assert_eq!(Crc::checksum(&out[before..]), crc);
        stream_crc = combine(stream_crc, crc);
    }
}

/// Decodes a block from behind its checksum on to its text.
fn decode_block(reader: &mut Reader<'_>) -> Vec<u8> {
    assert_eq!(reader.bits(1), 0, "a random block");
    let origin = reader.bits(24) as usize;
    let ranges = reader.bits(16);
    let mut list = Vec::new();
    for range in (0..16).filter(|range| ranges >> (15 - range) & 1 != 0) {
        let used = reader.bits(16);
        assert_ne!(used, 0);
        let bytes = (0..16).filter(|byte| used >> (15 - byte) & 1 != 0);
        list.extend(bytes.map(|byte| (16 * range + byte) as u8));
    }
    let end = list.len() + 1;
    let tables = reader.bits(3) as usize;
    assert!((2..=6).contains(&tables));
    let mut order: Vec<usize> = (0..tables).collect();
    let selectors: Vec<usize> = (0..reader.bits(15))
        .map(|_| {
            let place = (0..tables).find(|_| reader.bits(1) == 0).unwrap();
            let table = order.remove(place);
            order.insert(0, table);
            table
        })
        .collect();
    let codes: Vec<_> = (0..tables).map(|_| decode_code(reader, end)).collect();

    let (mut last, mut run, mut weight) = (Vec::new(), 0, 1);
    'groups: for (group, &table) in selectors.iter().enumerate() {
        for _ in 0..GROUP {
            let mut code = 1;
            let symbol = loop {
                code = code << 1 | reader.bits(1) as usize;
                if let Some(&symbol) = codes[table].get(&code) {
                    break symbol;
                }
            };
            if symbol < 2 {
                run += weight * (symbol + 1);
                weight *= 2;
                continue;
            }
            last.resize(last.len() + run, list[0]);
            (run, weight) = (0, 1);
            if symbol == end {
                assert_eq!(group + 1, selectors.len(), "selectors left");
                break 'groups;
            }
            let byte = list.remove(symbol - 1);
            list.insert(0, byte);
            last.push(byte);
        }
    }

    // The text starts with the first byte of row `origin`. That byte is the
    // last one of the row that starts behind it.
    let mut rows: Vec<usize> = (0..last.len()).collect();
    rows.sort_by_key(|&row| last[row]);
    let mut row = origin;
    let text = (0..last.len()).map(|_| {
        row = rows[row];
        last[row]
    });
    text.collect()
}

/// Decodes a table: the symbol for each code, which has a one in front so that
/// its length counts. The codes of a length follow the shorter ones.
fn decode_code(reader: &mut Reader<'_>, end: usize) -> HashMap<usize, usize> {
    let mut length = reader.bits(5);
    let mut lengths = Vec::new();
    for _ in 0..=end {
        while reader.bits(1) == 1 {
            length = if reader.bits(1) == 0 {
                length + 1
            } else {
                length - 1
            };
        }
        assert!((1..=17).contains(&length));
        lengths.push(length);
    }
    let mut codes = HashMap::new();
    let mut next = 1;
    for length in 1..=17 {
        next <<= 1;
        for symbol in (0..=end).filter(|&symbol| lengths[symbol] == length) {
            codes.insert(next, symbol);
            next += 1;
        }
        assert!(next <= 2 << length, "too many codes");
    }
    codes
}

fn decode_runs(text: &[u8], out: &mut Vec<u8>) {
    let mut run = 0;
    let mut bytes = text.iter();
    while let Some(&byte) = bytes.next() {
        run = if run > 0 && out.last() == Some(&byte) {
            run + 1
        } else {
            1
        };
        out.push(byte);
        if run == 4 {
            let more = *bytes.next().expect("a block ends without a count");
            out.resize(out.len() + usize::from(more), byte);
            run = 0;
        }
    }
}

/// Decodes all streams of `data`.
fn decode_all(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let (more, _, len) = decode(data);
        out.extend_from_slice(&more);
        data = &data[len..];
    }
    out
}

/// Bytes that look random.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 56) as u8
    };
    core::iter::repeat_with(next).take(len).collect()
}

/// Words in some order, with runs between them.
fn text(len: usize) -> Vec<u8> {
    let words = [
        &b"the "[..],
        b"block ",
        b"of ",
        b"sorted ",
        b"bytes",
        b", ",
        b"      ",
        b"\n",
    ];
    let words = noise(len).into_iter().map(|n| words[usize::from(n) % 8]);
    let mut out: Vec<u8> = words.flatten().copied().take(len).collect();
    out.truncate(len);
    out
}

#[test]
fn short_streams_are_those_of_bzip2() {
    // From bzip2 1.0.8.
    let vectors: [(&[u8], &[u8]); 3] = [
        (b"", b"BZh9\x17\x72\x45\x38\x50\x90\0\0\0\0"),
        (
            b"a",
            b"BZh91AY&SY\x19\x93\x9b\x6b\0\0\0\x01\0\x20\0\x20\0\x21\x18\x46\x82\xee\x48\xa7\x0a\
              \x12\x03\x32\x73\x6d\x60",
        ),
        (
            b"aaaa",
            b"BZh91AY&SY\x88\x12\x33\xa6\0\0\x02\x41\0\x40\0\x20\0\x20\0\x21\0\x82\x0b\x17\x72\x45\
              \x38\x50\x90\x88\x12\x33\xa6",
        ),
    ];
    for (input, stream) in vectors {
        assert_eq!(compress(input, Level::DEFAULT), stream);
    }
}

#[test]
fn streams_decode_to_the_input() {
    let mut inputs = vec![
        (0..=255).collect(),
        (0..=255).rev().collect::<Vec<u8>>().repeat(20),
        noise(30_000),
        text(150_000),
        b"ab".repeat(5000),
        vec![0; 300_000],
    ];
    // All short lengths, and runs whose tokens are different.
    inputs.extend((0..70).map(text));
    for run in [
        1, 2, 3, 4, 5, 254, 255, 256, 257, 258, 259, 260, 510, 513, 514,
    ] {
        inputs.push(vec![b'x'; run]);
        inputs.push([vec![b'x'; run], b"yy".to_vec(), vec![b'y'; run]].concat());
    }
    for input in inputs {
        let stream = compress(&input, Level::FASTEST);
        let (output, _, len) = decode(&stream);
        assert_eq!(len, stream.len());
        assert!(output == input, "{} bytes", input.len());
    }
}

#[test]
fn a_block_gets_the_tokens_that_start_in_its_share() {
    let share = share(Level::FASTEST);
    assert_eq!(share, 99_976);
    let filler: Vec<u8> = (0..=255).cycle().take(share).collect();
    for (before, run, blocks) in [
        // The run is a token that starts with the last byte of the share.
        (share - 1, 1, vec![share]),
        (share - 1, 3, vec![share + 2]),
        (share - 1, 255, vec![share + 4]),
        // The rest of the run belongs to the next block.
        (share - 1, 256, vec![share + 4, 1]),
        (share - 1, 600, vec![share + 4, 10]),
        (share - 2, 2, vec![share]),
        (share, 1, vec![share, 1]),
        (share, 255, vec![share, 5]),
        (share - 5, 256, vec![share, 1]),
    ] {
        let mut input = filler[..before].to_vec();
        // Not the byte before it.
        input.resize(before + run, 99);
        let (output, lens, _) = decode(&compress(&input, Level::FASTEST));
        assert_eq!(lens, blocks, "{before} {run}");
        assert!(output == input);
    }
}

#[test]
fn the_size_of_the_writes_does_not_matter() {
    let mut input = text(120_000);
    input.splice(60_000..60_000, [0; 5000]);
    let whole = compress(&input, Level::FASTEST);
    for size in [1, 3, 254, 255, 256, 99_975, 99_976, 99_977] {
        let mut out = Vec::new();
        let mut encoder = Encoder::new(Level::FASTEST);
        for part in input.chunks(size) {
            encoder.write(part, &mut out);
            encoder.write(&[], &mut out);
        }
        assert_eq!(encoder.total_in(), input.len() as u64);
        encoder.finish(&mut out);
        assert!(out == whole, "{size}");
    }
}

#[test]
fn a_flush_ends_the_stream() {
    let level = Level::new(2).unwrap();
    let (one, two) = (text(1000), noise(250_000));
    let mut out = Vec::new();
    let mut encoder = Encoder::new(level);
    // Nothing to flush yet.
    encoder.flush(&mut out);
    assert!(out.is_empty());
    encoder.write(&one, &mut out);
    encoder.flush(&mut out);
    let first = out.len();
    assert!(out == compress(&one, level));
    encoder.flush(&mut out);
    encoder.write(&[], &mut out);
    encoder.flush(&mut out);
    assert_eq!(out.len(), first);
    let copy = encoder.clone();
    copy.finish(&mut out);
    assert_eq!(out.len(), first);
    encoder.write(&two, &mut out);
    encoder.finish(&mut out);
    assert!(out[first..] == compress(&two, level));
    assert!(decode_all(&out) == [one, two].concat());
}

/// A block may end in the middle of a run. If the stream ends there, the
/// next one starts with a whole share again.
#[test]
fn a_flush_after_a_block_with_part_of_a_run() {
    let level = Level::FASTEST;
    let mut one: Vec<u8> = (0..=255).cycle().take(share(level) - 1).collect();
    one.resize(one.len() + 300, 99);
    let two = noise(150_000);
    let mut out = Vec::new();
    let mut encoder = Encoder::new(level);
    encoder.write(&one, &mut out);
    encoder.flush(&mut out);
    encoder.write(&two, &mut out);
    encoder.finish(&mut out);
    assert!(out == [compress(&one, level), compress(&two, level)].concat());
}

#[test]
fn the_longest_blocks() {
    let input = text(1_000_000);
    let (output, lens, _) = decode(&compress(&input, Level::DEFAULT));
    assert!(output == input);
    assert_eq!(lens.len(), 2);
    assert!((899_976..=899_980).contains(&lens[0]), "{lens:?}");
}

#[test]
fn a_clone_goes_on_like_the_original() {
    let input = text(130_000);
    let mut out = Vec::new();
    let mut encoder = Encoder::new(Level::FASTEST);
    encoder.write(&input[..110_000], &mut out);
    let (mut copy, mut copied) = (encoder.clone(), out.clone());
    encoder.write(&input[110_000..], &mut out);
    encoder.finish(&mut out);
    copy.write(&input[110_000..], &mut copied);
    copy.finish(&mut copied);
    assert!(out == copied && out == compress(&input, Level::FASTEST));
}

#[test]
fn levels() {
    assert_eq!(Level::new(0), None);
    assert_eq!(Level::new(10), None);
    let input = noise(1000);
    for number in 1..=9 {
        let level = Level::new(number).unwrap();
        assert_eq!(level.get(), number);
        let stream = compress(&input, level);
        assert_eq!(stream[3], b'0' + number);
        assert_eq!(stream[4..], compress(&input, Level::DEFAULT)[4..]);
    }
}
