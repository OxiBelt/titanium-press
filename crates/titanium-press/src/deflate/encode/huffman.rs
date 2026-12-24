//! Length-limited Huffman code construction and canonical codes.
//!
//! The code lengths come from the in-place minimum-redundancy algorithm of
//! Moffat and Katajainen over the symbols sorted by frequency. When the
//! longest code exceeds the limit, the lengths are clamped and the Kraft
//! sum is restored by lengthening the deepest codes that are still short
//! enough (the heuristic of zlib and miniz). The result is always a
//! complete prefix code with at least two codes.

/// The largest alphabet: the literal/length alphabet with its two
/// reserved symbols.
pub(super) const MAX_SYMBOLS: usize = 288;

/// Computes length-limited code lengths for the frequencies `freqs` into
/// `lens` (of the same length).
///
/// Symbols with frequency 0 get length 0. The code is complete: when
/// fewer than two symbols are used, the lowest unused symbols get length 1
/// as well, as zlib does, so that every decoder accepts the code (RFC 1951
/// section 3.2.7 asks for at least one distance code of one bit).
/// `limit` is at most 20, and `2^limit` is at least the number of used
/// symbols.
pub(crate) fn build_lengths(freqs: &[u32], limit: u8, lens: &mut [u8]) {
    debug_assert!(freqs.len() <= MAX_SYMBOLS && freqs.len() == lens.len());
    debug_assert!((1..=20).contains(&limit));
    lens.fill(0);
    let mut sorted = [0u64; MAX_SYMBOLS];
    let mut used = 0;
    for (symbol, &freq) in freqs.iter().enumerate() {
        if freq != 0 {
            sorted[used] = u64::from(freq) << 16 | symbol as u64;
            used += 1;
        }
    }
    debug_assert!(used <= 1 << limit);
    if used < 2 {
        // Pad to two codes of one bit with the lowest unused symbols.
        let mut missing = 2 - used;
        for (symbol, len) in lens.iter_mut().enumerate() {
            if missing == 0 {
                break;
            }
            let is_used = used == 1 && sorted[0] & 0xffff == symbol as u64;
            if !is_used {
                *len = 1;
                missing -= 1;
            }
        }
        if used == 1 {
            lens[(sorted[0] & 0xffff) as usize] = 1;
        }
        return;
    }
    let mut depths = [0u32; MAX_SYMBOLS];
    assign_lengths(&mut sorted[..used], &mut depths[..used], limit, lens);
}

/// Computes length-limited code lengths for at least two used symbols.
///
/// An entry of `keys` is a symbol with its frequency, not 0, from bit 16
/// on; they get sorted. `depths` is scratch space of the same length. The
/// lengths go to the entries of `lens` that the symbols name. The code is
/// complete. `limit` is at most 20, and `2^limit` is at least the number
/// of symbols.
pub(crate) fn assign_lengths(keys: &mut [u64], depths: &mut [u32], limit: u8, lens: &mut [u8]) {
    debug_assert!(keys.len() >= 2 && keys.len() == depths.len());
    debug_assert!(limit <= 20 && keys.len() <= 1 << limit);
    keys.sort_unstable();
    for (depth, &key) in depths.iter_mut().zip(keys.iter()) {
        *depth = (key >> 16) as u32;
    }
    minimum_redundancy(depths);

    // Count the codes per length, clamping to the limit, then repair the
    // Kraft sum.
    let limit_usize = usize::from(limit);
    let mut counts = [0u32; 21];
    for &depth in depths.iter() {
        counts[(depth as usize).min(limit_usize)] += 1;
    }
    let mut total: u32 = 0;
    for (len, &count) in counts.iter().enumerate().take(limit_usize + 1).skip(1) {
        total += count << (limit_usize - len);
    }
    let full = 1u32 << limit;
    while total > full {
        counts[limit_usize] -= 1;
        for len in (1..limit_usize).rev() {
            if counts[len] != 0 {
                counts[len] -= 1;
                counts[len + 1] += 2;
                break;
            }
        }
        total -= 1;
    }

    // The least frequent symbols (first in `keys`) get the longest codes.
    let mut next = keys.iter();
    for len in (1..=limit_usize).rev() {
        for _ in 0..counts[len] {
            if let Some(&key) = next.next() {
                lens[(key & 0xffff) as usize] = len as u8;
            }
        }
    }
}

