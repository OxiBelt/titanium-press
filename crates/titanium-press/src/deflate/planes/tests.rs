//! Decoding in two planes and filling them in gives what the decoder that
//! knows the window gives.

#![allow(clippy::unwrap_used, clippy::panic)]

use super::*;
use crate::deflate::{Deflater, Expect, HistoryPolicy, Level, WindowTransfer, inflate_append};

struct Rng(u32);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }
}

/// Words, runs, noise and copies from any distance up to the window.
fn sample(len: usize, seed: u32) -> Vec<u8> {
    let mut rng = Rng(seed | 1);
    let words = ["window", "plane", "the", "of", "a", "known", "byte", "low"];
    let mut out = Vec::with_capacity(len + 300);
    while out.len() < len {
        match rng.below(12) {
            0 => out.extend((0..rng.below(60)).map(|_| rng.next() as u8)),
            1 => out.extend(std::iter::repeat_n(b'=', rng.below(400))),
            2 | 3 if out.len() > 300 => {
                let from = out.len() - 1 - rng.below(out.len().min(WINDOW_SIZE) - 1);
                for i in from..from + 3 + rng.below(80) {
                    out.push(out[i]);
                }
            }
            _ => {
                out.extend_from_slice(words[rng.below(words.len())].as_bytes());
                out.push(b' ');
            }
        }
    }
    out.truncate(len);
    out
}

/// What the serial decoder gives for `stream` after `window`: the output
/// and the input bytes consumed.
fn serial(stream: &[u8], window: &[u8]) -> Result<(Vec<u8>, usize), DecodeError> {
    let mut out = Vec::new();
    let expect = Expect::Nothing;
    let used = inflate_append(stream, &mut out, None, WINDOW_SIZE, Some(window), expect)?;
    Ok((out, used))
}

/// Decodes `stream` in two planes for as long as that goes, at most `max`
/// bytes, fills them in, and lets the serial decoder do the rest.
fn planar(stream: &[u8], window: &[u8], max: usize) -> Result<(Vec<u8>, usize), DecodeError> {
    let mut planes = Planes::new(max);
    let mut core = Core::new(WINDOW_SIZE);
    let mut ip = 0;
    while planes.decode_block(&mut core, stream, &mut ip)? && !core.is_done() {}
    assert!(planes.len() <= max);

    let mut history = History::new();
    history.push(window);
    let mut out = vec![0; planes.len()];
    // In pieces, which may start and end anywhere.
    let mut at = 0;
    for piece in out.chunks_mut(3001) {
        history.fill(&planes, at, piece);
        at += piece.len();
    }
    let mut next = History::new();
    next.follow(&history, &planes);
    history.push(&out);
    assert!(next.window() == history.window());

    let mut ring = Window::new(WINDOW_SIZE, HistoryPolicy::Eager, WindowTransfer::Compact);
    ring.preset(next.window());
    let (start, mut op) = (out.len(), 0);
    loop {
        match core.run(stream, &mut ip, &mut out[start..], &mut op, &ring)? {
            Status::Done => break,
            Status::NeedsInput => return Err(DecodeError::Truncated),
            Status::NeedsOutput => out.resize(start + op + 5000, 0),
        }
    }
    out.truncate(start + op);
    Ok((out, ip))
}

/// A stream after `window` with blocks of every type.
fn compress(data: &[u8], window: &[u8], level: u8) -> Vec<u8> {
    let level = Level::new(level).unwrap();
    let mut out = Vec::new();
    let mut deflater = Deflater::with_dictionary(level, window);
    deflater.write(data, &mut out);
    deflater.finish(&mut out);
    out
}

#[test]
fn planes_filled_in_are_the_output_of_the_serial_decoder() {
    let window = sample(WINDOW_SIZE, 1);
    // The window again, so that matches reach all of it, then new data.
    let mut data = window[20_000..].to_vec();
    data.extend_from_slice(&window[..25_000]);
    data.extend_from_slice(&sample(250_000, 2));
    data.extend((0..3000).map(|i| ((i * i) >> 5) as u8));
    for level in [0, 1, 2, 6, 9] {
        for len in [0, 1, 200, 30_000, data.len()] {
            let mut stream = compress(&data[..len], &window, level);
            let used = stream.len();
            stream.extend_from_slice(&[0xa5; 20]);
            for end in [used, stream.len()] {
                let stream = &stream[..end];
                let expected = Ok((data[..len].to_vec(), used));
                assert!(serial(stream, &window) == expected, "{level} {len}");
                for max in [0, 290, 1000, 40_000, 1 << 20] {
                    let got = planar(stream, &window, max);
                    assert!(got == expected, "{level} {len} {max}");
                }
            }
        }
    }
}

