//! gzip decoder tests: header fields and their limits, the header CRC,
//! multiple members, trailers and split invariance.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use common::{Bits, HELLO, drive, gzip_header, gzip_member, text};
use titanium_press::checksum::Crc32;
use titanium_press::deflate::{
    DecodeError, HistoryPolicy, InflateOptions, Level, Status, WindowTransfer, deflate,
};
use titanium_press::gzip::{Decoder, GzipOptions, Header, decompress, decompress_with};

const HELLO_TEXT: &[u8] = b"hello hello hello";

fn opts() -> InflateOptions {
    InflateOptions::default()
}

/// Every streaming configuration decodes `input` like the one-shot
/// decoder.
fn check_all(input: &[u8], gzip: GzipOptions, expected: &Result<Vec<u8>, DecodeError>) {
    assert_eq!(
        &decompress_with(input, &opts(), &gzip),
        expected,
        "one-shot"
    );
    for history in [
        HistoryPolicy::Eager,
        HistoryPolicy::Powers,
        HistoryPolicy::Minimax,
        HistoryPolicy::Terminal,
    ] {
        for transfer in [WindowTransfer::Compact, WindowTransfer::Every] {
            let o = InflateOptions {
                history,
                transfer,
                ..opts()
            };
            for (cuts, outs) in [
                (&[1usize][..], &[1usize][..]),
                (&[2, 9], &[3, 40_000]),
                (&[input.len()], &[1 << 20]),
            ] {
                let mut d = Decoder::with_gzip_options(o, gzip);
                let r = drive(&mut d, input, cuts, outs);
                assert_eq!(&r, expected, "{history:?} {transfer:?} {cuts:?} {outs:?}");
            }
        }
    }
}

fn hello_member() -> Vec<u8> {
    gzip_member(&gzip_header(0, None, None, None, false), &HELLO, HELLO_TEXT)
}

#[test]
fn python_member_decodes() {
    // `gzip.GzipFile(filename="hello.txt", mtime=0)` in Python.
    let mut input = gzip_header(0, None, Some(b"hello.txt"), None, false);
    input[8] = 2;
    input[9] = 0xff;
    input.extend_from_slice(&HELLO);
    input.extend_from_slice(&[0x80, 0x88, 0xf9, 0xe5, 0x11, 0, 0, 0]);
    check_all(&input, GzipOptions::default(), &Ok(HELLO_TEXT.to_vec()));
    let big = text(70_000, 1);
    let raw = include_bytes!("data/text-dynamic.deflate");
    let member = gzip_member(&gzip_header(7, None, None, None, false), raw, &big);
    check_all(&member, GzipOptions::default(), &Ok(big));
}

#[test]
fn header_fields_are_reported() {
    let extra = b"AB\x02\x00hi";
    let header = gzip_header(
        0x1234_5678,
        Some(extra),
        Some(b"name.txt"),
        Some(b"a comment"),
        true,
    );
    let mut input = gzip_member(&header, &HELLO, HELLO_TEXT);
    input[3] |= 1; // FTEXT
    let n = header.len() - 2;
    let crc = Crc32::checksum(&input[..n]) as u16;
    input[n..n + 2].copy_from_slice(&crc.to_le_bytes());
    check_all(&input, GzipOptions::default(), &Ok(HELLO_TEXT.to_vec()));
    for cut in 1..input.len() {
        let mut d = Decoder::new();
        let r = drive(&mut d, &input, &[cut, input.len()], &[7]);
        assert_eq!(r.as_deref(), Ok(HELLO_TEXT), "cut {cut}");
        let h = d.header().unwrap();
        assert_eq!(h.mtime, 0x1234_5678);
        assert_eq!(h.os, 3);
        assert_eq!(h.extra.as_deref(), Some(&extra[..]));
        assert_eq!(h.name.as_deref(), Some(&b"name.txt"[..]));
        assert_eq!(h.comment.as_deref(), Some(&b"a comment"[..]));
        assert!(h.text && h.header_crc);
    }
    let mut d = Decoder::new();
    drive(&mut d, &hello_member(), &[100], &[100]).unwrap();
    let mut plain = Header::default();
    plain.os = 3;
    assert_eq!(d.header(), Some(&plain));
}

