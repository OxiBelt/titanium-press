//! The kernels of the decoding loop against the portable loop: every
//! kernel the processor supports must decode every stream, valid or not,
//! however it is split, to the same output, errors and streaming state.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::cell::Cell;

use super::{CANDIDATES, Kernel, OUT_MARGIN};
use crate::accel;
use crate::deflate::inflate::{Core, Status};
use crate::deflate::window::Window;
use crate::deflate::{
    DecodeError, HistoryPolicy, Inflater, Level, WINDOW_SIZE, WindowTransfer, deflate, inflate,
};

thread_local! {
    /// The loop this thread's decoders use: `Some(None)` for the portable
    /// loop, `Some(Some(kernel))` for a kernel; `None` follows the
    /// policy. Per thread, so that tests running in parallel do not
    /// share it, unlike the process-wide policy.
    pub(super) static FORCED: Cell<Option<Option<Kernel>>> = const { Cell::new(None) };
}

/// Runs `f` with `kernel` (`None`: the portable loop) forced.
fn with<T>(kernel: Option<Kernel>, f: impl FnOnce() -> T) -> T {
    FORCED.set(Some(kernel));
    let result = f();
    FORCED.set(None);
    result
}

/// The kernels to compare with the portable loop, with their names.
fn kernels() -> Vec<(&'static str, Kernel)> {
    accel::supported(CANDIDATES)
        .into_iter()
        .map(|(backend, kernel)| (backend.name(), kernel))
        .collect()
}

/// Shrinks sizes under Miri, which is slow.
fn scaled(n: usize) -> usize {
    if cfg!(miri) { n / 64 + 1 } else { n }
}

/// A small deterministic generator (xorshift64*).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Text-like data: words with spaces and punctuation.
fn text(len: usize, seed: u64) -> Vec<u8> {
    const WORDS: [&str; 16] = [
        "the",
        "decoder",
        "window",
        "<div class=\"item\">",
        "match",
        "of",
        "a",
        "literal",
        "and",
        "block",
        "</div>\n",
        "length",
        "distance",
        "huffman",
        "table",
        "stream",
    ];
    let mut rng = Rng(seed | 1);
    let mut out = Vec::with_capacity(len + 32);
    while out.len() < len {
        out.extend_from_slice(WORDS[rng.below(WORDS.len())].as_bytes());
        out.push(if rng.below(9) == 0 { b'.' } else { b' ' });
    }
    out.truncate(len);
    out
}

/// Binary-like data: random bytes, runs and copies of earlier data at
/// every distance up to the window.
fn binary(len: usize, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed | 1);
    let mut out = Vec::with_capacity(len + 300);
    while out.len() < len {
        match rng.below(4) {
            0 => {
                for _ in 0..rng.below(40) + 1 {
                    out.push(rng.next() as u8);
                }
            }
            1 => {
                let byte = rng.next() as u8;
                let n = rng.below(300) + 1;
                out.extend(std::iter::repeat_n(byte, n));
            }
            _ if !out.is_empty() => {
                let dist = 1 + rng.below(out.len().min(WINDOW_SIZE + 10));
                let n = rng.below(300) + 3;
                for _ in 0..n {
                    out.push(out[out.len() - dist]);
                }
            }
            _ => out.push(0),
        }
    }
    out.truncate(len);
    out
}

/// What a decoder did: each call's consumed bytes (`None` after an error,
/// where the bit position is unspecified and differs with the loops that
/// ran), produced bytes and result, and the output, including what each
/// call wrote before an error.
#[derive(Debug, PartialEq)]
struct Trace {
    calls: Vec<(Option<usize>, usize, Result<Status, DecodeError>)>,
    out: Vec<u8>,
}

