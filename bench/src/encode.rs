//! One fresh raw encoder per message, driven by scripts/encode.py.
//! A process measures one case so different builds can be interleaved.

use std::hint::black_box;
use std::time::{Duration, Instant};
use std::{env, fs};

use titanium_press::deflate::{Deflater, Level};

use crate::alloc::snapshot;
use crate::codecs::{COMPRESSORS, ONE_SHOT, Wrap};

pub(crate) fn run() {
    let mut args = env::args().skip(2);
    let path = args.next().expect("input path");
    let level: u8 = args.next().expect("level").parse().expect("numeric level");
    let name = args.next().expect("codec");
    let ms: u64 = args
        .next()
        .expect("milliseconds")
        .parse()
        .expect("duration");
    let data = fs::read(path).expect("read input");
    let &(_, encode) = COMPRESSORS.iter().find(|(s, _)| *s == name).expect("codec");
    assert!(level <= 9 && (name != "libdeflate" || level > 0));
    let before = snapshot();
    if name == "titanium-press" {
        black_box(Deflater::new(Level::new(level).expect("level")));
    }
    let state = snapshot();
    let packed = encode(&data, level, Wrap::Raw);
    let after = snapshot();
    let decoder = if name == "titanium-press" {
        "zlib-rs"
    } else {
        "titanium-press"
    };
    let &(_, decode) = ONE_SHOT
        .iter()
        .find(|(s, _)| *s == decoder)
        .expect("decoder");
    let decoded = decode(&packed, data.len(), Wrap::Raw).expect("decode");
    assert_eq!(decoded.as_slice(), data.as_slice());
    drop(decoded);
    let bytes = packed.len();
    drop(packed);
    let duration = Duration::from_millis(ms);
    let mut runs = 0_u64;
    let start = Instant::now();
    if ms > 0 {
        loop {
            black_box(encode(black_box(&data), level, Wrap::Raw));
            runs += 1;
            if start.elapsed() >= duration {
                break;
            }
        }
    }
    let elapsed = start.elapsed().as_nanos();
    println!(
        "{},{bytes},{},{},{},{},{runs},{elapsed}",
        data.len(),
        state.0 - before.0,
        state.1 - before.1,
        after.0 - state.0,
        after.1 - state.1
    );
}
