//! The codes of lengths and block counts (RFC 7932 sections 5 and 6).
//!
//! A length is a code and the extra bits that are added to the base of the
//! code. An insert-and-copy symbol, here a command symbol, stands for an
//! insert code and a copy code at once, and tells whether the distance is
//! the last one again.

/// The base and the number of extra bits of a code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Code {
    pub(super) base: u32,
    pub(super) extra: u8,
}

/// The number of command symbols.
pub(super) const COMMAND_SYMBOLS: usize = 704;
/// The number of symbols for the length of a block.
pub(super) const COUNT_SYMBOLS: usize = 26;

/// Codes that follow each other without a gap, from their extra bits.
const fn codes<const N: usize>(first: u32, extra: [u8; N]) -> [Code; N] {
    let mut codes = [Code { base: 0, extra: 0 }; N];
    let mut base = first;
    let mut i = 0;
    while i < N {
        codes[i] = Code {
            base,
            extra: extra[i],
        };
        base += 1 << extra[i];
        i += 1;
    }
    codes
}

/// The codes of the number of literals that a command inserts.
pub(super) static INSERT: [Code; 24] = codes(
    0,
    [
        0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 12, 14, 24,
    ],
);

/// The codes of the number of bytes that a command copies.
pub(super) static COPY: [Code; 24] = codes(
    2,
    [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 24,
    ],
);

/// The codes of the number of symbols in a block.
pub(super) static COUNT: [Code; COUNT_SYMBOLS] = codes(
    1,
    [
        2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 7, 8, 9, 10, 11, 12, 13, 24,
    ],
);

/// The insert code, in units of 8, and the copy code of each range of 64
/// command symbols. The first two ranges repeat the last distance.
const RANGES: [(u8, u8); 11] = [
    (0, 0),
    (0, 1),
    (0, 0),
    (0, 1),
    (1, 0),
    (1, 1),
    (0, 2),
    (2, 0),
    (1, 2),
    (2, 1),
    (2, 2),
];

/// The insert code and the copy code of a command symbol, below
/// [`COMMAND_SYMBOLS`].
pub(super) const fn insert_and_copy(symbol: usize) -> (usize, usize) {
    let (insert, copy) = RANGES[symbol >> 6];
    (
        ((insert as usize) << 3) | ((symbol >> 3) & 7),
        ((copy as usize) << 3) | (symbol & 7),
    )
}

/// Whether a command symbol repeats the last distance, so that no distance
/// follows.
pub(super) const fn repeats_distance(symbol: usize) -> bool {
    symbol < 128
}

/// The command symbol of an insert code and a copy code. With `repeat` the
/// last distance is used again, which only exists for insert codes below
/// 8 and copy codes below 16.
pub(super) const fn command_symbol(insert: usize, copy: usize, repeat: bool) -> usize {
    const ROWS: [[u16; 3]; 3] = [[128, 192, 384], [256, 320, 512], [448, 576, 640]];
    let low = ((insert & 7) << 3) | (copy & 7);
    if repeat && insert < 8 && copy < 16 {
        return ((copy >> 3) << 6) | low;
    }
    ROWS[insert >> 3][copy >> 3] as usize | low
}

/// The insert code of `len` literals.
pub(super) const fn insert_code(len: u32) -> usize {
    match len {
        0..=5 => len as usize,
        6..=129 => {
            // Two codes for each number of extra bits.
            let bits = (len - 2).ilog2() - 1;
            ((bits << 1) + ((len - 2) >> bits) + 2) as usize
        }
        130..=2113 => ((len - 66).ilog2() + 10) as usize,
        2114..=6209 => 21,
        6210..=22593 => 22,
        _ => 23,
    }
}

/// The copy code of `len` bytes, at least 2.
pub(super) const fn copy_code(len: u32) -> usize {
    match len {
        0..=9 => len.saturating_sub(2) as usize,
        10..=133 => {
            let bits = (len - 6).ilog2() - 1;
            ((bits << 1) + ((len - 6) >> bits) + 4) as usize
        }
        134..=2117 => ((len - 70).ilog2() + 12) as usize,
        _ => 23,
    }
}

/// The code of a block of `len` symbols, at least 1.
pub(super) const fn count_code(len: u32) -> usize {
    // The first code that could hold it, then the one that does.
    let mut code = match len {
        0..=16 => 0,
        17..=176 => 4,
        177..=752 => 14,
        _ => 20,
    };
    while code + 1 < COUNT_SYMBOLS && len >= COUNT[code + 1].base {
        code += 1;
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_have_the_ranges_of_the_rfc() {
        let bases = |codes: &[Code]| codes.iter().map(|c| c.base).collect::<Vec<_>>();
        assert_eq!(
            bases(&INSERT),
            [
                0, 1, 2, 3, 4, 5, 6, 8, 10, 14, 18, 26, 34, 50, 66, 98, 130, 194, 322, 578, 1090,
                2114, 6210, 22594,
            ]
        );
        assert_eq!(
            bases(&COPY),
            [
                2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 14, 18, 22, 30, 38, 54, 70, 102, 134, 198, 326,
                582, 1094, 2118,
            ]
        );
        assert_eq!(
            bases(&COUNT),
            [
                1, 5, 9, 13, 17, 25, 33, 41, 49, 65, 81, 97, 113, 145, 177, 209, 241, 305, 369,
                497, 753, 1265, 2289, 4337, 8433, 16625,
            ]
        );
    }

    #[test]
    fn every_length_has_its_code() {
        let find = |codes: &[Code], len: u32| codes.iter().rposition(|c| c.base <= len).unwrap();
        for len in (0..70_000).chain([1 << 20, (1 << 24) - 1, 1 << 24]) {
            assert_eq!(insert_code(len), find(&INSERT, len), "{len}");
            if len >= 2 {
                assert_eq!(copy_code(len), find(&COPY, len), "{len}");
            }
            if len >= 1 {
                assert_eq!(count_code(len), find(&COUNT, len), "{len}");
            }
        }
    }

    #[test]
    fn command_symbols_follow_the_table_of_the_rfc() {
        for symbol in 0..COMMAND_SYMBOLS {
            let (insert, copy) = insert_and_copy(symbol);
            let repeat = repeats_distance(symbol);
            assert_eq!(command_symbol(insert, copy, repeat), symbol);
        }
        // The corners of the cells of section 5.
        for (symbol, codes) in [
            (0, (0, 0)),
            (127, (7, 15)),
            (128, (0, 0)),
            (255, (7, 15)),
            (256, (8, 0)),
            (383, (15, 15)),
            (384, (0, 16)),
            (447, (7, 23)),
            (448, (16, 0)),
            (511, (23, 7)),
            (512, (8, 16)),
            (575, (15, 23)),
            (576, (16, 8)),
            (639, (23, 15)),
            (640, (16, 16)),
            (703, (23, 23)),
        ] {
            assert_eq!(insert_and_copy(symbol), codes, "{symbol}");
        }
        // Where the last distance has no symbol of its own.
        assert_eq!(command_symbol(8, 0, true), 256);
        assert_eq!(command_symbol(0, 16, true), 384);
    }
}
