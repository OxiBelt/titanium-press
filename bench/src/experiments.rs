//! The experiments. Every output is verified before it is timed.

use std::hint::black_box;
use std::process;

use titanium_press::deflate::{HistoryPolicy, InflateOptions, WindowTransfer};

use crate::codecs::{self, COMPRESSORS, ONE_SHOT, SIZED, STREAMING, Wrap};
use crate::timing::{Sample, measure};
use crate::{Config, Input, Row, alloc};

pub(crate) fn run(experiment: &str, inputs: &[Input], config: &Config) -> Vec<Row> {
    let mut rows = Vec::new();
    for input in inputs {
        eprintln!("  {} ({} bytes)", input.name, input.data.len());
        match experiment {
            "compress" => compress(input, config, &mut rows),
            "decompress" => decompress(input, config, &mut rows),
            "stream" => stream(input, config, &mut rows),
            "containers" => containers(input, config, &mut rows),
            "history" => history(input, config, &mut rows),
            "small" => small(input, config, &mut rows),
            "checksum" => crate::checksums::checksum(input, config, &mut rows),
            #[cfg(feature = "dictionary")]
            "dictionary" => crate::dictionary::run(input, config, &mut rows),
            _ => unreachable!("unknown experiment"),
        }
    }
    rows
}

pub(crate) fn fail(what: &str) -> ! {
    eprintln!("VERIFICATION FAILED: {what}");
    process::exit(1)
}

/// Bytes allocated by one call of `f`.
pub(crate) fn allocated<T>(f: impl FnOnce() -> T) -> u64 {
    let (before, _) = alloc::snapshot();
    black_box(f());
    alloc::snapshot().0 - before
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn row(
    experiment: &'static str,
    input: &Input,
    implementation: &str,
    mode: &str,
    parameter: String,
    compressed: usize,
    sample: Sample,
    alloc_bytes: u64,
) -> Row {
    let bytes = input.data.len() as u64;
    let best = bytes as f64 / sample.best.as_secs_f64().max(1e-12) / 1e6;
    Row {
        experiment,
        file: input.name.clone(),
        size: input.data.len(),
        implementation: implementation.into(),
        mode: mode.into(),
        parameter,
        compressed,
        mb_per_s: sample.mb_per_s(bytes),
        best_mb_per_s: best,
        runs: sample.runs,
        alloc_bytes,
    }
}

fn levels(config: &Config) -> &'static [u8] {
    if config.quick { &[1, 6] } else { &[1, 6, 9] }
}

fn compress(input: &Input, config: &Config, rows: &mut Vec<Row>) {
    let data = &input.data;
    for &level in levels(config) {
        for &(name, f) in COMPRESSORS {
            let packed = f(data, level, Wrap::Raw);
            let ours = codecs::ONE_SHOT[0].1(&packed, data.len(), Wrap::Raw);
            let theirs = codecs::ONE_SHOT[1].1(&packed, data.len(), Wrap::Raw);
            if ours.as_deref() != Some(data) || theirs.as_deref() != Some(data) {
                fail(&format!("{name} level {level} on {}", input.name));
            }
            let sample = measure(config.budget, || f(data, level, Wrap::Raw).len());
            let a = allocated(|| f(data, level, Wrap::Raw));
            rows.push(row(
                "compress",
                input,
                name,
                "one-shot",
                format!("level={level}"),
                packed.len(),
                sample,
                a,
            ));
        }
    }
}

/// Reference streams: zlib-rs at level 6 and titanium-press at level 6.
fn sources(data: &[u8], wrap: Wrap) -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("src=zlib-rs-6", COMPRESSORS[1].1(data, 6, wrap)),
        ("src=titanium-press-6", COMPRESSORS[0].1(data, 6, wrap)),
    ]
}

