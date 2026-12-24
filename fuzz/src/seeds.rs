//! Starting inputs for each target, generated rather than committed.
//!
//! `cargo test` runs every harness over its seeds on the stable toolchain;
//! `cargo run --example seed_corpus` writes them to `corpus/<target>/` for
//! `cargo fuzz`. `scripts/fuzz/plan.py check` keeps [`TARGETS`] in step
//! with `targets.toml` and the `[[bin]]` targets of `Cargo.toml`.

use titanium_press::deflate::{self, Deflater, Level};
use titanium_press::{gzip, zlib};

use crate::input::{put_field, put_short_field};
use crate::stream::Encoder;

/// A target name, its harness and its seeds.
pub type Target = (&'static str, fn(&[u8]), fn() -> Vec<Vec<u8>>);

/// Every fuzz target.
pub const TARGETS: &[Target] = &[
    ("format_detect", crate::format_detect, format_detect),
    ("inflate", crate::inflate, inflate),
    ("zlib_decode", crate::zlib_decode, zlib_decode),
    ("gzip_decode", crate::gzip_decode, gzip_decode),
    (
        "deflate_roundtrip",
        crate::deflate_roundtrip,
        deflate_roundtrip,
    ),
    (
        "deflate_segments",
        crate::deflate_segments,
        deflate_segments,
    ),
    ("inflate_accel", crate::inflate_accel, inflate_accel),
    ("deflate_accel", crate::deflate_accel, deflate_accel),
    (
        "inflate_parallel",
        crate::inflate_parallel,
        inflate_parallel,
    ),
    ("brotli_decode", crate::brotli_decode, brotli_decode),
    (
        "brotli_roundtrip",
        crate::brotli_roundtrip,
        brotli_roundtrip,
    ),
    ("brotli_parallel", crate::brotli_parallel, brotli_parallel),
    ("io_adapters", crate::io_adapters, io_adapters),
    ("pool_contexts", crate::pool_contexts, pool_contexts),
];

fn format_detect() -> Vec<Vec<u8>> {
    [
        &b""[..],
        b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x03",
        b"\x78\x9c\x03\x00\x00\x00\x00\x01",
        b"\x28\xb5\x2f\xfd\x24\x00\x01\x00\x00",
        b"\xfd7zXZ\x00\x00\x04\xe6\xd6\xb4\x46",
        b"BZh91AY&SY",
        b"\x04\x22\x4d\x18\x64\x40\xa7",
        b"gzip",
        b"zstd",
    ]
    .iter()
    .map(|s| s.to_vec())
    .collect()
}

/// Sample data: text with repeats, a run, a counter and a few bytes of
/// noise, `len` bytes long.
fn sample(len: usize) -> Vec<u8> {
    let text = b"the window of a match is a literal stream; ";
    let mut state = 0x2545_f491_u32;
    (0..len)
        .map(|i| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            match (i / 512) % 4 {
                0 => text[i % text.len()],
                1 => b'z',
                2 => (i / 3) as u8,
                _ => state as u8,
            }
        })
        .collect()
}

/// Random numbers.
fn noise(len: usize) -> impl Iterator<Item = u32> {
    let mut state = 0x9e37_79b9_u32;
    (0..len).map(move |_| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    })
}

/// Random hexadecimal digits. After a block of them, the encoder does
/// not take the shortest matches.
fn digits(len: usize) -> Vec<u8> {
    noise(len)
        .map(|n| b"0123456789abcdef"[n as usize % 16])
        .collect()
}

/// The streams the decoder seeds wrap: (level, data).
fn payloads() -> Vec<(Level, Vec<u8>)> {
    vec![
        (Level::DEFAULT, Vec::new()),
        (Level::DEFAULT, b"hello hello hello".to_vec()),
        (Level::NONE, sample(300)),
        (Level::FASTEST, sample(3000)),
        (Level::BEST, sample(40_000)),
    ]
}

/// The option bytes of `stream::inflate_options` (history policy, window
/// transfer, limit kind and the limit) for seed number `i`.
fn options(i: usize) -> Vec<u8> {
    let mut out = vec![i as u8 % 4, i as u8 / 2 % 2];
    match i % 3 {
        0 => out.push(0),
        1 => out.extend_from_slice(&[2, 0xff, 0x00]),
        _ => out.push(3),
    }
    out
}

