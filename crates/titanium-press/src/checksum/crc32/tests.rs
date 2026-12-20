use super::*;

/// The bit-by-bit definition, as the reference for short inputs.
fn reference(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ POLY
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// The CRC values of every prefix of `data` (index = length), computed
/// a byte at a time with a table built from the bitwise definition.
fn prefix_crcs(data: &[u8]) -> Vec<u32> {
    // The register after byte `b` from a zero register.
    let table: Vec<u32> = (0..=255u32)
        .map(|b| {
            (0..8).fold(b, |crc, _| {
                if crc & 1 == 1 {
                    (crc >> 1) ^ POLY
                } else {
                    crc >> 1
                }
            })
        })
        .collect();
    let mut out = Vec::with_capacity(data.len() + 1);
    let mut crc = !0u32;
    out.push(!crc);
    for &byte in data {
        crc = (crc >> 8) ^ table[usize::from(crc as u8 ^ byte)];
        out.push(!crc);
    }
    out
}

/// Deterministic pseudo-random bytes (xorshift64).
fn noise(len: usize, mut seed: u64) -> Vec<u8> {
    (0..len)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as u8
        })
        .collect()
}

#[test]
fn check_values() {
    assert_eq!(Crc32::checksum(b""), 0);
    assert_eq!(Crc32::checksum(b"a"), 0xE8B7_BE43);
    assert_eq!(Crc32::checksum(b"123456789"), 0xCBF4_3926);
    let fox = b"The quick brown fox jumps over the lazy dog";
    assert_eq!(Crc32::checksum(fox), 0x414F_A339);
    assert_eq!(Crc32::checksum(&[0; 1 << 16]), 0xD797_8EEB);
    assert_eq!(Crc32::checksum(&[0xff; 1 << 16]), 0xDEAB_7E4E);
}

#[test]
fn matches_reference_for_every_length_and_split() {
    let data: Vec<u8> = (0u32..=300).map(|i| (i * 7 + i / 3) as u8).collect();
    for len in 0..=300 {
        let want = reference(&data[..len]);
        assert_eq!(Crc32::checksum(&data[..len]), want, "length {len}");
        for split in [0, 1, len / 2, len.saturating_sub(1)] {
            let split = split.min(len);
            let mut crc = Crc32::new();
            crc.update(&data[..split]);
            let mut crc = Crc32::from_value(crc.value());
            crc.update(&data[split..len]);
            assert_eq!(crc.value(), want, "length {len} split {split}");
        }
    }
}

/// Lengths around the fold threshold and over several refills of its
/// pending buffer, with every remainder modulo 8.
fn long_lengths() -> Vec<usize> {
    let mut lengths: Vec<usize> = (fold::MIN_LEN - 70..fold::MIN_LEN + 70).collect();
    for words in (300..300 + 3 * 1024).step_by(16 * 7 + 1) {
        for rest in [0, 1, 7] {
            lengths.push(8 * words + rest);
        }
    }
    lengths.extend([1 << 16, (1 << 18) + 5]);
    lengths.retain(|&len| len >= 301);
    lengths.sort_unstable();
    lengths.dedup();
    lengths
}

#[test]
fn long_inputs_match_reference_at_any_alignment() {
    let lengths = long_lengths();
    let max = lengths.iter().max().copied().unwrap_or_default();
    let data = noise(max + 8, 0x9E37_79B9_7F4A_7C15);
    for start in [0, 1, 3, 4, 7] {
        let want = prefix_crcs(&data[start..]);
        for &len in &lengths {
            let got = Crc32::checksum(&data[start..start + len]);
            assert_eq!(got, want[len], "start {start} length {len}");
        }
    }
}

#[test]
fn split_updates_match_one_update() {
    let data = noise((1 << 18) + 123, 7);
    let want = prefix_crcs(&data);
    let mut sizes = noise(4096, 99).into_iter().map(usize::from);
    for scale in [1, 16, 64, 300] {
        let mut crc = Crc32::new();
        let mut at = 0;
        while at < data.len() {
            let size = (sizes.next().unwrap_or(1) * scale).min(data.len() - at);
            crc.update(&data[at..at + size]);
            at += size;
            assert_eq!(crc.value(), want[at], "scale {scale} at {at}");
            // Continuing from the value is the same as continuing the CRC.
            crc = Crc32::from_value(crc.value());
        }
    }
}

#[test]
fn zero_bytes_and_all_ones() {
    // Inputs that leave the register unchanged or all ones exercise the
    // register injection of the fold.
    for byte in [0x00, 0xff] {
        let data = vec![byte; fold::MIN_LEN + 1000];
        let want = prefix_crcs(&data);
        for len in [fold::MIN_LEN, fold::MIN_LEN + 999] {
            assert_eq!(Crc32::checksum(&data[..len]), want[len]);
            let mut crc = Crc32::from_value(0xFFFF_FFFF);
            crc.update(&data[..len]);
            let mut slow = Crc32::from_value(0xFFFF_FFFF);
            for chunk in data[..len].chunks(100) {
                slow.update(chunk);
            }
            assert_eq!(crc, slow, "byte {byte} length {len}");
        }
    }
}
