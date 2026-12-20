//! Starting inputs for each target, generated rather than committed.
//!
//! `cargo test` runs every harness over its seeds on the stable toolchain;
//! `cargo run --example seed_corpus` writes them to `corpus/<target>/` for
//! `cargo fuzz`. `scripts/fuzz/plan.py check` keeps [`TARGETS`] in step
//! with `targets.toml` and the `[[bin]]` targets of `Cargo.toml`.

use titanium_press::deflate::{self, Level};
use titanium_press::{gzip, zlib};

use crate::input::{put_field, put_short_field};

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