fn decode_table(
    experiment: &'static str,
    input: &Input,
    config: &Config,
    wrap: Wrap,
    rows: &mut Vec<Row>,
) {
    let data = &input.data;
    for (source, packed) in sources(data, wrap) {
        for (mode, table) in [("one-shot", ONE_SHOT), ("sized", SIZED)] {
            for &(name, f) in table {
                match f(&packed, data.len(), wrap) {
                    Some(out) if out == *data => {}
                    None if name == "miniz_oxide" && wrap == Wrap::Gzip => continue,
                    _ => fail(&format!("{name} {mode} {} on {}", wrap.name(), input.name)),
                }
                let sample = measure(config.budget, || {
                    f(&packed, data.len(), wrap).map(|v| v.len())
                });
                let a = allocated(|| f(&packed, data.len(), wrap));
                let parameter = format!("{source};{}", wrap.name());
                rows.push(row(
                    experiment,
                    input,
                    name,
                    mode,
                    parameter,
                    packed.len(),
                    sample,
                    a,
                ));
            }
        }
    }
}

fn decompress(input: &Input, config: &Config, rows: &mut Vec<Row>) {
    decode_table("decompress", input, config, Wrap::Raw, rows);
}

fn containers(input: &Input, config: &Config, rows: &mut Vec<Row>) {
    decode_table("containers", input, config, Wrap::Zlib, rows);
    decode_table("containers", input, config, Wrap::Gzip, rows);
}

fn verify_stream(name: &str, input: &Input, got: Option<usize>, collected: &[u8]) {
    if got != Some(input.data.len()) || collected != input.data {
        fail(&format!("{name} streaming on {}", input.name));
    }
}

fn stream(input: &Input, config: &Config, rows: &mut Vec<Row>) {
    let packed = COMPRESSORS[1].1(&input.data, 6, Wrap::Raw);
    for chunk in [4096usize, 65_536] {
        let mut buf = vec![0u8; chunk];
        for &(name, f) in STREAMING {
            let mut collected = Vec::new();
            let got = f(&packed, &mut buf, &mut |c| collected.extend_from_slice(c));
            verify_stream(name, input, got, &collected);
            let sample = measure(config.budget, || {
                f(&packed, &mut buf, &mut |c| {
                    black_box(c.len());
                })
            });
            let a = allocated(|| f(&packed, &mut buf, &mut |_| {}));
            let parameter = format!("src=zlib-rs-6;chunk={chunk}");
            rows.push(row(
                "stream",
                input,
                name,
                "streaming",
                parameter,
                packed.len(),
                sample,
                a,
            ));
        }
    }
}

const POLICIES: [(&str, HistoryPolicy); 4] = [
    ("eager", HistoryPolicy::Eager),
    ("powers", HistoryPolicy::Powers),
    ("minimax", HistoryPolicy::Minimax),
    ("terminal", HistoryPolicy::Terminal),
];

const TRANSFERS: [(&str, WindowTransfer); 2] = [
    ("compact", WindowTransfer::Compact),
    ("every", WindowTransfer::Every),
];

fn options(history: HistoryPolicy, transfer: WindowTransfer) -> InflateOptions {
    InflateOptions {
        history,
        transfer,
        ..InflateOptions::default()
    }
}

/// The Lean history experiments on whole files: every growth policy and
/// transfer at output chunk sizes on both sides of the 32 KiB window.
fn history(input: &Input, config: &Config, rows: &mut Vec<Row>) {
    let packed = COMPRESSORS[1].1(&input.data, 6, Wrap::Raw);
    let chunks: &[usize] = if config.quick {
        &[16_384, 1 << 20]
    } else {
        &[1024, 16_384, 65_536, 1 << 20]
    };
    for &chunk in chunks {
        let mut buf = vec![0u8; chunk];
        for (pname, policy) in POLICIES {
            for (tname, transfer) in TRANSFERS {
                let o = options(policy, transfer);
                let mut collected = Vec::new();
                let got = codecs::tp_stream_with(&packed, &mut buf, o, &mut |c| {
                    collected.extend_from_slice(c);
                });
                verify_stream("titanium-press", input, got, &collected);
                let sample = measure(config.budget, || {
                    codecs::tp_stream_with(&packed, &mut buf, o, &mut |c| {
                        black_box(c.len());
                    })
                });
                let a = allocated(|| codecs::tp_stream_with(&packed, &mut buf, o, &mut |_| {}));
                let parameter = format!("chunk={chunk};history={pname};transfer={tname}");
                rows.push(row(
                    "history",
                    input,
                    "titanium-press",
                    "streaming",
                    parameter,
                    packed.len(),
                    sample,
                    a,
                ));
            }
        }
    }
}

