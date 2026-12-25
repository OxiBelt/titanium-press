//! Blocks (RFC 8878 section 3.1.1.2): the choice of their type.

use alloc::vec::Vec;

use super::literals::{Literals, write_raw};
use super::sequences::Sequences;
use super::{Effort, Sequence};
use crate::zstd::frame::{BLOCK_HEADER, BLOCK_MAX};

/// The types of a block.
#[derive(Clone, Copy)]
enum Kind {
    Raw = 0,
    Rle = 1,
    Compressed = 2,
}

/// Writes the blocks of a frame one after the other, each in the smallest
/// form.
#[derive(Clone, Debug)]
pub(crate) struct BlockWriter {
    literals: Literals,
    sequences: Sequences,
    /// The next block is the first one of a frame.
    first: bool,
}

impl BlockWriter {
    pub(crate) const fn new() -> Self {
        Self {
            literals: Literals::new(),
            sequences: Sequences::new(),
            first: true,
        }
    }

    /// Forgets the tables of earlier blocks: at the start of a frame, which
    /// `first` says it is, or where an encoder starts over.
    pub(crate) fn reset(&mut self, first: bool) {
        self.literals.reset();
        self.sequences.reset();
        self.first = first;
    }

    /// Appends a block with its header.
    ///
    /// `block` is its content, at most 128 KiB. `literals` and `sequences`
    /// are a parse of it: each sequence takes some of the literals and
    /// copies a match of at least 3 bytes, and the literals that are left
    /// come last. That they lead to `block` is not checked.
    ///
    /// Returns whether it is a compressed block. If not, the sequences are
    /// not in it, and do not change the decoder's repeat offsets.
    pub(crate) fn write(
        &mut self,
        out: &mut Vec<u8>,
        block: &[u8],
        literals: &[u8],
        sequences: &[Sequence],
        last: bool,
        effort: Effort,
    ) -> bool {
        debug_assert!(block.len() <= BLOCK_MAX);
        debug_assert!(is_parse(block.len(), literals.len(), sequences));
        let start = out.len();
        let first = core::mem::take(&mut self.first);
        // Versions of the reference implementation up to 1.4.3 refuse a frame
        // that starts with a repeated byte in this form.
        if !first && block.len() > 1 && block[1..] == block[..block.len() - 1] {
            header(out, Kind::Rle, block.len(), last);
            out.push(block[0]);
            return false;
        }
        out.extend_from_slice(&[0; BLOCK_HEADER]);
        let compressed = self.literals.compress(out, literals, effort);
        // Without that, only sequences can make a block smaller.
        if compressed || !sequences.is_empty() {
            if !compressed {
                write_raw(out, literals);
            }
            self.sequences.write(out, sequences, effort);
            let size = out.len() - start - BLOCK_HEADER;
            if size < block.len() {
                self.literals.commit();
                self.sequences.commit();
                let header = header_bytes(Kind::Compressed, size, last);
                out[start..start + BLOCK_HEADER].copy_from_slice(&header);
                return true;
            }
        }
        out.truncate(start);
        header(out, Kind::Raw, block.len(), last);
        out.extend_from_slice(block);
        false
    }
}

/// Whether the lengths of a parse fit those of its block.
fn is_parse(block: usize, literals: usize, sequences: &[Sequence]) -> bool {
    let copied: usize = sequences.iter().map(|s| s.match_len as usize).sum();
    let before: usize = sequences.iter().map(|s| s.literals as usize).sum();
    before <= literals && literals + copied == block
}

/// Appends the header of a block.
fn header(out: &mut Vec<u8>, kind: Kind, size: usize, last: bool) {
    out.extend_from_slice(&header_bytes(kind, size, last));
}

/// The header of a block: whether it is the last one, its type, and the
/// size of what follows, or of the content if that is one repeated byte.
fn header_bytes(kind: Kind, size: usize, last: bool) -> [u8; BLOCK_HEADER] {
    let header = u32::from(last) | (kind as u32) << 1 | (size as u32) << 3;
    let [a, b, c, _] = header.to_le_bytes();
    [a, b, c]
}

#[cfg(test)]
mod tests {
    use super::super::spec::{self, Random, next_offset};
    use super::*;

    const EFFORTS: [Effort; 4] = [Effort::Least, Effort::Fast, Effort::Normal, Effort::Best];

    /// A simple parse of `data[start..end]`: its literals and sequences.
    fn parse(
        data: &[u8],
        start: usize,
        end: usize,
        table: &mut [usize],
        offsets: &mut [u32; 3],
    ) -> (Vec<u8>, Vec<Sequence>) {
        let (mut literals, mut sequences) = (Vec::new(), Vec::new());
        let mut next = start;
        let mut at = start;
        while at + 4 <= end {
            let bytes = u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
            let entry = &mut table[(bytes.wrapping_mul(0x9e37_79b1) >> 18) as usize];
            let from = std::mem::replace(entry, at);
            let len = (from..end)
                .zip(at..end)
                .take_while(|&(a, b)| data[a] == data[b])
                .count();
            if len < 4 || from == at {
                at += 1;
                continue;
            }
            literals.extend(&data[next..at]);
            let mut sequence = Sequence {
                literals: (at - next) as u32,
                offset_value: 0,
                match_len: len as u32,
            };
            let offset = (at - from) as u32;
            sequence.offset_value = (1..=3)
                .find(|&offset_value| {
                    let sequence = Sequence {
                        offset_value,
                        ..sequence
                    };
                    next_offset(&mut offsets.clone(), sequence) == offset
                })
                .unwrap_or(offset + 3);
            assert_eq!(next_offset(offsets, sequence), offset);
            sequences.push(sequence);
            at += len;
            next = at;
        }
        literals.extend(&data[next..end]);
        (literals, sequences)
    }

