//! Makes data, also long data from a few bytes of input.

use crate::input::Input;

/// The steps that data is made in, as the input has them: a byte modulo 8.
/// All but the first are followed by a length ([`put_step`] writes both).
#[derive(Clone, Copy, Debug)]
pub(super) enum Step {
    /// Bytes of the input (8-bit length-prefixed).
    Bytes,
    /// A copy from a distance before (byte, plus one): with one of 0, a run.
    Near,
    /// A copy from any distance before (32 bits, modulo what there is).
    Far,
    /// A copy (distance in 16 bits) of which some bytes are changed: one
    /// after each so many (byte).
    Changed,
    /// Pieces of so many bytes (byte) that come from one to four times a
    /// distance before (16 bits), in no order.
    Pieces,
    /// Bytes without any order, from a seed (byte).
    Noise,
    /// The same, but only so many symbols (seed, then a byte modulo 64).
    Symbols,
    /// Numbers of 32 bits, each so much larger than the last (16 bits).
    Numbers,
}

const STEPS: [Step; 8] = [
    Step::Bytes,
    Step::Near,
    Step::Far,
    Step::Changed,
    Step::Pieces,
    Step::Noise,
    Step::Symbols,
    Step::Numbers,
];

/// Appends `step` with a length and its fields. A length has 12 bits and
/// says how many zero bits follow them: up to 4095 bytes any length can be
/// given, and half a megabyte at most.
pub(super) fn put_step(out: &mut Vec<u8>, step: Step, len: usize, fields: &[u8]) {
    let zeros = (0..7).find(|zeros| len >> zeros < 1 << 12).unwrap_or(7);
    let len = (zeros << 12 | len >> zeros & 0xfff) as u16;
    out.push(step as u8);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(fields);
}

/// Numbers that look random, from a seed.
struct Noise(u32);

impl Noise {
    fn next(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 8) as usize
    }
}

/// Follows the steps in the rest of `input` until it ends or there are
/// `most` bytes.
pub(super) fn data(input: &mut Input<'_>, most: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while !input.is_empty() && out.len() < most {
        let room = most - out.len();
        let step = *input.pick(&STEPS);
        if let Step::Bytes = step {
            let bytes = input.short_field();
            out.extend_from_slice(&bytes[..bytes.len().min(room)]);
            continue;
        }
        let len = usize::from(input.u16());
        let len = ((len & 0xfff) << (len >> 12 & 7)).min(room);
        add(&mut out, input, step, len);
    }
    out
}

/// Appends `len` bytes for a step other than [`Step::Bytes`].
fn add(out: &mut Vec<u8>, input: &mut Input<'_>, step: Step, len: usize) {
    let mut noise = Noise(0x9e37_79b9);
    let (mut distance, mut count) = (1, 1);
    match step {
        Step::Near => distance += usize::from(input.byte()),
        Step::Far => distance += input.u32() as usize % (out.len() + 1),
        Step::Changed | Step::Pieces => {
            distance += usize::from(input.u16());
            count += usize::from(input.byte());
        }
        Step::Bytes | Step::Noise => noise.0 ^= u32::from(input.byte()),
        Step::Symbols => {
            noise.0 ^= u32::from(input.byte());
            count += input.choose(64);
        }
        Step::Numbers => count = usize::from(input.u16()),
    }
    let mut times = 1;
    for i in 0..len {
        // There are zeros before the data.
        let older = |distance| out.len().checked_sub(distance).map_or(0, |at| out[at]);
        let byte = match step {
            Step::Near | Step::Far => older(distance),
            Step::Changed => older(distance).wrapping_add(u8::from(i % count == count - 1)),
            Step::Pieces => {
                if i % count == 0 {
                    times = 1 + noise.next() % 4;
                }
                older(times * distance)
            }
            Step::Bytes | Step::Noise => noise.next() as u8,
            Step::Symbols => b'0' + (noise.next() % count) as u8,
            Step::Numbers => ((i / 4 * count) as u32).to_le_bytes()[i % 4],
        };
        out.push(byte);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_few_bytes_make_long_data() {
        let mut steps = vec![Step::Bytes as u8, 3];
        steps.extend_from_slice(b"abc");
        put_step(&mut steps, Step::Near, 4, &[2]);
        put_step(&mut steps, Step::Far, 2, &[0, 0, 0, 6]);
        put_step(&mut steps, Step::Changed, 4, &[0, 8, 1]);
        put_step(&mut steps, Step::Numbers, 8, &[1, 2]);
        put_step(&mut steps, Step::Near, 300_032, &[0]);
        let data_of = |most| data(&mut Input::new(&steps), most);
        let made = data_of(1 << 20);
        assert_eq!(&made[..13], b"abcabcaabaccb");
        assert_eq!(made[13..21], [0, 0, 0, 0, 2, 1, 0, 0]);
        assert_eq!(made[21..], vec![0; 300_032]);
        assert_eq!(data_of(1000), made[..1000]);
        assert!(data_of(0).is_empty());
    }
}