/// Decodes `stream` like the streaming decoder, with input pieces and
/// output slices of the sizes of `ins` and `outs` (cycled), the loop of
/// call `k` being `pick(k)`.
fn drive(
    stream: &[u8],
    ins: &[usize],
    outs: &[usize],
    pick: &dyn Fn(usize) -> Option<Kernel>,
) -> Trace {
    let mut core = Core::new(WINDOW_SIZE);
    let mut window = Window::new(WINDOW_SIZE, HistoryPolicy::Powers, WindowTransfer::Compact);
    let room = outs.iter().map(|&n| n.min(1 << 20)).max().unwrap();
    // Slack after the output slice: the loops must not write there.
    let mut buf = vec![0xa5u8; room + 64];
    let mut trace = Trace {
        calls: Vec::new(),
        out: Vec::new(),
    };
    let mut pos = 0usize;
    for call in 0usize.. {
        let n_in = ins[call % ins.len()];
        let n_out = outs[call % outs.len()].min(room);
        let input = &stream[pos..stream.len().min(pos.saturating_add(n_in))];
        let (mut ip, mut op) = (0, 0);
        buf[n_out..].fill(0xa5);
        let result = with(pick(call), || {
            core.run(input, &mut ip, &mut buf[..n_out], &mut op, &window)
        });
        assert!(
            buf[n_out..].iter().all(|&b| b == 0xa5),
            "wrote past the slice"
        );
        trace.out.extend_from_slice(&buf[..op]);
        trace
            .calls
            .push((result.is_ok().then_some(ip), op, result.clone()));
        pos += ip;
        match result {
            Ok(Status::Done) | Err(_) => break,
            Ok(Status::NeedsInput) if pos == stream.len() => break,
            Ok(_) => window.update(&buf[..op]),
        }
        assert!(call < 10_000_000, "no progress");
    }
    trace
}

/// Decodes `stream` at once into an output of `room` bytes, without a
/// window, like the one-shot decoder, from the offsets `shift` of
/// misaligned copies of the input and output.
fn whole(stream: &[u8], room: usize, shift: usize, kernel: Option<Kernel>) -> Trace {
    whole_within(stream, room, shift, kernel, WINDOW_SIZE)
}

/// [`whole`] with matches limited to `ceiling` bytes back, as a zlib
/// header's window size limits them.
fn whole_within(
    stream: &[u8],
    room: usize,
    shift: usize,
    kernel: Option<Kernel>,
    ceiling: usize,
) -> Trace {
    let mut input = vec![0u8; shift];
    input.extend_from_slice(stream);
    let mut buf = vec![0x5au8; shift + room + 64];
    let mut core = Core::new(ceiling);
    let window = Window::new(ceiling, HistoryPolicy::Eager, WindowTransfer::Compact);
    let (mut ip, mut op) = (0, 0);
    let out = &mut buf[shift..shift + room];
    let result = with(kernel, || {
        core.run(&input[shift..], &mut ip, out, &mut op, &window)
    });
    assert!(
        buf[shift + room..].iter().all(|&b| b == 0x5a),
        "wrote past the slice"
    );
    Trace {
        calls: vec![(result.is_ok().then_some(ip), op, result)],
        out: buf[shift..shift + op].to_vec(),
    }
}

/// Input piece and output slice sizes of the streaming comparisons: a
/// whole stream, slices just around the kernels' margins and the
/// window, and small pieces.
const SPLITS: [(&[usize], &[usize]); 6] = [
    (&[usize::MAX], &[usize::MAX]),
    (&[usize::MAX], &[OUT_MARGIN + 11]),
    (&[usize::MAX], &[65_536]),
    (&[40, 7, 1000], &[300, 4096, 333]),
    (&[usize::MAX], &[1, 2000, 291, 292, 17]),
    (&[16, 15, 14, 100_000], &[50_000, 999]),
];

/// Decodes `stream` with `kernel` into two planes of at most `room` bytes,
/// without knowing the window: the planes with the window before them, the
/// input consumed (`None` after an error) and the result of the last call.
#[cfg(feature = "std")]
fn two_planes(
    stream: &[u8],
    room: usize,
    kernel: Option<Kernel>,
) -> (Vec<u8>, Vec<u8>, Option<usize>, Result<bool, DecodeError>) {
    use crate::deflate::planes::Planes;
    with(kernel, || {
        let mut planes = Planes::new(room);
        let mut core = Core::new(WINDOW_SIZE);
        let mut ip = 0;
        loop {
            let result = planes.decode_block(&mut core, stream, &mut ip);
            if result != Ok(true) || core.is_done() {
                let consumed = result.is_ok().then_some(ip);
                let (low, high) = planes.into_parts();
                return (low, high, consumed, result);
            }
        }
    })
}

