//! Raw DEFLATE decoder tests: block types, errors, split invariance and
//! the history window policies.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use common::{Bits, drive, text};
use titanium_press::checksum::Crc32;
use titanium_press::deflate::{
    DecodeError, HistoryPolicy, InflateOptions, Inflater, Level, Status, WindowTransfer, deflate,
    inflate,
};

const POLICIES: [HistoryPolicy; 4] = [
    HistoryPolicy::Eager,
    HistoryPolicy::Powers,
    HistoryPolicy::Minimax,
    HistoryPolicy::Terminal,
];
const TRANSFERS: [WindowTransfer; 2] = [WindowTransfer::Compact, WindowTransfer::Every];

fn opts() -> InflateOptions {
    InflateOptions::default()
}

/// Vectors compressed by Python's zlib module (`tests/data/README.md`).
fn vectors() -> Vec<(&'static str, &'static [u8], Vec<u8>)> {
    let big = text(70_000, 1);
    let small = text(20_000, 7);
    vec![
        (
            "dynamic",
            include_bytes!("data/text-dynamic.deflate"),
            big.clone(),
        ),
        (
            "fast",
            include_bytes!("data/text-fast.deflate"),
            small.clone(),
        ),
        (
            "fixed",
            include_bytes!("data/text-fixed.deflate"),
            small.clone(),
        ),
        (
            "huffman",
            include_bytes!("data/text-huffman.deflate"),
            small,
        ),
    ]
}

/// The decoded text of every streaming configuration.
fn every_config(input: &[u8], cuts: &[usize], outs: &[usize]) -> Vec<Result<Vec<u8>, DecodeError>> {
    let mut results = Vec::new();
    for history in POLICIES {
        for transfer in TRANSFERS {
            let o = InflateOptions {
                history,
                transfer,
                ..opts()
            };
            results.push(drive(&mut Inflater::with_options(o), input, cuts, outs));
        }
    }
    results
}

#[test]
fn text_generator_matches_the_vectors() {
    assert_eq!(Crc32::checksum(&text(70_000, 1)), 3_927_908_090);
    assert_eq!(Crc32::checksum(&text(20_000, 7)), 3_214_029_308);
}

#[test]
fn python_vectors_decode() {
    for (name, input, expected) in vectors() {
        assert_eq!(
            inflate(input, &opts()).as_deref(),
            Ok(&expected[..]),
            "{name}"
        );
        for r in every_config(input, &[input.len()], &[expected.len() + 1]) {
            assert_eq!(r.as_deref(), Ok(&expected[..]), "{name}");
        }
    }
}

