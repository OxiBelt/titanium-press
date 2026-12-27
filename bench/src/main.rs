//! Benchmarks titanium-press's DEFLATE, zlib and gzip codecs against
//! zlib-rs (through flate2), miniz_oxide and libdeflate, and runs the
//! history-window experiments that the Lean research proposed.
//!
//! ```text
//! titanium-press-bench [--corpus PATH]... [--out FILE.csv]
//!     [--only EXPERIMENT]... [--min-time SECONDS] [--quick]
//!     [--accel accelerated|portable]
//! ```
//!
//! Each `--corpus` is a file or a directory (its regular files, not
//! recursive). Without one, a synthetic corpus is generated. Results go
//! to the CSV file (default `results.csv`) and a summary to standard
//! output. The experiments are `compress`, `decompress`, `stream`,
//! `containers`, `history`, `small` and `checksum`; see README.md.
//! `--accel portable` runs titanium-press with its portable code only
//! (`titanium_press::accel::Policy::PORTABLE`).

mod alloc;
mod checksums;
mod codecs;
#[cfg(feature = "dictionary")]
mod dictionary;
mod encode;
mod experiments;
mod threads;
mod timing;

use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{env, fs, process};

use alloc::Counting;
use timing::Budget;
use titanium_press::accel::{self, Family, Policy};

#[global_allocator]
static GLOBAL: Counting = Counting;

/// One input file.
pub(crate) struct Input {
    pub(crate) name: String,
    pub(crate) data: Vec<u8>,
}

/// One result row.
pub(crate) struct Row {
    pub(crate) experiment: &'static str,
    pub(crate) file: String,
    pub(crate) size: usize,
    pub(crate) implementation: String,
    pub(crate) mode: String,
    pub(crate) parameter: String,
    pub(crate) compressed: usize,
    pub(crate) mb_per_s: f64,
    pub(crate) best_mb_per_s: f64,
    pub(crate) runs: usize,
    pub(crate) alloc_bytes: u64,
}

/// The run configuration.
pub(crate) struct Config {
    pub(crate) budget: Budget,
    pub(crate) quick: bool,
}

const EXPERIMENTS: &[&str] = &[
    "compress",
    "decompress",
    "stream",
    "containers",
    "history",
    "small",
    "checksum",
    #[cfg(feature = "dictionary")]
    "dictionary",
];

fn usage() -> ! {
    eprintln!(
        "usage: titanium-press-bench [--corpus PATH]... [--out FILE.csv] \
         [--only {}]... [--min-time SECONDS] [--quick] \
         [--accel accelerated|portable]",
        EXPERIMENTS.join("|")
    );
    process::exit(2)
}

fn main() {
    match env::args().nth(1).as_deref() {
        Some("--encode") => return encode::run(),
        Some("--threads") => return threads::run(),
        Some("--lz4") => return threads::lz4::run(),
        _ => {}
    }
    let mut corpus: Vec<PathBuf> = Vec::new();
    let mut out = PathBuf::from("results.csv");
    let mut only: Vec<String> = Vec::new();
    let mut min_time = 1.0f64;
    let mut quick = false;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--corpus" => corpus.push(args.next().unwrap_or_else(|| usage()).into()),
            "--out" => out = args.next().unwrap_or_else(|| usage()).into(),
            "--only" => only.push(args.next().unwrap_or_else(|| usage())),
            "--min-time" => {
                min_time = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            "--quick" => quick = true,
            "--accel" => match args.next().as_deref() {
                Some("accelerated") => accel::set_policy(Policy::ACCELERATED),
                Some("portable") => accel::set_policy(Policy::PORTABLE),
                _ => usage(),
            },
            _ => usage(),
        }
    }
    if only.iter().any(|o| !EXPERIMENTS.contains(&o.as_str())) {
        usage();
    }
    let inputs = if corpus.is_empty() {
        synthetic()
    } else {
        load(&corpus)
    };
    if quick {
        min_time = min_time.min(0.2);
    }
    let config = Config {
        budget: Budget {
            min_runs: 3,
            max_runs: if quick { 5 } else { 50 },
            min_time: Duration::from_secs_f64(min_time),
        },
        quick,
    };
    eprintln!(
        "{} input files, {} bytes",
        inputs.len(),
        inputs.iter().map(|i| i.data.len()).sum::<usize>()
    );
    let backends: Vec<String> = Family::ALL
        .iter()
        .map(|&f| format!("{f:?}: {}", accel::backend(f)))
        .collect();
    eprintln!("titanium-press backends: {}", backends.join(", "));
    println!("titanium-press backends: {}", backends.join(", "));
    let mut rows = Vec::new();
    for &experiment in EXPERIMENTS {
        if !only.is_empty() && !only.iter().any(|o| o == experiment) {
            continue;
        }
        eprintln!("== {experiment}");
        let new = experiments::run(experiment, &inputs, &config);
        experiments::summarize(experiment, &new);
        rows.extend(new);
    }
    if let Err(e) = write_csv(&out, &rows) {
        eprintln!("cannot write {}: {e}", out.display());
        process::exit(1);
    }
    eprintln!("wrote {} rows to {}", rows.len(), out.display());
}

