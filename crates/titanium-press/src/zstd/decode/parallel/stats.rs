//! Experiment: what the matches of a frame need from before their portion.
use super::group::{Before, Worker, draft};
use super::target::{BYTES, Draft, Missing};
use super::{Front, PORTION};
use crate::zstd::decode::{DecodeOptions, decompress};
use crate::zstd::frame::{Header, Parsed, read_header};
use alloc::vec::Vec;
use std::println;

struct Made {
    start: usize,
    end: usize,
    /// Drafts of the group with all missing, in order of their numbers.
    drafts: Vec<(usize, usize, Vec<u16>, Vec<Missing>)>,
}

#[test]
#[ignore]
fn stats() {
    let lag: usize = std::env::var("LAG").map_or(36, |v| v.parse().unwrap());
    for path in std::env::var("FILES").unwrap().split(' ') {
        let input = std::fs::read(path).unwrap();
        let options = DecodeOptions {
            max_window: 1 << 31,
            ..Default::default()
        };
        let out = decompress(&input, &options).unwrap();
        let Parsed::Header(Header::Frame(header), start) = read_header(&input).unwrap() else {
            panic!()
        };
        let window = header.window as usize;
        let mut front = Front::new(&input, start, header.block_max());
        let mut worker = Worker::new();
        let pieces: Vec<_> = out.as_chunks().0.iter().collect();
        let mut made: Vec<Made> = Vec::new();
        let mut portions = 0;
        let mut hist = [(0_u64, 0_u64); 9];
        let (mut runs_all, mut bytes_all, mut used_all, mut drafts_all) =
            (0_u64, 0_u64, 0_u64, 0_u64);
        while !front.walk.ended {
            let blocks = front.walk.next(PORTION).unwrap();
            portions += 1;
            for group in worker
                .decode(&blocks, 2 * PORTION, Default::default(), || ())
                .unwrap()
            {
                let place = front.place;
                front.place = place.after(&group);
                let known = if made.len() >= lag {
                    made[made.len() - lag].start
                } else {
                    0
                };
                let mut before = Before {
                    pieces: pieces[..known / super::PIECE].to_vec(),
                };
                let drafts = draft(
                    &group,
                    place,
                    window,
                    &mut before,
                    |_| (),
                    (1 << 20, |_| ()),
                    Draft::default,
                )
                .unwrap();
                let mut mine = Vec::new();
                for d in drafts {
                    drafts_all += 1;
                    let numbers = d.parts().0;
                    used_all += numbers.iter().filter(|n| **n >= BYTES as u16).count() as u64;
                    for run in d.parts().1 {
                        let from = d.start - run.parts().0;
                        runs_all += 1;
                        bytes_all += run.parts().2 as u64;
                        // the group that has the source
                        let index = made.partition_point(|m| m.end <= from);
                        let dist = made.len() - index;
                        let slot = [0, 0, 1, 2, 2, 3, 3, 3, 3].get(dist).copied().unwrap_or(
                            if dist <= 16 {
                                4
                            } else if dist <= 32 {
                                5
                            } else {
                                6
                            },
                        );
                        let slot = if index == made.len() { 7 } else { slot };
                        hist[slot].0 += 1;
                        hist[slot].1 += run.parts().2 as u64;
                    }
                    mine.push((d.start, d.end, numbers.to_vec(), d.parts().1.to_vec()));
                }
                made.push(Made {
                    start: place.start,
                    end: front.place.start,
                    drafts: mine,
                });
            }
        }
        let n = made.len() as f64;
        println!(
            "{path}: {} bytes, window {} KiB, {portions} portions, {} groups of {:.0} KiB, {drafts_all} drafts",
            out.len(),
            window >> 10,
            made.len(),
            out.len() as f64 / n / 1024.0
        );
        println!(
            "  for each group: {:.0} runs of {:.1} bytes, {:.0} missing bytes = {:.1}% of the output; {:.1}% of the output has a number",
            runs_all as f64 / n,
            bytes_all as f64 / runs_all as f64,
            bytes_all as f64 / n,
            100.0 * bytes_all as f64 / out.len() as f64,
            100.0 * used_all as f64 / out.len() as f64
        );
        let names = [
            "1 before",
            "2",
            "3-4",
            "5-8",
            "9-16",
            "17-32",
            "33-",
            "same group",
        ];
        let line: Vec<_> = names
            .iter()
            .zip(&hist)
            .map(|(name, h)| std::format!("{name}: {:.0}% ", 100.0 * h.0 as f64 / runs_all as f64))
            .collect();
        println!("  sources of the runs, by the group: {}", line.concat());
        // Two levels: the runs of each group that go to earlier ones of the
        // same set of G groups are followed until they leave the set.
        for g in [2, 4, 6, 8, 12, 16, 32] {
            let (mut inside, mut hops, mut after, mut bytes_after, mut bytes_known) =
                (0_u64, 0_u64, 0_u64, 0_u64, 0_u64);
            let mut deepest = 0;
            for (index, m) in made.iter().enumerate() {
                let set = index / g * g;
                let base = made[set].start;
                for d in &m.drafts {
                    for run in &d.3 {
                        let from = d.0 - run.parts().0;
                        if from + run.parts().2 <= base {
                            after += 1;
                            bytes_after += run.parts().2 as u64;
                            continue;
                        }
                        inside += 1;
                        // (from, len) that are not yet outside
                        let mut open = alloc::vec![(from, run.parts().2, 0)];
                        while let Some((from, len, depth)) = open.pop() {
                            if from + len <= base {
                                after += 1;
                                bytes_after += len as u64;
                                continue;
                            }
                            if from < base {
                                after += 1;
                                bytes_after += (base - from) as u64;
                                open.push((base, len - (base - from), depth));
                                continue;
                            }
                            deepest = deepest.max(depth);
                            hops += 1;
                            let j = made.partition_point(|m| m.end <= from);
                            let k = made[j].drafts.partition_point(|d| d.1 <= from);
                            let e = &made[j].drafts[k];
                            let count = len.min(e.1 - from);
                            if count < len {
                                open.push((from + count, len - count, depth));
                            }
                            let numbers = &e.2[from - e.0..][..count];
                            let mut at = 0;
                            while at < count {
                                let first = numbers[at];
                                if first < BYTES as u16 {
                                    let stop = numbers[at..]
                                        .iter()
                                        .position(|n| *n >= BYTES as u16)
                                        .unwrap_or(count - at);
                                    bytes_known += stop as u64;
                                    at += stop;
                                    continue;
                                }
                                let r = e.3.partition_point(|r| {
                                    r.parts().1 + r.parts().2 <= first as usize
                                });
                                let r = &e.3[r];
                                let most =
                                    (count - at).min(r.parts().1 + r.parts().2 - first as usize);
                                let same = (0..most)
                                    .take_while(|t| numbers[at + t] as usize == first as usize + t)
                                    .count();
                                open.push((
                                    e.0 - r.parts().0 + (first as usize - r.parts().1),
                                    same,
                                    depth + 1,
                                ));
                                at += same;
                            }
                        }
                    }
                }
            }
            println!(
                "  sets of {g:2}: {:4.1}% of the runs go to the same set, {:.2} steps for each of these; then {:.0} runs of {:.1} bytes are left for a group ({:.2} times as many), {:.1}% of the missing bytes are known; most steps {}",
                100.0 * inside as f64 / runs_all as f64,
                hops as f64 / inside.max(1) as f64,
                after as f64 / n,
                bytes_after as f64 / after.max(1) as f64,
                after as f64 / runs_all as f64,
                100.0 * bytes_known as f64 / bytes_all as f64,
                deepest + 1
            );
        }
    }
}