#[test]
fn small_dynamic_block() {
    let input = hex(concat!(
        "658a410ac2301405aff2dc971ec09d604b172ebd40f2f324c1341f9a8f243d7d0b82",
        "1b6198d9ccc29c75c0f29f0beed3fcb83d27845edc9a043eabbc2b0a19e090935926",
        "56dd08633398c21312b5b2403fdc609178a576eea28103aa22f2dc9321d52b9c971f",
        "687ddffbd7e301"
    ));
    let expected: &[u8] = b"Hello, Hello, Hello, Hello! DEFLATE dynamic blocks need a \
        little more text to be chosen over the fixed code, so here it is: abcabcabcabc \
        xyzzy xyzzy.";
    assert_eq!(input[0] & 7, 0b101, "a last dynamic block");
    assert_eq!(inflate(&input, &opts()).as_deref(), Ok(expected));
    assert_eq!(inflate(&[0x03, 0x00], &opts()), Ok(Vec::new()));
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn stored_blocks() {
    let data: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
    let mut b = Bits::new();
    b.stored(false, &[]);
    b.stored(false, &data[..65_535]);
    // A fixed block between stored ones leaves the stream unaligned.
    b.header(false, 1).literal(data[65_535]).end_of_block();
    b.stored(true, &data[65_536..]);
    let input = b.finish();
    assert_eq!(inflate(&input, &opts()), Ok(data.clone()));
    for r in every_config(&input, &[1, 2, 3, 5, 7], &[1, 2, 1000]) {
        assert_eq!(r, Ok(data.clone()));
    }
}

/// Fixed blocks with literals and matches at the window edge.
fn window_edge_stream() -> (Vec<u8>, Vec<u8>) {
    let mut b = Bits::new();
    let mut data = Vec::new();
    b.header(false, 1);
    for i in 0..40_000u32 {
        let byte = (i.wrapping_mul(2_654_435_761) >> 24) as u8;
        b.literal(byte);
        data.push(byte);
    }
    b.end_of_block();
    b.header(true, 1);
    // Matches reaching exactly 32 KiB back, overlapping ones, and short
    // distances, in between literals.
    for (len, dist) in [
        (258, 32_768),
        (3, 32_768),
        (100, 1),
        (258, 2),
        (31, 3),
        (17, 7),
        (40, 16),
        (258, 32_767),
        (5, 12_000),
    ] {
        b.fixed_match(len, dist);
        for _ in 0..len {
            data.push(data[data.len() - dist as usize]);
        }
        b.literal(b'x');
        data.push(b'x');
    }
    b.end_of_block();
    (b.finish(), data)
}

#[test]
fn distances_at_the_window_edge() {
    let (input, data) = window_edge_stream();
    assert_eq!(inflate(&input, &opts()), Ok(data.clone()));
    let cuts: &[&[usize]] = &[&[input.len()], &[1], &[7, 3000], &[32_768]];
    let outs: &[&[usize]] = &[
        &[1],
        &[257],
        &[32_767, 32_768, 32_769],
        &[100_000],
        &[3, 40_000],
    ];
    for c in cuts {
        for o in outs {
            for r in every_config(&input, c, o) {
                assert!(r.as_ref() == Ok(&data), "cuts {c:?} outs {o:?}");
            }
        }
    }
}

#[test]
fn distance_beyond_the_history() {
    // One byte of history, then a match two bytes back.
    let mut b = Bits::new();
    b.header(true, 1)
        .literal(b'a')
        .fixed_match(3, 2)
        .end_of_block();
    let input = b.finish();
    assert_eq!(
        inflate(&input, &opts()),
        Err(DecodeError::DistanceTooFarBack)
    );
    for r in every_config(&input, &[1], &[1]) {
        assert_eq!(r, Err(DecodeError::DistanceTooFarBack));
    }
    // A match at the very start.
    let mut b = Bits::new();
    b.header(true, 1).fixed_match(3, 1).end_of_block();
    let input = b.finish();
    assert_eq!(
        inflate(&input, &opts()),
        Err(DecodeError::DistanceTooFarBack)
    );
}

#[test]
fn every_split_gives_the_same_output() {
    for (name, input, expected) in vectors().into_iter().skip(1) {
        // Two pieces, cut at every position, with small output slices.
        for cut in (0..=input.len()).step_by(97).chain([1, input.len() - 1]) {
            let mut d = Inflater::new();
            let r = drive(&mut d, input, &[cut.max(1), input.len()], &[4093]);
            assert!(r.as_ref() == Ok(&expected), "{name} cut {cut}");
            assert!(d.is_done());
            assert_eq!(d.total_out(), expected.len() as u64);
        }
    }
    // Every cut position of a short stream, and one byte at a time.
    let (input, data) = window_edge_stream();
    let small = hex("cb48cdc9c957c8409000");
    for cut in 1..small.len() {
        for out in [1, 2, 3, 17] {
            let r = drive(&mut Inflater::new(), &small, &[cut, 100], &[out]);
            assert_eq!(r.as_deref(), Ok(&b"hello hello hello"[..]));
        }
    }
    let r = drive(&mut Inflater::new(), &input, &[1], &[1]);
    assert!(r == Ok(data));
}

#[test]
fn trailing_bytes_are_not_consumed() {
    let mut input = hex("cb48cdc9c957c8409000");
    // The bytes after the stream belong to whatever follows it.
    let len = input.len();
    input.extend_from_slice(b"zz");
    let mut d = Inflater::new();
    let mut out = [0u8; 64];
    let p = d.decompress(&input, &mut out).unwrap();
    assert_eq!(p.status, Status::Done);
    assert_eq!(p.consumed, len);
    assert_eq!(&out[..p.produced], b"hello hello hello");
    // Further calls consume nothing.
    let p = d.decompress(&input[p.consumed..], &mut out).unwrap();
    assert_eq!((p.consumed, p.produced, p.status), (0, 0, Status::Done));
    assert_eq!(inflate(&input, &opts()), Err(DecodeError::TrailingData));
    d.reset();
    assert!(!d.is_done());
    assert_eq!(d.total_out(), 0);
}

#[test]
fn output_limit_is_exact() {
    for (name, input, expected) in vectors() {
        let n = expected.len() as u64;
        let exact = InflateOptions {
            max_output: Some(n),
            ..opts()
        };
        assert!(inflate(input, &exact).is_ok(), "{name}");
        assert!(drive(&mut Inflater::with_options(exact), input, &[999], &[1000]).is_ok());
        let less = InflateOptions {
            max_output: Some(n - 1),
            ..opts()
        };
        assert_eq!(
            inflate(input, &less),
            Err(DecodeError::OutputLimit),
            "{name}"
        );
        let mut d = Inflater::with_options(less);
        let r = drive(&mut d, input, &[999], &[1000]);
        assert_eq!(r, Err(DecodeError::OutputLimit), "{name}");
        // The error sticks.
        let mut out = [0u8; 8];
        assert_eq!(d.decompress(&[], &mut out), Err(DecodeError::OutputLimit));
    }
    let zero = InflateOptions {
        max_output: Some(0),
        ..opts()
    };
    assert_eq!(inflate(&[0x03, 0x00], &zero), Ok(Vec::new()));
    let hello = hex("cb48cdc9c957c8409000");
    assert_eq!(inflate(&hello, &zero), Err(DecodeError::OutputLimit));
}

#[test]
fn truncated_streams() {
    for (name, input, _) in vectors() {
        for end in [0, 1, input.len() / 2, input.len() - 1] {
            let part = &input[..end];
            assert_eq!(
                inflate(part, &opts()),
                Err(DecodeError::Truncated),
                "{name}"
            );
            let r = drive(&mut Inflater::new(), part, &[3], &[100]);
            assert_eq!(r, Err(DecodeError::Truncated), "{name}");
        }
    }
}

/// Decodes a hand-built stream at once and one byte at a time.
fn both(input: &[u8]) -> Result<Vec<u8>, DecodeError> {
    let one = inflate(input, &opts());
    let streamed = drive(&mut Inflater::new(), input, &[1], &[1]);
    assert_eq!(one, streamed);
    one
}

/// A dynamic block header with code length code lengths `pre` (in
/// symbol order 0..=18) and `hlit`, `hdist` counts.
fn dynamic(b: &mut Bits, hlit: u32, hdist: u32, pre: &[u32; 19]) {
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    b.header(true, 2)
        .put(hlit - 257, 5)
        .put(hdist - 1, 5)
        .put(19 - 4, 4);
    for &sym in &ORDER {
        b.put(pre[sym], 3);
    }
}

#[test]
fn every_error_is_reported() {
    use DecodeError::*;
    assert_eq!(both(&[0b111]), Err(InvalidBlockType));
    let mut b = Bits::new();
    b.header(true, 0).align().put(5, 16).put(0, 16);
    assert_eq!(both(&b.finish()), Err(StoredLengthMismatch));
    let mut b = Bits::new();
    b.header(true, 2).put(30, 5).put(0, 5).put(0, 4);
    assert_eq!(both(&b.finish()), Err(TooManySymbols));
    let mut b = Bits::new();
    b.header(true, 2).put(0, 5).put(30, 5).put(0, 4);
    assert_eq!(both(&b.finish()), Err(TooManySymbols));
    // An empty code length code.
    let mut b = Bits::new();
    dynamic(&mut b, 257, 1, &[0; 19]);
    assert_eq!(both(&b.finish()), Err(InvalidCodeLengths));
    // Code length code: symbols 0, 1, 16, 18 with two bits each
    // (canonical codes 00, 01, 10, 11).
    let mut pre = [0; 19];
    for s in [0, 1, 16, 18] {
        pre[s] = 2;
    }
    let mut b = Bits::new();
    dynamic(&mut b, 257, 1, &pre);
    b.code(0b10, 2).put(0, 2);
    assert_eq!(both(&b.finish()), Err(InvalidRepeat));
    // 18 repeating past the 258 lengths.
    let mut b = Bits::new();
    dynamic(&mut b, 257, 1, &pre);
    b.code(0b11, 2).put(127, 7).code(0b11, 2).put(127, 7);
    assert_eq!(both(&b.finish()), Err(InvalidRepeat));
    // All zero lengths: no end of block.
    let mut b = Bits::new();
    dynamic(&mut b, 257, 1, &pre);
    b.code(0b11, 2).put(127, 7).code(0b11, 2).put(120 - 11, 7);
    assert_eq!(both(&b.finish()), Err(MissingEndOfBlock));
    // Lengths of the literal/length symbols 256..=258 and of distance 0,
    // after 256 zero lengths.
    let tail = |b: &mut Bits, lens: [u32; 4]| {
        dynamic(b, 259, 1, &pre);
        b.code(0b11, 2)
            .put(138 - 11, 7)
            .code(0b11, 2)
            .put(118 - 11, 7);
        for len in lens {
            b.code(len, 2);
        }
    };
    // Three one-bit codes: over-subscribed.
    let mut b = Bits::new();
    tail(&mut b, [1, 1, 1, 0]);
    assert_eq!(both(&b.finish()), Err(InvalidCodeLengths));
    // A single one-bit literal/length code (end of block) and an empty
    // distance code are accepted; the unused code bit is invalid.
    let mut b = Bits::new();
    tail(&mut b, [1, 0, 0, 0]);
    b.put(0, 1);
    assert_eq!(both(&b.finish()), Ok(Vec::new()));
    let mut b = Bits::new();
    tail(&mut b, [1, 0, 0, 0]);
    b.put(1, 1);
    assert_eq!(both(&b.finish()), Err(InvalidLiteralLength));
    // An incomplete code with a two-bit code is rejected.
    let mut b = Bits::new();
    tail(&mut b, [1, 2, 0, 0]);
    assert_eq!(both(&b.finish()), Err(InvalidCodeLengths));
    // A length with an empty distance code.
    let mut b = Bits::new();
    tail(&mut b, [1, 1, 0, 0]);
    b.put(1, 1);
    assert_eq!(both(&b.finish()), Err(InvalidDistance));
    // Reserved fixed symbols.
    for sym in [286, 287] {
        let mut b = Bits::new();
        b.header(true, 1).literal(b'a').fixed_symbol(sym);
        assert_eq!(both(&b.finish()), Err(InvalidLiteralLength));
    }
    for dist in [30, 31] {
        let mut b = Bits::new();
        b.header(true, 1)
            .literal(b'a')
            .fixed_symbol(257)
            .code(dist, 5);
        assert_eq!(both(&b.finish()), Err(InvalidDistance));
    }
    let mut b = Bits::new();
    b.header(true, 1).fixed_match(3, 1);
    assert_eq!(both(&b.finish()), Err(DistanceTooFarBack));
    assert_eq!(both(&[]), Err(Truncated));
    assert_eq!(inflate(&[0x03, 0x00, 0x00], &opts()), Err(TrailingData));
    for e in [InvalidBlockType, OutputLimit, Truncated, TrailingData] {
        assert!(!e.to_string().is_empty());
    }
}

/// A decoder reused after `reset` keeps its window cells; copies from the
/// window must not carry the earlier stream's bytes into the output, not
/// even past what a call reports as produced.
#[test]
fn reset_does_not_leak_the_previous_stream() {
    let secret: Vec<u8> = (0..1000u32).map(|i| b'S' + (i % 3) as u8).collect();
    let a = Bits::new().stored(true, &secret).finish();
    let mut b = Bits::new();
    b.header(true, 1);
    for _ in 0..21 {
        b.literal(b'b');
    }
    let mut b = b.fixed_match(3, 5).end_of_block().finish();
    b.extend_from_slice(&[0; 20]);
    for history in POLICIES {
        for transfer in TRANSFERS {
            let mut d = Inflater::with_options(InflateOptions {
                history,
                transfer,
                ..InflateOptions::default()
            });
            let mut buf = [0u8; 500];
            let p = d.decompress(&a, &mut buf).unwrap();
            let q = d.decompress(&a[p.consumed..], &mut buf).unwrap();
            assert_eq!(q.status, Status::Done);
            d.reset();
            let mut first = [0u8; 20];
            let p = d.decompress(&b, &mut first).unwrap();
            assert_eq!(p.status, Status::NeedsOutput);
            let mut second = [0xee_u8; 1000];
            let q = d.decompress(&b[p.consumed..], &mut second).unwrap();
            assert_eq!(q.status, Status::Done);
            assert_eq!(&second[..q.produced], b"bbbb");
            assert!(
                second.iter().all(|c| !b"STU".contains(c)),
                "{history:?} {transfer:?}: {:?}",
                &second[..32]
            );
        }
    }
}

#[test]
fn errors_stick_and_reset_clears_them() {
    let mut d = Inflater::new();
    let mut out = [0u8; 4];
    assert_eq!(
        d.decompress(&[0b111], &mut out),
        Err(DecodeError::InvalidBlockType)
    );
    assert_eq!(
        d.decompress(&[0x03, 0x00], &mut out),
        Err(DecodeError::InvalidBlockType)
    );
    d.reset();
    let p = d.decompress(&[0x03, 0x00], &mut out).unwrap();
    assert_eq!((p.consumed, p.status), (2, Status::Done));
}

#[test]
fn policies_and_transfers_agree_on_every_vector() {
    for (name, input, expected) in vectors() {
        for (cuts, outs) in [
            (&[1usize, 2, 3][..], &[1usize, 5, 300][..]),
            (&[4096], &[33_000, 70_000]),
            (&[17], &[65_536]),
        ] {
            for r in every_config(input, cuts, outs) {
                assert!(r.as_ref() == Ok(&expected), "{name} {cuts:?} {outs:?}");
            }
        }
    }
}

fn limited(max: usize) -> InflateOptions {
    InflateOptions {
        max_output: Some(max as u64),
        ..opts()
    }
}

/// The one-shot decoder grows its output in steps and appends stored
/// blocks straight from the input. Streams of every block type that end
/// on and around its step boundaries decode like the streaming decoder,
/// and the output limit stays exact.
#[test]
fn one_shot_output_grows_across_its_steps() {
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let noise: Vec<u8> = (0..300_000)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .collect();
    let runs: Vec<u8> = (0..300_000u32)
        .map(|i| b'a' + (i / 700 % 5) as u8)
        .collect();
    let lens = [
        0, 1, 1023, 1024, 1025, 1304, 1305, 70_000, 262_143, 262_144, 262_145, 300_000,
    ];
    for (name, data) in [("noise", &noise), ("runs", &runs)] {
        for level in [0, 1, 6] {
            for len in lens {
                let data = &data[..len];
                let packed = deflate(data, Level::new(level).unwrap());
                let what = format!("{name} level {level} length {len}");
                assert!(inflate(&packed, &opts()).as_deref() == Ok(data), "{what}");
                assert!(
                    inflate(&packed, &limited(len)).as_deref() == Ok(data),
                    "{what}"
                );
                if len > 0 {
                    let less = inflate(&packed, &limited(len - 1));
                    assert_eq!(less, Err(DecodeError::OutputLimit), "{what}");
                    let half = inflate(&packed, &limited(len / 2));
                    assert_eq!(half, Err(DecodeError::OutputLimit), "{what}");
                    let cut = inflate(&packed[..packed.len() - 1], &opts());
                    assert_eq!(cut, Err(DecodeError::Truncated), "{what}");
                }
            }
        }
    }
    // Far beyond the guess from the input length.
    let long: Vec<u8> = runs.iter().copied().cycle().take(3_000_000).collect();
    let packed = deflate(&long, Level::new(1).unwrap());
    assert!(packed.len() * 100 < long.len());
    assert!(inflate(&packed, &opts()) == Ok(long.clone()));
    let streamed = drive(&mut Inflater::new(), &packed, &[packed.len()], &[1 << 16]);
    assert!(streamed == Ok(long.clone()));
    let less = inflate(&packed, &limited(long.len() - 1));
    assert_eq!(less, Err(DecodeError::OutputLimit));
}

/// Stored blocks split by the output limit, and stored blocks after an
/// unaligned block, through the one-shot decoder.
#[test]
fn one_shot_stored_blocks_respect_the_limit() {
    let data: Vec<u8> = (0..190_000u32).map(|i| (i * 7 % 253) as u8).collect();
    let mut b = Bits::new();
    b.stored(false, &data[..65_535]);
    b.header(false, 1).literal(data[65_535]).end_of_block();
    b.stored(false, &data[65_536..131_071]);
    b.stored(false, &[]);
    b.stored(true, &data[131_071..]);
    let input = b.finish();
    assert!(inflate(&input, &opts()) == Ok(data.clone()));
    for max in [0, 1, 65_534, 65_535, 65_536, 65_537, 131_071, 189_999] {
        assert_eq!(
            inflate(&input, &limited(max)),
            Err(DecodeError::OutputLimit),
            "{max}"
        );
    }
    assert!(inflate(&input, &limited(190_000)) == Ok(data));
    for end in [1, 5, 6, 1000, 65_540, 65_545, input.len() - 1] {
        let r = inflate(&input[..end], &opts());
        assert_eq!(r, Err(DecodeError::Truncated), "{end}");
    }
}

/// Streaming through output buffers smaller than the fast loop's margin
/// and around it: the exact tail loop, matches cut by the end of the
/// output, and window copies that wrap around the ring, under every
/// growth policy and transfer, decode like the one-shot decoder.
#[test]
fn small_outputs_and_window_copies_match_one_shot() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let block: Vec<u8> = (0..32_768)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .collect();
    // Matches 32 KiB back, the farthest the window reaches.
    let mut far = block.repeat(3);
    for k in (40_000..far.len()).step_by(997) {
        far[k] ^= 0x55;
    }
    for (name, data) in [("text", text(60_000, 3)), ("far", far)] {
        for level in [1, 6, 9] {
            let packed = deflate(&data, Level::new(level).unwrap());
            assert!(inflate(&packed, &opts()) == Ok(data.clone()), "{name}");
            for (cuts, outs) in [
                (&[packed.len()][..], &[4096usize][..]),
                (&[packed.len()], &[279, 280, 281, 1, 300]),
                (&[packed.len()], &[16, 17, 15, 258, 259]),
                (&[999], &[1000, 3]),
            ] {
                for r in every_config(&packed, cuts, outs) {
                    let what = format!("{name} level {level} {cuts:?} {outs:?}");
                    assert!(r.as_ref() == Ok(&data), "{what}");
                }
            }
        }
    }
}

/// The code lengths decode alike whether eight bytes at a time or byte
/// by byte, invalid repeats included.
#[test]
fn code_length_errors_with_input_to_spare() {
    let mut pre = [0; 19];
    for s in [0, 1, 16, 18] {
        pre[s] = 2;
    }
    let mut first = Bits::new();
    dynamic(&mut first, 257, 1, &pre);
    first.code(0b10, 2).put(0, 2);
    let mut past = Bits::new();
    dynamic(&mut past, 257, 1, &pre);
    past.code(0b11, 2).put(127, 7).code(0b11, 2).put(127, 7);
    // 16 after some lengths, repeating past the end.
    let mut late = Bits::new();
    dynamic(&mut late, 257, 1, &pre);
    late.code(0b11, 2).put(127, 7).code(0b11, 2).put(105, 7);
    late.code(0b01, 2).code(0b10, 2).put(3, 2);
    for mut b in [first, past, late] {
        let input = b.finish();
        for pad in [0, 1, 7, 8, 9, 40] {
            let mut padded = input.clone();
            padded.resize(input.len() + pad, 0);
            assert_eq!(both(&padded), Err(DecodeError::InvalidRepeat), "{pad}");
        }
    }
}
