//! One stream on several threads, against the same work without a joint:
//! the threads then compress units of the input, such as segments or blocks,
//! or decode a stream for each, and keep what they get. The difference is
//! what it costs to give one stream or to split one.

mod brotli;
mod bzip2;
mod gzip;
pub(crate) mod lz4;
mod xz;
mod zstd;

use std::any::Any;
use std::hint::black_box;
use std::num::NonZeroUsize;
use std::path::Path;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use std::{env, fs, iter, process, thread};

use crate::load;

const USAGE: &str = "usage: titanium-press-bench --threads N[,N]... \
    [--format gzip|zstd|brotli|xz|bzip2] [--levels L[,L]...] \
    [--frame-sizes N[,N]...] [--block-budgets N[,N]...] [--rounds N] PATH...";

/// The functions of a format that are measured, and what a thread keeps
/// from unit to unit.
trait Codec: Default {
    /// The end of the name of a file that is a stream.
    const EXTENSION: &'static str;
    /// The levels to measure if none are given.
    const LEVELS: &'static [i32];
    type Level: Copy + Sync;

    fn level(level: i32) -> Option<Self::Level>;

    /// `level` with a new frame after `size` bytes of input, or with a single
    /// one if that is zero. `None` if the format has no such option.
    fn with_frame_size(level: Self::Level, size: u64) -> Option<Self::Level> {
        let _ = (level, size);
        None
    }

    /// `level` with a budget for more blocks, in ten-thousandths of the
    /// output, or without one if that is zero. `None` if the format has no
    /// such option.
    fn with_block_budget(level: Self::Level, budget: u16) -> Option<Self::Level> {
        let _ = (level, budget);
        None
    }

    /// The function for one call on so many threads, or the serial one.
    fn compress(data: &[u8], level: Self::Level, threads: Option<NonZeroUsize>) -> Vec<u8>;

    /// See [`Codec::compress`].
    fn decompress(stream: &[u8], threads: Option<NonZeroUsize>) -> Vec<u8>;

    /// The length of the input of a unit.
    fn unit(level: Self::Level) -> usize;

    /// Compresses a unit that follows the data `before`.
    fn compress_unit(&mut self, before: &[u8], unit: &[u8], level: Self::Level) -> Vec<u8>;

    /// Decodes the stream of a unit of `len` bytes.
    fn decompress_unit(&mut self, stream: &[u8], len: usize) -> Vec<u8>;
}

/// The output of a measured function, to be freed once the time is taken.
type Output = Box<dyn Any>;
/// A function of the number of threads.
type Work<'a> = Box<dyn Fn(NonZeroUsize) -> Output + 'a>;

/// What is measured: a name, which fills all columns up to that of the
/// threads, the size of the data, the call on so many threads and the same
/// work without a joint.
struct Case<'a> {
    name: String,
    bytes: usize,
    call: Work<'a>,
    apart: Option<Work<'a>>,
}

/// The arguments of a run.
struct Plan {
    threads: Vec<NonZeroUsize>,
    levels: Option<Vec<i32>>,
    /// To be compared at each level.
    frame_sizes: Vec<usize>,
    block_budgets: Vec<usize>,
    rounds: usize,
    paths: Vec<String>,
}

pub(crate) fn run() {
    let mut threads = Vec::new();
    let mut format = None;
    let mut plan = Plan {
        threads: Vec::new(),
        levels: None,
        frame_sizes: Vec::new(),
        block_budgets: Vec::new(),
        rounds: 5,
        paths: Vec::new(),
    };
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--threads" => threads = numbers(args.next()),
            "--format" => format = args.next().or_else(|| usage()),
            "--levels" => plan.levels = Some(numbers(args.next())),
            "--frame-sizes" => plan.frame_sizes = numbers(args.next()),
            "--block-budgets" => plan.block_budgets = numbers(args.next()),
            "--rounds" => plan.rounds = numbers::<usize>(args.next())[0].max(1),
            _ if arg.starts_with("--") => usage(),
            _ => plan.paths.push(arg),
        }
    }
    plan.threads = threads.into_iter().filter_map(NonZeroUsize::new).collect();
    if plan.threads.is_empty() || plan.paths.is_empty() {
        usage();
    }
    match format.as_deref() {
        None | Some("gzip") => plan.run::<gzip::Gzip>(),
        Some("zstd") => plan.run::<zstd::Zstd>(),
        Some("brotli") => plan.run::<brotli::Brotli>(),
        Some("xz") => plan.run::<xz::Xz>(),
        Some("bzip2") => plan.run::<bzip2::Bzip2>(),
        Some(_) => usage(),
    }
}

fn usage() -> ! {
    eprintln!("{USAGE}");
    process::exit(2)
}

fn numbers<T: FromStr>(list: Option<String>) -> Vec<T> {
    let numbers = list.map(|list| list.split(',').map(str::parse).collect());
    match numbers {
        Some(Ok(numbers)) => numbers,
        _ => usage(),
    }
}

impl Plan {
    fn run<C: Codec>(&self) {
        println!(
            "input,bytes,operation,compressed,threads,\
             call_ms,call_best_ms,apart_ms,apart_best_ms,rounds"
        );
        let levels = self.levels.as_deref().unwrap_or(C::LEVELS);
        for path in &self.paths {
            let name = Path::new(path)
                .file_name()
                .map_or(path.clone(), |name| name.to_string_lossy().into_owned());
            if Path::new(path)
                .extension()
                .is_some_and(|e| e == C::EXTENSION)
            {
                let stream = fs::read(path).expect("read the stream");
                let mut case = self.decode::<C>(&stream, None);
                case.name += &format!(",{}", stream.len());
                self.measure(&name, &case);
                continue;
            }
            let data: Vec<u8> = load(&[path.into()])
                .into_iter()
                .flat_map(|input| input.data)
                .collect();
            for &number in levels {
                let Some(level) = C::level(number) else {
                    usage()
                };
                for (level, option) in self.variants::<C>(level) {
                    let suffix = format!(" level {number}{option}");
                    self.level::<C>(&name, &data, level, &suffix);
                }
            }
        }
    }