/// Compares every kernel with the portable loop on `stream`: at once
/// with misaligned buffers, and streaming with every split, also
/// switching between a kernel and the portable loop on every call, and
/// into two planes.
fn compare(stream: &[u8], room: usize) {
    let portable = whole(stream, room, 0, None);
    #[cfg(feature = "std")]
    for room in [room, room / 2] {
        let portable = two_planes(stream, room, None);
        for (name, kernel) in kernels() {
            let got = two_planes(stream, room, Some(kernel));
            assert!(got == portable, "{name}, two planes, {room}");
        }
    }
    // Under Miri, only the splits that need few calls.
    let splits: Vec<_> = SPLITS[..if cfg!(miri) { 2 } else { SPLITS.len() }]
        .iter()
        .map(|(ins, outs)| (ins, outs, drive(stream, ins, outs, &|_| None)))
        .collect();
    for (name, kernel) in kernels() {
        for shift in [0, 1, 3, 7] {
            let got = whole(stream, room, shift, Some(kernel));
            assert_eq!(got, portable, "{name}, shift {shift}");
        }
        for (ins, outs, expected) in &splits {
            let got = drive(stream, ins, outs, &|_| Some(kernel));
            assert_eq!(&got, expected, "{name}, {ins:?} {outs:?}");
            let mixed = drive(stream, ins, outs, &|k| (k % 2 == 1).then_some(kernel));
            assert_eq!(&mixed, expected, "{name} mixed, {ins:?} {outs:?}");
        }
    }
}

#[test]
fn kernels_decode_encoder_output_like_the_portable_loop() {
    let n = scaled(70_000);
    for (kind, data) in [("text", text(n, 1)), ("binary", binary(n, 2))] {
        for level in 0..=9 {
            if cfg!(miri) && level % 3 != 1 {
                continue;
            }
            let stream = deflate(&data, Level::new(level).unwrap());
            let trace = whole(&stream, data.len() + 1000, 0, None);
            assert_eq!(trace.out, data, "{kind} level {level}");
            compare(&stream, data.len() + 1000);
        }
    }
}

#[test]
fn kernels_decode_every_length_like_the_portable_loop() {
    // Lengths around every threshold of the loops, with exact outputs,
    // where the margins end the kernels early.
    let mut lens: Vec<usize> = (0..scaled(320)).collect();
    if !cfg!(miri) {
        lens.extend([
            511, 512, 513, 1023, 1024, 4095, 4096, 32_767, 32_768, 32_769,
        ]);
    }
    for len in lens {
        for (data, level) in [(text(len, len as u64), 6), (binary(len, 9), 1)] {
            let stream = deflate(&data, Level::new(level).unwrap());
            for room in [len, len + 1, len + OUT_MARGIN, len + OUT_MARGIN + 40] {
                let portable = whole(&stream, room, 0, None);
                for (name, kernel) in kernels() {
                    assert_eq!(
                        whole(&stream, room, 5, Some(kernel)),
                        portable,
                        "{name} {len} {room}"
                    );
                }
            }
        }
    }
}

/// Writes DEFLATE bits by hand: fixed-code blocks with chosen literals
/// and matches.
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    acc: u64,
    n: u32,
}