    /// Writes `data` as blocks of the lengths that `len` returns.
    fn encode(
        writer: &mut BlockWriter,
        data: &[u8],
        len: impl FnMut() -> usize,
        effort: Effort,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        append(&mut out, writer, data, len, effort);
        out
    }

    /// Like [`encode`], but appends to `out`.
    fn append(
        out: &mut Vec<u8>,
        writer: &mut BlockWriter,
        data: &[u8],
        mut len: impl FnMut() -> usize,
        effort: Effort,
    ) {
        let mut table = vec![0; 1 << 14];
        let mut offsets = [1, 4, 8];
        let mut start = 0;
        loop {
            let end = data.len().min(start + len());
            let before = offsets;
            let (literals, sequences) = parse(data, start, end, &mut table, &mut offsets);
            let last = end == data.len();
            let block = &data[start..end];
            let at = out.len();
            if !writer.write(out, block, &literals, &sequences, last, effort) {
                offsets = before;
            }
            assert!(out.len() - at <= BLOCK_HEADER + block.len());
            start = end;
            if last {
                return;
            }
        }
    }

    /// Text, random bytes, records and runs in turn.
    fn mixed(random: &mut Random, n: usize) -> Vec<u8> {
        let mut data = Vec::new();
        while data.len() < n {
            let len = 1 + random.below(1 << 14) as usize;
            let words = [
                &b"block "[..],
                b"literal ",
                b"sequence ",
                b"of ",
                b"the ",
                b"a ",
                b".\n",
            ];
            match random.below(4) {
                0 => {
                    let end = data.len() + len;
                    while data.len() < end {
                        let word = random.below(7).min(random.below(7));
                        data.extend(words[word as usize]);
                    }
                }
                1 => data.extend((0..len).map(|_| random.below(256) as u8)),
                2 => {
                    let start = random.0;
                    let record = |i: u32| (start.wrapping_add(i * 3) | 1 << 30).to_le_bytes();
                    data.extend((0..len as u32 / 4).flat_map(record));
                }
                _ => data.extend((0..len).map(|_| b'0')),
            }
        }
        data.truncate(n);
        data
    }

    #[test]
    fn blocks_round_trip() {
        let mut random = Random(1);
        for effort in EFFORTS {
            for shift in [0, 3, 6, 10, 13, 17] {
                let data = mixed(&mut random, 1 << (9 + shift / 2));
                let mut writer = BlockWriter::new();
                let mut lens = Random(shift + 1);
                let len = || 1 + lens.below(1 << shift) as usize;
                let out = encode(&mut writer, &data, len, effort);
                assert!(spec::blocks(&out) == data, "{shift}");

                // The result depends on the arguments only.
                writer.reset(true);
                let mut lens = Random(shift + 1);
                let len = || 1 + lens.below(1 << shift) as usize;
                assert!(encode(&mut writer, &data, len, effort) == out);
            }
        }
    }

    #[test]
    fn full_blocks_round_trip() {
        let data = mixed(&mut Random(2), 600_000);
        let mut sizes = Vec::new();
        for effort in EFFORTS {
            let out = encode(&mut BlockWriter::new(), &data, || BLOCK_MAX, effort);
            assert!(spec::blocks(&out) == data);
            sizes.push(out.len());
        }
        assert!(sizes[0] < data.len() / 2);
        assert!(sizes[2] <= sizes[0], "{sizes:?}");
    }

    #[test]
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    fn blocks_after_4_gib_of_output() {
        let data = mixed(&mut Random(4), 300_000);
        let mut writer = BlockWriter::new();
        let expected = encode(&mut writer, &data, || BLOCK_MAX, Effort::Normal);
        writer.reset(true);
        // This memory is zero already, so only its end is really used.
        let start = (1 << 32) + 5;
        let mut out = vec![0; start + data.len()];
        out.truncate(start);
        append(&mut out, &mut writer, &data, || BLOCK_MAX, Effort::Normal);
        assert!(out[start..] == expected);
    }

    #[test]
    fn each_type_of_block() {
        let write = |block: &[u8], last| {
            let (mut writer, mut out) = (BlockWriter::new(), Vec::new());
            writer.reset(false);
            let compressed = writer.write(&mut out, block, block, &[], last, Effort::Fast);
            (compressed, out)
        };
        assert_eq!(write(b"", true), (false, vec![1, 0, 0]));
        assert_eq!(write(b"a", false), (false, vec![1 << 3, 0, 0, b'a']));
        assert_eq!(
            write(b"ab", true),
            (false, vec![2 << 3 | 1, 0, 0, b'a', b'b'])
        );
        assert_eq!(
            write(b"aa", true),
            (false, vec![2 << 3 | 1 << 1 | 1, 0, 0, b'a'])
        );
        let zeros = write(&[0; BLOCK_MAX], false);
        assert_eq!(zeros, (false, vec![1 << 1, 0, 0x10, 0]));
        // Not as the first block of a frame.
        let mut out = Vec::new();
        assert!(BlockWriter::new().write(&mut out, &[7; 99], &[7; 99], &[], true, Effort::Fast));
        assert!(out.len() < 12 && spec::blocks(&out) == [7; 99]);
        let random: Vec<u8> = {
            let mut random = Random(3);
            (0..BLOCK_MAX).map(|_| random.below(256) as u8).collect()
        };
        let (compressed, out) = write(&random, true);
        assert!(!compressed && out[..3] == [1, 0, 0x10] && out[3..] == random);
        let few: Vec<u8> = random.iter().map(|byte| byte % 5).collect();
        let (compressed, out) = write(&few, true);
        assert!(compressed && out.len() < BLOCK_MAX / 3);
        assert!(spec::blocks(&out) == few);
    }
}
