//! Seeds: options, pieces and steps for each level.

use super::data::{Step, put_step};
use super::{FLUSH, LEVELS, TAKE};
use crate::input::put_short_field;

/// Some of each step, most with `len` bytes.
fn all_steps(len: usize) -> Vec<u8> {
    let mut out = vec![Step::Bytes as u8];
    put_short_field(&mut out, b"the pieces of a segment are the segment; ");
    put_step(&mut out, Step::Near, len, &[41]);
    put_step(&mut out, Step::Symbols, len, &[1, 20]);
    put_step(&mut out, Step::Changed, len, &[1, 0, 11]);
    put_step(&mut out, Step::Noise, 3 * len, &[2]);
    put_step(&mut out, Step::Far, len, &[0, 0, 1, 0]);
    put_step(&mut out, Step::Numbers, len, &[0, 3]);
    put_step(&mut out, Step::Pieces, len, &[0, 70, 8]);
    put_step(&mut out, Step::Near, len, &[0]);
    out
}

/// Matches as far back as the dictionary of a level reaches with `--cfg
/// fuzzing`, and one byte further, then so much data that the window of the
/// streaming encoder moves.
fn far_matches(dictionary: usize) -> Vec<u8> {
    let mut out = Vec::new();
    put_step(&mut out, Step::Near, 64, &[0]);
    put_step(&mut out, Step::Noise, 1280, &[3]);
    put_step(&mut out, Step::Near, dictionary - 1280, &[0]);
    // The field has the distance less one.
    for distance in [dictionary - 1, dictionary] {
        let distance = (distance as u32).to_be_bytes();
        put_step(&mut out, Step::Far, 640, &distance);
    }
    put_step(&mut out, Step::Near, 3 * dictionary, &[99]);
    out
}

/// An input with a level, given by its place in [`LEVELS`], a block size or
/// budget as the input has it, pieces and steps.
fn seed(level: usize, block: &[u8], pieces: &[u16], steps: &[u8]) -> Vec<u8> {
    let mut out = vec![level as u8, level as u8 % 4];
    out.extend_from_slice(block);
    // The number of threads, less one.
    out.push(1 + level as u8 % 3);
    let pieces: Vec<u8> = pieces.iter().flat_map(|p| p.to_be_bytes()).collect();
    put_short_field(&mut out, &pieces);
    out.extend_from_slice(steps);
    out
}

pub(crate) fn seeds() -> Vec<Vec<u8>> {
    let blocks: [&[u8]; 4] = [&[0], &[2, 0x1f, 0xff], &[3], &[2, 0x20, 0x01]];
    let pieces: [&[u16]; 4] = [
        &[],
        &[1, 0, TAKE | 8191, 8264, TAKE],
        &[FLUSH, 5000, FLUSH | 9000, FLUSH, TAKE | 300],
        &[FLUSH | 1, 16_383, FLUSH | 16_383],
    ];
    let mut seeds: Vec<_> = (0..LEVELS.len())
        .map(|i| {
            let steps = all_steps(600 + 200 * (i % 4));
            seed(i, blocks[i % 4], pieces[(i + i / 4) % 4], &steps)
        })
        .collect();
    seeds.extend([
        seed(3, &[0], &[], &far_matches(1 << 13)),
        seed(9, &[0], &[], &far_matches(1 << 12)),
        // Blocks that are shorter than a segment, down to a single byte.
        seed(3, &[2, 0, 0], &[7, FLUSH | 3], &all_steps(500)),
        seed(4, &[2, 0, 99], &[7, FLUSH | 3], &all_steps(500)),
        // A budget for a few blocks, and one for all that there can be.
        seed(3, &[1, 0x01, 0xf4], &[TAKE | 3000], &all_steps(3000)),
        seed(11, &[1, 0xff, 0xff], &[5000, FLUSH | 100], &all_steps(1200)),
        // No data.
        seed(0, &[0], &[FLUSH], &[]),
    ]);
    seeds
}
