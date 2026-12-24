//! The copies of the decoder within its output.

/// Copies a match within `out` exactly (`distance <= op`). The source may
/// overlap the destination, which repeats the last `distance` bytes.
pub(super) fn copy_exact<T: Copy>(out: &mut [T], op: usize, distance: usize, len: usize) {
    let from = op - distance;
    let mut done = 0;
    while done < len {
        // The bytes from `from` on repeat with the period `distance`, so
        // each copy can take twice as much as the previous one.
        let n = (distance + done).min(len - done);
        out.copy_within(from..from + n, op + done);
        done += n;
    }
}

/// Copies `N` elements, whose number the compiler knows: two moves for each
/// vector.
#[inline(always)]
pub(super) fn copy_chunk<T: Copy + Default, const N: usize>(out: &mut [T], from: usize, to: usize) {
    let mut chunk = [T::default(); N];
    chunk.copy_from_slice(&out[from..from + N]);
    out[to..to + N].copy_from_slice(&chunk);
}

/// Copies a match of at most 18 bytes (`distance <= op`). It may write up to
/// 32 bytes, which later output overwrites.
#[inline(always)]
pub(super) fn copy_short(out: &mut [u8], op: usize, distance: usize, len: usize) {
    debug_assert!(len <= 18);
    let from = op - distance;
    if distance >= 16 {
        copy_chunk::<_, 16>(out, from, op);
        copy_chunk::<_, 2>(out, from + 16, op + 16);
    } else if distance >= 8 {
        copy_chunk::<_, 8>(out, from, op);
        copy_chunk::<_, 8>(out, from + 8, op + 8);
        copy_chunk::<_, 2>(out, from + 16, op + 16);
    } else {
        copy_near(out, op, distance, len);
    }
}

/// Copies a match (`distance <= op`). It may write up to 32 bytes beyond the
/// end, which later output overwrites.
#[inline(always)]
pub(super) fn copy_match(out: &mut [u8], op: usize, distance: usize, len: usize) {
    if distance < 16 {
        copy_near(out, op, distance, len);
        return;
    }
    let from = op - distance;
    if len > 256 && distance >= len {
        out.copy_within(from..from + len, op);
        return;
    }
    let mut done = 0;
    while done < len {
        copy_chunk::<_, 16>(out, from + done, op + done);
        done += 16;
    }
}

/// For each distance below 8, the factor that repeats the pattern in the
/// lowest bytes of a word over the whole word.
const REPEAT: [u64; 8] = {
    let mut factors = [0; 8];
    let mut distance = 1;
    while distance < 8 {
        let mut at = 0;
        while at < 8 {
            factors[distance] |= 1 << (8 * at);
            at += distance;
        }
        distance += 1;
    }
    factors
};

/// [`copy_match`] for distances below 16.
fn copy_near(out: &mut [u8], op: usize, distance: usize, len: usize) {
    let end = op + len;
    let mut at = op;
    if distance >= 8 {
        while at < end {
            copy_chunk::<_, 8>(out, at - distance, at);
            at += 8;
        }
    } else if len < 64
        && let Some(last) = out[..op].last_chunk::<8>()
    {
        // The pattern is in the highest bytes of the last word. Each store
        // moves on by the largest multiple of the distance up to 8.
        let pattern = u64::from_le_bytes(*last) >> (64 - 8 * distance);
        let word = pattern.wrapping_mul(REPEAT[distance]).to_le_bytes();
        let stride = 8 - 8 % distance;
        while at < end {
            out[at..at + 8].copy_from_slice(&word);
            at += stride;
        }
    } else {
        copy_exact(out, op, distance, len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_copy_repeats_the_last_bytes() {
        for start in [1, 7, 8, 40, 300] {
            for distance in 1..=start.min(40) {
                for len in (4..=70).chain([255, 256, 257, 300]) {
                    let mut expected: Vec<u8> = (0..start as u32).map(|i| (i * 7) as u8).collect();
                    let mut out = expected.clone();
                    out.resize(start + len + 32, 0xAA);
                    for _ in 0..len {
                        expected.push(expected[expected.len() - distance]);
                    }
                    let blank = out.clone();
                    let mut check = |copy: fn(&mut [u8], usize, usize, usize), exact: bool| {
                        out.copy_from_slice(&blank);
                        copy(&mut out, start, distance, len);
                        assert_eq!(out[..start + len], expected, "{start} {distance} {len}");
                        assert!(!exact || out[start + len..] == blank[start + len..]);
                    };
                    check(copy_exact, true);
                    check(copy_match, false);
                    if len <= 18 {
                        check(copy_short, false);
                    }
                }
            }
        }
    }
}
