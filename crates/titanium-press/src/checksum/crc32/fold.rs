//! CRC-32 of long inputs by folding them modulo a sparse multiple of the
//! CRC polynomial, the method of Sam Russell's Chorba
//! (<https://arxiv.org/abs/2412.16398>), with word-aligned terms.
//!
//! The CRC of a message depends only on the message polynomial modulo the
//! CRC polynomial `P`, so the message can first be reduced modulo any
//! multiple `Q` of `P`. With 64-bit words as the unit, and the stream
//! order running from high to low powers,
//!
//! ```text
//! Q = x^(64 * 300) + x^(64 * 155) + x^(64 * 117) + x^(64 * 89) + 1
//! ```
//!
//! is such a multiple (the tests check it; a search over word-aligned
//! terms found no shorter one with five terms). Reducing a word modulo `Q`
//! clears it and XORs it into the words 145, 183, 211 and 300 words later.
//! Every word but the last 300 is reduced this way, with no tables and no
//! dependency between neighbouring words, so the compiler vectorizes the
//! loop with the baseline instructions of the target; the remaining 300
//! words and the trailing bytes go through the braid.

use super::braid;

/// The degree of `Q` in words: the words left after the fold.
const LEFT: usize = 300;
/// The other distances, in words, at which a reduced word is XORed in.
const D1: usize = 145;
const D2: usize = 183;
const D3: usize = 211;

/// The words reduced in one step. Words of one step do not affect each
/// other because the smallest distance is larger, and the five ranges a
/// step touches are disjoint because the distances are at least `STEP`
/// apart.
const STEP: usize = 16;

/// The words of the pending buffer, which holds the XORs owed to the words
/// ahead of the current one.
const PENDING: usize = 1024;

/// The first word of the pending buffer in use: with the buffer aligned to
/// 16 bytes, it aligns the three read-modify-write ranges of a step.
const START: usize = 1;

/// The shortest input that is folded; shorter ones go through the braid.
/// The fold overtakes the braid at about 3.5 KiB on x86-64.
pub(super) const MIN_LEN: usize = 4096;

// The steps are independent and fit in the pending buffer.
const _: () = assert!(STEP < D1 && STEP <= D2 - D1 && STEP <= D3 - D2);
const _: () = assert!(STEP <= LEFT - D3 && START + LEFT + STEP <= PENDING);
const _: () = assert!(MIN_LEN >= 8 * (LEFT + STEP));

/// The pending buffer, aligned for vector loads and stores.
#[repr(C, align(16))]
struct Pending([[u8; 8]; PENDING]);

/// Feeds `data` to the register `crc`. Inputs shorter than [`MIN_LEN`]
/// are slower than through the braid.
pub(super) fn update(crc: u32, data: &[u8]) -> u32 {
    let (words, _) = data.as_chunks::<8>();
    if words.len() < LEFT + STEP {
        return braid::update(crc, data);
    }
    let folded = (words.len() - LEFT) / STEP * STEP;
    let mut pending = Pending([[0; 8]; PENDING]);
    let pending = &mut pending.0;
    // The register is XORed into the first four bytes.
    pending[START] = u64::from(crc).to_le_bytes();
    // `pending[p..p + LEFT]` holds what the next `LEFT` words owe.
    let mut p = START;
    let (steps, _) = words[..folded].as_chunks::<STEP>();
    for step in steps {
        if p + LEFT + STEP > PENDING {
            pending.copy_within(p..p + LEFT, START);
            p = START;
        }
        let (current, ahead) = pending[p..].split_at_mut(D1);
        let (at1, ahead) = ahead.split_at_mut(D2 - D1);
        let (at2, ahead) = ahead.split_at_mut(D3 - D2);
        let (at3, ahead) = ahead.split_at_mut(LEFT - D3);
        let current = &current[..STEP];
        let at1 = &mut at1[..STEP];
        let at2 = &mut at2[..STEP];
        let at3 = &mut at3[..STEP];
        let at_left = &mut ahead[..STEP];
        for k in 0..STEP {
            let x = u64::from_le_bytes(step[k]) ^ u64::from_le_bytes(current[k]);
            at1[k] = (u64::from_le_bytes(at1[k]) ^ x).to_le_bytes();
            at2[k] = (u64::from_le_bytes(at2[k]) ^ x).to_le_bytes();
            at3[k] = (u64::from_le_bytes(at3[k]) ^ x).to_le_bytes();
            // The first contribution to that word (the others come from
            // later steps), which also replaces what `copy_within` left.
            at_left[k] = x.to_le_bytes();
        }
        p += STEP;
    }
    let left = &mut pending[p..p + LEFT];
    for (owed, word) in left.iter_mut().zip(&words[folded..]) {
        *owed = (u64::from_le_bytes(*owed) ^ u64::from_le_bytes(*word)).to_le_bytes();
    }
    // The folded words are zero now, and zero words leave a zero register
    // unchanged.
    let crc = braid::update(0, left.as_flattened());
    braid::update(crc, &data[8 * (folded + LEFT)..])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `x^n` modulo the CRC polynomial in its normal (unreflected) form.
    fn x_pow_mod_p(n: usize) -> u32 {
        (0..n).fold(1u32, |r, _| {
            let carry = r & 0x8000_0000 != 0;
            let r = r << 1;
            if carry { r ^ 0x04C1_1DB7 } else { r }
        })
    }

    #[test]
    fn q_is_a_multiple_of_the_polynomial() {
        let terms = [LEFT, LEFT - D1, LEFT - D2, LEFT - D3, 0];
        let rem = terms
            .iter()
            .fold(0, |rem, &words| rem ^ x_pow_mod_p(64 * words));
        assert_eq!(rem, 0);
    }
}
