//! One gzip stream on several threads, against the same work without a
//! joint: the threads then compress the segments of the input, or decode
//! streams of 1 MiB each, and keep what they get. The difference is what
//! it costs to give one stream or to split one.

use std::any::Any;
use std::hint::black_box;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use std::{env, fs, iter, process, thread};

use titanium_press::checksum::Crc32;
use titanium_press::deflate::{Deflater, InflateOptions, Level};
use titanium_press::gzip;

use crate::load;

const USAGE: &str = "usage: titanium-press-bench --threads N[,N]... \
    [--levels L[,L]...] [--rounds N] PATH...";

/// The input of one unit of the work without a joint.
const UNIT: usize = Deflater::SEGMENT_LEN;

/// The output of a measured function, to be freed once the time is taken.
type Output = Box<dyn Any>;
/// A function of the number of threads.
type Work<'a> = Box<dyn Fn(NonZeroUsize) -> Output + 'a>;

/// What is measured: a name, the size of the data, the call on so many
/// threads and the same work without a joint.
struct Case<'a> {
    name: String,
    bytes: usize,
    call: Work<'a>,
    apart: Option<Work<'a>>,
}

pub(crate) fn run() {
    let mut threads = Vec::new();
    let mut levels = vec![1, 6];
    let mut rounds = 5;
    let mut paths = Vec::new();
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--threads" => threads = numbers(args.next()),
            "--levels" => levels = numbers(args.next()),
            "--rounds" => rounds = numbers(args.next())[0].max(1),
            _ if arg.starts_with("--") => usage(),
            _ => paths.push(arg),
        }
    }
    let threads: Vec<NonZeroUsize> = threads.into_iter().filter_map(NonZeroUsize::new).collect();
    let levels: Vec<Level> = levels
        .into_iter()
        .filter_map(|l| Level::new(l.try_into().ok()?))
        .collect();
    if threads.is_empty() || paths.is_empty() {
        usage();
    }
    println!("input,bytes,operation,threads,call_ms,call_best_ms,apart_ms,apart_best_ms,rounds");
    for path in &paths {
        let name = Path::new(path)
            .file_name()
            .map_or(path.clone(), |name| name.to_string_lossy().into_owned());
        if path.ends_with(".gz") {
            let stream = fs::read(path).expect("read the stream");
            measure(&name, &decode(&stream, None, &threads), &threads, rounds);
            continue;
        }
        let data: Vec<u8> = load(&[path.into()])
            .into_iter()
            .flat_map(|input| input.data)
            .collect();
        for &level in &levels {
            measure(&name, &encode(&data, level, &threads), &threads, rounds);
            let stream = gzip::compress(&data, level);
            let units: Vec<Vec<u8>> = (data.chunks(UNIT))
                .map(|unit| gzip::compress(unit, level))
                .collect();
            let mut case = decode(&stream, Some(&units), &threads);
            case.name += &format!(" level {}", level.get());
            measure(&name, &case, &threads, rounds);
        }
    }
}

fn usage() -> ! {
    eprintln!("{USAGE}");
    process::exit(2)
}

fn numbers(list: Option<String>) -> Vec<usize> {
    let numbers = list.map(|list| list.split(',').map(str::parse).collect());
    match numbers {
        Some(Ok(numbers)) => numbers,
        _ => usage(),
    }
}

/// Compression of `data`. Any number of `threads` has to give the output of
/// the serial function.
fn encode<'a>(data: &'a [u8], level: Level, threads: &[NonZeroUsize]) -> Case<'a> {
    let call = move |threads| -> Output { Box::new(gzip::compress_parallel(data, level, threads)) };
    let apart = move |threads| {
        apart(threads, data.len().div_ceil(UNIT), |unit| {
            let (before, rest) = data.split_at(unit * UNIT);
            let input = &rest[..rest.len().min(UNIT)];
            let mut out = Vec::new();
            let mut deflater = Deflater::for_segment(level, before);
            deflater.write(input, &mut out);
            deflater.finish(&mut out);
            (out, Crc32::checksum(input))
        })
    };
    let expected = gzip::compress(data, level);
    for &threads in threads {
        assert!(gzip::compress_parallel(data, level, threads) == expected);
    }
    Case {
        name: format!("compress level {}", level.get()),
        bytes: data.len(),
        call: Box::new(call),
        apart: Some(Box::new(apart)),
    }
}

/// Decoding of `stream`. Any number of `threads` has to give the output of
/// the serial function.
fn decode<'a>(
    stream: &'a [u8],
    units: Option<&'a [Vec<u8>]>,
    threads: &[NonZeroUsize],
) -> Case<'a> {
    let options = InflateOptions::default();
    let call = move |threads| -> Output {
        let out = gzip::decompress_parallel(stream, &options, threads);
        Box::new(out.expect("decode the stream"))
    };
    let expected = gzip::decompress(stream, &options).expect("decode the stream");
    for &threads in threads {
        let out = gzip::decompress_parallel(stream, &options, threads);
        assert!(out.as_ref() == Ok(&expected));
    }
    Case {
        name: "decompress".into(),
        bytes: expected.len(),
        call: Box::new(call),
        apart: units.map(|units| {
            Box::new(move |threads| {
                apart(threads, units.len(), |unit| {
                    gzip::decompress(&units[unit], &options).expect("decode a unit")
                })
            }) as Work<'a>
        }),
    }
}

/// Runs `work` for every number below `units` on `threads` threads, which
/// take one number after the other. Returns the results: the output of one
/// call takes as much new memory.
fn apart<T: Send + 'static>(
    threads: NonZeroUsize,
    units: usize,
    work: impl Fn(usize) -> T + Sync,
) -> Output {
    let next = AtomicUsize::new(0);
    let run = || {
        let mut results = Vec::new();
        loop {
            let unit = next.fetch_add(1, Ordering::Relaxed);
            if unit >= units {
                break;
            }
            results.push(work(unit));
        }
        results
    };
    let results: Vec<Vec<T>> = thread::scope(|scope| {
        let others: Vec<_> = (1..threads.get()).map(|_| scope.spawn(run)).collect();
        let first = run();
        let others = others.into_iter().map(|t| t.join().expect("join a thread"));
        iter::once(first).chain(others).collect()
    });
    Box::new(results)
}

/// Prints a row for each number of threads. The rounds go over all of
/// them, so that a disturbance does not hit one of them alone.
fn measure(input: &str, case: &Case<'_>, threads: &[NonZeroUsize], rounds: usize) {
    let time = |work: &Work<'_>, threads| {
        let start = Instant::now();
        let output = black_box(work(threads));
        let time = start.elapsed();
        drop(output);
        time
    };
    let mut call = vec![Vec::new(); threads.len()];
    let mut apart = call.clone();
    for _ in 0..rounds {
        for (i, &n) in threads.iter().enumerate() {
            call[i].push(time(&case.call, n));
            if let Some(f) = &case.apart {
                apart[i].push(time(f, n));
            }
        }
    }
    for ((n, call), apart) in threads.iter().zip(call).zip(apart) {
        let (name, bytes) = (&case.name, case.bytes);
        println!(
            "{input},{bytes},{name},{n},{},{},{rounds}",
            millis(call),
            millis(apart)
        );
    }
}

/// The median and the least of the times in milliseconds.
fn millis(mut times: Vec<Duration>) -> String {
    times.sort_unstable();
    match (times.get(times.len() / 2), times.first()) {
        (Some(median), Some(best)) => {
            let ms = |time: &Duration| time.as_secs_f64() * 1e3;
            format!("{:.3},{:.3}", ms(median), ms(best))
        }
        _ => ",".into(),
    }
}
