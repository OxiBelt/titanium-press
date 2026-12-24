//! Zstandard decoder tests: frames of the reference library, frames made by
//! hand, limits, dictionaries and split invariance.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use common::{Stream, drive, text};
use titanium_press::checksum::Xxh64;
use titanium_press::deflate::{DecodeError, Progress};
use titanium_press::zstd::{
    DecodeOptions, Decoder, Dictionary, FormatError, decompress, decompress_with_dictionary,
};

const FAST: &[u8] = include_bytes!("data/zstd/fast.zst");
const BEST: &[u8] = include_bytes!("data/zstd/best.zst");
const SMALL_WINDOW: &[u8] = include_bytes!("data/zstd/small-window.zst");
const FLUSHED: &[u8] = include_bytes!("data/zstd/flushed.zst");
const WITH_DICTIONARY: &[u8] = include_bytes!("data/zstd/with-dictionary.zst");
const DICTIONARY: &[u8] = include_bytes!("data/zstd/dictionary");

type Output = Result<Vec<u8>, DecodeError>;

impl Stream for Decoder {
    fn step(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        self.decompress(input, output)
    }
}

/// The result of the one-shot decoder, which the streaming decoder must
/// have for every split.
fn decode(input: &[u8], options: DecodeOptions, dictionary: Option<&Dictionary>) -> Output {
    let result = match dictionary {
        Some(dictionary) => decompress_with_dictionary(input, &options, dictionary),
        None => decompress(input, &options),
    };
    let mut decoder = match dictionary {
        Some(dictionary) => Decoder::with_dictionary(options, dictionary.clone()),
        None => Decoder::with_options(options),
    };
    for (cuts, outs) in [
        (&[1_usize][..], &[7_usize][..]),
        (&[2, 9, 300], &[3, 40_000]),
        (&[input.len().max(1)], &[1 << 20]),
    ] {
        // The memory of an earlier stream does not matter.
        decoder.reset();
        assert_eq!(drive(&mut decoder, input, cuts, outs), result, "{cuts:?}");
        if let Err(error) = &result
            && *error != DecodeError::Truncated
            && *error != DecodeError::TrailingData
        {
            // It is reported again.
            let again = decoder.decompress(&[], &mut []);
            assert_eq!(again.as_ref(), Err(error));
        }
    }
    result
}

fn check(input: &[u8]) -> Output {
    decode(input, DecodeOptions::default(), None)
}

fn error(error: FormatError) -> Output {
    Err(DecodeError::Zstd(error))
}

/// A frame header with a window of 1 KiB and no other fields.
const HEADER: [u8; 6] = [0x28, 0xb5, 0x2f, 0xfd, 0, 0];

/// A block header with the type 0 (raw), 1 (RLE), 2 (compressed) or 3.
fn header(last: bool, kind: u32, size: usize) -> [u8; 3] {
    let bits = u32::from(last) | kind << 1 | (size as u32) << 3;
    let [first, second, third, _] = bits.to_le_bytes();
    [first, second, third]
}

/// A compressed block of raw literals (at most 31) and sequences that all
/// have the same codes for literal lengths, offsets and match lengths.
/// `extra` has the extra bits of each sequence, in the order in which they
/// are read, and their number.
fn block(last: bool, literals: &[u8], codes: [u8; 3], extra: &[(u32, u32)]) -> Vec<u8> {
    let mut content = vec![(literals.len() as u8) << 3];
    content.extend_from_slice(literals);
    // One RLE table each.
    content.extend_from_slice(&[extra.len() as u8, 0b0101_0100]);
    content.extend_from_slice(&codes);
    // The bits are read from the last one to the first one, after a 1.
    let (mut word, mut len) = (1_u128, 1);
    for &(bits, count) in extra {
        word = word << count | u128::from(bits);
        len += count;
    }
    content.extend_from_slice(&word.to_le_bytes()[..len.div_ceil(8) as usize]);
    let mut block = header(last, 2, content.len()).to_vec();
    block.extend(content);
    block
}

#[test]
fn frames_of_the_reference_library() {
    assert_eq!(check(FAST), Ok(text(20_000, 7)));
    assert_eq!(check(BEST), Ok(text(70_000, 1)));
    assert_eq!(check(SMALL_WINDOW), Ok(text(40_000, 3)));
    assert_eq!(check(FLUSHED), Ok(text(30_000, 5)));
}

