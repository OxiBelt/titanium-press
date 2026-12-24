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
    ("zstd_decode", crate::zstd_decode, zstd_decode),
    ("zstd_roundtrip", crate::zstd_roundtrip, zstd_roundtrip),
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
    ("zstd_parallel", crate::zstd_parallel, zstd_parallel),
    ("bzip2_decode", crate::bzip2_decode, bzip2_decode),
    ("bzip2_parallel", crate::bzip2_parallel, bzip2_parallel),
    ("bzip2_roundtrip", crate::bzip2_roundtrip, bzip2_roundtrip),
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

/// Random hexadecimal digits. After a block of them, the encoder does
/// not take the shortest matches.
fn digits(len: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            b"0123456789abcdef"[state as usize % 16]
        })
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

/// Frames of the reference library, from the tests of the crate, and small
/// ones by hand.
fn zstd_decode() -> Vec<Vec<u8>> {
    const DATA: [&[u8]; 4] = [
        include_bytes!("../../crates/titanium-press/tests/data/zstd/fast.zst"),
        include_bytes!("../../crates/titanium-press/tests/data/zstd/small-window.zst"),
        include_bytes!("../../crates/titanium-press/tests/data/zstd/flushed.zst"),
        // A raw and an RLE block, then a skippable frame.
        b"\x28\xb5\x2f\xfd\x00\x00\x18\x00\x00abc\x03\x10\x00d\x50\x2a\x4d\x18\x01\0\0\0x",
    ];
    const DICTIONARY: &[u8] =
        include_bytes!("../../crates/titanium-press/tests/data/zstd/dictionary");
    const WITH_DICTIONARY: &[u8] =
        include_bytes!("../../crates/titanium-press/tests/data/zstd/with-dictionary.zst");
    let mut seeds: Vec<Vec<u8>> = DATA
        .iter()
        .enumerate()
        .map(|(i, frame)| {
            // The limits are 1 MiB for the output and 8 MiB for the window.
            let mut seed = vec![3, 13, 0, 0];
            splits(&mut seed, i);
            seed.extend_from_slice(frame);
            seed
        })
        .collect();
    let mut seed = vec![3, 13, 0, 3];
    put_field(&mut seed, DICTIONARY);
    splits(&mut seed, 1);
    seed.extend_from_slice(WITH_DICTIONARY);
    seeds.push(seed);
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

/// Streams of bzip2 1.0.8, in hexadecimal digits.
const BZIP2: [&str; 5] = [
    // Nothing.
    "425a683117724538509000000000",
    // `hello hello hello`.
    "425a68393141592653599e625bfe000002910040000244a000211460668291ef23470bb9229c2848\
     4f312dff00",
    // Runs of 3, 4, 255 and 600 equal bytes.
    "425a6831314159265359c615a4cf0000014300c00001003f800008200021b4a327a210030a997e54\
     3b9843468d6bbf177245385090c615a4cf",
    // Text, twice.
    "425a6835314159265359f7886ac60000149b8040050008080033449e2020007050d34c0005509346\
     834694c964b025c29265a6175cc25125de09361494967cb3b5286e87a87ae1f3c694ba1d211869f8\
     bb9229c28487bc435630",
    // The 256 byte values, in an order that leaves long codes.
    "425a683131415926535900dc4f100000017ffffffffffffffdff797b94f17fccd765bf9d7b38f76f\
     bdeeecb7e3df4adbdf55d7b000f8820d01a68001a000c8034d01a01a01a000034d06806803468346\
     8d0069a6801a34f50d18d11ea6264f537a53691034346806101a0d0302000d01a640680c0203269a\
     00001a609a698203268c8346100064308699035540c86d468068064681a0d36a0d00000683403434\
     34001a032064680000007a80000d0000268f02cbcbe092c24dcdbd8c31028804b28321919854c634\
     85ad6111a043683a455b8048e4300d8ef7405d4d6bb05af03fae8f04720fa3f523d058807cef2c26\
     081b0f30609054208507e18438b9891c3160e151a0ec70d4d3911242f6503f4a8961d8cf388ecebc\
     e7ddc5874c05ad0bfe8215547a28b3e77d131446874cacba969593e2f0ecd51a36016553e6772a4d\
     e2dbb48130fa85f05080c02a546f2b45b8f7ec138ed011944865a98604cf72204a719f2f01b66a0f\
     af56c4afbc775ba0130ae1f5a3a8111ca0fbc28f6b96b482560645547337cc356fcb39c934778188\
     6475692a5e659d210045d50209f1f85f4b88614bfca96c06431ec5483a2425d7c5b23f1a64eff7eb\
     568597502e624c34e300e8e5a488b09918d0e38edbfc5dc914e1424003713c40",
];

/// Those streams, and all of them, one after the other.
fn bzip2_streams() -> Vec<Vec<u8>> {
    let mut streams: Vec<Vec<u8>> = BZIP2
        .iter()
        .map(|digits| {
            (0..digits.len() / 2)
                .map(|i| u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).unwrap())
                .collect()
        })
        .collect();
    streams.push(streams.concat());
    streams
}