fn load(paths: &[PathBuf]) -> Vec<Input> {
    let mut files = Vec::new();
    for path in paths {
        if path.is_dir() {
            let Ok(entries) = fs::read_dir(path) else {
                continue;
            };
            let mut found: Vec<PathBuf> = entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .collect();
            found.sort();
            files.extend(found);
        } else {
            files.push(path.clone());
        }
    }
    files
        .into_iter()
        .filter_map(|p| {
            let data = fs::read(&p).ok()?;
            let name = p.file_name().map_or_else(
                || p.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            (!data.is_empty()).then_some(Input { name, data })
        })
        .collect()
}

/// A deterministic synthetic corpus: English-like text, a mix of runs and
/// copies, and random bytes, 4 MiB each.
fn synthetic() -> Vec<Input> {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let words = [
        "the",
        "of",
        "and",
        "to",
        "in",
        "is",
        "compression",
        "window",
        "history",
        "stream",
        "decoder",
        "encoder",
        "block",
        "huffman",
        "length",
        "distance",
        "literal",
        "match",
    ];
    let n = 4 << 20;
    let mut text = Vec::with_capacity(n + 16);
    while text.len() < n {
        text.extend_from_slice(words[(next() % words.len() as u64) as usize].as_bytes());
        text.push(if next() % 12 == 0 { b'\n' } else { b' ' });
    }
    text.truncate(n);
    let mut mixed = Vec::with_capacity(n + 300);
    while mixed.len() < n {
        match next() % 3 {
            0 => mixed.extend(std::iter::repeat_n(
                (next() & 0xff) as u8,
                (next() % 200) as usize,
            )),
            1 if mixed.len() > 40_000 => {
                let d = 1 + (next() % 32_000) as usize;
                let l = 3 + (next() % 255) as usize;
                for _ in 0..l {
                    mixed.push(mixed[mixed.len() - d]);
                }
            }
            _ => mixed.extend((0..(next() % 64)).map(|_| (next() & 0x3f) as u8)),
        }
    }
    mixed.truncate(n);
    let random: Vec<u8> = (0..n / 8).flat_map(|_| next().to_le_bytes()).collect();
    vec![
        Input {
            name: "synthetic-text".into(),
            data: text,
        },
        Input {
            name: "synthetic-mixed".into(),
            data: mixed,
        },
        Input {
            name: "synthetic-random".into(),
            data: random,
        },
    ]
}

fn write_csv(path: &Path, rows: &[Row]) -> std::io::Result<()> {
    let mut s = String::from(
        "experiment,file,size,implementation,mode,parameter,compressed,mb_per_s,best_mb_per_s,runs,alloc_bytes\n",
    );
    for r in rows {
        s.push_str(&format!(
            "{},{},{},{},{},{},{},{:.2},{:.2},{},{}\n",
            r.experiment,
            r.file,
            r.size,
            r.implementation,
            r.mode,
            r.parameter,
            r.compressed,
            r.mb_per_s,
            r.best_mb_per_s,
            r.runs,
            r.alloc_bytes
        ));
    }
    fs::write(path, s)
}
