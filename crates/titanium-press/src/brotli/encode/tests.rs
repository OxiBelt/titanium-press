#[cfg(feature = "std")]
pub(in crate::brotli) mod by_hand;

use alloc::vec;
use alloc::vec::Vec;

use super::segment::Layout;
use super::*;
use crate::brotli::{DecodeOptions, decompress};

/// Pseudo-random numbers below `n`.
pub(in crate::brotli) fn random(mut state: u64) -> impl FnMut(usize) -> usize {
    move |n| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 20) as usize % n
    }
}

/// `len` bytes with words, numbers, noise, runs, and copies of all kinds
/// from everywhere.
pub(in crate::brotli) fn sample(len: usize) -> Vec<u8> {
    let mut random = random(0x9e37_79b9_7f4a_7c15);
    let mut data = Vec::with_capacity(len + 200);
    while data.len() < len {
        match random(8) {
            0..3 => data.extend_from_slice(
                [&b"the time of "[..], b"information, ", b"<div class=\""][random(3)],
            ),
            3 => data.extend((0..random(9)).map(|_| b'0' + random(10) as u8)),
            4 => data.extend((0..random(30)).map(|_| random(256) as u8)),
            5 => data.resize(data.len() + random(100), random(3) as u8),
            _ if data.is_empty() => {}
            _ => {
                let start = random(data.len());
                let end = data.len().min(start + 2 + random(60));
                data.extend_from_within(start..end);
            }
        }
    }
    data.truncate(len);
    data
}

/// Ways to divide the input: with windows shorter and longer than a segment
/// and a stripe.
pub(in crate::brotli) const LAYOUTS: [Layout; 4] = [
    layout(10, 512, 4096),
    layout(10, 2048, 2048),
    layout(12, 1000, 3000),
    layout(16, 700, 2800),
];

const fn layout(window_bits: u32, segment: usize, stripe: usize) -> Layout {
    Layout {
        window_bits,
        segment,
        stripe,
    }
}

fn levels() -> impl Iterator<Item = Level> {
    (0..=11).map(|n| Level::new(n).unwrap())
}

/// Every level with every layout and lengths around those of segments and
/// stripes. The slow levels have fewer of them.
pub(in crate::brotli) fn cases() -> impl Iterator<Item = (Level, Layout, usize)> {
    let layouts = levels().flat_map(|level| LAYOUTS.map(|layout| (level, layout)));
    layouts.flat_map(|(level, layout)| {
        let Layout {
            segment, stripe, ..
        } = layout;
        let around = [segment, stripe, stripe + segment, 3 * stripe];
        let around = around.into_iter().flat_map(|len| [len, len + 1, len - 1]);
        let step = if level.get() < 10 { 1 } else { 4 };
        let lengths = [1, 0, 2, 100].into_iter().chain(around).step_by(step);
        lengths.map(move |len| (level, layout, len))
    })
}

/// A [`sample`] as long as the longest of the [`cases`].
pub(in crate::brotli) fn longest_sample() -> Vec<u8> {
    sample(LAYOUTS.iter().map(|l| 3 * l.stripe + 1).max().unwrap())
}

fn decode(stream: &[u8]) -> Vec<u8> {
    decompress(stream, &DecodeOptions::default()).unwrap()
}

#[test]
fn writes_of_any_size_give_the_same_stream() {
    let data = longest_sample();
    let mut random = random(5);
    for (level, layout, len) in cases() {
        let data = &data[..len];
        let whole = compress_with(Coder::with_layout(level, layout), data);
        assert!(decode(&whole) == data, "{level:?} {layout:?} {len}");
        let mut encoder = Encoder::with_coder(Coder::with_layout(level, layout));
        let mut out = Vec::new();
        let mut rest = data;
        let most = [50, 900, 20_000][random(3)];
        while !rest.is_empty() {
            let (now, later) = rest.split_at(rest.len().min(random(most)));
            encoder.write(now, &mut out);
            rest = later;
            assert_eq!(encoder.total_in(), (len - rest.len()) as u64);
        }
        encoder.finish(&mut out);
        assert!(out == whole, "{level:?} {layout:?} {len}");
    }
}

#[test]
fn a_flush_makes_all_input_decodable() {
    let mut random = random(6);
    for level in levels() {
        for layout in LAYOUTS {
            let data = sample(2 * layout.stripe + 500);
            let mut encoder = Encoder::with_coder(Coder::with_layout(level, layout));
            let mut out = Vec::new();
            encoder.flush(&mut out);
            let mut written = 0;
            // The second one is behind a segment, the third behind a stripe.
            for next in [0, layout.segment, layout.stripe, data.len()] {
                while written < next {
                    let end = next.min(written + 1 + random(1500));
                    encoder.write(&data[written..end], &mut out);
                    written = end;
                    if random(2) == 0 || written == next {
                        encoder.flush(&mut out);
                        let mut stream = out.clone();
                        // An empty meta-block ends the stream.
                        stream.push(3);
                        assert!(decode(&stream) == data[..written], "{level:?} {written}");
                        let before = out.len();
                        encoder.flush(&mut out);
                        assert_eq!(out.len(), before);
                    }
                }
            }
            encoder.finish(&mut out);
            assert!(decode(&out) == data);
        }
    }
}