#[test]
fn header_errors() {
    use DecodeError::*;
    let defaults = GzipOptions::default();
    let good = hello_member();
    check_all(b"\x1f\x8c", defaults, &Err(NotGzip));
    check_all(b"x", defaults, &Err(NotGzip));
    let mut bad = good.clone();
    bad[2] = 7;
    check_all(&bad, defaults, &Err(UnsupportedMethod));
    let mut bad = good.clone();
    bad[3] = 0x20;
    check_all(&bad, defaults, &Err(ReservedFlags));
    check_all(&good[..5], defaults, &Err(Truncated));
    check_all(&[], defaults, &Err(Truncated));
    // Field limits.
    let member = |extra: Option<&[u8]>, name: Option<&[u8]>, comment: Option<&[u8]>| {
        gzip_member(
            &gzip_header(0, extra, name, comment, false),
            &HELLO,
            HELLO_TEXT,
        )
    };
    let small = GzipOptions {
        max_extra: 4,
        max_name: 4,
        max_comment: 4,
        ..defaults
    };
    let ok = Ok(HELLO_TEXT.to_vec());
    check_all(
        &member(Some(b"1234"), Some(b"1234"), Some(b"1234")),
        small,
        &ok,
    );
    check_all(
        &member(Some(b"12345"), None, None),
        small,
        &Err(HeaderFieldTooLong),
    );
    check_all(
        &member(None, Some(b"12345"), None),
        small,
        &Err(HeaderFieldTooLong),
    );
    check_all(
        &member(None, None, Some(b"12345")),
        small,
        &Err(HeaderFieldTooLong),
    );
    // An unterminated name longer than the limit fails before the input
    // ends; within the limit it is truncated.
    let mut long = gzip_header(0, None, Some(b""), None, false);
    long.pop();
    long.extend_from_slice(&[b'n'; 70_000]);
    check_all(&long, defaults, &Err(HeaderFieldTooLong));
    check_all(&long[..1000], defaults, &Err(Truncated));
}

/// The CRC-32 byte table and its inverse by top byte.
fn crc_tables() -> ([u32; 256], [u8; 256]) {
    let mut table = [0u32; 256];
    let mut inverse = [0u8; 256];
    for (b, slot) in table.iter_mut().enumerate() {
        let mut c = b as u32;
        for _ in 0..8 {
            c = if c & 1 == 1 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            };
        }
        *slot = c;
        inverse[(c >> 24) as usize] = b as u8;
    }
    (table, inverse)
}

/// The fixed header bytes whose CRC register (before the final
/// inversion) is `target`: the MTIME bytes are solved for, the way the
/// Lean construction bridges a fixed prefix and suffix.
fn header_reaching(flags: u8, target: u32) -> Vec<u8> {
    let (table, inverse) = crc_tables();
    let head = [0x1f, 0x8b, 8, flags];
    let tail = [0u8, 3];
    let step = |r: u32, b: u8| (r >> 8) ^ table[((r ^ u32::from(b)) & 0xff) as usize];
    // The register before the tail bytes.
    let mut r = target;
    for &b in tail.iter().rev() {
        let j = inverse[(r >> 24) as usize];
        r = ((r ^ table[usize::from(j)]) << 8) | u32::from(j ^ b);
    }
    // The table indices of the four MTIME steps, then the bytes.
    let mut start = !0u32;
    for &b in &head {
        start = step(start, b);
    }
    let mut js = [0u8; 4];
    for k in (0..4).rev() {
        let j = inverse[(r >> 24) as usize];
        js[k] = j;
        r = (r ^ table[usize::from(j)]) << 8;
    }
    let mut h = head.to_vec();
    let mut s = start;
    for &j in &js {
        let b = ((s ^ u32::from(j)) & 0xff) as u8;
        h.push(b);
        s = step(s, b);
    }
    h.extend_from_slice(&tail);
    let mut check = !0u32;
    for &b in &h {
        check = step(check, b);
    }
    assert_eq!(check, target);
    h
}

