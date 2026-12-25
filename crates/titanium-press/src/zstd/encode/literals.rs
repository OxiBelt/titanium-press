//! The literals section of a block (RFC 8878 section 3.1.1.3.1).

use alloc::vec::Vec;
use core::array;

use super::Effort;
use super::bits::Sink;
use super::huffman::{BITS_MAX, Code, Counts, Lens, TREE_MAX, Tree};

/// With fewer literals a code cannot pay: the shortest section with one has
/// 4 bytes.
const CODED_MIN: usize = 4;
/// From this many literals on there are four streams, which are faster to
/// decode but take 9 bytes more.
const FOUR_STREAMS: usize = 256;
/// The most literals that the format allows in one stream.
const ONE_STREAM_MAX: usize = 1023;
/// The bytes of the lengths of the first three streams.
const JUMP_TABLE: usize = 6;

/// The types of a section.
#[derive(Clone, Copy)]
enum Kind {
    Raw = 0,
    Equal = 1,
    /// With a new code.
    Coded = 2,
    /// With the code of an earlier block.
    Treeless = 3,
}

/// The writer of literals sections, with the code of an earlier block.
#[derive(Clone, Debug)]
pub(super) struct Literals {
    /// The code of an earlier block, and room for that of the next one.
    codes: [Code; 2],
    /// Which one is that of the earlier block.
    previous: usize,
    /// Whether there is an earlier block.
    valid: bool,
    /// Whether the section written last has a new code.
    renewed: bool,
}

impl Literals {
    pub(super) const fn new() -> Self {
        Self {
            codes: [Code::EMPTY; 2],
            previous: 0,
            valid: false,
            renewed: false,
        }
    }

    /// Forgets the code of earlier blocks.
    pub(super) fn reset(&mut self) {
        self.valid = false;
    }

    /// Keeps the code of the section written last for the next block.
    pub(super) fn commit(&mut self) {
        if self.renewed {
            self.previous = 1 - self.previous;
            self.valid = true;
            self.renewed = false;
        }
    }

    /// Appends the section of `literals` if it can be smaller than that of
    /// raw ones. [`Literals::commit`] has to follow if the block is
    /// written with it.
    pub(super) fn compress(&mut self, out: &mut Vec<u8>, literals: &[u8], effort: Effort) -> bool {
        self.renewed = false;
        let n = literals.len();
        if n > 1 && literals[1..] == literals[..n - 1] {
            uncoded_header(out, Kind::Equal, n);
            out.push(literals[0]);
            return true;
        }
        if n < CODED_MIN
            || effort == Effort::Least
            || (effort < Effort::Best && looks_random(literals))
        {
            return false;
        }
        let one = n < FOUR_STREAMS || (effort == Effort::Best && n <= ONE_STREAM_MAX);
        let (streams, table) = if one { (1, 0) } else { (4, JUMP_TABLE) };
        let mut parts = literals.chunks(n.div_ceil(streams));
        let parts: [&[u8]; 4] = array::from_fn(|_| parts.next().unwrap_or_default());
        let counts = count(parts);
        let mut sum = counts[0];
        for part in &counts[1..streams] {
            for (sum, count) in sum.iter_mut().zip(part) {
                *sum += count;
            }
        }

        // The sizes are exact, up to the closing bit of each stream.
        let size = |lens: &Lens| -> usize {
            let sizes = counts[..streams].iter().map(|n| stream_size(lens, n));
            table + sizes.sum::<usize>()
        };
        let format = Format::new(one, n);
        let raw = n + uncoded_header_len(n);
        let mut least = raw - format.header;
        let mut kind = Kind::Raw;
        let previous = self.codes[self.previous].lens();
        if self.valid && previous.has(&sum) {
            let size = size(previous);
            if size < least {
                (kind, least) = (Kind::Treeless, size);
            }
        }
        let tree = Tree::new(&sum);
        let mut description = ([0; TREE_MAX], 0);
        // Most of the work is for nothing if no code can be better.
        if table + (tree.bits() as usize).div_ceil(8) < least {
            let mut best = None;
            let (low, high) = limits(n, tree.least_limit(), effort);
            for lens in tree.lens(low, high) {
                let mut text = [0; TREE_MAX];
                let Some(len) = lens.describe(&mut text) else {
                    continue;
                };
                let size = len + size(&lens);
                if size < least {
                    (kind, least) = (Kind::Coded, size);
                    description = (text, len);
                    best = Some(lens);
                }
            }
            if let Some(lens) = best {
                self.codes[1 - self.previous].build(lens);
                self.renewed = true;
            }
        }
        let code = match kind {
            Kind::Coded => &self.codes[1 - self.previous],
            Kind::Treeless => &self.codes[self.previous],
            _ => return false,
        };

        format.write(out, kind, n, least);
        let start = out.len();
        let (text, len) = &description;
        out.extend_from_slice(&text[..*len]);
        out.resize(start + least + Sink::MARGIN, 0);
        let section = &mut out[start..];
        let at = len + table;
        let end = if one {
            code.encode(literals, section, at)
        } else {
            let [a, b, c, d] = parts;
            let sizes: [usize; 3] = array::from_fn(|i| stream_size(code.lens(), &counts[i]));
            for (i, size) in sizes.iter().enumerate() {
                let bytes = (*size as u16).to_le_bytes();
                section[len + 2 * i..][..2].copy_from_slice(&bytes);
            }
            let third = code.encode_two([a, b], section, at, at + sizes[0]);
            code.encode_two([c, d], section, third, third + sizes[2])
        };
        debug_assert_eq!(end, least);
        out.truncate(start + end);
        true
    }
}

