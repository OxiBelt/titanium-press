//! Tests of the match search, and of its kernels against the portable
//! code.

use core::cell::Cell;

use super::super::{Deflater, Level};
use super::*;

std::thread_local! {
    /// The kernel that [`Lz::parse`] uses on this thread when set:
    /// `Some(None)` for the portable code.
    pub(super) static FORCE: Cell<Option<Option<Kernel>>> = const { Cell::new(None) };
}

/// A xorshift generator for test inputs.
fn rng(seed: u32) -> impl FnMut() -> u32 {
    let mut state = seed | 1;
    move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    }
}

/// Checks the [`Search`] steps of `search` against [`Portable`] on
/// matches of every length up to 258 that differ at every offset, at
/// many alignments and up to the end of the buffer, and on chain links
/// of every kind: stale, outside the window and live, also where the
/// offsets wrap around the chain table.
pub(super) fn check_search<S: Search + core::fmt::Debug>(search: S) {
    let mut next = rng(0x9E37_79B9);
    let mut buf = Box::new([0u8; BUF_PADDED]);
    for byte in buf.iter_mut() {
        *byte = (next() % 3) as u8;
    }
    let lens: Vec<usize> = if cfg!(miri) {
        vec![0, 1, 15, 16, 17, 33, 64, 65, 258]
    } else {
        (0..=MAX_MATCH).collect()
    };
    let places = [(1000, 7), (5003, 4096), (BUF_SIZE - 300, 64), (40_000, 1)];
    for &max_len in &lens {
        for &(a, back) in &places {
            let a = a.min(BUF_SIZE - max_len);
            let b = a - back;
            let at_end = a + max_len == BUF_SIZE;
            // Equal for `max_len` bytes and beyond (padding included),
            // copied forward as a match is when it overlaps.
            for k in 0..(max_len + 64).min(BUF_PADDED - a) {
                buf[a + k] = buf[b + k];
            }
            let diffs: Vec<usize> = if cfg!(miri) {
                vec![0, max_len / 2, max_len.saturating_sub(1), max_len]
            } else {
                (0..=max_len).collect()
            };
            for &diff in &diffs {
                if diff < max_len {
                    buf[a + diff] ^= 1;
                }
                let expected = Portable.common_prefix(&buf, a, b, max_len);
                assert_eq!(expected, diff, "{max_len} {a} {b}");
                let got = search.common_prefix(&buf, a, b, max_len);
                assert_eq!(got, expected, "{search:?} {max_len} {a} {b} {at_end}");
                if diff < max_len {
                    buf[a + diff] ^= 1;
                }
            }
            // A difference just past `max_len`, inside the last vector a
            // kernel loads, must not shorten or lengthen the result.
            for k in [0, 1, 15, 16, 31, 32, 47, 63] {
                let at = a + max_len + k;
                if at >= BUF_PADDED {
                    continue;
                }
                buf[at] ^= 1;
                let got = search.common_prefix(&buf, a, b, max_len);
                assert_eq!(got, max_len, "{search:?} {max_len} {a} {b} past {k}");
                buf[at] ^= 1;
            }
        }
    }
    let mut prev = Box::new([NIL; WSIZE]);
    let rounds = if cfg!(miri) { 40 } else { 4000 };
    for round in 0..rounds {
        let n = 1 + next() as usize % 255;
        let candidate = match round % 4 {
            // Offsets that wrap around the table.
            0 => WSIZE - 1 - next() as usize % n.min(40) + WSIZE * (round / 4 % 2),
            _ => 1 + next() as usize % (BUF_SIZE - 300),
        };
        let pos = (candidate + n + 4 + next() as usize % 1000).min(SLIDE_AT - 1);
        let limit = pos.saturating_sub(MAX_DIST);
        // Mostly live links, some stale ones, rarely one outside; and in
        // some rounds, live links that tie on `p - i`.
        let outside = round % 3 == 0;
        let tie = here_tie(round, candidate, limit);
        for i in 0..n {
            let here = candidate + i;
            let p = match next() % 16 {
                0..=2 => here + next() as usize % 300,
                3 if outside => limit + i - next() as usize % (limit + i + 1),
                4..=9 if tie.is_some() => tie.unwrap_or(0) + i,
                _ => here - 1 - next() as usize % (here - limit - i).max(1),
            };
            prev[here % WSIZE] = p.min(usize::from(u16::MAX)) as u16;
        }
        let expected = Portable.chain_bound(&prev, candidate, n, limit);
        let got = search.chain_bound(&prev, candidate, n, limit);
        assert_eq!(got, expected, "{search:?} {candidate} {n} {limit}");
    }
}

