//! Random meta-blocks with every part of the format. All codes are complete,
//! so any bits behind the header stand for commands.

use super::writer::{Bits, Block, Code, Map, Types};
use super::*;

/// A generator of random numbers, which starts with any but 0.
struct Random(u32);

impl Random {
    /// A number below `n`.
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 4) as usize % n
    }

    fn pick(&mut self, values: &[usize]) -> usize {
        values[self.below(values.len())]
    }

    /// The number of block types or of codes: often one, sometimes many.
    fn few(&mut self) -> usize {
        let many = 1 + self.below(30);
        self.pick(&[1, 1, 2, 3, many])
    }

    /// A code for at most `most` of the first symbols of an alphabet.
    fn code(&mut self, alphabet: usize, first: usize, most: usize) -> Code {
        // A code grows where one of its codes becomes two longer ones.
        let mut lengths = vec![0u8];
        for _ in 0..self.below(most) {
            let i = self.below(lengths.len());
            if lengths[i] < 15 {
                lengths[i] += 1;
                lengths.push(lengths[i]);
            }
        }
        let mut code = vec![0; alphabet];
        for len in lengths {
            let start = self.below(first);
            let mut symbols = (start..start + first).map(|i| i % first);
            let unused = symbols.find(|&symbol| code[symbol] == 0).unwrap();
            code[unused] = len.max(1);
        }
        Code(code)
    }

    /// A context map with `size` values and the codes for them.
    fn map(&mut self, codes: usize, size: usize) -> Option<Map> {
        if codes == 1 {
            return None;
        }
        let runs = self.below(17);
        let mut symbols = Vec::new();
        let mut left = size;
        while left > 0 {
            let run = self.below(runs + 1);
            if run > 0 && left >= 2 << run {
                let extra = self.below(1 << run);
                symbols.push((run, extra as u64));
                left -= (1 << run) + extra;
            } else {
                let code = self.below(codes);
                symbols.push((if code == 0 { 0 } else { runs + code }, 0));
                left -= 1;
            }
        }
        Some(Map {
            codes,
            runs,
            symbols,
            positions: self.below(2) == 0,
        })
    }

    /// A meta-block without a length.
    fn block(&mut self) -> Block {
        let postfix = self.below(4) as u32;
        let direct = self.below(16) << postfix;
        let mut block = Block::new(1).with_distances(postfix, direct);
        let types = [self.few(), self.few(), self.few()];
        block.types = types.map(|types| {
            let first = 1 + self.below(30) as u32;
            (types > 1).then_some(Types { types, first })
        });
        block.modes = (0..types[0]).map(|_| self.below(4) as u8).collect();
        let codes = [self.few(), types[1], self.few()];
        block.maps = [
            self.map(codes[0], 64 * types[0]),
            self.map(codes[2], 4 * types[2]),
        ];
        let most = self.pick(&[2, 20, 256]);
        block.literals = (0..codes[0]).map(|_| self.code(256, 256, most)).collect();
        // The first commands have short lengths, and the first distances are
        // short.
        block.commands = (0..codes[1]).map(|_| self.code(704, 384, 50)).collect();
        let (short, all) = (24 + direct + (8 << postfix), 16 + direct + (48 << postfix));
        block.distances = (0..codes[2]).map(|_| self.code(all, short, 24)).collect();
        block
    }
}

/// Decodes byte by byte. Returns how it ended, the bytes consumed and the
/// output, also that in front of an error.
fn decode_slowly(stream: &[u8]) -> (Result<Status, DecodeError>, usize, Vec<u8>) {
    let mut decoder = Decoder::new();
    let (mut at, mut out) = (0, Vec::new());
    loop {
        let input = &stream[at..stream.len().min(at + 1)];
        let mut byte = [0];
        match decoder.decompress(input, &mut byte) {
            Ok(progress) => {
                at += progress.consumed;
                out.extend_from_slice(&byte[..progress.produced]);
                let more = progress.status == Status::NeedsInput && at < stream.len();
                if progress.status != Status::NeedsOutput && !more {
                    return (Ok(progress.status), at, out);
                }
            }
            Err(error) => return (Err(error), at, out),
        }
    }
}

/// A decoder that gets one byte after another never enters the fast loop,
/// which decodes most of a stream that is there at once.
#[test]
fn both_loops_decode_random_blocks_alike() {
    let bytes = noise(3000);
    for seed in 1..=200 {
        let mut random = Random(seed);
        let mut block = random.block();
        block.len = 1 + random.below(3000);
        let mut bits = Bits::stream();
        bits.stored(&bytes[random.below(3000)..]);
        block.header(&mut bits);
        bits.raw(&bytes[random.below(1000)..]);
        let stream = bits.bytes;
        let (slow, consumed, expected) = decode_slowly(&stream);
        let mut out = [0; 6000];
        let fast = Decoder::new().decompress(&stream, &mut out);
        assert_eq!(out[..expected.len()], expected, "{seed}");
        match fast {
            Ok(progress) => {
                assert_eq!(Ok(progress.status), slow, "{seed}");
                assert_eq!(progress.consumed, consumed);
                assert_eq!(progress.produced, expected.len());
            }
            Err(error) => assert_eq!(Err(error), slow, "{seed}"),
        }
    }
}