#[test]
fn frames_with_a_dictionary() {
    let dictionary = Dictionary::new(DICTIONARY).unwrap();
    assert_eq!(dictionary.id(), 0x1234);
    let content = dictionary.content();
    assert!(DICTIONARY.ends_with(content) && content.len() > 3000);
    let options = DecodeOptions::default();
    let decode = |dictionary| decode(WITH_DICTIONARY, options, dictionary);
    assert_eq!(decode(Some(&dictionary)), Ok(text(3000, 7)));
    assert_eq!(
        decode(None),
        Err(DecodeError::DictionaryRequired { id: 0x1234 })
    );
    let other = Dictionary::raw(content);
    assert_eq!(
        decode(Some(&other)),
        Err(DecodeError::DictionaryMismatch {
            expected: 0x1234,
            actual: 0
        })
    );
    // A frame that does not need the dictionary does not mind it.
    let result = decompress_with_dictionary(FAST, &options, &dictionary);
    assert_eq!(result, Ok(text(20_000, 7)));
}

#[test]
fn malformed_dictionaries() {
    let wrong = Some(FormatError::Dictionary);
    let content = Dictionary::new(DICTIONARY).unwrap().content().len();
    // Without all of its tables and offsets, or with offsets that reach
    // before the content.
    let tables = DICTIONARY.len() - content;
    for len in (4..tables).chain([tables, tables + 7]) {
        assert_eq!(Dictionary::new(&DICTIONARY[..len]).err(), wrong, "{len}");
    }
    let mut zero = DICTIONARY.to_vec();
    zero[tables - 12..tables - 8].fill(0);
    assert_eq!(Dictionary::new(&zero).err(), wrong);
    assert!(Dictionary::new(&DICTIONARY[..tables + 8]).is_ok());
    // Without the magic number, everything is content.
    for bytes in [&b"abc"[..], b"", &DICTIONARY[1..]] {
        let dictionary = Dictionary::new(bytes).unwrap();
        assert_eq!((dictionary.id(), dictionary.content()), (0, bytes));
    }
}

#[test]
fn frames_by_hand() {
    // Nothing, in a raw block and in one of each size of the content size.
    let empty = [&HEADER[..], &header(true, 0, 0)].concat();
    assert_eq!(check(&empty), Ok(vec![]));
    let single = [0x28, 0xb5, 0x2f, 0xfd, 0x20, 0, 1, 0, 0];
    assert_eq!(check(&single), Ok(vec![]));
    // Raw and RLE blocks.
    let mut frame = HEADER.to_vec();
    frame.extend(header(false, 0, 3));
    frame.extend(b"abc");
    frame.extend(header(false, 1, 1024));
    frame.extend(b"d");
    frame.extend(header(true, 1, 0));
    frame.extend(b"e");
    let expected = [&b"abc"[..], &[b'd'; 1024]].concat();
    assert_eq!(check(&frame), Ok(expected.clone()));
    // With a checksum.
    frame[4] = 4;
    let sum = Xxh64::checksum(&expected) as u32;
    let good = [&frame[..], &sum.to_le_bytes()].concat();
    assert_eq!(check(&good), Ok(expected));
    let bad = [&frame[..], &(sum ^ 1).to_le_bytes()].concat();
    let mismatch = DecodeError::ChecksumMismatch {
        expected: sum ^ 1,
        actual: sum,
    };
    assert_eq!(check(&bad), Err(mismatch));
}

#[test]
fn repeat_offsets() {
    // Two literals each, then matches of three bytes. The value of the
    // offset code 0 is 1, those of the code 1 are 2 and 3.
    let repeat = |code, extra: &[(u32, u32)]| {
        let block = block(true, b"abcdefghijkl", [2, code, 0], extra);
        check(&[&HEADER[..], &block].concat())
    };
    // The offsets are 1, 4 and 8 at first.
    assert_eq!(repeat(0, &[(0, 0); 2]), Ok(b"abbbbcddddefghijkl".to_vec()));
    // 4 is too far back after two bytes, and in the second sequence 1 is
    // the second offset.
    let far = Err(DecodeError::DistanceTooFarBack);
    assert_eq!(repeat(1, &[(0, 1)]), far);
    let literals = b"abcdefghijkl";
    let first = block(false, literals, [4, 0, 0], &[(0, 0)]);
    let second = block(true, b"xy", [2, 1, 0], &[(0, 1)]);
    let frame = [&HEADER[..], &first, &second].concat();
    let expected = b"abcddddefghijklxyklx".to_vec();
    assert_eq!(check(&frame), Ok(expected));
    // Without literals, the value 3 is the first offset less 1: 0 here.
    let zero = block(true, literals, [0, 1, 0], &[(1, 1)]);
    let frame = [&HEADER[..], &first, &zero].concat();
    assert_eq!(check(&frame), error(FormatError::Offset));
}