/// In some rounds, a value of `p - i` that live links may share.
fn here_tie(round: usize, candidate: usize, limit: usize) -> Option<usize> {
    (round % 5 == 1 && candidate > limit + 2).then(|| limit + 1 + (candidate - limit) / 2)
}

#[test]
fn portable_search_steps() {
    check_search(Portable);
}

#[test]
fn common_prefix_lengths() {
    let a: Vec<u8> = (0..300).map(|i| (i % 7) as u8).collect();
    for len in [0usize, 1, 7, 8, 9, 15, 16, 17, 258] {
        for diff in 0..=len {
            let mut b = a[..len].to_vec();
            if diff < len {
                b[diff] ^= 0x80;
            }
            assert_eq!(common_prefix(&a[..len], &b), diff, "{len} {diff}");
        }
    }
}

#[test]
fn hashes_stay_in_range() {
    for v in [[0u8; 4], [255; 4], [1, 2, 3, 4]] {
        let mut buf = Box::new([0; BUF_PADDED]);
        buf[BUF_SIZE - 1..BUF_SIZE + 3].copy_from_slice(&v);
        for p in [0, BUF_SIZE - 1] {
            assert!(hash4(&buf, p) < HASH_SIZE);
            let (h, entry) = hash3(&buf, p);
            assert!(h < HASH3_SIZE);
            assert_eq!(entry & 0xffff, p as u32 & 0xffff);
        }
        let (_, entry) = hash3(&buf, BUF_SIZE - 1);
        assert_eq!(entry >> 16, u32::from(v[1]) | u32::from(v[2]) << 8);
    }
}

#[test]
fn three_byte_matches_stay_near() {
    let mut lz = Lz::new(Level::DEFAULT.config());
    let pos = 20_000;
    lz.end = pos + 300;
    lz.buf[pos..pos + 4].copy_from_slice(b"xyz!");
    for (dist, bytes, found) in [
        (3, b"xyz", true),
        (TOO_FAR, b"xyz", true),
        (TOO_FAR + 1, b"xyz", false),
        (100, b"xyw", false),
        (100, b"wyz", false),
    ] {
        let c = pos - dist;
        lz.buf[c..c + 3].copy_from_slice(bytes);
        let (_, entry) = hash3(&lz.buf, c);
        let expected = if found { (3, dist) } else { (0, 0) };
        assert_eq!(lz.match3(Portable, pos, entry, TOO_FAR), expected, "{dist}");
        lz.buf[c..c + 3].fill(0);
    }
    // An entry for the position itself, or one after it, is no match.
    let (_, entry) = hash3(&lz.buf, pos);
    assert_eq!(lz.match3(Portable, pos, entry, TOO_FAR), (0, 0));
    assert_eq!(lz.match3(Portable, pos, entry + 1, TOO_FAR), (0, 0));
}

