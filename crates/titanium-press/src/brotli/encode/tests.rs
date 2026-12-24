use alloc::vec;
use alloc::vec::Vec;

use super::writer::Writer;
use super::*;
use crate::brotli::marker::Marker;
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

/// A stream whose stripes are written by hand.
pub(in crate::brotli) struct Stream {
    writer: Writer,
    level: Level,
    pub(in crate::brotli) out: Vec<u8>,
    data: Vec<u8>,
    /// Where the current stripe starts in `out`.
    pub(in crate::brotli) start: usize,
}

impl Stream {
    pub(in crate::brotli) fn new(level: u8) -> Self {
        Self::with_window(level, 16)
    }

    pub(in crate::brotli) fn with_window(level: u8, window_bits: u32) -> Self {
        let mut writer = Writer::new();
        let mut out = Vec::new();
        writer.stream_header(window_bits, &mut out);
        Self {
            writer,
            level: Level::new(level).unwrap(),
            out,
            data: Vec::new(),
            start: 0,
        }
    }

    /// Adds a meta-block that makes `data` with `commands`.
    pub(in crate::brotli) fn block(&mut self, data: &[u8], commands: &[Command]) {
        let range = self.data.len()..self.data.len() + data.len();
        self.data.extend_from_slice(data);
        self.writer.meta_block(
            &self.data,
            range,
            commands,
            self.level,
            false,
            &mut self.out,
        );
    }

    /// Ends a stripe.
    pub(in crate::brotli) fn marker(&mut self) {
        let marker = Marker {
            position: self.data.len() as u64,
            stripe: 0,
            before: *self.data.last_chunk().unwrap_or(&[0; 2]),
        };
        self.writer.metadata(&marker.to_bytes(), &mut self.out);
        let len = self.out.len() - self.start;
        Marker::lengthen_stripe(&mut self.out, len);
        self.start = self.out.len();
    }

    /// Adds a last meta-block, which is empty.
    pub(in crate::brotli) fn end(&mut self) {
        self.writer.finish(&mut self.out);
    }

    /// Ends the last stripe and the stream. Returns the data and the stream.
    pub(in crate::brotli) fn finish(mut self) -> (Vec<u8>, Vec<u8>) {
        self.marker();
        self.end();
        (self.data, self.out)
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
    use super::super::parallel::{compress_jobs, job_len};
    use super::*;

    #[test]
    fn jobs_of_any_length_give_the_same_stream() {
        for layout in LAYOUTS {
            let data = sample(3 * layout.stripe + 1);
            for level in [1, 3, 6, 10].map(|n| Level::new(n).unwrap()) {
                for len in [1, layout.stripe, layout.stripe + 1, data.len()] {
                    let data = &data[..len];
                    let whole = compress_with(Coder::with_layout(level, layout), data);
                    let stripe = layout.stripe / layout.segment;
                    // Parts of a stripe, a whole one, and two.
                    for job in [1, 2, 4, stripe, 2 * stripe] {
                        if stripe % job == 0 || job % stripe == 0 {
                            let threads = 1 + job % 3;
                            let job = job * layout.segment;
                            let out = compress_jobs(data, level, layout, threads, job);
                            assert!(out == whole, "{level:?} {layout:?} {len} {job}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn jobs_get_longer_with_more_input_for_a_thread() {
        let layout = layout(10, 1000, 8000);
        for (segments, threads, expected) in [
            (0, 1, 1),
            (1, 1, 1),
            (15, 4, 1),
            (16, 4, 2),
            (64, 4, 4),
            (63, 4, 2),
            (1000, 4, 8),
            (1000, 1000, 1),
            (100_000, 1000, 8),
            (3, usize::MAX, 1),
        ] {
            let job = job_len(segments * 1000 + 999, &layout, threads);
            assert_eq!(job, expected * 1000, "{segments} {threads}");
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