/// Replaces the frequencies `a`, sorted in increasing order, by optimal
/// (unlimited) code lengths, in place (Moffat and Katajainen, "In-place
/// calculation of minimum-redundancy codes", 1995). `a` has at least two
/// entries.
fn minimum_redundancy(a: &mut [u32]) {
    let n = a.len();
    debug_assert!(n >= 2);
    // Phase 1: build the tree, leaving parent pointers in `a`.
    a[0] += a[1];
    let mut root = 0;
    let mut leaf = 2;
    for next in 1..n - 1 {
        if leaf >= n || a[root] < a[leaf] {
            a[next] = a[root];
            a[root] = next as u32;
            root += 1;
        } else {
            a[next] = a[leaf];
            leaf += 1;
        }
        if leaf >= n || (root < next && a[root] < a[leaf]) {
            a[next] += a[root];
            a[root] = next as u32;
            root += 1;
        } else {
            a[next] += a[leaf];
            leaf += 1;
        }
    }
    // Phase 2: internal node depths.
    a[n - 2] = 0;
    for next in (0..n - 2).rev() {
        a[next] = a[a[next] as usize] + 1;
    }
    // Phase 3: leaf depths.
    let mut available = 1usize;
    let mut used = 0usize;
    let mut depth = 0u32;
    let mut root = n as isize - 2;
    let mut next = n as isize - 1;
    while available > 0 {
        while root >= 0 && a[root as usize] == depth {
            used += 1;
            root -= 1;
        }
        while available > used {
            a[next as usize] = depth;
            next -= 1;
            available -= 1;
        }
        available = 2 * used;
        depth += 1;
        used = 0;
    }
}