/// Input piece and output slice sizes for seed number `i`.
fn splits(out: &mut Vec<u8>, i: usize) {
    let patterns: [(&[u8], &[u8]); 3] = [(&[], &[]), (&[1, 7, 0], &[0, 3, 255]), (&[200], &[1])];
    let (ins, outs) = patterns[i % patterns.len()];
    put_short_field(out, ins);
    put_short_field(out, outs);
}

fn inflate() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for (i, (level, data)) in payloads().into_iter().enumerate() {
        let mut seed = options(i);
        splits(&mut seed, i);
        seed.push(level.get());
        seed.extend_from_slice(&deflate::deflate(&data, level));
        seeds.push(seed);
    }
    // Output over a limit of 100 bytes.
    let mut seed = vec![1, 1, 1, 100];
    splits(&mut seed, 1);
    seed.push(1);
    seed.extend_from_slice(&deflate::deflate(&sample(3000), Level::FASTEST));
    seeds.push(seed);
    // Matches into a preset dictionary, which raw DEFLATE decoding lacks.
    let mut seed = options(0);
    splits(&mut seed, 0);
    seed.push(6);
    let mut deflater = deflate::Deflater::with_dictionary(Level::DEFAULT, &sample(200));
    deflater.write(&sample(100), &mut seed);
    deflater.finish(&mut seed);
    seeds.push(seed);
    seeds
}

fn zlib_decode() -> Vec<Vec<u8>> {
    let dictionary = sample(600);
    let mut seeds = Vec::new();
    for (i, (level, data)) in payloads().into_iter().enumerate() {
        let mut seed = options(i);
        let stream = if i % 2 == 1 {
            seed.push(1);
            put_field(&mut seed, &dictionary);
            let mut encoder = zlib::Encoder::with_dictionary(level, &dictionary);
            let mut stream = Vec::new();
            encoder.write(&data, &mut stream);
            encoder.finish(&mut stream);
            stream
        } else {
            seed.push(0);
            zlib::compress(&data, level)
        };
        splits(&mut seed, i);
        seed.push(level.get());
        seed.extend_from_slice(&stream);
        seeds.push(seed);
    }
    seeds
}

fn gzip_decode() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for (i, (level, data)) in payloads().into_iter().enumerate() {
        let mut seed = options(i);
        // Multi-member, default field limits.
        seed.extend_from_slice(&[0, 0xff, 0xff, 0xff]);
        splits(&mut seed, i);
        seed.push(level.get());
        let mut stream = if i % 2 == 1 {
            let mut encoder = gzip::Encoder::builder()
                .mtime(1_700_000_000)
                .os(3)
                .name(b"notes.txt")
                .unwrap()
                .comment(b"a comment")
                .unwrap()
                .header_crc(true)
                .build(level);
            let mut stream = Vec::new();
            encoder.write(&data, &mut stream);
            encoder.finish(&mut stream);
            stream
        } else {
            gzip::compress(&data, level)
        };
        if i == 3 {
            // A second member.
            stream.extend_from_slice(&gzip::compress(b"second member", Level::FASTEST));
        }
        seed.extend_from_slice(&stream);
        seeds.push(seed);
    }
    seeds
}

fn deflate_roundtrip() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for container in 0u8..3 {
        for (i, level) in [0u8, 1, 4, 9].into_iter().enumerate() {
            let mut seed = vec![container, level, i as u8 * 3];
            put_short_field(&mut seed, [[].as_slice(), &[1, 50, 0], &[255, 7], &[3]][i]);
            put_short_field(&mut seed, [[].as_slice(), &[0b101], &[], &[0xff]][i]);
            match container {
                1 => {
                    seed.push(i as u8 % 2);
                    if i % 2 == 1 {
                        put_short_field(&mut seed, b"the window of a match");
                    }
                }
                2 => {
                    seed.push([0, 7, 2, 5][i]);
                    if i != 0 {
                        seed.extend_from_slice(&[0, 1, 2, 3, 3]);
                    }
                    if i == 1 || i == 2 {
                        put_short_field(&mut seed, b"name\0rest");
                    }
                    if i == 1 || i == 3 {
                        put_short_field(&mut seed, b"comment");
                    }
                }
                _ => {}
            }
            seed.extend_from_slice(&sample(1000 * i));
            seeds.push(seed);
        }
    }
    seeds
}