#[test]
fn old_input_is_dropped() {
    let layout = layout(10, 512, 4096);
    let mut encoder = Encoder::with_coder(Coder::with_layout(Level::DEFAULT, layout));
    let mut out = Vec::new();
    for _ in 0..100 {
        encoder.write(&sample(300), &mut out);
        assert!(encoder.buffer.len() <= 2 * layout.window() + layout.segment);
    }
    encoder.finish(&mut out);
    assert!(decode(&out) == sample(300).repeat(100));
}

#[test]
fn noise_takes_only_a_few_bytes_more() {
    let mut random = random(7);
    let noise: Vec<u8> = (0..longest_sample().len())
        .map(|_| random(256) as u8)
        .collect();
    for (level, layout, len) in cases() {
        let data = &noise[..len];
        let out = compress_with(Coder::with_layout(level, layout), data);
        let segments = len.div_ceil(layout.segment);
        // A meta-block takes at most 5 bytes, and an empty one up to 2. A
        // marker takes 21.
        let markers = match len.div_ceil(layout.stripe) {
            0 | 1 => 0,
            stripes => stripes,
        };
        assert!(out.len() <= len + 7 * segments + 21 * markers + 2);
        assert!(decode(&out) == data);
    }
}

#[test]
fn levels_have_the_windows_and_stripes_of_their_table() {
    let windows = [18, 18, 20, 20, 20, 21, 22, 22, 22, 22, 24, 24];
    let stripes = [16, 16, 16, 16, 16, 32, 32, 32, 32, 32, 64, 64];
    for ((level, bits), stripe) in levels().zip(windows).zip(stripes) {
        let layout = Layout::new(level);
        assert_eq!(layout.window_bits, bits);
        assert_eq!(layout.segment, 1 << 20);
        assert_eq!(layout.stripe, stripe << 20);
        assert!(layout.stripe >= 4 << bits);
    }
}

#[cfg(feature = "std")]
mod parallel {
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
    use std::thread::sleep;
    use std::time::Duration;

    use super::super::parallel::{
        Piece, Places, Queue, compress_queue, longest_run, share, takes_last, writer,
    };
    use super::*;

    #[test]
    fn runs_of_any_length_give_the_same_stream() {
        for layout in LAYOUTS {
            let data = sample(3 * layout.stripe + 1);
            for level in [1, 3, 6, 10].map(|n| Level::new(n).unwrap()) {
                for len in [1, layout.stripe, layout.stripe + 1, data.len()] {
                    let data = &data[..len];
                    let whole = compress_with(Coder::with_layout(level, layout), data);
                    let segments = len.div_ceil(layout.segment);
                    for (threads, longest) in [(1, 1), (2, 3), (3, 1), (3, 100), (5, 2)] {
                        let queue = Queue::new(segments, threads, longest, threads % 2 == 0);
                        let out = compress_queue(data, level, layout, queue);
                        assert!(out == whole, "{level:?} {layout:?} {len} {threads}");
                    }
                }
            }
        }
    }

    /// A thread that takes over segments can go back in the input.
    #[test]
    fn segments_in_any_order_give_the_same_stream() {
        let mut random = random(8);
        for level in levels() {
            for layout in LAYOUTS {
                let data = sample(2 * layout.stripe + 1);
                let whole = compress_with(Coder::with_layout(level, layout), &data);
                let mut order: Vec<_> = (0..data.len().div_ceil(layout.segment)).collect();
                for i in 1..order.len() {
                    order.swap(i, random(i + 1));
                }
                let mut out = vec![0; whole.len() + 1];
                let mut places = Places::new(&mut out, 1);
                let mut write = writer(&data, level, layout);
                for &segment in &order {
                    places.settle(0, segment, write(segment, Vec::new()));
                }
                assert_eq!(places.rest.len(), 1);
                for (place, bytes) in places.settled.remove(0) {
                    place.copy_from_slice(&bytes);
                }
                assert!(
                    out[..whole.len()] == whole,
                    "{level:?} {layout:?} {order:?}"
                );
            }
        }
    }