#[test]
fn matches_reach_a_window_back() {
    // The window is 1024, and a block has at most as many bytes. A match of
    // three bytes at 1500, with an offset code of 10 (1024 to 2047).
    let literals: Vec<u8> = (0..1000_u32).map(|i| ((i * i) >> 5) as u8).collect();
    let raw = [&header(false, 0, 1000)[..], &literals].concat();
    let half = [&header(false, 0, 499)[..], &literals[..499]].concat();
    let with = |offset: u32| {
        let block = block(true, b"x", [1, 10, 0], &[(offset + 3 - 1024, 10)]);
        check(&[&HEADER[..], &raw, &half, &block].concat())
    };
    let expected = [&literals[..], &literals[..499], b"x", &literals[476..479]].concat();
    assert_eq!(with(1024), Ok(expected));
    assert_eq!(with(1025), Err(DecodeError::DistanceTooFarBack));
}

#[test]
fn a_dictionary_of_content_is_in_reach_for_a_window() {
    let content: Vec<u8> = (0..2000_u32).map(|i| ((i * i) >> 6) as u8).collect();
    let dictionary = Dictionary::raw(&content);
    let decode = |done: usize, offset: u32| {
        let raw = [&header(false, 0, done)[..], &vec![1; done]].concat();
        let block = block(true, b"", [0, 11, 0], &[(offset + 3 - 2048, 11)]);
        let frame = [&HEADER[..], &raw, &block].concat();
        decode(&frame, DecodeOptions::default(), Some(&dictionary))
    };
    // From the start of the dictionary, as long as at most a window is
    // done; the end of the match may be after the dictionary.
    let far = Err(DecodeError::DistanceTooFarBack);
    let expected = [&[1; 100][..], &content[..3]].concat();
    assert_eq!(decode(100, 2100), Ok(expected));
    assert_eq!(decode(100, 2101), far);
    let expected = [&[1; 1024][..], &content[..3]].concat();
    assert_eq!(decode(1024, 3024), Ok(expected));
    assert_eq!(decode(1024, 3025), far);
}

#[test]
fn several_frames() {
    let skippable = [0x5a, 0x2a, 0x4d, 0x18, 3, 0, 0, 0, 1, 2, 3];
    let both = [text(20_000, 7), text(70_000, 1)].concat();
    let input = [&skippable, FAST, &skippable[..], &skippable, BEST].concat();
    assert_eq!(check(&input), Ok(both));
    assert_eq!(check(&skippable), Ok(vec![]));
    // Garbage after a frame is trailing data, also if it is short.
    for rest in [&b"x"[..], b"\x28\xb5\x2f\xfe", &[0; 100]] {
        let input = [FAST, rest].concat();
        assert_eq!(check(&input), Err(DecodeError::TrailingData));
    }
    // The start of a frame is a truncated one.
    let input = [FAST, &FAST[..3]].concat();
    assert_eq!(check(&input), Err(DecodeError::Truncated));

    let options = DecodeOptions {
        multi_frame: false,
        ..DecodeOptions::default()
    };
    let first = decode(FAST, options, None);
    assert_eq!(first, Ok(text(20_000, 7)));
    let input = [FAST, BEST].concat();
    assert_eq!(decompress(&input, &options), Err(DecodeError::TrailingData));
    let mut decoder = Decoder::with_options(options);
    let mut output = vec![0; 30_000];
    let progress = decoder.decompress(&input, &mut output).unwrap();
    assert_eq!((progress.consumed, progress.produced), (FAST.len(), 20_000));
    assert!(decoder.is_done() && !decoder.accepts_input());
}

#[test]
fn limits() {
    let with_max = |max_output| DecodeOptions {
        max_output: Some(max_output),
        ..DecodeOptions::default()
    };
    let limit = Err(DecodeError::OutputLimit);
    for (input, data) in [(FAST, text(20_000, 7)), (BEST, text(70_000, 1))] {
        let len = data.len() as u64;
        assert_eq!(decode(input, with_max(len), None), Ok(data));
        assert_eq!(decode(input, with_max(len - 1), None), limit);
        assert_eq!(decode(input, with_max(0), None), limit);
    }
    // The limit is for all frames together.
    let twice = [FAST, FAST].concat();
    assert_eq!(decode(&twice, with_max(39_999), None), limit);
    assert!(decode(&twice, with_max(40_000), None).is_ok());

    let with_window = |max_window| DecodeOptions {
        max_window,
        ..DecodeOptions::default()
    };
    assert!(decode(SMALL_WINDOW, with_window(1024), None).is_ok());
    let too_large = error(FormatError::WindowTooLarge);
    assert_eq!(decode(SMALL_WINDOW, with_window(1023), None), too_large);
    // The content is the window of a single segment.
    assert!(decode(FAST, with_window(20_000), None).is_ok());
    assert_eq!(decode(FAST, with_window(19_999), None), too_large);
}