const LENGTH_BASE: [u32; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const DIST_BASE: [u32; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];

impl Bits {
    fn put(&mut self, v: u32, n: u32) {
        self.acc |= u64::from(v) << self.n;
        self.n += n;
        while self.n >= 8 {
            self.bytes.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    /// A fixed literal/length code.
    fn symbol(&mut self, sym: u32) {
        let (code, len) = match sym {
            0..=143 => (0x30 + sym, 8),
            144..=255 => (0x190 + sym - 144, 9),
            256..=279 => (sym - 256, 7),
            _ => (0xc0 + sym - 280, 8),
        };
        self.put(code.reverse_bits() >> (32 - len), len);
    }

    fn literal(&mut self, byte: u8) {
        self.symbol(u32::from(byte));
    }

    /// A match; its length and distance must be valid.
    fn copy(&mut self, len: u32, dist: u32) {
        let l = LENGTH_BASE.iter().rposition(|&b| b <= len).unwrap();
        let l = if len == 258 { 28 } else { l.min(27) };
        self.symbol(257 + l as u32);
        let extra = [
            0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4,
        ]
        .get(l)
        .copied()
        .unwrap_or(5);
        if l < 28 {
            self.put(len - LENGTH_BASE[l], extra);
        }
        let d = DIST_BASE.iter().rposition(|&b| b <= dist).unwrap();
        self.put((d as u32).reverse_bits() >> 27, 5);
        self.put(dist - DIST_BASE[d], (d as u32 / 2).saturating_sub(1));
    }

    fn finish(mut self) -> Vec<u8> {
        self.symbol(256);
        self.put(0, 7);
        self.bytes
    }
}

/// A fixed-code block of `prefix` random literals followed by `ops`:
/// `(len, dist)` matches, or literals for `len == 0`.
fn crafted(prefix: usize, ops: &[(u32, u32)]) -> (Vec<u8>, Vec<u8>) {
    let mut rng = Rng(7);
    let mut bits = Bits::default();
    bits.put(0b011, 3);
    let mut data = Vec::new();
    for _ in 0..prefix {
        let byte = rng.next() as u8;
        bits.literal(byte);
        data.push(byte);
    }
    for &(len, dist) in ops {
        if len == 0 {
            bits.literal(dist as u8);
            data.push(dist as u8);
            continue;
        }
        bits.copy(len, dist);
        for _ in 0..len {
            data.push(data[data.len() - dist as usize]);
        }
    }
    (bits.finish(), data)
}

#[test]
fn kernels_copy_every_distance_like_the_portable_loop() {
    // Distances 1..=40 with lengths around the chunk sizes, then the
    // farthest distances and the longest matches.
    let mut ops = Vec::new();
    let near = if cfg!(miri) { 18 } else { 40 };
    for dist in 1..=near {
        for len in [3, 4, 15, 16, 17, 31, 32, 33, 47, 48, 49, 80, 257, 258] {
            if cfg!(miri) && len > 49 {
                continue;
            }
            ops.push((len, dist));
            ops.push((0, dist));
        }
    }
    let (stream, data) = crafted(100, &ops);
    assert_eq!(inflate(&stream, &Default::default()).unwrap(), data);
    compare(&stream, data.len() + 300);

    if !cfg!(miri) {
        let mut ops = vec![(258, 32_768), (258, 32_767), (3, 32_768), (100, 24_577)];
        ops.extend((1..200).map(|k| (3 + k % 256, 32_768 - 97 * k)));
        let (stream, data) = crafted(33_000, &ops);
        assert_eq!(inflate(&stream, &Default::default()).unwrap(), data);
        compare(&stream, data.len() + 300);
    }
}

#[test]
fn kernels_report_the_errors_of_the_portable_loop() {
    // A distance past the output, invalid length and distance symbols,
    // each after enough output for the kernels to run.
    let mut far = Bits::default();
    far.put(0b011, 3);
    for k in 0..400 {
        far.literal(k as u8);
    }
    let mut bad_len = Bits::default();
    bad_len.put(0b011, 3);
    let mut bad_dist = Bits::default();
    bad_dist.put(0b011, 3);
    for k in 0..400 {
        bad_len.literal(k as u8);
        bad_dist.literal(k as u8);
    }
    far.copy(10, 401);
    bad_len.symbol(286);
    bad_dist.symbol(260);
    bad_dist.put(30u32.reverse_bits() >> 27, 5);
    // Input after the error, so that the kernels reach it.
    for bits in [&mut far, &mut bad_len, &mut bad_dist] {
        for _ in 0..64 {
            bits.literal(b'x');
        }
    }
    let cases = [
        (far.finish(), DecodeError::DistanceTooFarBack),
        (bad_len.finish(), DecodeError::InvalidLiteralLength),
        (bad_dist.finish(), DecodeError::InvalidDistance),
    ];
    for (stream, error) in cases {
        let trace = whole(&stream, 2000, 0, None);
        assert_eq!(trace.calls[0].2, Err(error.clone()));
        assert_eq!(trace.out.len(), 400);
        compare(&stream, 2000);
    }
}

#[test]
fn kernels_limit_distances_to_the_ceiling_like_the_portable_loop() {
    // Matches within the output but farther back than a small window
    // allows must fail in the kernels as in the portable loop.
    for ceiling in [256, 512, 1024] {
        for dist in [ceiling - 1, ceiling, ceiling + 1, ceiling + 17] {
            let mut ops = vec![(0, 0); 64];
            ops.push((10, dist as u32));
            ops.extend([(0, 0); 64]);
            let (stream, _) = crafted(2000, &ops);
            let portable = whole_within(&stream, 4000, 0, None, ceiling);
            let failed = portable.calls[0].2.is_err();
            assert_eq!(failed, dist > ceiling, "{ceiling} {dist}");
            for (name, kernel) in kernels() {
                let got = whole_within(&stream, 4000, 0, Some(kernel), ceiling);
                assert_eq!(got, portable, "{name}, ceiling {ceiling}, distance {dist}");
            }
        }
    }
}

#[test]
fn kernels_reject_corrupt_streams_like_the_portable_loop() {
    let n = scaled(20_000);
    let mut streams = Vec::new();
    for (data, levels) in [(text(n, 3), [1, 6, 9]), (binary(n, 4), [1, 4, 9])] {
        for level in levels {
            streams.push(deflate(&data, Level::new(level).unwrap()));
        }
    }
    let mut rng = Rng(11);
    let rounds = if cfg!(miri) { 2 } else { 60 };
    for stream in &streams {
        for round in 0..rounds {
            let mut bad = stream.clone();
            match round % 4 {
                0 => {
                    let at = rng.below(bad.len());
                    bad[at] ^= 1 << rng.below(8);
                }
                1 => {
                    for _ in 0..4 {
                        let at = rng.below(bad.len());
                        bad[at] = rng.next() as u8;
                    }
                }
                2 => bad.truncate(rng.below(bad.len())),
                _ => {
                    // Random bytes after a valid start.
                    let at = rng.below(bad.len());
                    for b in &mut bad[at..] {
                        *b = rng.next() as u8;
                    }
                }
            }
            let portable = whole(&bad, 3 * n, 0, None);
            let split = drive(&bad, &[700, 64], &[500, 4096], &|_| None);
            for (name, kernel) in kernels() {
                assert_eq!(whole(&bad, 3 * n, 2, Some(kernel)), portable, "{name}");
                let got = drive(&bad, &[700, 64], &[500, 4096], &|_| Some(kernel));
                assert_eq!(got, split, "{name}");
            }
        }
    }
}

#[test]
fn the_public_decoders_agree_with_every_kernel() {
    let data = binary(scaled(100_000), 5);
    let stream = deflate(&data, Level::new(6).unwrap());
    for (name, kernel) in kernels() {
        let decoded = with(Some(kernel), || inflate(&stream, &Default::default()));
        assert_eq!(decoded.unwrap(), data, "{name}");
        // Kernel and portable loop in turn on every call of a stream.
        let mut inflater = Inflater::new();
        let mut out = vec![0u8; 1000];
        let (mut pos, mut got) = (0, Vec::new());
        for call in 0.. {
            let progress = with((call % 2 == 0).then_some(kernel), || {
                inflater.decompress(&stream[pos..], &mut out)
            })
            .unwrap();
            pos += progress.consumed;
            got.extend_from_slice(&out[..progress.produced]);
            if progress.status == Status::Done {
                break;
            }
        }
        assert_eq!(got, data, "{name}");
    }
}

#[test]
fn the_reported_backend_is_the_one_selected() {
    let selected = accel::select(CANDIDATES).map(|(b, _)| b);
    let backend = accel::backend(accel::Family::Inflate);
    assert_eq!(selected.unwrap_or(accel::Backend::PORTABLE), backend);
    if cfg!(titanium_press_force_soft) {
        assert!(!backend.is_accelerated());
    }
}