/// Appends the section of raw literals.
pub(super) fn write_raw(out: &mut Vec<u8>, literals: &[u8]) {
    uncoded_header(out, Kind::Raw, literals.len());
    out.extend_from_slice(literals);
}

/// The bytes of a stream of the literals counted in `counts`.
fn stream_size(lens: &Lens, counts: &Counts) -> usize {
    lens.bits(counts) as usize / 8 + 1
}

/// How often each literal occurs in each part. The parts have the same
/// length, but later ones may be shorter.
fn count(parts: [&[u8]; 4]) -> [Counts; 4] {
    let mut counts = [[0; 256]; 4];
    let [a, b, c, d] = parts;
    let [in_a, in_b, in_c, in_d] = &mut counts;
    for (((&a, &b), &c), &d) in a.iter().zip(b).zip(c).zip(d) {
        in_a[usize::from(a)] += 1;
        in_b[usize::from(b)] += 1;
        in_c[usize::from(c)] += 1;
        in_d[usize::from(d)] += 1;
    }
    for (counts, part) in counts.iter_mut().zip(parts) {
        for &literal in &part[d.len()..] {
            counts[usize::from(literal)] += 1;
        }
    }
    counts
}

/// Whether a sample of many literals looks like random ones.
fn looks_random(literals: &[u8]) -> bool {
    const PIECE: usize = 128;
    const PIECES: usize = 32;
    const SAMPLE: u64 = (PIECE * PIECES) as u64;
    if (literals.len() as u64) < 4 * SAMPLE {
        return false;
    }
    let mut counts = [0u64; 256];
    for piece in literals.chunks(literals.len() / PIECES).take(PIECES) {
        for &literal in piece.iter().take(PIECE) {
            counts[usize::from(literal)] += 1;
        }
    }
    // Of the pairs of random literals 1 in 256 is one of equal ones. A
    // share that is higher by a factor `f` leaves an entropy of at least
    // `8 - log2(f)` bits. So with 2% more a code saves 0.4% at the most.
    // For random literals the standard deviation is 0.6%.
    let equal: u64 = counts.iter().map(|&n| n * n).sum::<u64>() - SAMPLE;
    equal * 256 * 100 <= SAMPLE * SAMPLE * 102
}

