//! Helpers of the decoder tests: a bit writer that builds DEFLATE streams
//! by hand, the test text, and streaming drivers with chosen splits.

#![allow(dead_code)]

pub(crate) mod xz;

use titanium_press::checksum::{Adler32, Crc32};
use titanium_press::deflate::{DecodeError, Inflater, Progress, Status};
use titanium_press::{gzip, zlib};

/// Writes bits least significant first, as DEFLATE packs them.
#[derive(Default)]
pub(crate) struct Bits {
    pub(crate) bytes: Vec<u8>,
    acc: u64,
    n: u32,
}

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u32; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u32; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

impl Bits {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Writes the low `n` bits of `v`.
    pub(crate) fn put(&mut self, v: u32, n: u32) -> &mut Self {
        self.acc |= u64::from(v) << self.n;
        self.n += n;
        while self.n >= 8 {
            self.bytes.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
        self
    }

    /// Writes a Huffman code of `len` bits, most significant bit first.
    pub(crate) fn code(&mut self, code: u32, len: u32) -> &mut Self {
        self.put(code.reverse_bits() >> (32 - len), len)
    }

    /// Pads to a byte boundary with zero bits.
    pub(crate) fn align(&mut self) -> &mut Self {
        if self.n > 0 {
            let pad = 8 - self.n;
            self.put(0, pad);
        }
        self
    }

    pub(crate) fn finish(&mut self) -> Vec<u8> {
        self.align();
        std::mem::take(&mut self.bytes)
    }

    /// A block header.
    pub(crate) fn header(&mut self, last: bool, kind: u32) -> &mut Self {
        self.put(u32::from(last), 1).put(kind, 2)
    }

    /// A whole stored block.
    pub(crate) fn stored(&mut self, last: bool, data: &[u8]) -> &mut Self {
        self.header(last, 0).align();
        let len = data.len() as u32;
        self.put(len, 16).put(!len & 0xffff, 16);
        for &b in data {
            self.put(u32::from(b), 8);
        }
        self
    }

    /// A symbol of the fixed literal/length code.
    pub(crate) fn fixed_symbol(&mut self, sym: u32) -> &mut Self {
        match sym {
            0..=143 => self.code(0x30 + sym, 8),
            144..=255 => self.code(0x190 + sym - 144, 9),
            256..=279 => self.code(sym - 256, 7),
            _ => self.code(0xc0 + sym - 280, 8),
        }
    }

    pub(crate) fn literal(&mut self, b: u8) -> &mut Self {
        self.fixed_symbol(u32::from(b))
    }

    pub(crate) fn end_of_block(&mut self) -> &mut Self {
        self.fixed_symbol(256)
    }

    /// A match in the fixed code.
    pub(crate) fn fixed_match(&mut self, len: u32, dist: u32) -> &mut Self {
        let li = (0..29)
            .rev()
            .find(|&i| u32::from(LENGTH_BASE[i]) <= len)
            .unwrap();
        let li = if len == 258 { 28 } else { li.min(27) };
        self.fixed_symbol(257 + li as u32);
        self.put(len - u32::from(LENGTH_BASE[li]), LENGTH_EXTRA[li]);
        let di = (0..30)
            .rev()
            .find(|&i| u32::from(DIST_BASE[i]) <= dist)
            .unwrap();
        self.code(di as u32, 5);
        self.put(dist - u32::from(DIST_BASE[di]), DIST_EXTRA[di])
    }
}

/// The test text of the vectors in `tests/data/`: words of a random
/// vocabulary, from a 64-bit linear congruential generator. Python's zlib
/// module compressed it to the vectors (see `tests/data/README.md`).
pub(crate) fn text(n: usize, seed: u64) -> Vec<u8> {
    let mut s = seed;
    let mut next = move || {
        s = s
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        s >> 33
    };
    let vocab: Vec<Vec<u8>> = (0..64)
        .map(|_| {
            let l = 1 + next() % 9;
            (0..l).map(|_| b'a' + (next() % 26) as u8).collect()
        })
        .collect();
    let mut out = Vec::new();
    while out.len() < n {
        let a = next() % 64;
        let b = next() % 64;
        out.extend_from_slice(&vocab[a.min(b) as usize]);
        out.push(if next() % 16 == 0 { b'\n' } else { b' ' });
    }
    out.truncate(n);
    out
}

/// A streaming decoder of any of the formats.
pub(crate) trait Stream {
    fn step(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError>;
}

impl Stream for Inflater {
    fn step(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        self.decompress(input, output)
    }
}

impl Stream for zlib::Decoder {
    fn step(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        self.decompress(input, output)
    }
}

impl Stream for gzip::Decoder {
    fn step(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        self.decompress(input, output)
    }
}

impl Stream for titanium_press::xz::Decoder {
    fn step(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        self.decompress(input, output)
    }
}

/// The hello stream: "hello hello hello" in one fixed block.
pub(crate) const HELLO: [u8; 10] = [0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0xc8, 0x40, 0x90, 0x00];

/// A zlib stream around a raw DEFLATE stream of `data`, with the header
/// bytes `cmf` and the FLG with the FCHECK that makes it valid.
pub(crate) fn zlib_wrap(
    cmf: u8,
    level: u8,
    dict: Option<&[u8]>,
    raw: &[u8],
    data: &[u8],
) -> Vec<u8> {
    let mut flg = level << 6 | u8::from(dict.is_some()) << 5;
    flg |= (31 - ((u16::from(cmf) << 8 | u16::from(flg)) % 31) as u8) % 31;
    let mut out = vec![cmf, flg];
    if let Some(d) = dict {
        out.extend_from_slice(&Adler32::checksum(d).to_be_bytes());
    }
    out.extend_from_slice(raw);
    out.extend_from_slice(&Adler32::checksum(data).to_be_bytes());
    out
}

/// A gzip header with the given flags and fields; with FHCRC when `hcrc`.
pub(crate) fn gzip_header(
    mtime: u32,
    extra: Option<&[u8]>,
    name: Option<&[u8]>,
    comment: Option<&[u8]>,
    hcrc: bool,
) -> Vec<u8> {
    let flags = u8::from(hcrc) << 1
        | u8::from(extra.is_some()) << 2
        | u8::from(name.is_some()) << 3
        | u8::from(comment.is_some()) << 4;
    let mut h = vec![0x1f, 0x8b, 8, flags];
    h.extend_from_slice(&mtime.to_le_bytes());
    h.extend_from_slice(&[0, 3]);
    if let Some(e) = extra {
        h.extend_from_slice(&(e.len() as u16).to_le_bytes());
        h.extend_from_slice(e);
    }
    for field in [name, comment].into_iter().flatten() {
        h.extend_from_slice(field);
        h.push(0);
    }
    if hcrc {
        let crc = Crc32::checksum(&h) as u16;
        h.extend_from_slice(&crc.to_le_bytes());
    }
    h
}

/// A gzip member: `header`, the raw stream and the trailer of `data`.
pub(crate) fn gzip_member(header: &[u8], raw: &[u8], data: &[u8]) -> Vec<u8> {
    let mut m = header.to_vec();
    m.extend_from_slice(raw);
    m.extend_from_slice(&Crc32::checksum(data).to_le_bytes());
    m.extend_from_slice(&(data.len() as u32).to_le_bytes());
    m
}

/// Decodes `input` cut into pieces of the sizes `cuts` cycles through,
/// with output slices of the sizes `outs` cycles through. Checks the
/// streaming contract and reports truncation and trailing bytes like the
/// one-shot decoders.
pub(crate) fn drive<S: Stream>(
    d: &mut S,
    input: &[u8],
    cuts: &[usize],
    outs: &[usize],
) -> Result<Vec<u8>, DecodeError> {
    let mut out = Vec::new();
    let mut buf = vec![0u8; outs.iter().copied().max().unwrap_or(1)];
    let (mut pos, mut k) = (0, 0);
    let mut end = 0;
    loop {
        if pos == end && end < input.len() {
            end = (end + cuts[k % cuts.len()]).min(input.len());
        }
        let m = outs[k % outs.len()];
        k += 1;
        let p = d.step(&input[pos..end], &mut buf[..m])?;
        assert!(p.consumed <= end - pos && p.produced <= m);
        out.extend_from_slice(&buf[..p.produced]);
        pos += p.consumed;
        match p.status {
            Status::Done => {
                if pos < end {
                    return Err(DecodeError::TrailingData);
                }
                if end == input.len() {
                    return Ok(out);
                }
            }
            Status::NeedsInput => {
                assert_eq!(pos, end, "NeedsInput leaves input");
                if end == input.len() {
                    return Err(DecodeError::Truncated);
                }
            }
            Status::NeedsOutput => assert_eq!(p.produced, m, "NeedsOutput with room"),
            _ => unreachable!(),
        }
        assert!(k < 100_000_000, "no progress");
    }
}
