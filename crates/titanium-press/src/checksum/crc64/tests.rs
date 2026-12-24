use super::*;

/// The CRC values of every prefix of `data` (index = length), from the
/// bit-by-bit definition.
fn prefix_crcs(data: &[u8]) -> Vec<u64> {
    let mut crc = !0;
    let mut out = vec![!crc];
    for &byte in data {
        crc ^= u64::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ POLY
            } else {
                crc >> 1
            };
        }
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
    assert_eq!(Crc64::checksum(b""), 0);
    assert_eq!(Crc64::checksum(b"123456789"), 0x995D_C9BB_DF19_39FA);
    // The check fields of `xz --check=crc64` of these inputs.
    assert_eq!(Crc64::checksum(b"a"), 0x3302_8477_2E65_2B05);
    let fox = b"The quick brown fox jumps over the lazy dog";
    assert_eq!(Crc64::checksum(fox), 0x5B5E_B8C2_E54A_A1C4);
    assert_eq!(Crc64::checksum(&[0; 1 << 16]), 0x26AF_09CA_494F_655E);
}

#[test]
fn tables_are_the_bitwise_definition() {
    // Byte `b` at offset `k` followed by zeros up to the next word of its
    // lane, from a zero register.
    for (tables, len) in [(&SLICE, 8), (&BRAID, 8 * LANES)] {
        for (k, table) in tables.iter().enumerate() {
            for (b, &entry) in (0..=255u64).zip(table) {
                let crc = (0..8 * (len - k))
                    .fold(b, |crc, _| (crc >> 1) ^ if crc & 1 == 1 { POLY } else { 0 });
                assert_eq!(entry, crc, "offset {k} byte {b}");
            }
        }
    }
}

#[test]
fn every_length_and_split_matches_the_definition() {
    let data = noise(400, 0x2545_F491_4F6C_DD1D);
    let want = prefix_crcs(&data);
    for len in 0..=data.len() {
        assert_eq!(Crc64::checksum(&data[..len]), want[len], "length {len}");
        for split in [0, 1, 7, len / 2, len.saturating_sub(1)] {
            let split = split.min(len);
            let mut crc = Crc64::new();
            crc.update(&data[..split]);
            assert_eq!(crc.value(), want[split]);
            let mut crc = Crc64::from_value(crc.value());
            crc.update(&data[split..len]);
            assert_eq!(crc.value(), want[len], "length {len} split {split}");
        }
    }
}

#[test]
fn long_inputs_match_at_any_alignment() {
    let len = if cfg!(miri) { 1_000 } else { 100_000 };
    let data = noise(len, 7);
    for start in [0, 1, 3, 4, 7] {
        let data = &data[start..];
        let want = prefix_crcs(data);
        for len in [data.len() / 3, data.len() - 9, data.len()] {
            assert_eq!(Crc64::checksum(&data[..len]), want[len], "{start} {len}");
        }
        let mut crc = Crc64::new();
        let mut at = 0;
        for size in noise(4096, 99).into_iter().map(usize::from).cycle() {
            let size = (size * 3 + 1).min(data.len() - at);
            crc.update(&data[at..at + size]);
            at += size;
            assert_eq!(crc.value(), want[at], "start {start} at {at}");
            if at == data.len() {
                break;
            }
        }
    }
}

#[test]
fn append_matches_update() {
    let data = noise(5_000, 0x9E37_79B9_7F4A_7C15);
    let want = prefix_crcs(&data);
    for len in [0, 1, 2, 3, 255, 256, 257, 4_096, data.len()] {
        for split in [0, 1, len / 3, len / 2, len.saturating_sub(1), len] {
            let split = split.min(len);
            let mut crc = Crc64::from_value(want[split]);
            let next = Crc64::from_value(Crc64::checksum(&data[split..len]));
            crc.append(next, (len - split) as u64);
            assert_eq!(crc.value(), want[len], "length {len} split {split}");
        }
    }
}

/// Doubles a run of zero bytes 63 times, then joins runs whose lengths
/// have many bits set.
#[test]
fn append_takes_any_length() {
    let mut doubled = vec![Crc64::from_value(Crc64::checksum(&[0]))];
    for k in 0..63 {
        let mut crc = doubled[k];
        crc.append(crc, 1 << k);
        doubled.push(crc);
    }
    assert_eq!(doubled[16].value(), Crc64::checksum(&[0; 1 << 16]));
    for len in [0x1_2345_6789, u64::MAX, 0xAAAA_AAAA_AAAA_AAAA] {
        // The runs from the shortest to the longest and the other way.
        let bits: Vec<usize> = (0..64).filter(|k| len >> k & 1 == 1).collect();
        let mut up = Crc64::new();
        for &k in &bits {
            up.append(doubled[k], 1 << k);
        }
        let mut down = Crc64::new();
        for &k in bits.iter().rev() {
            down.append(doubled[k], 1 << k);
        }
        assert_eq!(up, down, "{len:#x}");
        // One step over all of them at once.
        let mut crc = Crc64::from_value(0x995D_C9BB_DF19_39FA);
        let mut steps = crc;
        crc.append(up, len);
        for &k in &bits {
            steps.append(doubled[k], 1 << k);
        }
        assert_eq!(crc, steps, "{len:#x}");
    }
}