/// The limits of the code length worth a try for `n` literals, from the
/// first to the second. `least` has just enough codes.
///
/// Shorter codes have a shorter description, which matters more with fewer
/// literals.
fn limits(n: usize, least: u32, effort: Effort) -> (u32, u32) {
    let usual = (n - 1).ilog2().saturating_sub(1).max(least + 1);
    let usual = usual.min(BITS_MAX);
    match effort {
        Effort::Least | Effort::Fast => (usual, usual),
        Effort::Normal => (usual - 1, usual),
        Effort::Best => (least, BITS_MAX),
    }
}

/// The size format of a section with codes: two bits, and the number of
/// bits of each of the two sizes.
struct Format {
    code: u64,
    bits: u32,
    /// The bytes of the header.
    header: usize,
}

impl Format {
    /// The shortest format for `n` literals and fewer bytes in one stream
    /// or four.
    const fn new(one: bool, n: usize) -> Self {
        let (code, bits, header) = match n {
            0..0x400 => (!one as u64, 10, 3),
            0x400..0x4000 => (2, 14, 4),
            _ => (3, 18, 5),
        };
        Self { code, bits, header }
    }

    /// Appends the header of a section of `n` literals and `size` bytes.
    fn write(&self, out: &mut Vec<u8>, kind: Kind, n: usize, size: usize) {
        let sizes = n as u64 | (size as u64) << self.bits;
        let header = kind as u64 | self.code << 2 | sizes << 4;
        out.extend_from_slice(&header.to_le_bytes()[..self.header]);
    }
}

/// The bytes of the header of a section of `n` raw or equal literals.
const fn uncoded_header_len(n: usize) -> usize {
    match n {
        0..32 => 1,
        32..4096 => 2,
        _ => 3,
    }
}

/// Appends the header of a section of `n` raw or equal literals.
fn uncoded_header(out: &mut Vec<u8>, kind: Kind, n: usize) {
    let len = uncoded_header_len(n);
    let kind = kind as u32;
    let n = n as u32;
    let header = match len {
        1 => kind | n << 3,
        2 => kind | 1 << 2 | n << 4,
        _ => kind | 3 << 2 | n << 4,
    };
    out.extend_from_slice(&header.to_le_bytes()[..len]);
}

#[cfg(test)]
mod tests {
    use super::super::spec::{Decoder, Random};
    use super::*;