/// Many small independent messages, as a server decoding requests would
/// see them: each message is its own raw DEFLATE stream and gets a fresh
/// decoder. This is where the window growth policies can matter.
fn small(input: &Input, config: &Config, rows: &mut Vec<Row>) {
    let cap = if config.quick { 512 << 10 } else { 4 << 20 };
    let data = &input.data[..input.data.len().min(cap)];
    for size in [256usize, 1024, 4096, 16_384] {
        let messages: Vec<&[u8]> = data.chunks(size).collect();
        let packed: Vec<Vec<u8>> = messages
            .iter()
            .map(|m| COMPRESSORS[1].1(m, 6, Wrap::Raw))
            .collect();
        let packed_len: usize = packed.iter().map(Vec::len).sum();
        let view = Input {
            name: input.name.clone(),
            data: data.to_vec(),
        };
        let count = messages.len() as u64;
        // The titanium-press streaming decoder under every growth policy,
        // reading through a small output buffer so the history window is
        // needed once a message outgrows it.
        for out_buf in [1024usize, 4096] {
            let mut buf = vec![0u8; out_buf];
            for (pname, policy) in POLICIES {
                let o = options(policy, WindowTransfer::Compact);
                for (m, p) in messages.iter().zip(&packed) {
                    let mut collected = Vec::new();
                    let got = codecs::tp_stream_with(p, &mut buf, o, &mut |c| {
                        collected.extend_from_slice(c);
                    });
                    if got != Some(m.len()) || collected != *m {
                        fail(&format!("small messages, {pname}, on {}", input.name));
                    }
                }
                let mut pass = || {
                    for p in &packed {
                        black_box(codecs::tp_stream_with(p, &mut buf, o, &mut |c| {
                            black_box(c.len());
                        }));
                    }
                };
                let sample = measure(config.budget, &mut pass);
                let a = allocated(&mut pass) / count;
                let parameter = format!("msg={size};buf={out_buf};history={pname}");
                rows.push(row(
                    "small",
                    &view,
                    "titanium-press",
                    "streaming",
                    parameter,
                    packed_len,
                    sample,
                    a,
                ));
            }
        }
        // One-shot and sized decoders of every implementation.
        for (mode, table) in [("one-shot", ONE_SHOT), ("sized", SIZED)] {
            for &(name, f) in table {
                for (m, p) in messages.iter().zip(&packed) {
                    if f(p, m.len(), Wrap::Raw).as_deref() != Some(*m) {
                        fail(&format!("small messages, {name} {mode}, on {}", input.name));
                    }
                }
                let pass = || {
                    for (m, p) in messages.iter().zip(&packed) {
                        black_box(f(p, m.len(), Wrap::Raw));
                    }
                };
                let sample = measure(config.budget, pass);
                let a = allocated(pass) / count;
                let parameter = format!("msg={size}");
                rows.push(row(
                    "small", &view, name, mode, parameter, packed_len, sample, a,
                ));
            }
        }
    }
}

/// Prints the rows of one experiment as a Markdown table per file and
/// setting, one column per implementation.
pub(crate) fn summarize(experiment: &str, rows: &[Row]) {
    let mut groups: Vec<(String, String, String)> = Vec::new();
    for r in rows {
        let key = (r.file.clone(), r.mode.clone(), r.parameter.clone());
        if !groups.contains(&key) {
            groups.push(key);
        }
    }
    println!("\n### {experiment}\n");
    println!("| file | mode | parameter | implementation: MB/s (compressed bytes, alloc bytes) |");
    println!("|---|---|---|---|");
    for (file, mode, parameter) in groups {
        let cells: Vec<String> = rows
            .iter()
            .filter(|r| r.file == file && r.mode == mode && r.parameter == parameter)
            .map(|r| {
                if experiment == "dictionary" && r.compressed > 0 {
                    return format!(
                        "{} {:.0} ({} = {:.2}%, {})",
                        r.implementation,
                        r.mb_per_s,
                        r.compressed,
                        100.0 * r.compressed as f64 / r.size as f64,
                        r.alloc_bytes
                    );
                }
                format!(
                    "{} {:.0} ({}, {})",
                    r.implementation, r.mb_per_s, r.compressed, r.alloc_bytes
                )
            })
            .collect();
        println!("| {file} | {mode} | {parameter} | {} |", cells.join("; "));
    }
}