/// The header CRC witness: two header states that differ only in their
/// high byte agree in the low 16 bits of the CRC after zero or one more
/// byte, and differ after two. A reader that kept only 16 bits of the
/// state at the end of the fixed header would accept a wrong FHCRC.
#[test]
fn header_crc_needs_the_full_state() {
    const FHCRC_FNAME: u8 = 0x0a;
    let a = header_reaching(FHCRC_FNAME, 0);
    let b = header_reaching(FHCRC_FNAME, 0x0100_0000);
    let crc16 = |h: &[u8]| Crc32::checksum(h) as u16;
    let with = |fixed: &[u8], name: &[u8], crc: u16| {
        let mut h = fixed.to_vec();
        h.extend_from_slice(name);
        h.extend_from_slice(&crc.to_le_bytes());
        gzip_member(&h, &HELLO, HELLO_TEXT)
    };
    let field = |fixed: &[u8], name: &[u8]| {
        let mut h = fixed.to_vec();
        h.extend_from_slice(name);
        crc16(&h)
    };
    // One byte after the fixed header (an empty name): the fields agree.
    assert_eq!(field(&a, b"\0"), field(&b, b"\0"));
    // Two bytes (the name "\x01"): they differ.
    let (ca, cb) = (field(&a, b"\x01\0"), field(&b, b"\x01\0"));
    assert_ne!(ca, cb);
    let ok = Ok(HELLO_TEXT.to_vec());
    let defaults = GzipOptions::default();
    check_all(&with(&a, b"\0", field(&a, b"\0")), defaults, &ok);
    check_all(&with(&b, b"\0", field(&a, b"\0")), defaults, &ok);
    check_all(&with(&a, b"\x01\0", ca), defaults, &ok);
    check_all(&with(&b, b"\x01\0", cb), defaults, &ok);
    let wrong = Err(DecodeError::HeaderChecksumMismatch {
        expected: ca,
        actual: cb,
    });
    let input = with(&b, b"\x01\0", ca);
    check_all(&input, defaults, &wrong);
    // In particular with a cut right after the fixed header.
    let r = drive(&mut Decoder::new(), &input, &[10, 1, 1], &[64]);
    assert_eq!(r, wrong);
}

#[test]
fn members_are_concatenated_with_fresh_history() {
    let big = text(20_000, 7);
    let raw = include_bytes!("data/text-fixed.deflate");
    let mut input = hello_member();
    input.extend_from_slice(&gzip_member(
        &gzip_header(1, None, Some(b"x"), None, true),
        raw,
        &big,
    ));
    // An empty member: a final empty fixed block.
    input.extend_from_slice(&gzip_member(
        &gzip_header(2, None, None, None, false),
        &[3, 0],
        b"",
    ));
    input.extend_from_slice(&hello_member());
    let mut expected = HELLO_TEXT.to_vec();
    expected.extend_from_slice(&big);
    expected.extend_from_slice(HELLO_TEXT);
    check_all(&input, GzipOptions::default(), &Ok(expected.clone()));
    for cut in (1..input.len()).step_by(13) {
        let r = drive(&mut Decoder::new(), &input, &[cut, 50, 4000], &[1, 3000]);
        assert!(r.as_ref() == Ok(&expected), "cut {cut}");
    }
    let mut d = Decoder::new();
    let r = drive(&mut d, &input, &[input.len()], &[1 << 20]);
    assert!(r.is_ok());
    assert_eq!(d.header().unwrap().mtime, 0);
    assert_eq!(d.total_out(), expected.len() as u64);
    // A match into the previous member is out of range.
    let mut b = Bits::new();
    b.header(true, 1).fixed_match(3, 1).end_of_block();
    let mut two = hello_member();
    two.extend_from_slice(&gzip_member(
        &gzip_header(0, None, None, None, false),
        &b.finish(),
        b"ooo",
    ));
    check_all(
        &two,
        GzipOptions::default(),
        &Err(DecodeError::DistanceTooFarBack),
    );
}

#[test]
fn single_member_mode_and_trailing_data() {
    let mut input = hello_member();
    let n = input.len();
    input.extend_from_slice(&hello_member());
    let single = GzipOptions {
        multi_member: false,
        ..GzipOptions::default()
    };
    assert_eq!(
        decompress_with(&input, &opts(), &single),
        Err(DecodeError::TrailingData)
    );
    let mut d = Decoder::with_gzip_options(opts(), single);
    let mut out = [0u8; 64];
    let p = d.decompress(&input, &mut out).unwrap();
    assert_eq!((p.consumed, p.produced, p.status), (n, 17, Status::Done));
    let p = d.decompress(&input[n..], &mut out).unwrap();
    assert_eq!((p.consumed, p.status), (0, Status::Done));
    assert!(d.is_done());
    // Bytes after a member that are not a gzip header.
    for garbage in [&b"z"[..], b"\0\0\0\0", b"\x1fz"] {
        let mut bad = hello_member();
        bad.extend_from_slice(garbage);
        check_all(
            &bad,
            GzipOptions::default(),
            &Err(DecodeError::TrailingData),
        );
    }
    // A partial magic is a truncated member.
    let mut part = hello_member();
    part.push(0x1f);
    check_all(&part, GzipOptions::default(), &Err(DecodeError::Truncated));
    assert_eq!(
        decompress(&hello_member(), &opts()).as_deref(),
        Ok(HELLO_TEXT)
    );
}

