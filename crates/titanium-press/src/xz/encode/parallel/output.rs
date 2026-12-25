//! The output of several threads, in order.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::mem;

use super::super::EncodeOptions;
use super::super::container::{Digest, Records, block_header, header_len};
use super::Spot;
use crate::xz::Check;
use crate::xz::index::padding;

/// Bytes that have to be copied to their place.
pub(super) type Copy<'a> = (&'a mut [u8], Vec<u8>);

/// What becomes of a segment.
pub(super) struct Piece<'a> {
    pub(super) spot: Spot<'a>,
    pub(super) chunks: Vec<u8>,
    /// The check of its data alone.
    pub(super) digest: Digest,
    /// The blocks if `chunks` has whole ones, with their headers.
    pub(super) records: Option<Records>,
}

/// A block whose chunks have their places. The header, and the check after
/// them, are written at the end.
struct Block {
    header: usize,
    check: usize,
    /// The sizes of the compressed data and of the input.
    packed: usize,
    size: usize,
    digest: Digest,
}

/// The output, in which every piece gets the place after the one before.
/// The threads copy the pieces, so there is no pass over the output at the
/// end.
pub(super) struct Output<'a> {
    check: Check,
    /// Whether the block headers have the sizes.
    sizes: bool,
    /// The dictionary size byte.
    dictionary: u8,
    /// The zeroed output from `len` on, and nothing if that was too short
    /// for a piece.
    rest: &'a mut [u8],
    len: usize,
    /// The number of the segment that gets the next place, and the pieces
    /// of later ones.
    next: usize,
    waiting: BTreeMap<usize, Piece<'a>>,
    /// The pieces for which `rest` was too short, with their places.
    late: Vec<(usize, Vec<u8>)>,
    blocks: Vec<Block>,
    records: Records,
    /// Research: the number, the length and the compressed size of every
    /// segment.
    pub(super) log: Vec<(usize, u32, u32)>,
}

impl<'a> Output<'a> {
    /// The output behind the first `len` bytes, with room for some of it.
    pub(super) fn new(
        options: &EncodeOptions,
        dictionary: u8,
        len: usize,
        room: &'a mut [u8],
    ) -> Self {
        Self {
            check: options.check,
            sizes: options.block_size.is_some(),
            dictionary,
            rest: room,
            len,
            next: 0,
            waiting: BTreeMap::new(),
            late: Vec::new(),
            blocks: Vec::new(),
            records: Records::default(),
            log: Vec::new(),
        }
    }

    pub(super) fn dictionary(&self) -> u8 {
        self.dictionary
    }

    /// How many segments have got their places.
    pub(super) fn settled(&self) -> usize {
        self.next
    }

    /// Leaves out `count` bytes and returns where they are.
    fn skip(&mut self, count: usize) -> usize {
        let start = self.len;
        self.len += count;
        self.rest = mem::take(&mut self.rest)
            .split_at_mut_checked(count)
            .map_or(&mut [], |(_, rest)| rest);
        start
    }

    /// Gives the next place to `bytes`.
    fn place(&mut self, bytes: Vec<u8>, copies: &mut Vec<Copy<'a>>) {
        let len = bytes.len();
        match mem::take(&mut self.rest).split_at_mut_checked(len) {
            Some((place, rest)) => {
                self.rest = rest;
                copies.push((place, bytes));
            }
            None => self.late.push((self.len, bytes)),
        }
        self.len += len;
    }

    /// Takes a piece, and adds to `copies` those whose places are known
    /// now.
    pub(super) fn settle(&mut self, piece: Piece<'a>, copies: &mut Vec<Copy<'a>>) {
        self.waiting.insert(piece.spot.number, piece);
        while let Some(piece) = self.waiting.remove(&self.next) {
            self.next += 1;
            if let Some(records) = piece.records {
                self.records.append(records);
                self.place(piece.chunks, copies);
                continue;
            }
            let Spot {
                data, start, end, ..
            } = piece.spot;
            if start == 0 {
                let header = self.skip(header_len(self.sizes.then_some(data.len() as u64)));
                self.blocks.push(Block {
                    header,
                    check: 0,
                    packed: 0,
                    size: data.len(),
                    digest: Digest::new(self.check),
                });
            }
            let len = piece.chunks.len();
            self.log.push((piece.spot.number, end - start, len as u32));
            self.place(piece.chunks, copies);
            let mut packed = 0;
            if let Some(block) = self.blocks.last_mut() {
                block.digest.append(piece.digest, (end - start).into());
                block.packed += len;
                packed = block.packed;
            }
            if end as usize == data.len() {
                // The end marker and the padding are zeros.
                self.skip(1 + padding(packed as u64 + 1));
                let check = self.skip(self.check.size());
                if let Some(block) = self.blocks.last_mut() {
                    block.packed += 1;
                    block.check = check;
                }
            }
        }
    }

    /// Ends the borrow of the room.
    pub(super) fn close(self) -> Closed {
        Closed {
            check: self.check,
            sizes: self.sizes,
            dictionary: self.dictionary,
            len: self.len,
            late: self.late,
            blocks: self.blocks,
            records: self.records,
        }
    }
}

/// What is left to write when all pieces are in their places.
pub(super) struct Closed {
    check: Check,
    sizes: bool,
    dictionary: u8,
    len: usize,
    late: Vec<(usize, Vec<u8>)>,
    blocks: Vec<Block>,
    records: Records,
}

impl Closed {
    /// Completes `out`: the late pieces, the headers and checks of the
    /// blocks, and the end of the stream. `hashes` has the digests of the
    /// blocks if they were not made from those of the pieces.
    pub(super) fn finish(mut self, hashes: &[Digest], out: &mut Vec<u8>) {
        out.resize(self.len, 0);
        let mut put = |at: usize, bytes: &[u8]| out[at..at + bytes.len()].copy_from_slice(bytes);
        for (at, chunks) in &self.late {
            put(*at, chunks);
        }
        let mut bytes = Vec::new();
        for (number, block) in self.blocks.iter().enumerate() {
            let (packed, size) = (block.packed as u64, block.size as u64);
            bytes.clear();
            let sizes = self.sizes.then_some((packed, size));
            let header = block_header(self.dictionary, sizes, &mut bytes);
            put(block.header, &bytes);
            bytes.clear();
            hashes
                .get(number)
                .unwrap_or(&block.digest)
                .write(&mut bytes);
            put(block.check, &bytes);
            self.records.add(header, packed, self.check, size);
        }
        self.records.finish(self.check, out);
        out.shrink_to_fit();
    }
}
