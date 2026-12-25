//! Research: cuts an input into xz blocks by several rules.
//!
//! ```text
//! xz_blocks files LEVEL THREADS RULE,.. DIR FILE    writes DIR/NAME.LEVEL.RULE.xz
//! xz_blocks encode LEVEL THREADS,.. RULE,.. FILE    ms of the plan and of the rest
//! xz_blocks scan LEVEL FILE                         estimated sizes and costs by MiB
//! ```
//!
//! Rules (`_` separates their numbers):
//! - `today`: the default of the crate.
//! - `bytes_N`: N blocks of the same length.
//! - `even_N`: N blocks that take about the same time to decode.
//! - `near_N_SLACK`: the same with the cuts moved to the cheapest places, so
//!   that no block takes longer than this by more than the share SLACK.
//! - `budget_SHARE_SAFETY`: the shortest longest block while the estimated
//!   costs, times SAFETY, stay below this share of the size.
//! - `causal_SHARE_SAFETY`: decided from the start on, as an encoder has to
//!   that does not know the rest of the input.
use std::num::NonZeroU64;
use std::time::Instant;
use titanium_press::xz::research::{self, Rule, plan, scan};
use titanium_press::xz::{self, DecodeOptions, EncodeOptions, Level};

const MIB: usize = 1 << 20;

fn cuts(input: &[u8], level: Level, rule: &str, threads: usize) -> Vec<usize> {
    let window = research::dictionary(level);
    let every = |block: usize| (1..input.len().div_ceil(block)).map(move |k| k * block);
    let mut words = rule.split('_');
    let kind = words.next().unwrap();
    let mut number = |or: f64| words.next().map_or(or, |word| word.parse().unwrap());
    let (rule, safety, ahead) = match kind {
        "today" => return every((48 * window).max(24 * MIB)).collect(),
        "bytes" => {
            let count = number(16.0) as usize;
            return every(input.len().div_ceil(count).next_multiple_of(MIB)).collect();
        }
        "even" => (Rule::Even(number(16.0) as usize), 1.0, None),
        "near" => (Rule::Near(number(16.0) as usize, number(0.25)), 1.0, None),
        "budget" => {
            let share = number(0.001);
            (Rule::Budget { share }, number(1.5), None)
        }
        "causal" => {
            let share = number(0.001);
            (Rule::Causal { share }, number(1.5), Some(4))
        }
        _ => panic!("no rule {rule}"),
    };
    plan(&scan(input, window, ahead, threads), rule, safety)
}

fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let path = words.last().unwrap();
    let input = std::fs::read(path).unwrap();
    let name = path.rsplit('/').next().unwrap();
    let level = Level::new(words[1].parse().unwrap()).unwrap();
    // With a block size, the headers of the blocks have the sizes, which the
    // `xz` program needs to decode them at the same time. The rules replace
    // the size itself.
    let options = EncodeOptions {
        level,
        block_size: NonZeroU64::new(1 << 40),
        ..EncodeOptions::default()
    };
    match &words[0][..] {
        "files" => {
            let threads = words[2].parse().unwrap();
            for rule in words[3].split(',') {
                let cuts = cuts(&input, level, rule, threads);
                let (out, _) = research::compress_cuts(&input, &options, &cuts, threads);
                let back = xz::decompress(&out, &DecodeOptions::default());
                assert!(back.as_ref() == Ok(&input), "round trip");
                let mib: Vec<_> = cuts.iter().map(|cut| cut / MIB).collect();
                println!("file,{name},{},{rule},{},{:?}", words[1], out.len(), mib);
                std::fs::write(format!("{}/{name}.{}.{rule}.xz", words[4], words[1]), out).unwrap();
            }
        }
        "encode" => {
            for threads in words[2].split(',') {
                let count = threads.parse().unwrap();
                for rule in words[3].split(',') {
                    let start = Instant::now();
                    let cuts = cuts(&input, level, rule, count);
                    let planned = start.elapsed().as_secs_f64() * 1e3;
                    let (out, _) = research::compress_cuts(&input, &options, &cuts, count);
                    let all = start.elapsed().as_secs_f64() * 1e3;
                    println!(
                        "encode,{name},{},{rule},{threads},{planned:.2},{all:.2},{}",
                        words[1],
                        out.len()
                    );
                }
            }
        }
        "scan" => {
            let scan = scan(&input, research::dictionary(level), None, 1);
            for (size, cost) in scan.sizes.iter().zip(&scan.costs) {
                println!("{size:.0} {cost:.0}");
            }
        }
        _ => panic!("files, encode or scan"),
    }
}
