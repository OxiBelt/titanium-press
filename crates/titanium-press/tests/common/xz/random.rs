//! Random xz blocks that use every kind of LZMA symbol and chunk.

use super::writer::{Chunks, Literal, Match, Repeat, Reset, Short, Symbol};

pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn below(&mut self, end: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005);
        self.0 = self.0.wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % end
    }
}

/// Symbols of all kinds, valid for a dictionary of `size` bytes that holds
/// `filled` already, for about `len` bytes of output.
pub(crate) fn symbols(rng: &mut Rng, size: usize, mut filled: usize, len: usize) -> Vec<Symbol> {
    let mut symbols = Vec::new();
    let mut last = [0; 4];
    let mut left = len as isize;
    while left > 0 {
        let reach = filled.min(size);
        let length = match rng.below(4) {
            0 => 2 + rng.below(8),
            1 => 10 + rng.below(8),
            2 => 18 + rng.below(256),
            _ => 273,
        };
        let which = rng.below(4);
        let symbol = match rng.below(8) {
            0..3 if reach > 0 => {
                // Near, anywhere, or as far as it goes.
                let distance = match rng.below(4) {
                    0 => 1 + rng.below(reach.min(40)),
                    1 => reach - rng.below(reach.min(3)),
                    _ => 1 + rng.below(reach),
                };
                last.rotate_right(1);
                last[0] = distance;
                Match(distance as u32, length)
            }
            3 if last[which] > 0 => {
                last[..=which].rotate_right(1);
                Repeat(which, length)
            }
            4 if last[0] > 0 => Short,
            _ => {
                let kinds = [3, 256][rng.below(2)];
                Literal(rng.below(kinds) as u8)
            }
        };
        let size = match symbol {
            Match(_, length) | Repeat(_, length) => length,
            Literal(_) | Short => 1,
        };
        symbols.push(symbol);
        filled += size;
        left -= size as isize;
    }
    symbols
}

/// Random chunks of a block with this dictionary size.
pub(crate) fn random_chunks(rng: &mut Rng, size: usize, count: usize, len: usize) -> Chunks {
    let mut chunks = Chunks::new();
    let mut start = 0;
    let mut stale = true;
    for number in 0..count {
        let filled = chunks.output.len() - start;
        let properties = match rng.below(4) {
            0 => (0, 4, 4),
            1 => (4, 0, 0),
            2 => (1, 2, 3),
            _ => (3, 0, 2),
        };
        let (lc, lp, pb) = properties;
        let reset = match rng.below(12) {
            _ if number == 0 => Reset::Dictionary(lc, lp, pb),
            0 => Reset::Dictionary(lc, lp, pb),
            1 => {
                let data: Vec<u8> = (0..1 + rng.below(3000)).map(|i| i as u8).collect();
                let reset = rng.below(3) == 0;
                if reset {
                    start = chunks.output.len();
                    stale = true;
                }
                chunks.stored(reset, &data);
                continue;
            }
            2 => Reset::Properties(lc, lp, pb),
            _ if stale => Reset::Properties(lc, lp, pb),
            _ => Reset::State,
        };
        let filled = match reset {
            Reset::Dictionary(..) => {
                start = chunks.output.len();
                0
            }
            _ => filled,
        };
        stale = false;
        let len = 1 + rng.below(len);
        chunks.lzma(reset, &symbols(rng, size, filled, len));
    }
    chunks
}