fn deflate_segments() -> Vec<Vec<u8>> {
    // Few, and two of them short: a run compresses the last 64 KiB of a
    // segment twice, and `cargo test` also runs the truncations of these.
    let cases: [(u8, &[u8], Vec<u8>, usize); 4] = [
        (1, &[255, 7], sample(8000), 5000),
        (2, &[30], sample(30), 20),
        (6, &[1, 50, 0], digits(8000), 5000),
        (9, &[], sample(1), 0),
    ];
    let mut seeds = Vec::new();
    for (level, sizes, data, cut) in cases {
        let mut seed = vec![level - 1, 0];
        put_short_field(&mut seed, sizes);
        let (before, after) = data.split_at(cut);
        put_field(&mut seed, before);
        seed.extend_from_slice(after);
        seeds.push(seed);
    }
    seeds
}

/// Appends 16-bit sizes as the 8-bit length-prefixed field of big-endian
/// sizes that `inflate_accel` reads.
fn put_sizes(out: &mut Vec<u8>, sizes: &[u16]) {
    let bytes: Vec<u8> = sizes.iter().flat_map(|s| s.to_be_bytes()).collect();
    put_short_field(out, &bytes);
}

fn inflate_accel() -> Vec<Vec<u8>> {
    let dictionary = sample(600);
    let in_sizes: [&[u16]; 4] = [&[], &[1, 7, 300], &[16, 4096], &[2000]];
    let out_sizes: [&[u16]; 4] = [&[], &[0, 2, 257], &[2999, 31], &[63]];
    let mut seeds = Vec::new();
    for (i, (level, data)) in payloads().into_iter().enumerate() {
        for container in 0..3u8 {
            let k = i + usize::from(container);
            // Streams compressed here (mode 0) and data the harness
            // compresses (mode 1), corrupts (2) or truncates (4).
            for mode in [0u8, 1, 3, 5] {
                let mut seed = vec![container];
                seed.extend_from_slice(&options(k));
                seed.extend_from_slice(&[mode, level.get()]);
                let dict = container == 1 && k % 2 == 1;
                if container == 1 {
                    seed.push(u8::from(dict));
                    if dict {
                        put_short_field(&mut seed, &dictionary[..255]);
                    }
                }
                put_sizes(&mut seed, in_sizes[k % 4]);
                put_sizes(&mut seed, out_sizes[(k + usize::from(mode)) % 4]);
                seed.extend_from_slice(&(0x9e37_79b9_7f4a_7c15_u64 << k).to_be_bytes());
                // Two corruptions, then the truncation length.
                seed.extend_from_slice(&[2, 0, 40, 0x10, 0x01, 0x00, 0x81]);
                seed.extend_from_slice(&[0x02, 0x00]);
                if mode == 0 {
                    let stream = match container {
                        0 => deflate::deflate(&data, level),
                        1 if dict => {
                            let mut encoder =
                                zlib::Encoder::with_dictionary(level, &dictionary[..255]);
                            let mut stream = Vec::new();
                            encoder.write(&data, &mut stream);
                            encoder.finish(&mut stream);
                            stream
                        }
                        1 => zlib::compress(&data, level),
                        _ => gzip::compress(&data, level),
                    };
                    seed.extend_from_slice(&stream);
                } else {
                    // Fewer bytes: the harness expands copies.
                    seed.extend_from_slice(&data[..data.len().min(4000)]);
                    seed.extend_from_slice(&[0xc3, 40, b'x', 0xff, 200]);
                }
                seeds.push(seed);
            }
        }
    }
    seeds
}

