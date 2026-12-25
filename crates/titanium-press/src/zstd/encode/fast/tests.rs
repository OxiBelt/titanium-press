//! The kernels against the portable code: every kernel that the processor
//! supports must find the same matches and leave the same table.

use super::super::matches::Offsets;
use super::*;

/// A small generator (xorshift64).
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % limit
    }

    /// A number of any magnitude below `limit`.
    fn any_below(&mut self, limit: usize) -> usize {
        let bits = self.below(limit.ilog2() as usize + 1) + 1;
        self.below(limit.min(1 << bits))
    }

    /// Literals and matches, some of them right after each other and some
    /// with the offset of the one before.
    fn data(&mut self, len: usize) -> Vec<u8> {
        let mut out = vec![0; 8];
        let mut offset = 1;
        // The fewer different bytes, the more matches that nobody made.
        let bytes = [2, 20, 256][self.below(3)];
        while out.len() < len {
            for _ in 0..[0, 1, 9, 40, 700][self.below(5)] {
                out.push(self.below(bytes) as u8);
            }
            if self.below(3) > 0 {
                offset = self.any_below(out.len()) + 1;
            }
            for _ in 0..self.any_below(300) + 3 {
                out.push(out[out.len() - offset]);
            }
        }
        out.truncate(len);
        out
    }
}

/// Parses the blocks `data[start..middle]` and `data[middle..]` with all
/// kernels and with the portable code, compares what they do, and returns the
/// number of matches.
fn check<const BYTES: u32>(
    fast: &Fast,
    offsets: Offsets,
    data: &[u8],
    (start, middle): (usize, usize),
    low: usize,
) -> usize {
    let run = |kernel: Option<Kernel>| {
        let mut fast = fast.clone();
        let mut parse = Parse::new();
        parse.offsets = offsets;
        // The second block goes on with the table and offsets of the first.
        [(start, middle), (middle, data.len())].map(|(start, end)| {
            parse.start(end - start);
            parse.offsets.limit(start - low);
            let data = &data[..end];
            match kernel {
                Some(kernel) => {
                    assert!(kernel(&mut fast, BYTES, data, start, low, &mut parse));
                }
                None => fast.portable::<BYTES>(data, start, low, &mut parse),
            }
            (fast.table.clone(), parse.clone())
        })
    };
    let expected = run(None);
    for (backend, kernel) in accel::supported(CANDIDATES) {
        let name = format!("{backend} {BYTES} {start} {middle} {low} {}", data.len());
        for ((table, actual), (expected_table, expected)) in run(Some(kernel)).iter().zip(&expected)
        {
            assert_eq!(actual.sequences(), expected.sequences(), "{name}");
            assert!(actual.literals() == expected.literals(), "{name}");
            assert_eq!(actual.offsets, expected.offsets, "{name}");
            assert!(table == expected_table, "{name}");
        }
    }
    expected
        .iter()
        .map(|(_, parse)| parse.sequences().len())
        .sum()
}

#[test]
fn kernels_parse_like_the_portable_code() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let mut matches = 0;
    // Miri is slow.
    for round in 0..if cfg!(miri) { 60 } else { 3_000 } {
        let most = [30, 300, 3_000, 40_000][round % if cfg!(miri) { 3 } else { 4 }];
        let len = random.below(most) + 1;
        let data = random.data(len);
        // One that looks past the end of the data only fails under Miri, or if
        // nothing comes after the data.
        let data = data.into_boxed_slice();
        let start = random.below(len + 1);
        let low = random.below(start + 1);
        let blocks = (start, start + random.below(len + 1 - start));
        let step = [2, 2, 3, 6, 51, 100_000][random.below(6)];
        let mut fast = Fast::new(random.below(14) as u32 + 1, step);
        let offsets = Offsets([0; 3].map(|_: u32| random.any_below(len) as u32));
        matches += match round % 3 {
            0 => {
                fast.start::<5>(&data, start);
                check::<5>(&fast, offsets, &data, blocks, low)
            }
            1 => {
                fast.start::<6>(&data, start);
                check::<6>(&fast, offsets, &data, blocks, low)
            }
            _ => {
                fast.start::<7>(&data, start);
                check::<7>(&fast, offsets, &data, blocks, low)
            }
        };
    }
    assert!(matches > if cfg!(miri) { 100 } else { 50_000 }, "{matches}");
}

#[test]
fn kernels_leave_alone_what_they_cannot_parse() {
    let data = Random(3).data(1_000);
    let known = Offsets::UNKNOWN;
    for (_, kernel) in accel::supported(CANDIDATES) {
        let run = |fast: &mut Fast, bytes, start, low, offsets| {
            let mut parse = Parse::new();
            parse.start(data.len());
            parse.offsets = offsets;
            let done = kernel(fast, bytes, &data, start, low, &mut parse);
            assert!(done || parse.literals().is_empty() && parse.sequences().is_empty());
            done
        };
        let mut fast = Fast::new(8, 2);
        assert!(run(&mut fast, 6, 100, 0, known));
        assert!(!run(&mut fast, 4, 100, 0, known));
        assert!(!run(&mut fast, 6, 100, 101, known));
        assert!(!run(&mut fast, 6, 1_001, 0, known));
        assert!(run(&mut fast, 6, 100, 0, Offsets([1, 100, 7])));
        assert!(!run(&mut fast, 6, 100, 0, Offsets([1, 101, 7])));
        assert!(!run(&mut Fast::new(8, 1 << 21), 6, 100, 0, known));
        // Entries that are no positions in the history.
        fast.table.fill(u32::MAX);
        assert!(run(&mut fast, 6, 100, 0, known));
        fast.table.fill(900);
        assert!(run(&mut fast, 6, 100, 0, known));
        fast.table.pop();
        assert!(!run(&mut fast, 6, 100, 0, known));
    }
}
