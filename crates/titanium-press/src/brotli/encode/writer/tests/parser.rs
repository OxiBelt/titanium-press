//! A simple greedy parse, to test the writer with.

use super::super::super::command::{Command, SHORT_CODES};

/// Divides `data[start..]` into commands with copies from anywhere before.
/// The last command may lack a copy.
pub(crate) fn parse(data: &[u8], start: usize) -> Vec<Command> {
    const HASH_BITS: u32 = 14;
    let key = |at: usize| {
        let word = u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
        (word.wrapping_mul(0x9e37_79b1) >> (32 - HASH_BITS)) as usize
    };
    let mut table = vec![usize::MAX; 1 << HASH_BITS];
    for at in 0..start.min(data.len().saturating_sub(3)) {
        table[key(at)] = at;
    }
    let mut commands = Vec::new();
    // The last distances of this part, the latest first.
    let mut ring: Vec<usize> = Vec::new();
    let (mut at, mut literals) = (start, start);
    while at + 4 <= data.len() {
        let slot = &mut table[key(at)];
        let candidate = std::mem::replace(slot, at);
        let far = (candidate != usize::MAX).then(|| at - candidate);
        let near = ring.first().copied();
        let len = |distance: usize| {
            let copy = data[at - distance..].iter().zip(&data[at..]);
            copy.take_while(|(a, b)| a == b).count()
        };
        let found = near.into_iter().chain(far).map(|d| (len(d), d));
        let (len, distance) = found.max_by_key(|&(len, _)| len).unwrap_or((0, 0));
        if len < 4 {
            at += 1;
            continue;
        }
        commands.push(Command {
            insert: (at - literals) as u32,
            copy: len as u32,
            output: len as u32,
            distance: distance_code(distance, &ring),
        });
        if ring.first() != Some(&distance) {
            ring.insert(0, distance);
            ring.truncate(4);
        }
        at += len;
        literals = at;
    }
    if literals < data.len() {
        commands.push(Command {
            insert: (data.len() - literals) as u32,
            ..Command::default()
        });
    }
    commands
}

/// The code of a distance, a short one if the last distances have it.
fn distance_code(distance: usize, ring: &[usize]) -> u32 {
    if let Some(code) = ring.iter().position(|&d| d == distance) {
        return code as u32;
    }
    for (base, &last) in [4, 10].iter().zip(ring) {
        let change = distance as isize - last as isize;
        if let Some(code) = [-1, 1, -2, 2, -3, 3].iter().position(|&c| c == change) {
            return base + code as u32;
        }
    }
    distance as u32 + SHORT_CODES - 1
}