#[test]
fn trailer_errors() {
    let good = hello_member();
    let n = good.len();
    let crc = Crc32::checksum(HELLO_TEXT);
    let mut bad = good.clone();
    bad[n - 8] ^= 1;
    check_all(
        &bad,
        GzipOptions::default(),
        &Err(DecodeError::ChecksumMismatch {
            expected: crc ^ 1,
            actual: crc,
        }),
    );
    let mut bad = good.clone();
    bad[n - 4] = 18;
    check_all(
        &bad,
        GzipOptions::default(),
        &Err(DecodeError::LengthMismatch {
            expected: 18,
            actual: 17,
        }),
    );
    for end in [n - 8, n - 1] {
        check_all(
            &good[..end],
            GzipOptions::default(),
            &Err(DecodeError::Truncated),
        );
    }
    for e in [
        DecodeError::NotGzip,
        DecodeError::LengthMismatch {
            expected: 1,
            actual: 2,
        },
        DecodeError::HeaderChecksumMismatch {
            expected: 1,
            actual: 2,
        },
        DecodeError::DictionaryRequired { id: 3 },
    ] {
        assert!(!e.to_string().is_empty());
    }
}

#[test]
fn output_limit_spans_members() {
    let mut input = hello_member();
    input.extend_from_slice(&hello_member());
    for (max, ok) in [(34, true), (33, false), (17, false), (0, false)] {
        let o = InflateOptions {
            max_output: Some(max),
            ..opts()
        };
        let one = decompress(&input, &o);
        let streamed = drive(&mut Decoder::with_options(o), &input, &[5], &[4]);
        assert_eq!(one, streamed, "{max}");
        assert_eq!(one.is_ok(), ok, "{max}");
        if !ok {
            assert_eq!(one, Err(DecodeError::OutputLimit));
        }
    }
}

/// Many tiny members decode in time linear in their number: the one-shot
/// decoder must not size every member's buffer from the whole input.
#[test]
fn many_empty_members_decode_quickly() {
    // An empty member: header, the empty fixed block, CRC-32 and size 0.
    let member: [u8; 20] = [
        0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0x03, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    let stream = member.repeat(50_000);
    let start = std::time::Instant::now();
    let data = decompress(&stream, &InflateOptions::default());
    assert_eq!(data, Ok(Vec::new()));
    assert!(
        start.elapsed() < std::time::Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );
}

fn member_of(data: &[u8]) -> Vec<u8> {
    let raw = deflate(data, Level::DEFAULT);
    gzip_member(&gzip_header(0, None, None, None, false), &raw, data)
}

/// An honest size field sizes the output once: the vector is not
/// regrown, so its capacity stays close to the output.
#[test]
fn honest_size_field_reserves_once() {
    for n in [1_000, 300_000, 3_000_000] {
        let data = text(n, 7);
        let out = decompress(&member_of(&data), &opts()).unwrap();
        assert!(out == data);
        assert!(out.capacity() < n + 4096, "{n}: {}", out.capacity());
    }
}

/// The one-shot decoder takes the size field at the end of the input as a
/// hint for the first member only: a wrong one changes nothing but the
/// trailer check, and the output limit holds whatever it claims.
#[test]
fn size_field_is_only_a_hint() {
    let data = text(200_000, 5);
    let member = member_of(&data);
    let n = data.len() as u32;
    for claim in [0, 1, n / 2, n - 1, n + 1, n * 4, 1 << 30, u32::MAX] {
        let mut lying = member.clone();
        let at = lying.len() - 4;
        lying[at..].copy_from_slice(&claim.to_le_bytes());
        let mismatch = Err(DecodeError::LengthMismatch {
            expected: claim,
            actual: n,
        });
        assert_eq!(decompress(&lying, &opts()), mismatch, "{claim}");
        for max in [0, 1, u64::from(n) / 2, u64::from(n) - 1] {
            let o = InflateOptions {
                max_output: Some(max),
                ..opts()
            };
            let r = decompress(&lying, &o);
            assert_eq!(r, Err(DecodeError::OutputLimit), "{claim} {max}");
        }
    }
    // The size field of the last member misleads the first one.
    let tiny = member_of(b"tiny");
    let runs = vec![b'r'; 3_000_000];
    for parts in [
        [&data[..], b"tiny"],
        [b"tiny", &data[..]],
        [&runs[..], b"tiny"],
        [b"tiny", &runs[..]],
    ] {
        let mut input = member_of(parts[0]);
        input.extend_from_slice(&member_of(parts[1]));
        let r = decompress(&input, &opts()).unwrap();
        assert!(r == [parts[0], parts[1]].concat());
    }
    assert_eq!(decompress(&tiny, &opts()).as_deref(), Ok(&b"tiny"[..]));
}