    #[test]
    fn every_segment_is_taken_once() {
        let mut random = random(9);
        for segments in [1, 2, 3, 10, 33, 203, 1000] {
            for threads in [1, 2, 3, 4, 16, 30, 500] {
                for longest in [1, 2, 8, 32] {
                    for takes_last in [false, true] {
                        let mut queue = Queue::new(segments, threads, longest, takes_last);
                        // The system may have refused some of the threads.
                        let mut threads: Vec<_> = (0..1 + random(threads.min(segments))).collect();
                        let mut taken = vec![0; segments];
                        while !threads.is_empty() {
                            let i = random(threads.len());
                            if let Some(segment) = queue.next(threads[i]) {
                                taken[segment] += 1;
                            } else {
                                threads.swap_remove(i);
                            }
                        }
                        assert!(taken.iter().all(|&n| n == 1), "{queue:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_thread_without_a_run_takes_half_of_another_one() {
        for takes_last in [false, true] {
            let mut queue = Queue::new(12, 3, 32, takes_last);
            let mut next = |thread| queue.next(thread);
            assert_eq!([0, 1, 2, 0].map(&mut next), [0, 4, 8, 1].map(Some));
            assert_eq!([2; 3].map(&mut next), [9, 10, 11].map(Some));
            // Thread 0 has 2 and 3 left, and thread 1 has 5, 6 and 7.
            let first = if takes_last { 6 } else { 7 };
            assert_eq!(next(2), Some(first));
        }
        // Whether a single segment that is left goes to another thread.
        for takes_last in [false, true] {
            let mut queue = Queue::new(4, 2, 32, takes_last);
            assert_eq!(
                [0, 1, 1].map(|thread| queue.next(thread)),
                [0, 2, 3].map(Some)
            );
            assert_eq!(queue.next(1), takes_last.then_some(1));
            assert_eq!(queue.next(1), None);
            assert_eq!(queue.next(0), (!takes_last).then_some(1));
            assert_eq!(queue.next(0), None);
        }
    }

    #[test]
    fn equally_fast_threads_enter_one_window_each() {
        let mut queue = Queue::new(203, 16, 32, false);
        let mut last = [None; 16];
        let mut starts = 0;
        loop {
            let next: [_; 16] = core::array::from_fn(|thread| queue.next(thread));
            if next == [None; 16] {
                break;
            }
            for (last, next) in last.iter_mut().zip(next) {
                starts += usize::from(next.is_some() && next != last.map(|n: usize| n + 1));
                *last = next;
            }
        }
        assert_eq!(starts, 16);
    }

    #[test]
    fn runs_have_the_length_for_their_level() {
        let expected = [4, 4, 16, 16, 16, 32, 32, 32, 32, 32, 64, 64];
        for (level, expected) in levels().zip(expected) {
            let layout = Layout::new(level);
            let longest = longest_run(&layout);
            assert_eq!(longest, expected);
            // Long inputs have runs of this length, so that from level 2 on
            // each run is a stripe and needs no window.
            assert!(layout.stripe.is_multiple_of(longest * layout.segment));
            let starts = |segments, threads| {
                let mut queue = Queue::new(segments, threads, longest, takes_last(level));
                (0..threads).map(move |thread| queue.next(thread).unwrap())
            };
            assert!(starts(4 * 64, 4).eq((0..4).map(|run| run * longest)));
            // Short ones have a run for each thread.
            assert!(starts(7, 4).eq([0, 1, 3, 5]));
        }
    }

    /// The piece of a segment, for tests without a coder: its number, up to
    /// 20 times.
    fn numbers(segment: usize, mut bytes: Vec<u8>) -> Piece {
        assert!(bytes.is_empty());
        bytes.resize(segment * 7 % 21, segment as u8);
        Piece {
            bytes,
            marker: None,
        }
    }

    #[test]
    fn threads_join_their_pieces() {
        for segments in [1, 2, 10, 200] {
            let expected: Vec<u8> = (0..segments)
                .flat_map(|segment| numbers(segment, Vec::new()).bytes)
                .collect();
            for threads in [1, 2, 3, 8] {
                for longest in [1, 4, 100] {
                    let mut out = vec![0; expected.len() + 5];
                    let queue = Queue::new(segments, threads, longest, true);
                    let len = share(&mut out, queue, || numbers);
                    assert!(out[..len] == expected, "{segments} {threads} {longest}");
                }
            }
        }
    }

    #[test]
    fn a_panic_of_one_thread_ends_the_call() {
        for threads in [1, 2, 5] {
            for failing in [0, 5, 11] {
                let queue = Queue::new(12, threads, 2, true);
                let worker = || {
                    move |segment, bytes| {
                        if segment == failing {
                            // The others are most likely waiting by then.
                            sleep(Duration::from_millis(20));
                            resume_unwind(Box::new("failed"));
                        }
                        numbers(segment, bytes)
                    }
                };
                let call = || share(&mut [0; 300], queue, worker);
                let panic = catch_unwind(AssertUnwindSafe(call)).unwrap_err();
                assert_eq!(panic.downcast_ref(), Some(&"failed"));
            }
        }
    }
}

#[test]
fn a_stream_of_one_segment_has_a_window_that_fits() {
    for (len, bits) in [
        (0, 16),
        (65_520, 16),
        (65_521, 17),
        (200_000, 18),
        (1 << 20, 21),
    ] {
        let data = vec![7; len];
        let out = compress(&data, Level::DEFAULT);
        // The bits of RFC 7932 section 9.1.
        let expected = match bits {
            16 => out[0] & 1 == 0,
            17 => out[0] & 0x7f == 1,
            _ => u32::from(out[0] & 15) == (bits - 17) << 1 | 1,
        };
        assert!(expected, "{len} {:#x}", out[0]);
        assert!(decode(&out) == data);
    }
}
