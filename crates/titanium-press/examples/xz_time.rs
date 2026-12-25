//! Research: the time and the size of xz calls, with the public functions
//! only, so that it also builds with other versions of the crate.
//!
//! ```text
//! xz_time encode LEVEL,.. THREADS,.. FILE
//! xz_time decode THREADS,.. FILE.xz..
//! ```
//!
//! It goes through all combinations once and prints one line for each.
use std::num::NonZeroUsize;
use std::time::Instant;
use titanium_press::xz::{self, DecodeOptions, Level};

fn numbers(list: &str) -> Vec<usize> {
    list.split(',').map(|n| n.parse().unwrap()).collect()
}

fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let name = |path: &str| path.rsplit('/').next().unwrap().to_string();
    match &words[0][..] {
        "encode" => {
            let input = std::fs::read(&words[3]).unwrap();
            for level in numbers(&words[1]) {
                for threads in numbers(&words[2]) {
                    let level = Level::new(level as u8).unwrap();
                    let count = NonZeroUsize::new(threads).unwrap();
                    let start = Instant::now();
                    let out = xz::compress_parallel(&input, level, count);
                    let ms = start.elapsed().as_secs_f64() * 1e3;
                    println!(
                        "encode,{},{level:?},{threads},{ms:.2},{}",
                        name(&words[3]),
                        out.len()
                    );
                }
            }
        }
        "decode" => {
            let files: Vec<_> = words[2..]
                .iter()
                .map(|path| (name(path), std::fs::read(path).unwrap()))
                .collect();
            let options = DecodeOptions::default();
            for threads in numbers(&words[1]) {
                for (name, data) in &files {
                    let count = NonZeroUsize::new(threads).unwrap();
                    let start = Instant::now();
                    let out = xz::decompress_parallel(data, &options, count).unwrap();
                    let ms = start.elapsed().as_secs_f64() * 1e3;
                    println!("decode,{name},{threads},{ms:.2},{}", out.len());
                }
            }
        }
        _ => panic!("encode or decode"),
    }
}