    const EFFORTS: [Effort; 3] = [Effort::Fast, Effort::Normal, Effort::Best];
    /// Numbers of literals around every limit of the format and the writer.
    const SIZES: [usize; 30] = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 31, 32, 33, 63, 64, 255, 256, 257, 258, 259, 1023, 1024,
        1025, 4095, 4096, 16383, 16384, 16385, 131_071, 131_072,
    ];

    /// Literals of up to `used` kinds, the lower ones more often.
    fn skewed(random: &mut Random, n: usize, used: u32) -> Vec<u8> {
        let mut literal = || {
            let most = random.below(used) + 1;
            random.below(most) as u8
        };
        (0..n).map(|_| literal()).collect()
    }

    /// Writes a section and reads it back. Returns its type.
    fn check(
        writer: &mut Literals,
        decoder: &mut Decoder,
        literals: &[u8],
        effort: Effort,
    ) -> Kind {
        let mut raw = Vec::new();
        write_raw(&mut raw, literals);
        assert_eq!(
            raw.len(),
            literals.len() + uncoded_header_len(literals.len())
        );
        assert_eq!(
            Decoder::default().literals(&raw),
            (literals.to_vec(), raw.len())
        );

        let mut out = vec![0xaa; 5];
        if !writer.compress(&mut out, literals, effort) {
            assert_eq!(out, [0xaa; 5]);
            return Kind::Raw;
        }
        writer.commit();
        assert_eq!(out[..5], [0xaa; 5]);
        let out = &out[5..];
        assert!(out.len() < raw.len());
        assert_eq!(decoder.literals(out), (literals.to_vec(), out.len()));
        [Kind::Raw, Kind::Equal, Kind::Coded, Kind::Treeless][usize::from(out[0] & 3)]
    }

    #[test]
    fn sections_of_all_sizes() {
        let mut random = Random(1);
        for effort in EFFORTS {
            for n in SIZES {
                for used in [2, 3, 20, 128, 129, 256] {
                    let literals = skewed(&mut random, n, used);
                    let mut writer = Literals::new();
                    let mut decoder = Decoder::default();
                    let kind = check(&mut writer, &mut decoder, &literals, effort);
                    assert!(n < 1023 || matches!(kind, Kind::Coded), "{n} {used}");
                    // The same code fits again, without its description.
                    if matches!(kind, Kind::Coded) {
                        let kind = check(&mut writer, &mut decoder, &literals, effort);
                        assert!(matches!(kind, Kind::Treeless), "{n} {used}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_least_effort_has_no_code() {
        let mut random = Random(4);
        for n in SIZES {
            let literals = skewed(&mut random, n, 3);
            let equal = n > 1 && literals[1..] == literals[..n - 1];
            let mut out = Vec::new();
            let mut writer = Literals::new();
            assert_eq!(writer.compress(&mut out, &literals, Effort::Least), equal);
            assert_eq!(out.is_empty(), !equal);
        }
    }

    #[test]
    fn equal_literals() {
        for effort in EFFORTS.into_iter().chain([Effort::Least]) {
            for n in SIZES {
                let literals = vec![b'a'; n];
                let mut writer = Literals::new();
                let kind = check(&mut writer, &mut Decoder::default(), &literals, effort);
                assert_eq!(matches!(kind, Kind::Equal), n > 1, "{n}");
                assert!(!writer.valid);
            }
        }
    }

    #[test]
    fn a_code_is_kept_until_the_next_one() {
        let mut random = Random(2);
        let mut writer = Literals::new();
        let mut decoder = Decoder::default();
        let mut check = |writer: &mut Literals, literals: &[u8]| {
            check(writer, &mut decoder, literals, Effort::Normal) as u32
        };
        let first = skewed(&mut random, 5000, 40);
        let mut second = skewed(&mut random, 5000, 40);
        second
            .iter_mut()
            .for_each(|literal| *literal = 39 - *literal);
        assert_eq!(check(&mut writer, &first), 2);
        // Neither raw nor equal ones replace it, nor a section that was not
        // used.
        assert_eq!(check(&mut writer, b"abc"), 0);
        assert_eq!(check(&mut writer, &[7; 100]), 1);
        assert!(writer.compress(&mut Vec::new(), &second, Effort::Normal));
        assert_eq!(check(&mut writer, &first), 3);
        assert_eq!(check(&mut writer, &second), 2);
        assert_eq!(check(&mut writer, &second[..300]), 3);
        // It pays even for a few literals.
        let treeless = (4..40).filter(|&n| check(&mut writer, &second[..n]) == 3);
        assert!(treeless.count() > 30);
        // A literal that has no code needs a new one.
        second.push(200);
        assert_eq!(check(&mut writer, &second), 2);
        writer.reset();
        assert_eq!(check(&mut writer, &second), 2);
    }

    #[test]
    fn random_literals_are_left_alone() {
        let mut random = Random(3);
        for n in [8, 100, 4096, 16_383, 16_384, 100_000, 131_072] {
            let mut literals: Vec<u8> = (0..n).map(|_| random.below(256) as u8).collect();
            for effort in EFFORTS {
                assert!(
                    !Literals::new().compress(&mut Vec::new(), &literals, effort),
                    "{n}"
                );
            }
            assert_eq!(looks_random(&literals), n >= 16_384);
            literals
                .iter_mut()
                .for_each(|literal| *literal = literal.saturating_sub(8));
            assert!(!looks_random(&literals));
        }
    }
}
