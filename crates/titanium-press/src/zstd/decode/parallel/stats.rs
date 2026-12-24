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

/// How long `THREADS` threads take for frames that do not need each other: a
/// way to decode one frame on several threads can hardly take less. And how
/// long they take only to fill as much new memory. `FILES` are not
/// compressed, and each `SIZE` MiB of them get a frame at `LEVEL`.
#[test]
#[ignore]
fn apart() {
    use crate::zstd::{Level, compress};
    use core::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    let number = |name, default| std::env::var(name).map_or(default, |v| v.parse().unwrap());
    let (size, level) = (number("SIZE", 4) << 20, number("LEVEL", 3) as u8);
    let rounds = number("ROUNDS", 11);
    // Runs `work` for all numbers below `count`, and gives the median time.
    // What it returns is dropped later.
    let time = |threads: usize, count: usize, work: &(dyn Fn(usize) -> Vec<u8> + Sync)| {
        let mut times: Vec<_> = (0..rounds)
            .map(|_| {
                let next = AtomicUsize::new(0);
                let take = || Some(next.fetch_add(1, Ordering::Relaxed)).filter(|n| *n < count);
                let start = Instant::now();
                let all: Vec<Vec<Vec<u8>>> = std::thread::scope(|scope| {
                    let run = || core::iter::from_fn(take).map(work).collect();
                    let threads: Vec<_> = (0..threads).map(|_| scope.spawn(run)).collect();
                    threads.into_iter().map(|t| t.join().unwrap()).collect()
                });
                let time = start.elapsed().as_secs_f64() * 1e3;
                drop(all);
                time
            })
            .collect();
        times.sort_by(f64::total_cmp);
        times[times.len() / 2]
    };
    for path in std::env::var("FILES").unwrap().split(' ') {
        let plain = std::fs::read(path).unwrap();
        let parts: Vec<_> = plain.chunks(size).collect();
        let level = Level::new(level).unwrap();
        let frames: Vec<_> = std::thread::scope(|scope| {
            let compress = |part| scope.spawn(move || compress(part, level));
            let threads: Vec<_> = parts.iter().map(|part| compress(*part)).collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        println!(
            "{path}: {} frames, {} bytes, on {} threads at most",
            frames.len(),
            frames.iter().map(Vec::len).sum::<usize>(),
            number("THREADS", 4)
        );
        for threads in [1, 2, 4, 6, 8, 12, 16, 20, 24, 30, 32] {
            if threads > number("THREADS", 4) {
                break;
            }
            let decode = |index: usize| {
                let frame: &Vec<u8> = &frames[index];
                decompress(frame, &DecodeOptions::default()).unwrap()
            };
            let fill = |index: usize| alloc::vec![1; parts[index].len()];
            println!(
                "  {threads:2} threads: decode {:6.1} ms, fill {:5.1} ms",
                time(threads, parts.len(), &decode),
                time(threads, parts.len(), &fill)
            );
        }
    }
}

/// The time of each step on one thread, while the drafts of `LAG` groups are
/// on the way, so that they are not in the first caches. `THREADS` threads
/// do the same at the same time, each with memory of its own.
#[test]
#[ignore]
fn stages() {
    let number = |name, default| std::env::var(name).map_or(default, |v| v.parse().unwrap());
    let (lag, set) = (number("LAG", 16), number("SET", 4));
    let (rounds, threads) = (number("ROUNDS", 3), number("THREADS", 1));
    for path in std::env::var("FILES").unwrap().split(' ') {
        let input = std::fs::read(path).unwrap();
        let options = DecodeOptions {
            max_window: 1 << 31,
            ..Default::default()
        };
        let out = decompress(&input, &options).unwrap();
        let all: Vec<_> = std::thread::scope(|scope| {
            let run = || steps(&input, &out, lag, set, rounds);
            let threads: Vec<_> = (0..threads).map(|_| scope.spawn(run)).collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let mean = |step: usize| {
            let sum: f64 = all.iter().map(|times| times[step]).sum();
            sum / all.len() as f64 * 1e3
        };
        println!(
            "{path}: decode {:.1} draft {:.1} link {:.1} find {:.1} fill {:.1} ms, all {:.1}",
            mean(0),
            mean(1),
            mean(2),
            mean(3),
            mean(4),
            (0..5).map(mean).sum::<f64>(),
        );
    }
}

/// The least time of each step in some rounds.
fn steps(input: &[u8], out: &[u8], lag: usize, set: usize, rounds: usize) -> [f64; 5] {
    use super::PIECE;
    use super::target::{Earlier, link};
    use alloc::collections::VecDeque;
    use alloc::sync::Arc;
    use std::time::Instant;

    let Parsed::Header(Header::Frame(header), start) = read_header(input).unwrap() else {
        panic!()
    };
    let window = header.window as usize;
    let pieces: Vec<_> = out.as_chunks::<PIECE>().0.iter().collect();
    let mut best = [f64::MAX; 5];
    let mut worker = Worker::new();
    let mut spare: Vec<Draft> = Vec::new();
    let mut memories = Vec::new();
    let mut buffer = alloc::vec![1; 32 << 20];
    for _ in 0..rounds {
        let mut times = [0.0; 5];
        let mut count = 0;
        let mut front = Front::new(input, start, header.block_max());
        // Linked drafts of the groups on the way, and where these start.
        let mut way: VecDeque<(usize, Vec<Arc<Draft>>)> = VecDeque::new();
        while !front.walk.ended {
            let blocks = front.walk.next(PORTION).unwrap();
            let t = Instant::now();
            let memory = memories.pop().unwrap_or_default();
            let groups = worker.decode(&blocks, 2 * PORTION, memory, || ());
            times[0] += t.elapsed().as_secs_f64();
            for group in groups.unwrap() {
                let place = front.place;
                front.place = place.after(&group);
                let known = way.front().map_or(place.start, |way| way.0);
                let mut before = Before {
                    pieces: pieces[..known / PIECE].to_vec(),
                };
                let t = Instant::now();
                let free = core::cell::RefCell::new(&mut spare);
                let new = || free.borrow_mut().pop().unwrap_or_default();
                let every = (1 << 20, |_: &mut Before<'_>| ());
                let drafts = draft(&group, place, window, &mut before, |_| (), every, new);
                times[1] += t.elapsed().as_secs_f64();
                let last = way.back().filter(|_| count % set > 0);
                let last = last.and_then(|way| way.1.last().cloned());
                let t = Instant::now();
                let drafts = link(drafts.unwrap(), last.as_ref(), &mut worker.missing);
                times[2] += t.elapsed().as_secs_f64();
                way.push_back((place.start, drafts));
                count += 1;
                memories.push(group.into_memory());
                // Find those of the group in the middle, and fill the output
                // from the last one.
                if let Some(middle) = way.len().checked_sub(lag / 2) {
                    let drafts = way.iter().take(middle).flat_map(|way| way.1.clone());
                    let mut drafts: Vec<_> = drafts.collect();
                    let pieces = &pieces[..known / PIECE];
                    // The bytes between the pieces and the drafts.
                    let end = pieces.len() * PIECE;
                    if end < known {
                        let mut part = Draft::default();
                        part.copy_from(end, &out[end..known]);
                        drafts.insert(0, Arc::new(part));
                    }
                    let own = way.get(middle).map(|way| way.1.clone());
                    for draft in own.into_iter().flatten() {
                        let runs = 0..draft.missing();
                        let from = draft.sources(&runs);
                        let first = drafts.partition_point(|draft| draft.end <= from.start);
                        let last = drafts.partition_point(|draft| draft.start < from.end);
                        let t = Instant::now();
                        let earlier = Earlier::new(pieces, &drafts[first..last.max(first)]);
                        draft.find(&earlier, runs);
                        times[3] += t.elapsed().as_secs_f64();
                        drop(earlier);
                        drafts.push(draft);
                    }
                }
                if way.len() >= lag
                    && let Some((_, drafts)) = way.pop_front()
                {
                    for draft in drafts {
                        let len = draft.end - draft.start;
                        let at = draft.start % (16 << 20);
                        let to = &mut buffer[at..at + len];
                        let t = Instant::now();
                        draft.look_up(draft.start, to);
                        times[4] += t.elapsed().as_secs_f64();
                        assert!(to == &out[draft.start..draft.end]);
                        if let Some(mut draft) = Arc::into_inner(draft) {
                            draft.take_mates();
                            spare.push(draft);
                        }
                    }
                }
            }
        }
        for (best, time) in best.iter_mut().zip(times) {
            *best = best.min(time);
        }
    }
    best
}