#[test]
fn output_goes_on_in_other_planes() {
    // Also with less than a whole window at the start.
    let window = sample(WINDOW_SIZE, 8);
    for window in [&window[..], &window[..100]] {
        // Copies of the window, that go from one plane to the next.
        let mut data = window.repeat(3);
        data.extend_from_slice(&sample(100_000, 9));
        data.extend_from_slice(&[7; 70_000]);
        for max in [300, 5000, WINDOW_SIZE, 70_000] {
            // They take turns, so there is other output in them.
            let mut planes = [Planes::new(max), Planes::new(max)];
            for level in [0, 1, 6] {
                let stream = compress(&data, window, level);
                go_on(&stream, window, &data, &mut planes);
            }
        }
    }
}

/// Decodes `stream` after `window` in two planes in turn.
fn go_on(stream: &[u8], window: &[u8], data: &[u8], planes: &mut [Planes; 2]) {
    let mut history = History::new();
    history.push(window);
    let mut core = Core::new(WINDOW_SIZE);
    let (mut ip, mut out) = (0, Vec::new());
    planes[0].clear();
    loop {
        let [now, later] = planes;
        while !core.is_done() && now.decode_block(&mut core, stream, &mut ip).unwrap() {}
        let start = out.len();
        out.resize(start + now.len(), 0);
        history.fill(now, 0, &mut out[start..]);
        assert!(out[start..] == data[start..out.len()], "{start}");
        let mut next = History::new();
        next.follow(&history, now);
        let all = [window, &out].concat();
        let last = &all[all.len().saturating_sub(WINDOW_SIZE)..];
        assert!(next.window() == last, "{start}");
        if out.len() == start {
            break;
        }
        later.follow(now);
        assert_eq!(later.len(), 0);
        planes.swap(0, 1);
    }
    // The decoding loop stops short of the end of the input.
    assert!(core.is_done() || stream.len() - ip < IN_MARGIN);
}

#[test]
fn a_whole_window_is_all_that_the_decoder_has_to_know() {
    // Damaged streams: the two planes give the error, or the output of a
    // stream that is still valid, without the bytes of the window.
    let window = sample(WINDOW_SIZE, 3);
    let mut data = window[10_000..20_000].to_vec();
    data.extend_from_slice(&sample(20_000, 4));
    let mut rng = Rng(77);
    let mut errors = 0;
    for round in 0..600_u32 {
        let mut stream = compress(&data, &window, 1 + (round % 9) as u8);
        // Often in the header of the first block.
        let at = rng.below(if round % 2 == 0 { 100 } else { stream.len() });
        stream[at] ^= 1 << rng.below(8);
        if round % 7 == 0 {
            stream.truncate(rng.below(stream.len()) + 1);
        }
        let expected = serial(&stream, &window);
        errors += usize::from(expected.is_err());
        let got = planar(&stream, &window, 1 << 20);
        assert!(got == expected, "{round}: {:?} {:?}", got.err(), expected);
    }
    assert!(errors > 100, "{errors}");
}

#[test]
fn a_history_keeps_the_last_bytes() {
    let data = sample(100_000, 5);
    for sizes in [&[1usize, 300, 32_768, 5][..], &[40_000, 1, 32_767], &[0, 7]] {
        let mut history = History::new();
        let mut at = 0;
        for &n in sizes.iter().cycle().take(20) {
            let n = n.min(data.len() - at);
            history.push(&data[at..at + n]);
            at += n;
            let window = &data[at.saturating_sub(WINDOW_SIZE)..at];
            assert!(history.window() == window, "{at}");
        }
    }
}

#[test]
fn every_position_of_the_window_has_a_code() {
    let mut planes = Planes::new(1000);
    let window = sample(WINDOW_SIZE, 6);
    let mut history = History::new();
    history.push(&window);
    // Without output, the next window is the same one.
    let mut next = History::new();
    next.follow(&history, &planes);
    assert!(next.window() == window);
    // A stored block of every byte value stays as it is.
    let bytes: Vec<u8> = (0..=255).collect();
    let mut stream = vec![1, 0, 1, 0xff, 0xfe];
    stream.extend_from_slice(&bytes);
    let mut core = Core::new(WINDOW_SIZE);
    let mut ip = 0;
    assert_eq!(planes.decode_block(&mut core, &stream, &mut ip), Ok(true));
    assert!(core.is_done() && ip == stream.len());
    let mut out = vec![0; planes.len()];
    history.fill(&planes, 0, &mut out);
    assert_eq!(out, bytes);
    // Cleared, the planes are as new, also if they followed others.
    let mut others = Planes::new(1000);
    others.follow(&planes);
    others.rewind();
    next.follow(&history, &others);
    let end = [&window, &bytes[..]].concat();
    assert!(next.window() == &end[256..]);
    for mut planes in [planes, others] {
        planes.clear();
        assert_eq!(planes.len(), 0);
        next.follow(&history, &planes);
        assert!(next.window() == window);
    }
}
