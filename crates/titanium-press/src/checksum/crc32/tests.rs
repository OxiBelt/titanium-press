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
fn append_matches_update() {
    let data = noise(5_000, 0x9E37_79B9_7F4A_7C15);
    let prefixes = prefix_crcs(&data);
    for len in [0, 1, 2, 3, 255, 256, 257, 4_096, data.len()] {
        for split in [0, 1, len / 3, len / 2, len.saturating_sub(1), len] {
            let split = split.min(len);
            let mut crc = Crc32::from_value(prefixes[split]);
            let next = Crc32::from_value(reference(&data[split..len]));
            crc.append(next, (len - split) as u64);
            assert_eq!(crc.value(), prefixes[len], "length {len} split {split}");
        }
    }
}

/// Doubles a run of zero bytes 63 times, then joins runs whose lengths
/// have many bits set.
#[test]
fn append_takes_any_length() {
    let mut doubled = vec![Crc32::from_value(Crc32::checksum(&[0]))];
    for k in 0..63 {
        let mut crc = doubled[k];
        crc.append(crc, 1 << k);
        doubled.push(crc);
    }
    assert_eq!(doubled[16].value(), 0xD797_8EEB);
    for len in [0x1_2345_6789, u64::MAX, 0xAAAA_AAAA_AAAA_AAAA] {
        // The runs from the shortest to the longest and the other way.
        let bits: Vec<usize> = (0..64).filter(|k| len >> k & 1 == 1).collect();
        let mut up = Crc32::new();
        for &k in &bits {
            up.append(doubled[k], 1 << k);
        }
        let mut down = Crc32::new();
        for &k in bits.iter().rev() {
            down.append(doubled[k], 1 << k);
        }
        assert_eq!(up, down, "{len:#x}");
        // One step over all of them at once.
        let mut crc = Crc32::from_value(0xCBF4_3926);
        crc.append(up, len);
        let mut steps = Crc32::from_value(0xCBF4_3926);
        for &k in &bits {
            steps.append(doubled[k], 1 << k);
        }
        assert_eq!(crc, steps, "{len:#x}");
    }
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

/// `x^n` modulo the CRC polynomial in its normal (unreflected) form.
fn x_pow_mod_p(n: usize) -> u32 {
    (0..n).fold(1u32, |r, _| {
        let carry = r & 0x8000_0000 != 0;
        let r = r << 1;
        if carry { r ^ 0x04C1_1DB7 } else { r }
    })
}

/// `x^n mod P` bit-reflected into 33 bits: a folding constant of the
/// carry-less multiplication kernels.
#[allow(dead_code, reason = "used by the tests of some targets only")]
pub(super) fn fold_constant(n: usize) -> u64 {
    u64::from(x_pow_mod_p(n).reverse_bits()) << 1
}

/// `x^n mod P` bit-reflected into 32 bits.
#[allow(dead_code, reason = "used by the tests of some targets only")]
pub(super) fn shift_constant(n: usize) -> u32 {
    x_pow_mod_p(n).reverse_bits()
}

/// `floor(x^64 / P)` (degree 32) bit-reflected into 33 bits, by long
/// division.
#[allow(dead_code, reason = "used by the tests of some targets only")]
pub(super) fn barrett_mu() -> u64 {
    let p: u128 = 0x1_04C1_1DB7;
    let mut rem: u128 = 1 << 64;
    let mut quotient: u64 = 0;
    for i in (32..=64).rev() {
        if rem >> i & 1 == 1 {
            rem ^= p << (i - 32);
            quotient |= 1 << (i - 32);
        }
    }
    quotient.reverse_bits() >> 31
}

#[test]
fn polynomial_helpers_agree_with_the_tables() {
    // From a zero register, one byte `b` gives `b * x^32 mod P`, and the
    // byte 1 (its first bit set) stands for `x^7`.
    assert_eq!(shift_constant(7 + 32), braid::update(0, &[1]));
    assert_eq!(fold_constant(32), u64::from(POLY) << 1);
}

/// Lengths for the kernels: every length up to 300 and a few around each
/// block size and threshold of the kernels.
fn kernel_lengths() -> Vec<usize> {
    if cfg!(miri) {
        let mut lengths: Vec<usize> = (0..=70).collect();
        for base in [128, 256, 384, 512, 1024, 3072] {
            lengths.extend([base - 1, base, base + 17]);
        }
        return lengths;
    }
    let mut lengths: Vec<usize> = (0..=300).collect();
    let bases = [
        384, 512, 768, 1024, 1536, 2048, 3072, 4096, 6144, 7168, 8192, 9216,
    ];
    for base in bases {
        lengths.extend(base - 17..=base + 17);
    }
    lengths.push((1 << 16) + 13);
    lengths
}

#[test]
fn kernels_match_portable() {
    let lengths = kernel_lengths();
    let max = lengths.iter().max().copied().unwrap_or_default();
    let all = noise(max + 16, 0x2545_F491_4F6C_DD1D);
    let starts: &[usize] = if cfg!(miri) {
        &[0, 3]
    } else {
        &[0, 1, 4, 8, 15]
    };
    for (backend, kernel) in accel::supported(CANDIDATES) {
        for &start in starts {
            let data = &all[start..];
            let want = prefix_crcs(data);
            for &len in &lengths {
                let got = !kernel(!0, &data[..len]);
                assert_eq!(got, want[len], "{backend} start {start} length {len}");
            }
            for register in [0, 0x1234_5678, !0] {
                for &len in lengths.iter().step_by(7) {
                    let data = &data[..len];
                    let got = kernel(register, data);
                    let want = braid::update(register, data);
                    assert_eq!(got, want, "{backend} register {register:#x} length {len}");
                }
            }
        }
    }
}

#[test]
fn kernels_match_portable_in_pieces() {
    let len = if cfg!(miri) { 3000 } else { 100_000 };
    let data = noise(len, 3);
    let want = prefix_crcs(&data);
    let scale = if cfg!(miri) { 4 } else { 37 };
    for (backend, kernel) in accel::supported(CANDIDATES) {
        let mut sizes = noise(4096, 5).into_iter().map(usize::from);
        let mut register = !0;
        let mut at = 0;
        let mut turn = 0;
        while at < data.len() {
            let size = (sizes.next().unwrap_or(1) * scale).min(data.len() - at);
            let piece = &data[at..at + size];
            // Alternating with the portable code, as a policy change
            // between calls would.
            register = if turn % 3 == 2 {
                update_portable(register, piece)
            } else {
                kernel(register, piece)
            };
            at += size;
            turn += 1;
            assert_eq!(!register, want[at], "{backend} at {at}");
        }
    }
}

#[test]
fn backend_is_the_selected_kernel() {
    let selected = accel::select(CANDIDATES).map(|(backend, _)| backend);
    assert_eq!(backend(), selected.unwrap_or(Backend::PORTABLE));
    if cfg!(titanium_press_force_soft) {
        assert!(!backend().is_accelerated());
    }
}