fn bzip2_decode() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for (i, stream) in bzip2_streams().iter().enumerate() {
        for limit in [&[0][..], &[1, 100], &[2, 3, 0x89]] {
            let mut seed = vec![[0, 4, 1][i % 3]];
            seed.extend_from_slice(limit);
            splits(&mut seed, i);
            seed.extend_from_slice(stream);
            seeds.push(seed);
        }
    }
    seeds
}

fn bzip2_parallel() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for (i, stream) in bzip2_streams().iter().enumerate() {
        // As it is, with another limit, changed and cut, one stream only.
        for (mode, limit, change, cut) in [
            (0, &[0][..], 0, 0),
            (1, &[1, 0, 9, 0], 0, 0),
            (2, &[190], 0, 0),
            (3, &[0], 0x10, 0),
            (1, &[0], 0, 9),
            (6, &[0], 0, 0),
        ] {
            let mut seed = vec![mode];
            seed.extend_from_slice(limit);
            seed.push([3, 11, 31][i % 3]);
            seed.extend_from_slice(&[1, 40, change, 0, 77, 0, 2, 13, change]);
            seed.extend_from_slice(&[0, cut]);
            seed.extend_from_slice(stream);
            seeds.push(seed);
        }
    }
    seeds
}

fn bzip2_roundtrip() -> Vec<Vec<u8>> {
    /// The level, the form of the data and how often it is repeated, then the
    /// piece sizes, the flushes and the data.
    type Case<'a> = ([u8; 3], &'a [u8], &'a [u8], Vec<u8>);
    let runs = [
        (b'a', 3),
        (b'b', 4),
        (b'a', 5),
        (b'c', 255),
        (b'b', 1),
        (b'c', 255),
        (b'c', 1),
        (b'a', 254),
        (b'a', 200),
    ];
    let all: Vec<u8> = (0..=255).collect();
    let cases: [Case<'_>; 6] = [
        ([9, 0, 1], &[], &[], Vec::new()),
        ([6, 0, 4], &[1, 4, 0], &[0b101], b"abracadabra".to_vec()),
        ([1, 1, 6], &[], &[], runs.map(|(b, len)| [b, len]).concat()),
        ([1, 1, 4], &[7, 255, 0], &[0b10], vec![b'x', 255]),
        ([1, 0, 2], &[200, 0], &[], sample(3000)),
        ([2, 0, 1], &[], &[], [all, digits(2000)].concat()),
    ];
    let mut seeds = Vec::new();
    for (i, ([level, form, repeat], sizes, flushes, data)) in cases.into_iter().enumerate() {
        let mut seed = vec![level - 1, i as u8, form, repeat - 1];
        put_short_field(&mut seed, sizes);
        put_short_field(&mut seed, flushes);
        seed.extend_from_slice(&data);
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

/// Data for each level of the Zstandard encoder, some of it in pieces, with
/// flushes or a checksum.
fn zstd_roundtrip() -> Vec<Vec<u8>> {
    (0..12)
        .map(|i| {
            let mut seed = vec![i, i % 4, i / 4];
            put_short_field(
                &mut seed,
                [&[][..], &[100, 7], &[0; 60]][usize::from(i) % 3],
            );
            seed.extend(sample(3000 * usize::from(i) + 20));
            seed
        })
        .collect()
}

/// Data that is compressed at different levels, with flushes, damage and
/// copies, and frames of the reference library.
fn zstd_parallel() -> Vec<Vec<u8>> {
    const FRAMES: [&[u8]; 2] = [
        include_bytes!("../../crates/titanium-press/tests/data/zstd/fast.zst"),
        include_bytes!("../../crates/titanium-press/tests/data/zstd/flushed.zst"),
    ];
    let mut seeds = Vec::new();
    for i in 0..12_u8 {
        // Data (mode 1), corrupted (2), truncated (4), doubled (8) and with
        // a checksum (16).
        let mode = [1, 17, 25, 1, 19, 5][usize::from(i % 6)];
        let mut seed = vec![i, [0, 0, 191, 0, 60, 0][usize::from(i % 6)], mode, i, i];
        put_short_field(
            &mut seed,
            [&[][..], &[200; 100], &[9; 250]][usize::from(i) % 3],
        );
        // Three corruptions, then the truncation length.
        seed.extend_from_slice(&[9, 40, 0x10, 90, 0x00, 0x81, 2, 3, 4, 0x20, 0x00]);
        seed.extend(sample(20_000 + 2000 * usize::from(i)));
        seeds.push(seed);
    }
    for frame in FRAMES {
        let mut seed = vec![1, 0, 0, 0, 0];
        put_short_field(&mut seed, &[]);
        seed.extend_from_slice(&[0; 11]);
        seed.extend_from_slice(frame);
        seeds.push(seed);
    }
    seeds
}