#[test]
fn malformed_frames() {
    let with = |blocks: &[u8]| check(&[&HEADER[..], blocks].concat());
    assert_eq!(check(b"PK\x03\x04"), error(FormatError::MagicNumber));
    assert_eq!(check(b""), Err(DecodeError::Truncated));
    let reserved = [&HEADER[..4], &[8, 0]].concat();
    assert_eq!(check(&reserved), error(FormatError::ReservedBit));
    assert_eq!(with(&header(true, 3, 0)), error(FormatError::BlockType));
    // A block of any kind has at most the size of the window.
    let too_large = error(FormatError::BlockTooLarge);
    for kind in 0..3 {
        assert_eq!(with(&header(true, kind, 1025)), too_large);
    }
    // 1000 literals (of one byte) and a match of 25 bytes are too many too.
    let long = |code| {
        let mut block = header(true, 2, 9).to_vec();
        // The literals: RLE with a size of 12 bits.
        block.extend([1 | 1 << 2 | (1000_u32 << 4) as u8, (1000 >> 4) as u8, b'a']);
        block.extend([1, 0b0101_0100, 10, 0, code, 1]);
        with(&block)
    };
    assert_eq!(long(21), Ok(vec![b'a'; 1024]));
    assert_eq!(long(22), too_large);
    // More literals than there are.
    let sequences = block(true, b"ab", [3, 0, 0], &[(0, 0)]);
    assert_eq!(with(&sequences), error(FormatError::LiteralLength));
    // Bits that no sequence takes, and too few of them.
    let sequences = block(true, b"ab", [2, 0, 0], &[(0, 1)]);
    assert_eq!(with(&sequences), error(FormatError::BitStream));
    let sequences = block(true, b"ab", [2, 3, 0], &[(0, 2)]);
    assert_eq!(with(&sequences), error(FormatError::BitStream));
    // Tables and codes of a block before, in the first one.
    let mut repeat = block(true, b"ab", [2, 0, 0], &[(0, 0)]);
    repeat[3 + 4] = 0b1101_0100;
    assert_eq!(with(&repeat), error(FormatError::MissingTable));
    let treeless = [header(true, 2, 5), [3 | 1 << 4, 1 << 6, 0]].concat();
    let treeless = [&treeless[..], &[1, 0]].concat();
    assert_eq!(with(&treeless), error(FormatError::MissingTable));
    // Another size of the content than the header says.
    for size in [2, 4] {
        let frame = [0x28, 0xb5, 0x2f, 0xfd, 0x20, size];
        let frame = [&frame[..], &header(true, 0, 3), b"abc"].concat();
        let expected = if size == 2 {
            // The window is the content.
            too_large.clone()
        } else {
            error(FormatError::ContentSize)
        };
        assert_eq!(check(&frame), expected);
    }
    let frame = [0x28, 0xb5, 0x2f, 0xfd, 0x40, 0, 0, 0];
    let short = [&frame[..], &header(true, 1, 255), b"a"].concat();
    assert_eq!(check(&short), error(FormatError::ContentSize));
    let long = [&frame[..], &header(true, 1, 257), b"a"].concat();
    assert_eq!(check(&long), error(FormatError::ContentSize));
}

#[test]
fn truncated_frames() {
    let options = DecodeOptions::default();
    for input in [FAST, SMALL_WINDOW] {
        for len in (0..input.len()).step_by(7) {
            let result = decompress(&input[..len], &options);
            assert_eq!(result, Err(DecodeError::Truncated), "{len}");
        }
        for len in (0..40).chain(input.len() - 40..input.len()) {
            assert_eq!(check(&input[..len]), Err(DecodeError::Truncated));
        }
    }
}

#[test]
fn changed_frames_have_the_same_result_in_any_way() {
    let mut state = 1_u64;
    let mut next = |below: usize| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) as usize % below
    };
    let dictionary = Dictionary::new(DICTIONARY).unwrap();
    let options = DecodeOptions {
        // Most changes of the header would ask for more.
        max_output: Some(1 << 20),
        max_window: 1 << 23,
        multi_frame: true,
    };
    let mut good = 0;
    for turn in 0..1500 {
        let frame = [FAST, SMALL_WINDOW, FLUSHED, WITH_DICTIONARY][turn % 4];
        let mut input = frame.to_vec();
        for _ in 0..=next(3) {
            // Early bytes have headers and tables.
            let below = [40, input.len()][next(2)];
            input[next(below)] ^= 1 << next(8);
        }
        let result = decode(&input, options, Some(&dictionary));
        good += usize::from(result.is_ok());
    }
    assert!(good > 10, "{good}");
}
