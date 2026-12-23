//! Adler-32 (RFC 1950 section 8.2).
//!
//! The portable code sums four interleaved lanes of bytes; inputs of at
//! least [`KERNEL_MIN_LEN`] bytes go to a vector kernel instead when
//! [`crate::accel`] selects one: AVX2 or AVX-512 on x86-64 (`x86_64`),
//! Advanced SIMD on aarch64 (`aarch64`).

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
mod aarch64;
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
mod x86_64;

use crate::accel::{self, Backend, Candidate};

/// A kernel: feeds the bytes to the sums `a` and `b` and returns them
/// reduced modulo [`BASE`]. The sums it is given may be up to `0xffff`
/// ([`Adler32::from_value`]). A kernel takes any input; like the portable
/// code, it returns the sums unchanged for an empty one.
type Kernel = fn(u32, u32, &[u8]) -> (u32, u32);

/// The kernels of this target, the best first.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
const CANDIDATES: &[Candidate<Kernel>] = &x86_64::CANDIDATES;
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
const CANDIDATES: &[Candidate<Kernel>] = &aarch64::CANDIDATES;
#[cfg(not(any(
    all(target_arch = "x86_64", target_feature = "sse2"),
    all(target_arch = "aarch64", target_feature = "neon")
)))]
const CANDIDATES: &[Candidate<Kernel>] = &[];

/// The shortest input given to a kernel; shorter ones go through the
/// portable code without asking [`accel`].
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
const KERNEL_MIN_LEN: usize = x86_64::MIN_LEN;
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
const KERNEL_MIN_LEN: usize = aarch64::MIN_LEN;
#[cfg(not(any(
    all(target_arch = "x86_64", target_feature = "sse2"),
    all(target_arch = "aarch64", target_feature = "neon")
)))]
const KERNEL_MIN_LEN: usize = isize::MAX as usize;

/// The modulus: the largest prime below 2^16.
const BASE: u32 = 65_521;

/// The block length of zlib's `NMAX`: the per-lane sums of a block stay far
/// below 2^32.
const NMAX: usize = 5_552;

/// An incremental Adler-32 (the zlib stream checksum, RFC 1950).
///
/// ```
/// use titanium_press::checksum::Adler32;
///
/// let mut adler = Adler32::new();
/// adler.update(b"Wiki");
/// adler.update(b"pedia");
/// assert_eq!(adler.value(), 0x11E6_0398);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Adler32 {
    /// The sum of the bytes plus one, modulo [`BASE`].
    a: u32,
    /// The sum of the successive values of `a`, modulo [`BASE`].
    b: u32,
}

impl Default for Adler32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Adler32 {
    /// The Adler-32 of the empty input, 1.
    #[must_use]
    pub const fn new() -> Self {
        Self { a: 1, b: 0 }
    }

    /// Continues from a finished Adler-32 value, as [`Adler32::value`]
    /// gives it.
    #[must_use]
    pub const fn from_value(value: u32) -> Self {
        Self {
            a: value & 0xffff,
            b: value >> 16,
        }
    }

    /// The Adler-32 of `data` in one call.
    #[must_use]
    pub fn checksum(data: &[u8]) -> u32 {
        let mut adler = Self::new();
        adler.update(data);
        adler.value()
    }

    /// Feeds `data`.
    pub fn update(&mut self, data: &[u8]) {
        let kernel = if data.len() >= KERNEL_MIN_LEN {
            accel::select(CANDIDATES)
        } else {
            None
        };
        (self.a, self.b) = if let Some((_, kernel)) = kernel {
            kernel(self.a, self.b, data)
        } else {
            update_portable(self.a, self.b, data)
        };
    }

    /// Feeds `len` bytes of which only the Adler-32, `next`, is known, so
    /// that parts of a stream can be checksummed apart.
    ///
    /// ```
    /// use titanium_press::checksum::Adler32;
    ///
    /// let mut adler = Adler32::new();
    /// adler.update(b"Wiki");
    /// let mut next = Adler32::new();
    /// next.update(b"pedia");
    /// adler.append(next, 5);
    /// assert_eq!(adler.value(), Adler32::checksum(b"Wikipedia"));
    /// ```
    pub fn append(&mut self, next: Self, len: u64) {
        // `next` started from `a = 1`. From the true `a`, each of its bytes
        // adds `a - 1` more to `b`.
        let base = u64::from(BASE);
        let before = u64::from(self.a) + base - 1;
        let b = u64::from(self.b) + u64::from(next.b) + len % base * (before % base);
        self.a = ((before + u64::from(next.a)) % base) as u32;
        self.b = (b % base) as u32;
    }