fn inflate_parallel() -> Vec<Vec<u8>> {
    let sizes: [&[u16]; 4] = [&[999], &[1, 300, 5000], &[20_000], &[]];
    let mut seeds = Vec::new();
    for (i, data) in [sample(9000), digits(3000), sample(1), sample(30_000)]
        .into_iter()
        .enumerate()
    {
        for container in 0..3u8 {
            // Data the harness compresses (mode 1), corrupts (2), truncates
            // (4), doubles (8) or compresses twice (16), and a stream with
            // flushes (0).
            for mode in [1u8, 3, 5, 9, 17, 0] {
                let k = i + usize::from(container);
                let mut seed = vec![container, k as u8];
                match k % 4 {
                    0 => seed.extend_from_slice(&[1, 0x00, 0xc0, 0x00]),
                    1 => seed.push(191 + container),
                    _ => seed.push(0),
                }
                seed.extend_from_slice(&[mode, 1 + 2 * k as u8, 15 * u8::from(i < 3), 11]);
                put_sizes(&mut seed, sizes[(i + usize::from(mode)) % 4]);
                // Three corruptions, then the truncation length.
                seed.extend_from_slice(&[0, 5, 40, 0x10, 0, 90, 0x00, 0x81, 1, 2, 3, 4]);
                seed.extend_from_slice(&[0, 0x40, 0x00]);
                if mode == 0 {
                    let level = Level::DEFAULT;
                    let mut encoder = match container {
                        0 => Encoder::Raw(Deflater::new(level)),
                        1 => Encoder::Zlib(zlib::Encoder::new(level)),
                        _ => Encoder::Gzip(gzip::Encoder::new(level)),
                    };
                    for piece in data.chunks(700) {
                        encoder.write(piece, &mut seed);
                        encoder.flush(&mut seed);
                    }
                    encoder.finish(&mut seed);
                } else {
                    seed.extend_from_slice(&data);
                }
                seeds.push(seed);
            }
        }
    }
    let stream = almost_a_marker();
    for threads in 0..3 {
        let mut seed = vec![0, threads];
        seed.resize(seed.len() + 21, 0);
        seed.extend_from_slice(&stream);
        seeds.push(seed);
    }
    seeds
}

/// A stream with a place that looks like the end of a marker. The decoder
/// gets there after a block, but the last bit before it already starts the
/// next block, the last one. A decoder that starts there instead reads the
/// rest as a block that others follow.
fn almost_a_marker() -> Vec<u8> {
    let stored = |out: &mut Vec<u8>, data: &[u8]| {
        let len = data.len() as u16;
        out.push(0);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(data);
    };
    // More than a window, with markers.
    let mut out = Vec::new();
    for data in digits(36_000).chunks(700) {
        stored(&mut out, data);
        stored(&mut out, &[]);
    }
    let mut bits = Vec::new();
    let mut put = |value: u32, n: u32| {
        bits.extend((0..n).map(|i| (value >> i) as u8 & 1));
        bits.len()
    };
    // A dynamic block with codes for 257 literals and one distance.
    put(0b100, 3);
    put(0, 10);
    put(15, 4);
    // The lengths up to 12 have codes of 4 bits, the others of 5 bits.
    let order = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    for len in order {
        put(4 + u32::from(len > 12), 3);
    }
    // The 15 letters from `a` on: a zero bit after more and more ones. The
    // end of the block is 15 ones.
    for symbol in 0..258 {
        let len: u32 = match symbol {
            97..112 => symbol - 96,
            256 => 15,
            257 => 1,
            _ => 0,
        };
        let (code, n) = if len > 12 { (len + 13, 5) } else { (len, 4) };
        put(code.reverse_bits() >> (32 - n), n);
    }
    // So much that a thread looks for a marker from within the block on.
    for _ in 0..2500 {
        put(0x0fff, 13);
    }
    // The four bytes: two of zeros, the end of the block and one more bit.
    while put(0, 1) % 8 != 0 {}
    put(0, 16);
    put(0x7fff, 15);
    put(1, 1);
    let bytes = bits.chunks(8);
    out.extend(bytes.map(|bits| bits.iter().rev().fold(0, |byte, bit| byte << 1 | bit)));
    stored(&mut out, &digits(9000));
    out
}

fn deflate_accel() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for container in 0u8..3 {
        for level in 0u8..10 {
            let i = usize::from(level);
            let mut seed = vec![container, level, level % 4];
            put_short_field(
                &mut seed,
                [[].as_slice(), &[1, 50, 0], &[255, 7], &[3]][i % 4],
            );
            put_short_field(&mut seed, [[].as_slice(), &[0b101], &[], &[0xff]][i % 4]);
            seed.extend_from_slice(&(0x9e37_79b9_7f4a_7c15_u64 << i).to_be_bytes());
            if container == 1 {
                seed.push(level % 2);
                if level % 2 == 1 {
                    put_short_field(&mut seed, &sample(2000)[1500..1700]);
                }
            }
            seed.extend_from_slice(&sample(500 + 1500 * (i % 5)));
            seeds.push(seed);
        }
    }
    seeds
}