    /// `level` with each of the options that are to be compared, and the
    /// names of these.
    fn variants<C: Codec>(&self, level: C::Level) -> Vec<(C::Level, String)> {
        let frames = self.frame_sizes.iter().map(|&size| {
            let level = C::with_frame_size(level, size as u64);
            (level, format!(" frames {size}"))
        });
        let budgets = self.block_budgets.iter().map(|&budget| {
            let budget = budget.try_into().ok();
            let level = budget.and_then(|budget| C::with_block_budget(level, budget));
            (level, format!(" budget {}", budget.unwrap_or(0)))
        });
        let mut variants = Vec::new();
        for (level, name) in frames.chain(budgets) {
            variants.push((level.unwrap_or_else(|| usage()), name));
        }
        if variants.is_empty() {
            variants.push((level, String::new()));
        }
        variants
    }

    /// Both directions for `data` at `level`. The names of the operations
    /// end with `suffix`.
    fn level<C: Codec>(&self, input: &str, data: &[u8], level: C::Level, suffix: &str) {
        let stream = C::compress(data, level, None);
        let suffix = format!("{suffix},{}", stream.len());
        let mut case = self.encode::<C>(data, level);
        case.name += &suffix;
        self.measure(input, &case);
        let units: Vec<(Vec<u8>, usize)> = (data.chunks(C::unit(level)))
            .map(|unit| (C::compress(unit, level, None), unit.len()))
            .collect();
        let mut case = self.decode::<C>(&stream, Some(&units));
        case.name += &suffix;
        self.measure(input, &case);
    }

    /// Compression of `data`. Any number of threads has to give the output
    /// of the serial function.
    fn encode<'a, C: Codec>(&self, data: &'a [u8], level: C::Level) -> Case<'a>
    where
        C::Level: 'a,
    {
        let expected = C::compress(data, level, None);
        for &threads in &self.threads {
            assert!(C::compress(data, level, Some(threads)) == expected);
        }
        let len = C::unit(level);
        Case {
            name: "compress".into(),
            bytes: data.len(),
            call: Box::new(move |threads| Box::new(C::compress(data, level, Some(threads)))),
            apart: Some(Box::new(move |threads| {
                apart(threads, data.len().div_ceil(len), |codec: &mut C, unit| {
                    let (before, rest) = data.split_at(unit * len);
                    codec.compress_unit(before, &rest[..rest.len().min(len)], level)
                })
            })),
        }
    }

    /// Decoding of `stream`. Any number of threads has to give the output of
    /// the serial function. The units are streams and the lengths of their
    /// data.
    fn decode<'a, C: Codec>(
        &self,
        stream: &'a [u8],
        units: Option<&'a [(Vec<u8>, usize)]>,
    ) -> Case<'a> {
        let expected = C::decompress(stream, None);
        for &threads in &self.threads {
            assert!(C::decompress(stream, Some(threads)) == expected);
        }
        Case {
            name: "decompress".into(),
            bytes: expected.len(),
            call: Box::new(|threads| Box::new(C::decompress(stream, Some(threads)))),
            apart: units.map(|units| {
                Box::new(|threads| {
                    apart(threads, units.len(), |codec: &mut C, unit| {
                        let (stream, len) = &units[unit];
                        codec.decompress_unit(stream, *len)
                    })
                }) as Work<'a>
            }),
        }
    }

    /// Prints a row for each number of threads. The rounds go over all of
    /// them, so that a disturbance does not hit one of them alone.
    fn measure(&self, input: &str, case: &Case<'_>) {
        let time = |work: &Work<'_>, threads| {
            let start = Instant::now();
            let output = black_box(work(threads));
            let time = start.elapsed();
            drop(output);
            time
        };
        let mut call = vec![Vec::new(); self.threads.len()];
        let mut apart = call.clone();
        for _ in 0..self.rounds {
            for (i, &n) in self.threads.iter().enumerate() {
                call[i].push(time(&case.call, n));
                if let Some(f) = &case.apart {
                    apart[i].push(time(f, n));
                }
            }
        }
        for ((n, call), apart) in self.threads.iter().zip(call).zip(apart) {
            let (name, bytes, rounds) = (&case.name, case.bytes, self.rounds);
            println!(
                "{input},{bytes},{name},{n},{},{},{rounds}",
                millis(call),
                millis(apart)
            );
        }
    }
}

/// Runs `work` for every number below `units` on `threads` threads, which
/// take one number after the other. Returns the results: the output of one
/// call takes as much new memory.
fn apart<C: Default, T: Send + 'static>(
    threads: NonZeroUsize,
    units: usize,
    work: impl Fn(&mut C, usize) -> T + Sync,
) -> Output {
    let next = AtomicUsize::new(0);
    let run = || {
        let mut codec = C::default();
        let mut results = Vec::new();
        loop {
            let unit = next.fetch_add(1, Ordering::Relaxed);
            if unit >= units {
                break;
            }
            results.push(work(&mut codec, unit));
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