    /// The Adler-32 of the bytes fed so far.
    #[must_use]
    pub const fn value(&self) -> u32 {
        (self.b << 16) | self.a
    }
}

/// Feeds `data` to the sums `a` and `b` with the portable code. The sums
/// come back reduced modulo [`BASE`] unless `data` is empty.
fn update_portable(mut a: u32, mut b: u32, data: &[u8]) -> (u32, u32) {
    for block in data.chunks(NMAX) {
        // Four interleaved lanes: lane `i` sums bytes `i`, `i + 4`, ...
        // `b` gains `4 * a_before` per group plus the weighted bytes.
        let mut lanes_a = [0u32; 4];
        let mut lanes_b = [0u32; 4];
        let (groups, rest) = block.as_chunks::<4>();
        let mut count: u32 = 0;
        for group in groups {
            for i in 0..4 {
                lanes_a[i] += u32::from(group[i]);
                lanes_b[i] += lanes_a[i];
            }
            count += 1;
        }
        // Recombine. Over the `n = 4 * count` grouped bytes, `b` gains
        // `n * a` plus `(n - j) * x[j]` for the byte `x[j]`, and with
        // `j = 4 * g + i` that weight is `4 * (count - g) - i`: lane `i`
        // contributes `4 * lanes_b[i] - i * lanes_a[i]`.
        let sum_a: u32 = lanes_a.iter().sum();
        let mut weighted: u64 = 0;
        for (i, (&la, &lb)) in lanes_a.iter().zip(&lanes_b).enumerate() {
            weighted += 4 * u64::from(lb) - (i as u64) * u64::from(la);
        }
        let base = u64::from(BASE);
        let b64 = u64::from(b) + 4 * u64::from(count) * u64::from(a) + weighted;
        let mut b64 = b64;
        let mut a64 = u64::from(a) + u64::from(sum_a);
        for &byte in rest {
            a64 += u64::from(byte);
            b64 += a64;
        }
        a = (a64 % base) as u32;
        b = (b64 % base) as u32;
    }
    (a, b)
}

/// The sums after a block of `n` bytes whose plain sum is `sum_a` and
/// whose sum weighted by the distance to the end (`n - j` for byte `j`)
/// is `sum_b`, from the sums `a` and `b`, reduced modulo [`BASE`]. A
/// kernel's vector sums of one block give `sum_a` and `sum_b`; for
/// `n <= NMAX` both fit in 32 bits (`255 * n * (n + 1) / 2 < 2^32`), so
/// wrapping 32-bit lanes add them up exactly.
#[allow(dead_code, reason = "used by the kernels of some targets only")]
fn after_block(a: u32, b: u32, n: usize, sum_a: u32, sum_b: u32) -> (u32, u32) {
    let base = u64::from(BASE);
    let a64 = u64::from(a) + u64::from(sum_a);
    let b64 = u64::from(b) + n as u64 * u64::from(a) + u64::from(sum_b);
    ((a64 % base) as u32, (b64 % base) as u32)
}