/// Brotli streams: those of a reference encoder at quality 11 (an empty
/// one, runs, a sentence, and short words between small numbers, with
/// context maps), and one with every other part of the format. The last one
/// has stored bytes, metadata, and two block types in each category.
const BROTLI: [&[u8]; 5] = [
    &[0x3b],
    &[
        0x1b, 0x07, 0x02, 0xf8, 0xa5, 0xf0, 0xf2, 0xea, 0x20, 0xc6, 0x0a, 0x00, 0x04, 0x04, 0xc0,
        0x5b, 0x01,
    ],
    &[
        0x1b, 0x1c, 0x01, 0x60, 0x44, 0xb7, 0x79, 0x7c, 0x87, 0x2e, 0x14, 0xaa, 0x49, 0x2b, 0x24,
        0x5b, 0x9e, 0x58, 0x80, 0x50, 0x5f, 0x69, 0x1c, 0xc5, 0x13, 0xda, 0xed, 0x82, 0x09, 0x4c,
        0x86, 0xe3, 0xe9, 0xe6, 0x18, 0x28, 0x62, 0x31, 0x1b, 0x2c, 0xf2, 0xc3, 0x19, 0x2b, 0x9f,
        0x5e, 0x40, 0x98, 0x7a, 0xa0, 0xf7, 0xea, 0x96, 0xad, 0xa3, 0xe6, 0x71, 0x3d, 0x73, 0x3f,
        0x3b, 0xe5, 0x5c, 0xa8, 0x41, 0xce, 0x7c, 0x63, 0x43, 0x8a, 0x81, 0xa2, 0x45, 0xb8, 0xce,
        0x7d, 0xa3, 0x4c, 0xa4, 0x3d, 0xfc, 0x81, 0xee, 0xc7, 0x97, 0x88, 0x0b, 0x87, 0xa9, 0x03,
        0xa6, 0x63, 0xad, 0x07, 0x43, 0x0c, 0xe1, 0x0e, 0x16, 0x0c, 0xb2, 0x0b, 0xe9, 0xd0, 0x76,
        0x02,
    ],
    &[
        0x1b, 0x59, 0x0a, 0x10, 0x1e, 0x09, 0x36, 0x2e, 0xd2, 0x33, 0xfd, 0xde, 0x08, 0x95, 0xde,
        0x00, 0x02, 0x01, 0x39, 0x03, 0x00, 0xdc, 0x60, 0x18, 0xcb, 0x02, 0xe8, 0x87, 0xc7, 0x7e,
        0x3a, 0xcb, 0xca, 0xe1, 0xb7, 0xd0, 0x18, 0xdb, 0xc3, 0x8a, 0x36, 0x65, 0xb6, 0x65, 0x4a,
        0x50, 0x0a, 0xc9, 0xbd, 0x1f, 0x66, 0xbe, 0x32, 0x0c, 0xa1, 0x0c, 0x4a, 0xb3, 0x3b, 0x13,
        0x87, 0x25, 0x2d, 0x73, 0x98, 0xc1, 0xa3, 0x98, 0xc4, 0x72, 0xdb, 0x1e, 0x82, 0xd9, 0x19,
        0x0c, 0x04, 0xa6, 0x1f, 0x08, 0xef, 0xbc, 0x70, 0x81, 0xf0, 0xe1, 0x02, 0x81, 0xff, 0x26,
        0x81, 0x00, 0x40, 0x02, 0x49, 0x06, 0xb8, 0x92, 0xfa, 0x1d, 0xcc, 0x64, 0x0d, 0xc7, 0xbc,
        0xd8, 0xe7, 0x60, 0x86, 0x90, 0xeb, 0x15, 0x14, 0x21, 0x5c, 0x8b, 0x01, 0x0a, 0x76, 0x32,
        0x02, 0x5b, 0x21, 0x1d, 0xc9, 0x63, 0xf4, 0x1c, 0x87, 0x77, 0x2b, 0xc5, 0xcc, 0x86, 0x90,
        0xc9, 0xcc, 0x24, 0x77, 0xcc, 0xca, 0xdd, 0x18, 0x94, 0xb0, 0x24, 0xc4, 0x3b, 0xe0, 0x95,
        0x09, 0x04, 0x24, 0x00, 0x07, 0x60, 0x71, 0x8c, 0x43, 0x63, 0xe3, 0x1b, 0x87, 0x70, 0x05,
        0x46, 0x72, 0xeb, 0x80, 0xa7, 0x6c, 0xbc, 0xd2, 0x65, 0x0d, 0x21, 0x72, 0x25, 0xc1, 0x68,
        0xe6, 0x37, 0xc0, 0x64, 0x1e, 0x5d, 0x4e, 0x21, 0x50, 0x14, 0x63, 0x22, 0x26, 0x1a, 0x38,
        0x10, 0x69, 0xc9, 0x30, 0x62, 0xf3, 0x83, 0xf2, 0x4b, 0x4d, 0xfa, 0xcd, 0x80, 0x27, 0xf1,
        0x4e, 0x93, 0x60, 0x43, 0x34, 0xae, 0x92, 0x79, 0x39, 0x0d, 0x00, 0xe3, 0x6e, 0xe0, 0xfa,
        0xa1, 0xd7, 0xa2, 0xfc, 0x13, 0x10, 0xda, 0x16, 0x10, 0x2c, 0xc0, 0xce, 0xab, 0x9d, 0x39,
        0x26, 0x9d, 0x8e, 0x04, 0x41, 0x1f, 0x1d, 0x16, 0x3e, 0x2f, 0x01, 0xb1, 0x04, 0x71, 0xe6,
        0x50, 0x82, 0x0b, 0x0f, 0xc5, 0x2c, 0x1f, 0x99, 0x41, 0x35, 0xa1, 0x2c, 0x12, 0x62, 0x6d,
        0xf0, 0x27, 0x40, 0x66, 0x92, 0x06, 0xaa, 0x27, 0xc7, 0xc9, 0x62, 0x52, 0xab, 0xfc, 0x7a,
        0x68, 0xce, 0xef, 0x04, 0x93, 0xca, 0xa9, 0xab, 0x7d, 0x11, 0xa4, 0xd0, 0x74, 0xe7, 0x33,
        0x2a, 0x14, 0xce, 0x0f, 0x43, 0x46, 0x4d, 0x52, 0x46, 0x71, 0xb4, 0x78, 0x1a, 0x4f, 0x2d,
        0xc3, 0xa3, 0x50, 0x3b, 0x7f, 0x57, 0x44, 0x59, 0x4c, 0xb7, 0x23, 0xdc, 0xd8, 0x65, 0xa0,
        0x56, 0xa7, 0x0f, 0x8a, 0x7c, 0x55, 0x14, 0x1e, 0x45, 0x1c, 0x7a, 0x41, 0xc7, 0x8d, 0xcc,
        0x20, 0x6d, 0x35, 0x7f, 0xa5, 0x7f, 0x76, 0x83, 0xa6, 0x9e, 0xa8, 0x8a, 0xee, 0xe5, 0xe7,
        0x42, 0x50, 0xdc, 0x8a, 0xfe, 0x59, 0x8e, 0xdd, 0xbb, 0x43, 0xfe, 0x29,
    ],
    &[
        0x90, 0x00, 0x10, 0x61, 0x62, 0x63, 0x64, 0x65, 0x61, 0x62, 0x63, 0x64, 0x65, 0xd6, 0x00,
        0x6d, 0x65, 0x74, 0x61, 0xd0, 0x00, 0x10, 0x54, 0xd5, 0xf7, 0x55, 0xd5, 0x3f, 0x11, 0x11,
        0x55, 0xf5, 0x7d, 0x55, 0xf5, 0x2f, 0x22, 0x22, 0xa2, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa,
        0xaa, 0xaa, 0xaa, 0x0a, 0x05, 0x55, 0xf5, 0x7d, 0x55, 0xf5, 0x4f, 0x44, 0x44, 0x55, 0x7d,
        0x5f, 0x55, 0xfd, 0x8b, 0x88, 0x88, 0xa8, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa,
        0xaa, 0x42, 0x41, 0x55, 0x7d, 0x5f, 0x55, 0xfd, 0x13, 0x11, 0x51, 0x55, 0xdf, 0x57, 0x55,
        0xff, 0x22, 0x22, 0x22, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0x50,
        0x21, 0x03, 0x55, 0xf5, 0x7d, 0x55, 0xf5, 0x8f, 0x44, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11,
        0x11, 0x11, 0x11, 0x11, 0x51, 0x5d, 0xd7, 0x75, 0x5d, 0xd7, 0x75, 0x5d, 0xd7, 0x75, 0x5d,
        0xd7, 0x75, 0x5d, 0xd7, 0x75, 0x9d, 0x40, 0x55, 0x7d, 0x5f, 0x55, 0xfd, 0x23, 0x5a, 0xa2,
        0xaa, 0xbe, 0xaf, 0xaa, 0xfe, 0xff, 0xe1, 0x1f, 0xfe, 0xe1, 0x1f, 0xfe, 0xe1, 0x1f, 0xfe,
        0xe1, 0x1f, 0xbe, 0x89, 0x88, 0xa8, 0xaa, 0xef, 0xab, 0xaa, 0xff, 0x7f, 0xf8, 0x87, 0x7f,
        0xf8, 0x87, 0x7f, 0xf8, 0x87, 0x7f, 0xf8, 0x87, 0x6f, 0x22, 0x22, 0xaa, 0xea, 0xfb, 0xaa,
        0xea, 0xff, 0x1f, 0xfe, 0xe1, 0x1f, 0xfe, 0xe1, 0x1f, 0xfe, 0xe1, 0x1f, 0xfe, 0xe1, 0x9b,
        0x88, 0x88, 0xaa, 0xfa, 0xbe, 0xaa, 0xfa, 0xff, 0x87, 0x7f, 0xf8, 0x87, 0x7f, 0xf8, 0x87,
        0x7f, 0xf8, 0x87, 0x7f, 0xf8, 0x87, 0x7f, 0xf8, 0x87, 0x6f, 0xfa, 0xa5, 0x3f, 0xfa, 0x25,
        0xaa, 0xea, 0xfb, 0xaa, 0xea, 0xff, 0x1f, 0xfe, 0xe1, 0x1f, 0xfe, 0xe1, 0x1f, 0xfe, 0xe1,
        0x1f, 0xfe, 0xe1, 0x1f, 0xfe, 0xe1, 0x1f, 0xbe, 0xe9, 0x97, 0xfe, 0xe8, 0x97, 0xa8, 0xaa,
        0xef, 0xab, 0xaa, 0x7f, 0xa2, 0x7f, 0xf8, 0xa0, 0x0f, 0xfe, 0x67, 0xaa, 0xea, 0xfb, 0xaa,
        0xea, 0x9f, 0xe8, 0x1f, 0x3e, 0xe8, 0x83, 0xff, 0x79, 0x14, 0x8a, 0x26, 0x0e, 0x1a, 0x47,
        0x8d, 0xf3, 0xa2, 0xff, 0x01,
    ],
];

