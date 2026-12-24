//! SHA-256 (FIPS 180-4), which xz files may use as their check.

/// The bytes of a block.
const BLOCK: usize = 64;

/// The initial hash value (FIPS 180-4 section 5.3.3).
const INITIAL: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

/// The round constants (FIPS 180-4 section 4.2.2), 16 rounds at a time.
const K: [[u32; 16]; 4] = [
    [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174,
    ],
    [
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc,
        0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
        0x06ca6351, 0x14292967,
    ],
    [
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e,
        0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624,
        0xf40e3585, 0x106aa070,
    ],
    [
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f,
        0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb,
        0xbef9a3f7, 0xc67178f2,
    ],
];

/// An incremental SHA-256.
///
/// ```
/// use titanium_press::checksum::Sha256;
///
/// let mut sha = Sha256::new();
/// sha.update(b"a");
/// sha.update(b"bc");
/// assert_eq!(sha.value(), Sha256::checksum(b"abc"));
/// assert_eq!(sha.value()[..4], [0xba, 0x78, 0x16, 0xbf]);
/// ```
#[derive(Clone, Debug)]
pub struct Sha256 {
    /// The hash value of the whole blocks so far.
    state: [u32; 8],
    /// Starts with the bytes after them.
    block: [u8; BLOCK],
    /// The number of bytes so far, modulo 2^64.
    len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    /// The hash of the empty input.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: INITIAL,
            block: [0; BLOCK],
            len: 0,
        }
    }

    /// The SHA-256 of `data` in one call.
    #[must_use]
    pub fn checksum(data: &[u8]) -> [u8; 32] {
        let mut sha = Self::new();
        sha.update(data);
        sha.value()
    }

    /// Feeds `data`.
    pub fn update(&mut self, mut data: &[u8]) {
        let have = self.pending();
        self.len = self.len.wrapping_add(data.len() as u64);
        if have != 0 {
            let (now, later) = data.split_at(data.len().min(BLOCK - have));
            let end = have + now.len();
            self.block[have..end].copy_from_slice(now);
            if end < BLOCK {
                return;
            }
            compress(&mut self.state, &[self.block]);
            data = later;
        }
        let (blocks, rest) = data.as_chunks();
        compress(&mut self.state, blocks);
        self.block[..rest.len()].copy_from_slice(rest);
    }

    /// The hash of the bytes fed so far. More bytes may follow.
    #[must_use]
    pub fn value(&self) -> [u8; 32] {
        // A set bit, zeros and the number of bits in the last eight bytes
        // of a block (FIPS 180-4 section 5.1.1).
        let have = self.pending();
        let mut blocks = [[0; BLOCK]; 2];
        let padding = blocks.as_flattened_mut();
        padding[..have].copy_from_slice(&self.block[..have]);
        padding[have] = 0x80;
        let len = if have < BLOCK - 8 { BLOCK } else { 2 * BLOCK };
        let bits = self.len.wrapping_mul(8);
        padding[len - 8..len].copy_from_slice(&bits.to_be_bytes());
        let mut state = self.state;
        compress(&mut state, &blocks[..len / BLOCK]);
        let mut value = [0; 32];
        for (bytes, word) in value.as_chunks_mut().0.iter_mut().zip(state) {
            *bytes = word.to_be_bytes();
        }
        value
    }

    /// The number of bytes after the last whole block.
    const fn pending(&self) -> usize {
        self.len as usize % BLOCK
    }
}

/// Feeds whole blocks to the hash value `state` (FIPS 180-4 section 6.2.2).
fn compress(state: &mut [u32; 8], blocks: &[[u8; BLOCK]]) {
    for block in blocks {
        let mut w = [0; 16];
        for (word, bytes) in w.iter_mut().zip(block.as_chunks().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        let mut s = *state;
        let [first, later @ ..] = &K;
        rounds(&mut s, &mut w, first, false);
        for k in later {
            rounds(&mut s, &mut w, k, true);
        }
        for (word, add) in state.iter_mut().zip(s) {
            *word = word.wrapping_add(add);
        }
    }
}

/// Runs 16 rounds with the constants `k`. The words `w` of the message
/// schedule are those of these rounds, or of the 16 before them if `next`
/// is set: then each round replaces its word first.
#[inline(always)]
fn rounds(s: &mut [u32; 8], w: &mut [u32; 16], k: &[u32; 16], next: bool) {
    let mut word = |t: usize| {
        if next {
            let (near, far) = (w[(t + 14) % 16], w[(t + 1) % 16]);
            // Rotations by 7 and 18, and by 17 and 19. Nested ones give the
            // same with fewer copies of the word, here and below.
            let s0 = (far ^ far.rotate_right(11)).rotate_right(7) ^ (far >> 3);
            let s1 = (near ^ near.rotate_right(2)).rotate_right(17) ^ (near >> 10);
            w[t] = w[t]
                .wrapping_add(s0)
                .wrapping_add(w[(t + 9) % 16])
                .wrapping_add(s1);
        }
        k[t].wrapping_add(w[t])
    };
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *s;
    // Instead of moving the eight words, every round gives them new names.
    macro_rules! round {
        ($a:ident $b:ident $c:ident $d:ident $e:ident $f:ident $g:ident $h:ident, $t:expr) => {
            // Rotations by 6, 11 and 25.
            let s1 = ($e ^ ($e ^ $e.rotate_right(14)).rotate_right(5)).rotate_right(6);
            let choice = $g ^ ($e & ($f ^ $g));
            let t1 = $h
                .wrapping_add(word($t))
                .wrapping_add(choice)
                .wrapping_add(s1);
            // Rotations by 2, 13 and 22.
            let s0 = ($a ^ ($a ^ $a.rotate_right(9)).rotate_right(11)).rotate_right(2);
            let majority = ($a & ($b ^ $c)) | ($b & $c);
            $d = $d.wrapping_add(t1);
            $h = t1.wrapping_add(s0.wrapping_add(majority));
        };
    }
    for t in [0, 8] {
        round!(a b c d e f g h, t);
        round!(h a b c d e f g, t + 1);
        round!(g h a b c d e f, t + 2);
        round!(f g h a b c d e, t + 3);
        round!(e f g h a b c d, t + 4);
        round!(d e f g h a b c, t + 5);
        round!(c d e f g h a b, t + 6);
        round!(b c d e f g h a, t + 7);
    }
    *s = [a, b, c, d, e, f, g, h];
}

#[cfg(test)]
mod tests;