/// The canonical codes of the code lengths `lens` (RFC 1951 section
/// 3.2.2), bit-reversed for the least-significant-first bit writer.
/// Symbols of length 0 get code 0.
pub(super) const fn canonical_codes<const N: usize>(lens: &[u8; N]) -> [u16; N] {
    let mut counts = [0u32; 16];
    let mut i = 0;
    while i < N {
        counts[lens[i] as usize] += 1;
        i += 1;
    }
    counts[0] = 0;
    let mut next = [0u32; 16];
    let mut code = 0u32;
    let mut bits = 1;
    while bits < 16 {
        code = (code + counts[bits - 1]) << 1;
        next[bits] = code;
        bits += 1;
    }
    let mut codes = [0u16; N];
    let mut i = 0;
    while i < N {
        let len = lens[i] as usize;
        if len != 0 {
            let code = next[len] as u16;
            codes[i] = code.reverse_bits() >> (16 - len);
            next[len] += 1;
        }
        i += 1;
    }
    codes
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Kraft sum of `lens`, scaled by `2^15`.
    fn kraft(lens: &[u8]) -> u32 {
        lens.iter()
            .filter(|&&len| len != 0)
            .map(|&len| 1u32 << (15 - len))
            .sum()
    }

    fn lengths(freqs: &[u32], limit: u8) -> Vec<u8> {
        let mut lens = vec![0; freqs.len()];
        build_lengths(freqs, limit, &mut lens);
        lens
    }

    fn cost(freqs: &[u32], lens: &[u8]) -> u64 {
        freqs
            .iter()
            .zip(lens)
            .map(|(&f, &l)| u64::from(f) * u64::from(l))
            .sum()
    }

    #[test]
    fn complete_for_few_symbols() {
        assert_eq!(lengths(&[0; 30], 15)[..3], [1, 1, 0]);
        assert_eq!(lengths(&[0, 0, 5, 0], 15), [1, 0, 1, 0]);
        assert_eq!(lengths(&[7, 0, 0], 7), [1, 1, 0]);
        assert_eq!(lengths(&[0, 3, 0], 7), [1, 1, 0]);
        assert_eq!(lengths(&[1, 1], 15), [1, 1]);
        assert_eq!(lengths(&[1, 1, 2], 15), [2, 2, 1]);
    }

    #[test]
    fn optimal_when_the_limit_does_not_bind() {
        let freqs = [5, 9, 12, 13, 16, 45];
        let lens = lengths(&freqs, 15);
        assert_eq!(kraft(&lens), 1 << 15);
        // The textbook Huffman cost of these frequencies is 224.
        assert_eq!(cost(&freqs, &lens), 224);
    }

    #[test]
    fn fibonacci_frequencies_respect_the_limit() {
        let mut freqs = vec![0u32; 286];
        let (mut a, mut b) = (1u32, 1u32);
        for f in freqs.iter_mut().take(30) {
            *f = a;
            (a, b) = (b, a + b);
        }
        let unlimited = lengths(&freqs[..30], 15);
        assert!(unlimited.iter().all(|&l| l <= 15));
        for limit in [7u8, 9, 15] {
            let lens = lengths(&freqs, limit);
            assert!(lens.iter().all(|&l| l <= limit), "limit {limit}");
            assert_eq!(kraft(&lens), 1 << 15, "limit {limit}");
            assert_eq!(lens.iter().filter(|&&l| l != 0).count(), 30);
            // More frequent symbols never get longer codes.
            for i in 1..30 {
                assert!(lens[i] <= lens[i - 1]);
            }
        }
        // 19 code length symbols with Fibonacci frequencies, limit 7.
        let lens = lengths(&freqs[..19], 7);
        assert!(lens.iter().all(|&l| (1..=7).contains(&l)));
        assert_eq!(kraft(&lens), 1 << 15);
    }

    #[test]
    fn pseudo_random_frequencies_form_complete_codes() {
        let mut state = 0x1234_5678_u32;
        for round in 0..500 {
            let n = [19usize, 30, 286, 288][round % 4];
            let limit = if n == 19 { 7 } else { 15 };
            let mut freqs = vec![0u32; n];
            for f in &mut freqs {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                *f = match state % 4 {
                    0 => 0,
                    1 => state >> 28,
                    2 => state >> 16,
                    _ => 1 << (state % 20),
                };
            }
            let lens = lengths(&freqs, limit);
            assert!(lens.iter().all(|&l| l <= limit));
            assert_eq!(kraft(&lens), 1 << 15);
            for (f, l) in freqs.iter().zip(&lens) {
                assert!(*f == 0 || *l != 0);
            }
        }
    }

    #[test]
    fn canonical_codes_follow_rfc_1951() {
        // RFC 1951 section 3.2.2: lengths (3, 3, 3, 3, 3, 2, 4, 4) give the
        // codes 010, 011, 100, 101, 110, 00, 1110, 1111.
        let lens = [3, 3, 3, 3, 3, 2, 4, 4];
        let codes = canonical_codes(&lens);
        let expected: [u16; 8] = [0b010, 0b011, 0b100, 0b101, 0b110, 0b00, 0b1110, 0b1111];
        for i in 0..8 {
            let len = u32::from(lens[i]);
            let reversed = expected[i].reverse_bits() >> (16 - len);
            assert_eq!(codes[i], reversed, "symbol {i}");
        }
    }

    #[test]
    fn codes_are_prefix_free() {
        let freqs: Vec<u32> = (0..286).map(|i| (i * 7919 % 1000) + 1).collect();
        let mut lens = [0u8; 286];
        build_lengths(&freqs, 15, &mut lens);
        let codes = canonical_codes(&lens);
        let mut seen = std::collections::HashSet::new();
        for (code, len) in codes.iter().zip(&lens) {
            // Unreverse and left-align to 15 bits.
            let code = code.reverse_bits() >> (16 - len);
            let start = u32::from(code) << (15 - len);
            for v in start..start + (1 << (15 - len)) {
                assert!(seen.insert(v), "overlapping codes");
            }
        }
        assert_eq!(seen.len(), 1 << 15);
    }
}
