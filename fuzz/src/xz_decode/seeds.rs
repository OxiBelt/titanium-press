//! Seeds: descriptions of files, and the files that are made from them.

use super::file::file;
use super::writer::{Chunks, Literal, Match, START};
use crate::input::{Input, put_field, put_short_field};

/// Each kind of symbol, in the terms of `file::Made::symbols`.
fn symbols() -> Vec<u8> {
    let parts: [&[u8]; 10] = [
        b"\0h\0e\0l\0l\0o\0 ",
        // 11 bytes from 6 back.
        &[3 | 9 << 3, 5],
        b"\0!",
        // One more of the last byte.
        &[7],
        // From the first byte.
        &[4 | 2 << 3, 0],
        // 22 bytes from 10 back.
        &[5, 0, 9, 20],
        // Three of the last distances.
        &[6 | 2 << 3, 40],
        &[6 | 3 << 3, 0],
        &[6, 255],
        b"\0.",
    ];
    parts.concat()
}

/// Calls for each of the filters for machine code, in 16 bytes each.
fn calls() -> Vec<u8> {
    let itanium = 0x10 | (5_u128 << 37 | 0x123 << 13) << 87;
    let others: [&[u8]; 7] = [
        &[0xe8, 0x10, 0, 0, 0, 0xe9, 0xf0, 0xff, 0xff, 0xff],
        &[0x48, 0, 1, 1],
        &[0x10, 0, 0, 0xeb],
        &[0x00, 0xf0, 0x10, 0xf8],
        &[0x40, 0, 0, 0x10],
        &[0x10, 0, 0, 0x94, 0, 0, 0, 0x90],
        &[0xef, 0, 0, 1, 0x97, 0, 0, 0, 0xe7, 0x80, 0, 0],
    ];
    let mut out = itanium.to_le_bytes().to_vec();
    for code in others {
        out.extend_from_slice(code);
        out.resize(out.len().next_multiple_of(16), 0);
    }
    out
}

/// A chunk of `kind` that resets at least what `resets` says.
fn chunk(kind: u8, resets: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![kind | resets << 2, 53 + resets];
    put_field(&mut out, data);
    out
}

/// A block with these filters, which are pairs of an ID and a property.
fn block(filters: &[(u8, u8)], dictionary: u8, chunks: &[Vec<u8>]) -> Vec<u8> {
    let sizes = dictionary & 1;
    let counts = (filters.len() | chunks.len() << 2) as u8;
    let mut out = vec![sizes | counts << 1];
    for (id, property) in filters {
        out.extend_from_slice(&[id - 3, *property]);
    }
    out.push(dictionary);
    out.extend(chunks.concat());
    out
}

/// A stream with these flags besides the number of blocks.
fn stream(flags: u8, blocks: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![flags | (blocks.len() as u8) << 2];
    out.extend(blocks.concat());
    out
}

fn descriptions() -> Vec<Vec<u8>> {
    let some = symbols();
    let symbols = |resets| chunk(1, resets, &some);
    let stored = |resets| chunk(0, resets, b"some stored bytes");
    let short = block(&[], 0, &[symbols(3)]);
    // Dictionary resets inside a block, and chunks that reset less.
    let parts = block(
        &[],
        23,
        &[
            symbols(3),
            symbols(1),
            stored(0),
            symbols(0),
            stored(3),
            symbols(2),
            symbols(3),
        ],
    );
    // More than the smallest dictionary holds.
    let mut long = some.clone();
    for i in 0..40 {
        long.extend_from_slice(&[5, i, 99, 250, 4, i, 0, i]);
    }
    let long = block(&[], 0, &[chunk(1, 3, &long), chunk(1, 0, &long)]);
    let code = [calls(), calls()].concat();
    let code = [chunk(0, 3, &code), symbols(0), chunk(0, 3, &code)];
    let filtered = |id| block(&[(id, id * 20)], id, &code);
    let three = block(&[(3, 3), (10, 0), (4, 255)], 40, &code);
    // Delta without its property.
    let mut unusual = block(&[(12, 0)], 2, &[symbols(3)]);
    unusual.insert(3, 3);
    // LZMA data in the input. The two bytes after the properties are the
    // size, less one.
    let packed = Chunks::new().pack(START, &[Literal(b'x'), Literal(b'y'), Match(2, 70)]);
    let mut raw = chunk(3, 3, &packed);
    raw[1] = 53;
    raw.splice(2..2, [0, 71]);
    let raw = block(&[], 9, &[raw, symbols(3)]);
    let broken = block(&[], 0, &[chunk(1, 3, &[0, b'a', 0xff, 0, 1])]);
    // Another size in the first record of the index.
    let mut other = stream(0x80, &[short.clone(), short.clone()]);
    other.extend_from_slice(&[0, 0, 0, 160]);
    put_short_field(&mut other, &[90]);
    let filters = [3, 4, 5, 6, 7, 8].map(filtered);
    let two = [
        stream(0x22, &[short.clone(), parts.clone()]),
        stream(1, &[]),
        stream(3, &[filtered(4)]),
    ];
    [
        stream(1, &[short]),
        stream(2, &[parts, long]),
        stream(3, &filters),
        stream(0x42, &[filtered(9), filtered(10), filtered(11), three]),
        two.concat(),
        stream(0, &[raw]),
        stream(1, &[broken]),
        stream(1, &[unusual]),
        other,
    ]
    .map(|streams| [vec![0], streams].concat())
    .to_vec()
}

/// Every description, and the file that it makes.
pub(crate) fn seeds() -> Vec<Vec<u8>> {
    let sizes: [(&[u8], &[u8]); 3] = [(&[], &[]), (&[1, 7, 0], &[0, 3, 255]), (&[200], &[1])];
    let mut seeds = Vec::new();
    for (i, description) in descriptions().into_iter().enumerate() {
        for is_file in [false, true] {
            let mut seed = vec![u8::from(i == 8), [0, 0, 0, 29][i % 4]];
            match i % 3 {
                0 => seed.extend_from_slice(&[2, 0, 200]),
                _ => seed.push(3),
            }
            seed.push(i as u8 + 1);
            let (ins, outs) = sizes[i % 3];
            put_short_field(&mut seed, ins);
            put_short_field(&mut seed, outs);
            seed.push(u8::from(!is_file));
            if is_file {
                seed.extend(file(&mut Input::new(&description)).bytes);
            } else {
                seed.extend_from_slice(&description);
            }
            seeds.push(seed);
        }
    }
    seeds
}

#[cfg(test)]
mod tests {
    use super::super::file::Expected;
    use super::*;

    /// Otherwise the seeds would not lead to what they are for.
    #[test]
    fn the_descriptions_are_of_valid_files_and_others() {
        let mut kinds = String::new();
        for description in descriptions() {
            let mut input = Input::new(&description);
            let file = file(&mut input);
            assert!(input.is_empty());
            kinds.push(match file.expected {
                Expected::Data(data) if data.is_empty() => '0',
                Expected::Data(_) => 'v',
                Expected::Error => 'e',
                Expected::Unknown => 'u',
            });
        }
        assert_eq!(kinds, "vvvvvveeu");
    }
}