/// The backend that [`Adler32::update`] uses now ([`crate::accel`]) for
/// inputs of at least [`KERNEL_MIN_LEN`] bytes.
pub(crate) fn backend() -> Backend {
    accel::select(CANDIDATES).map_or(Backend::PORTABLE, |(backend, _)| backend)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(data: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in data {
            a = (a + u32::from(byte)) % BASE;
            b = (b + a) % BASE;
        }
        (b << 16) | a
    }

    #[test]
    fn check_values() {
        assert_eq!(Adler32::checksum(b""), 1);
        assert_eq!(Adler32::checksum(b"Wikipedia"), 0x11E6_0398);
        assert_eq!(
            Adler32::checksum(&[0xff; NMAX * 3 + 5]),
            reference(&[0xff; NMAX * 3 + 5])
        );
    }

    #[test]
    fn matches_reference_for_every_length_and_split() {
        let data: Vec<u8> = (0u32..12_000).map(|i| (i * 31 + i / 7) as u8).collect();
        for len in (0..300).chain([NMAX - 1, NMAX, NMAX + 1, 11_999]) {
            let want = reference(&data[..len]);
            assert_eq!(Adler32::checksum(&data[..len]), want, "length {len}");
            for split in [1, len / 3, len.saturating_sub(2)] {
                let split = split.min(len);
                let mut adler = Adler32::new();
                adler.update(&data[..split]);
                let mut adler = Adler32::from_value(adler.value());
                adler.update(&data[split..len]);
                assert_eq!(adler.value(), want, "length {len} split {split}");
            }
        }
    }

    #[test]
    fn append_matches_update() {
        let data = noise(70_000, 0x9E37_79B9_7F4A_7C15);
        for len in [0, 1, 2, 255, 256, 5_000, data.len()] {
            for split in [0, 1, len / 3, len / 2, len.saturating_sub(1), len] {
                let split = split.min(len);
                let (first, second) = data[..len].split_at(split);
                let mut adler = Adler32::from_value(Adler32::checksum(first));
                let next = Adler32::from_value(Adler32::checksum(second));
                adler.append(next, second.len() as u64);
                assert_eq!(
                    adler.value(),
                    Adler32::checksum(&data[..len]),
                    "length {len} split {split}"
                );
            }
        }
    }

    /// The sums after `len` zero bytes: `a` stays, `b` gains `len * a`.
    #[test]
    fn append_takes_any_length() {
        for len in [
            u64::from(BASE) - 1,
            u64::from(BASE),
            1 << 32,
            u64::MAX - 1,
            u64::MAX,
        ] {
            for value in [1, 0x11E6_0398, 0xFFF0_FFF0, 0xFFFF_FFFF] {
                let start = Adler32::from_value(value);
                let zeros = (len % u64::from(BASE)) as u32;
                let mut adler = start;
                adler.append(Adler32 { a: 1, b: zeros }, len);
                let a = start.a % BASE;
                let b = (u64::from(start.b) + u64::from(zeros) * u64::from(a)) % u64::from(BASE);
                assert_eq!(adler, Adler32 { a, b: b as u32 }, "{value:#x} {len}");
            }
        }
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

    /// Lengths for the kernels: every length up to 300 and a few around
    /// each block length of the kernels.
    fn kernel_lengths() -> Vec<usize> {
        if cfg!(miri) {
            return (0..=70).chain([127, 128, 129, 200]).collect();
        }
        let mut lengths: Vec<usize> = (0..=300).collect();
        for base in [
            NMAX / 64 * 64,
            NMAX / 32 * 32,
            NMAX,
            2 * NMAX,
            3 * NMAX + 64,
        ] {
            lengths.extend((base - 66..=base + 66).step_by(3));
            lengths.extend([base - 1, base, base + 1]);
        }
        lengths
    }

    #[test]
    fn kernels_match_portable() {
        let lengths = kernel_lengths();
        let max = lengths.iter().max().copied().unwrap_or_default();
        let random = noise(max + 64, 0x2545_F491_4F6C_DD1D);
        let ones = vec![0xff; max + 64];
        let starts: &[usize] = if cfg!(miri) {
            &[0, 3]
        } else {
            &[0, 1, 5, 32, 63]
        };
        // Non-canonical sums such as 0xffff (`from_value`) maximize the
        // block sums.
        let sums = [(1, 0), (0xffff, 0xffff), (BASE - 1, BASE - 1), (12_345, 0)];
        let (datas, sums) = if cfg!(miri) {
            (&[&random][..], &sums[..2])
        } else {
            (&[&random, &ones][..], &sums[..])
        };
        for (backend, kernel) in accel::supported(CANDIDATES) {
            for data in datas {
                for &start in starts {
                    let data = &data[start..];
                    for &len in &lengths {
                        for &(a, b) in sums {
                            let got = kernel(a, b, &data[..len]);
                            let want = update_portable(a, b, &data[..len]);
                            let what = format!("{backend} start {start} length {len}");
                            assert_eq!(got, want, "{what} sums {a:#x} {b:#x}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn kernels_match_portable_in_pieces() {
        let len = if cfg!(miri) { 2000 } else { 60_000 };
        let data = noise(len, 3);
        let want = reference(&data);
        let scale = if cfg!(miri) { 3 } else { 41 };
        for (backend, kernel) in accel::supported(CANDIDATES) {
            let mut sizes = noise(4096, 5).into_iter().map(usize::from);
            let (mut a, mut b) = (1, 0);
            let mut at = 0;
            let mut turn = 0;
            while at < data.len() {
                let size = (sizes.next().unwrap_or(1) * scale).min(data.len() - at);
                let piece = &data[at..at + size];
                // Alternating with the portable code, as a policy change
                // between calls would.
                (a, b) = if turn % 3 == 2 {
                    update_portable(a, b, piece)
                } else {
                    kernel(a, b, piece)
                };
                at += size;
                turn += 1;
                let value = (b << 16) | a;
                assert_eq!(value, reference(&data[..at]), "{backend} at {at}");
            }
            assert_eq!((b << 16) | a, want, "{backend}");
        }
    }

    #[test]
    fn backend_is_the_selected_kernel() {
        let selected = accel::select(CANDIDATES).map(|(backend, _)| backend);
        assert_eq!(backend(), selected.unwrap_or(Backend::PORTABLE));
    }
}