/// Inputs that make long hash chains or long series of improving
/// matches.
fn pathological(len: usize) -> Vec<(&'static str, Vec<u8>)> {
    let mut state = 0x2545_f491_u32;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let two: Vec<u8> = (0..len).map(|_| b"ab"[(next() & 1) as usize]).collect();
    let four: Vec<u8> = (0..len).map(|_| b"acgt"[(next() & 3) as usize]).collect();
    let base: Vec<u8> = (0..300).map(|_| b'a' + (next() % 26) as u8).collect();
    let mut growing = Vec::new();
    let mut n = 1;
    while growing.len() < len {
        growing.push(b'#');
        growing.extend_from_slice(&base[..n]);
        n = n % MAX_MATCH + 1;
    }
    growing.truncate(len);
    let mut counter = Vec::new();
    let mut i = 0u32;
    while counter.len() < len {
        counter.extend_from_slice(format!("{i:08}\n").as_bytes());
        i += 1;
    }
    counter.truncate(len);
    vec![
        ("zeros", vec![0; len]),
        (
            "period 3",
            b"abc".iter().copied().cycle().take(len).collect(),
        ),
        ("two symbols", two),
        ("four symbols", four),
        ("growing prefixes", growing),
        ("counter", counter),
    ]
}

/// The search work per input byte stays within the chain depth (far
/// within on these inputs) where chains grow long, also with chain
/// switching, which adds the offsets it examines; and the output
/// decodes.
#[test]
fn search_work_is_bounded() {
    for (name, input) in pathological(100_000) {
        for level in (1..=9).filter_map(Level::new) {
            let config = level.config();
            let mut lz = Lz::new(config);
            let mut w = BitWriter::new();
            let mut out = Vec::new();
            lz.write(&input, &mut w, &mut out);
            lz.finish(&mut w, &mut out);
            let per_byte = lz.work.get() / input.len() as u64;
            assert!(per_byte <= config.chain as u64, "{name} {level:?}");
            let options = crate::deflate::InflateOptions::default();
            let decoded = crate::deflate::inflate(&out, &options);
            assert!(decoded.is_ok_and(|d| d == input), "{name} {level:?}");
        }
    }
}

/// Compresses `input` at `level` with `kernel` (`None`: the portable
/// code), in pieces of the sizes in `pieces` (cycled; empty: one call),
/// with a sync flush after every `flush_every` pieces (0: never), after
/// `dictionary`. With `alternate`, every other piece goes through the
/// portable code instead, as when the policy changes mid-stream.
fn compress(
    kernel: Option<Kernel>,
    alternate: bool,
    input: &[u8],
    level: Level,
    pieces: &[usize],
    flush_every: usize,
    dictionary: &[u8],
) -> Vec<u8> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCE.set(None);
        }
    }
    let _reset = Reset;
    let mut deflater = if dictionary.is_empty() {
        Deflater::new(level)
    } else {
        Deflater::with_dictionary(level, dictionary)
    };
    let mut out = Vec::new();
    let mut rest = input;
    let mut sizes = pieces.iter().cycle();
    let mut count = 0;
    while !rest.is_empty() {
        let size = sizes.next().map_or(rest.len(), |&s| s.min(rest.len()));
        let (piece, later) = rest.split_at(size);
        FORCE.set(Some(if alternate && count % 2 == 1 {
            None
        } else {
            kernel
        }));
        deflater.write(piece, &mut out);
        count += 1;
        if flush_every != 0 && count % flush_every == 0 {
            deflater.flush(&mut out);
        }
        rest = later;
    }
    FORCE.set(Some(kernel));
    deflater.finish(&mut out);
    out
}