fn brotli_decode() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for (i, stream) in BROTLI.into_iter().enumerate() {
        for limit in [&[0][..], &[1, 30], &[2, 1, 0]] {
            let mut seed = limit.to_vec();
            // How much of the stream the decoder takes before its reset.
            seed.extend_from_slice(&[0, 31 * i as u8]);
            splits(&mut seed, i);
            seed.extend_from_slice(stream);
            seeds.push(seed);
        }
    }
    seeds
}

fn brotli_roundtrip() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for level in 0u8..12 {
        let i = usize::from(level) % 4;
        // The repeat count and the threads.
        let mut seed = vec![level, [0, 11, 3, 31][i], level];
        put_short_field(&mut seed, [[].as_slice(), &[1, 50, 0], &[255, 7], &[3]][i]);
        put_short_field(&mut seed, [[].as_slice(), &[0b101], &[], &[0xff]][i]);
        seed.extend_from_slice(&sample([5000, 3000, 0, 700][i]));
        seeds.push(seed);
    }
    seeds
}

fn brotli_parallel() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    // Data the harness compresses (mode 1), corrupts (2), truncates (4) or
    // doubles (8), a bit more than one stripe of the level.
    for (i, level) in [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 1, 1, 1]
        .into_iter()
        .enumerate()
    {
        let mut seed = vec![level];
        match i % 3 {
            0 => seed.extend_from_slice(&[1, 0x00, 0xc0, 0x00]),
            1 => seed.push(191 + level % 2),
            _ => seed.push(0),
        }
        seed.extend_from_slice(&[[1, 3, 5, 9][(i + i / 12) % 4], level, 9]);
        // Three corruptions, then the truncation length.
        seed.extend_from_slice(&[0, 5, 40, 0x10, 0, 90, 0x00, 0x81, 1, 2, 3, 4]);
        seed.extend_from_slice(&[0, 0x40, 0x00]);
        let len = match level {
            0..5 => 5000,
            5..10 => 3500,
            _ => 6700,
        };
        seed.extend_from_slice(&sample(len));
        seeds.push(seed);
    }
    // Data that the encoder stores, so that the metadata behind a stripe
    // starts with a byte. The stream ends there (32), or it has no end (64),
    // or the bytes that change are near there (16).
    for mode in [1 | 32, 1 | 64, 1 | 2 | 16] {
        let mut seed = vec![1, 0, mode, 1, 9];
        seed.extend_from_slice(&[0, 0, 0, 1, 1, 0, 1, 1, 2, 0, 5, 1, 0, 0, 0]);
        seed.extend(noise(5000).map(|n| (n >> 8) as u8));
        seeds.push(seed);
    }
    for stream in BROTLI {
        let mut seed = vec![0; 20];
        seed.extend_from_slice(stream);
        seeds.push(seed);
    }
    seeds
}

