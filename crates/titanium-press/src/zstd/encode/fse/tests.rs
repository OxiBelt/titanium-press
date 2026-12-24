use super::super::spec::{self, Random};
use super::*;
use crate::zstd::codes::{
    LL_DEFAULT, LL_DEFAULT_LOG, ML_DEFAULT, ML_DEFAULT_LOG, OF_DEFAULT, OF_DEFAULT_LOG,
};

/// Counts of up to `symbols` symbols, at least two, of any skew.
fn random_counts(random: &mut Random, symbols: usize, most: u32) -> [u32; SYMBOLS] {
    let mut counts = [0; SYMBOLS];
    let shift = random.below(12);
    for count in &mut counts[..symbols] {
        if random.below(3) != 0 {
            *count = (random.below(most) >> random.below(shift + 1)).max(1);
        }
    }
    counts[random.below(symbols as u32 / 2) as usize] = 1 + random.below(most);
    counts[symbols / 2 + random.below(symbols as u32 / 2) as usize] = 1;
    counts
}

#[test]
fn logarithms() {
    assert_eq!(log2(1), 0);
    assert_eq!(log2(2), 1 << 24);
    assert_eq!(log2(512), 9 << 24);
    for n in 1..=512u32 {
        let exact = f64::from(n).log2() * f64::from(1 << 24);
        assert!((f64::from(log2(n)) - exact).abs() < 2.0, "{n}");
    }
}

#[test]
fn distributions_are_optimal() {
    // Compare with every distribution of 32 cells over 4 symbols.
    let mut random = Random(1);
    for _ in 0..30 {
        let mut counts = [0; SYMBOLS];
        for count in &mut counts[..4] {
            *count = (1 + random.below(1000)) >> random.below(9);
            *count = (*count).max(1);
        }
        let total = counts.iter().sum();
        let found = Distribution::new(&counts, total, 5);
        let bits = |cells: [i32; 4]| -> f64 {
            (cells.iter().zip(&counts))
                .map(|(&n, &count)| f64::from(count) * (5.0 - f64::from(n).log2()))
                .sum()
        };
        let mut best = f64::MAX;
        for a in 1..30 {
            for b in 1..31 - a {
                for c in 1..32 - a - b {
                    best = best.min(bits([a, b, c, 32 - a - b - c]));
                }
            }
        }
        let cells = [0, 1, 2, 3].map(|i: usize| i32::from(found.cells[i].abs()));
        assert_eq!(cells.iter().sum::<i32>(), 32);
        assert!(bits(cells) <= best + 1e-3, "{counts:?} {cells:?}");
    }
}

#[test]
fn descriptions_and_tables_round_trip() {
    let mut random = Random(2);
    for round in 0..2000u32 {
        let log = LOG_MIN + round % 5;
        let symbols = [2, 12, 32, 36, 53][round as usize / 5 % 5].min(1 << log);
        let counts = random_counts(&mut random, symbols, 1 << (round % 11));
        let total = counts.iter().sum();
        let distribution = Distribution::new(&counts, total, log);
        let mut description = [0; DESCRIPTION_MAX];
        let len = distribution.describe(&mut description);
        assert!(len + Sink::MARGIN <= DESCRIPTION_MAX);
        let (cells, read_log, used) = spec::distribution(&description[..len]);
        assert_eq!((read_log, used), (log, len));
        assert_eq!(cells, distribution.cells[..distribution.symbols]);
        check_table(&Table::new(&distribution), &cells, log);
        assert_eq!(
            Table::new(&distribution).price(&counts),
            distribution.price(&counts)
        );
    }
}

/// Every step of the encoder is undone by the decoding table.
fn check_table(table: &Table, cells: &[i16], log: u32) {
    let decoding = spec::decoding_table(cells, log);
    for (symbol, &n) in cells.iter().enumerate() {
        assert_eq!(table.has(1 << symbol), n != 0);
        if n == 0 {
            continue;
        }
        let symbol = symbol as u8;
        for before in 1 << log..2 << log {
            let mut sink = Sink::new(0);
            let after = table.encode(&mut sink, before, usize::from(symbol));
            let mut out = [0; 16];
            let len = sink.close(&mut out);
            let bits = 8 * len as u32 - 1 - out[len - 1].leading_zeros();
            let value = u32::from(u16::from_le_bytes([out[0], out[1]])) & ((1 << bits) - 1);
            let cell = decoding[after as usize - (1 << log)];
            assert_eq!((cell.symbol, cell.bits), (symbol, bits));
            assert_eq!(cell.base + value + (1 << log), before);
        }
        let start = decoding[table.start(symbol.into()) as usize - (1 << log)];
        assert_eq!(start.symbol, symbol);
        assert!(start.bits != 0);
    }
}

#[test]
fn predefined_tables() {
    let check = |cells: &[i16], table: &Table, log| check_table(table, cells, log);
    let ll = Distribution::predefined(&LL_DEFAULT, LL_DEFAULT_LOG);
    check(&LL_DEFAULT, &Table::new(&ll), LL_DEFAULT_LOG);
    let ml = Distribution::predefined(&ML_DEFAULT, ML_DEFAULT_LOG);
    check(&ML_DEFAULT, &Table::new(&ml), ML_DEFAULT_LOG);
    let of = Distribution::predefined(&OF_DEFAULT, OF_DEFAULT_LOG);
    check(&OF_DEFAULT, &Table::new(&of), OF_DEFAULT_LOG);
}

#[test]
fn a_single_symbol_takes_no_bits() {
    let mut table = Table::EMPTY;
    table.build_single(31);
    assert!(table.has(1 << 31) && !table.has(1 << 30));
    let mut sink = Sink::new(0);
    let mut state = table.start(31);
    for _ in 0..3 {
        assert_eq!(state, 1);
        state = table.encode(&mut sink, state, 31);
    }
    table.end(&mut sink, state);
    assert_eq!(sink.finish(&mut [0; 8]), 0);
}