/// Test inputs of many shapes and lengths: text, binary, runs, random
/// bytes and the inputs that make long chains, at lengths around the
/// lookahead, the window and the slide.
fn shapes(scale: usize) -> Vec<(String, Vec<u8>)> {
    let mut next = rng(0x2545_f491);
    let words = [
        &b"the "[..],
        b"match ",
        b"window ",
        b"<div class=\"item\">",
        b"fn main() {\n",
        b"    let x = 1;\n",
        b"}\n",
        b"compression ",
    ];
    let mut text = Vec::new();
    while text.len() < 8 * scale {
        text.extend_from_slice(words[next() as usize % words.len()]);
    }
    let mut binary = Vec::new();
    while binary.len() < 8 * scale {
        let v = next();
        if v.is_multiple_of(4) && binary.len() > 1000 {
            // A copy from up to 32 KiB back, of up to 300 bytes.
            let from = binary.len() - 1 - (v >> 8) as usize % binary.len().min(WSIZE);
            let len = (v >> 4) as usize % 300;
            for k in 0..len {
                binary.push(binary[from + k % (binary.len() - from)]);
            }
        } else {
            binary.extend_from_slice(&v.to_le_bytes()[..1 + v as usize % 4]);
        }
    }
    let random: Vec<u8> = (0..4 * scale).map(|_| next() as u8).collect();
    let mut out = vec![
        ("empty".to_owned(), Vec::new()),
        ("text".to_owned(), text.clone()),
        ("binary".to_owned(), binary.clone()),
        ("random".to_owned(), random),
    ];
    for (name, input) in pathological(scale) {
        out.push((name.to_owned(), input));
    }
    let lengths = [
        1,
        3,
        4,
        MIN_LOOKAHEAD - 1,
        MIN_LOOKAHEAD,
        MIN_LOOKAHEAD + 1,
        2 * MIN_LOOKAHEAD + 3,
        WSIZE - 1,
        WSIZE + MAX_MATCH,
        SLIDE_AT - 1,
        SLIDE_AT + 1,
        BUF_SIZE + 5,
    ];
    for len in lengths.into_iter().filter(|&len| len <= 8 * scale) {
        out.push((format!("text {len}"), text[..len].to_vec()));
        out.push((format!("binary {len}"), binary[..len].to_vec()));
    }
    // Matches of the longest length that end at the end of the input.
    let mut long = binary[..1000.min(binary.len())].to_vec();
    long.extend_from_within(..MAX_MATCH.min(long.len()));
    long.extend_from_within(..(2 * MAX_MATCH + 7).min(long.len()));
    out.push(("long matches".to_owned(), long));
    out
}

/// Every kernel that the processor supports gives the portable code's
/// output at `levels`, for inputs of many shapes, in one call, in
/// pieces, with sync flushes, after a dictionary, and switching to the
/// portable code between pieces; and the output decodes.
fn check_kernels(levels: core::ops::RangeInclusive<u8>) {
    let kernels = accel::supported(CANDIDATES);
    // Long enough for the lengths around a slide (`BUF_SIZE + 5`).
    let scale = if cfg!(miri) { 64 } else { 8_200 };
    let options = crate::deflate::InflateOptions::default();
    for (name, input) in shapes(scale) {
        let dictionary = &input[input.len() / 2..];
        let ways: [(&[usize], usize, &[u8]); 4] = [
            (&[], 0, &[]),
            (&[1, 4093, 7, 65_536, 300], 0, &[]),
            (&[777, 20_000], 3, &[]),
            (&[], 0, dictionary),
        ];
        for level in levels.clone().filter_map(Level::new) {
            for (way, &(pieces, flush_every, dictionary)) in ways.iter().enumerate() {
                let expected =
                    compress(None, false, &input, level, pieces, flush_every, dictionary);
                if dictionary.is_empty() {
                    let decoded = crate::deflate::inflate(&expected, &options);
                    assert!(decoded.is_ok_and(|d| d == input), "{name} {level:?} {way}");
                }
                for &(backend, kernel) in &kernels {
                    for alternate in [false, way == 1] {
                        let got = compress(
                            Some(kernel),
                            alternate,
                            &input,
                            level,
                            pieces,
                            flush_every,
                            dictionary,
                        );
                        assert!(
                            got == expected,
                            "{backend} {name} {level:?} {way} {alternate}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn kernels_compress_as_the_portable_code_at_levels_0_to_5() {
    check_kernels(0..=5);
}

#[test]
fn kernels_compress_as_the_portable_code_at_levels_6_and_7() {
    check_kernels(6..=7);
}

#[test]
fn kernels_compress_as_the_portable_code_at_levels_8_and_9() {
    check_kernels(8..=9);
}