fn io_adapters() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for (i, (level, data)) in payloads().into_iter().enumerate() {
        for container in 0u8..3 {
            for encode in [false, true] {
                let mut seed = vec![container, u8::from(encode)];
                seed.extend_from_slice(&options(i));
                // The source or sink, then the reader or writer.
                put_short_field(&mut seed, [[].as_slice(), &[1, 50, 0], &[255, 7]][i % 3]);
                seed.push([0, 0b0101_0110, 0xff][i % 3]);
                put_short_field(&mut seed, [[].as_slice(), &[3, 200], &[0]][i % 3]);
                seed.push(0);
                seed.push(level.get());
                seed.push([0, 0b101][usize::from(container) % 2]);
                match (encode, container) {
                    (true, _) => seed.extend_from_slice(&data),
                    (_, 0) => seed.extend_from_slice(&deflate::deflate(&data, level)),
                    (_, 1) => seed.extend_from_slice(&zlib::compress(&data, level)),
                    _ => seed.extend_from_slice(&gzip::compress(&data, level)),
                }
                if i == 1 {
                    // Bytes after the stream.
                    seed.extend_from_slice(b"rest");
                }
                seeds.push(seed);
            }
        }
    }
    seeds
}

fn pool_contexts() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for (i, (_, data)) in payloads().into_iter().enumerate() {
        // Streams of every kind, one after another on the same contexts.
        let mut seed = vec![(i % 3) as u8];
        for step in 0..12u8 {
            let container = step % 3;
            let level = step.wrapping_mul(3).wrapping_add(i as u8) % 10;
            let data = &data[..data.len().min(3000 * usize::from(step % 4 + 1))];
            seed.push(container);
            seed.push(step / 2);
            put_short_field(
                &mut seed,
                [[].as_slice(), &[1, 50, 0]][usize::from(step) % 2],
            );
            if step % 2 == 0 {
                seed.push(level);
                seed.push([0, 0, 0b101][i % 3]);
                seed.push(step % 4);
                put_field(&mut seed, data);
            } else {
                seed.extend_from_slice(&options(i));
                put_short_field(&mut seed, [[].as_slice(), &[9, 0]][i % 2]);
                let level = Level::new(level).unwrap_or_default();
                let stream = match container {
                    0 => deflate::deflate(data, level),
                    1 => zlib::compress(data, level),
                    _ => gzip::compress(data, level),
                };
                put_field(&mut seed, &stream);
            }
        }
        seeds.push(seed);
    }
    seeds
}
