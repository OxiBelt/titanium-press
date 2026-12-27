//! Decodes groups of blocks in two steps.
//!
//! The first one ([`Worker::decode`]) decodes the literals and the
//! sequences. That tells how many bytes a group decodes to, and what it does
//! to the repeat offsets, whatever they are. The second one ([`copy`]) needs
//! to know the place of the group in the output and the repeat offsets
//! there. It copies the literals and the matches: to the output if all bytes
//! before the group are there, else to [`Draft`]s.

use alloc::vec::Vec;
use core::mem;

use super::target::{Direct, Draft, LONGEST, Missing, PIECE, Target};
use super::walk::{Blocks, Sources};
use crate::zstd::decode::execute::{History, SLACK};
use crate::zstd::decode::literals::{Code, Header as LiteralsHeader, Kind};
use crate::zstd::decode::sequences::{
    Header as SequencesHeader, Mode, Sequence, Tables, UNKNOWN_OFFSETS, known_offset, most,
};
use crate::zstd::frame::BlockKind;

/// Blocks in a row whose literals and sequences are decoded.
pub(super) struct Group<'i> {
    blocks: Vec<Part<'i>>,
    /// The number of bytes that it decodes to.
    pub(super) size: usize,
    /// The repeat offsets after it, which may be unknown.
    pub(super) offsets: [u32; 3],
    /// The number of literals.
    literals: usize,
    memory: Memory,
}

/// The memory of a group.
#[derive(Default)]
pub(super) struct Memory {
    sequences: Vec<Sequence>,
    /// The literals, and at least [`SLACK`] after them.
    literals: Vec<u8>,
}

/// A block of a group.
enum Part<'i> {
    Raw(&'i [u8]),
    Rle(u8, usize),
    /// The number of its sequences, and of its literals.
    Compressed(usize, usize),
}

/// A place in the output of a frame.
#[derive(Clone, Copy, Debug)]
pub(in crate::zstd::decode) struct Place {
    /// The number of bytes before it.
    pub(in crate::zstd::decode) start: usize,
    /// The repeat offsets there.
    pub(in crate::zstd::decode) offsets: [u32; 3],
}

impl Place {
    /// The place after a group that starts here.
    pub(super) fn after(self, group: &Group<'_>) -> Self {
        Self {
            start: self.start + group.size,
            offsets: group
                .offsets
                .map(|offset| known_offset(offset, self.offsets)),
        }
    }
}

/// What a thread needs to decode groups.
pub(super) struct Worker {
    tables: Tables,
    code: Code,
    /// The tables of blocks before the group that are read.
    have: [bool; 3],
    /// Memory to sort the missing bytes of a draft.
    pub(super) missing: Vec<Missing>,
}

impl Worker {
    pub(super) const fn new() -> Self {
        Self {
            tables: Tables::new(),
            code: Code::new(),
            have: [false; 3],
            missing: Vec::new(),
        }
    }

    /// Decodes the literals and the sequences of `blocks`. They are one
    /// group, or some if they decode to more than `size` bytes. Calls
    /// `pause` before each block. Returns `None` if a block is malformed.
    pub(super) fn decode<'i>(
        &mut self,
        blocks: &Blocks<'i>,
        size: usize,
        memory: Memory,
        mut pause: impl FnMut(),
    ) -> Option<Vec<Group<'i>>> {
        self.tables.clear();
        self.code.known = false;
        self.have = [false; 3];
        let mut groups = Vec::new();
        let mut group = Group::new(memory);
        for &(block, content) in &blocks.blocks {
            pause();
            if group.size >= size {
                groups.push(group);
                group = Group::new(Memory::default());
            }
            match block.kind {
                BlockKind::Raw => group.add(Part::Raw(content), block.size),
                BlockKind::Rle => group.add(Part::Rle(*content.first()?, block.size), block.size),
                BlockKind::Compressed => {
                    let start = &blocks.start;
                    self.block(content, start.block_max, &start.sources, &mut group)?;
                }
            }
        }
        groups.push(group);
        Some(groups)
    }

    /// Decodes a compressed block, and adds it to `group`.
    fn block(
        &mut self,
        block: &[u8],
        block_max: usize,
        sources: &Sources<'_>,
        group: &mut Group<'_>,
    ) -> Option<()> {
        let header = LiteralsHeader::read(block).ok()?;
        let (payload, section) = header.split(block).ok()?;
        if header.size > block_max {
            return None;
        }
        if header.kind == Kind::Treeless && !self.code.known {
            sources.code(&mut self.code).ok()?;
        }
        let (count, mut size) = (header.size, header.size);
        let literals = group.literals(count);
        self.code.decode_to(&header, payload, literals).ok()?;

        let header = SequencesHeader::read(section).ok()?;
        if header.count > 0 {
            if header.count > most(block_max) {
                return None;
            }
            for (kind, mode) in header.modes.iter().enumerate() {
                if *mode == Mode::Repeat && !self.have[kind] {
                    sources.table(kind, &mut self.tables).ok()?;
                }
                self.have[kind] = true;
            }
            let stream = &section[header.len..];
            let stream = &stream[self.tables.read(header.modes, stream).ok()?..];
            let sequences = &mut group.memory.sequences;
            let (literals, matches) = (self.tables)
                .decode_unknown(stream, header.count, &mut group.offsets, sequences)
                .ok()?;
            if literals > size as u64 || matches > block_max as u64 {
                return None;
            }
            size += matches as usize;
        }
        if size > block_max {
            return None;
        }
        group.add(Part::Compressed(header.count, count), size);
        Some(())
    }
}

impl<'i> Group<'i> {
    /// A group without blocks.
    fn new(mut memory: Memory) -> Self {
        memory.sequences.clear();
        Self {
            blocks: Vec::new(),
            size: 0,
            offsets: UNKNOWN_OFFSETS,
            literals: 0,
            memory,
        }
    }

    /// Adds a block that decodes to `size` bytes.
    fn add(&mut self, block: Part<'i>, size: usize) {
        self.blocks.push(block);
        self.size += size;
    }

    /// Adds `count` literals, which are to be written.
    fn literals(&mut self, count: usize) -> &mut [u8] {
        let start = self.literals;
        self.literals += count;
        let literals = &mut self.memory.literals;
        if literals.len() < self.literals + SLACK {
            literals.resize((self.literals + SLACK).max(2 * start), 0);
        }
        &mut literals[start..start + count]
    }

    /// The memory, for another group.
    pub(super) fn into_memory(self) -> Memory {
        self.memory
    }
}

/// The pieces of the output that are final, from the start of the frame on.
#[derive(Default)]
pub(super) struct Before<'o> {
    pub(super) pieces: Vec<&'o [u8; PIECE]>,
}

impl<'o> Before<'o> {
    /// Adds the pieces that are new in `pieces`.
    pub(super) fn update(&mut self, pieces: &[&'o [u8; PIECE]]) {
        self.pieces.extend_from_slice(&pieces[self.pieces.len()..]);
    }
}

/// Copies `group` to `out`, a part of the output from `origin` on. All bytes
/// before the group are there or in `before`. Returns `None` if a match
/// reaches farther than the frame's history allows.
pub(super) fn write(
    group: &Group<'_>,
    place: Place,
    history: History<'_>,
    origin: usize,
    before: &Before<'_>,
    out: &mut [u8],
) -> Option<()> {
    let mut copy = Copy::new(group, place, history, origin);
    let mut target = Direct(out);
    let mut sequences = group.memory.sequences.as_slice();
    for block in &group.blocks {
        let Part::Compressed(count, literals) = *block else {
            copy.simple(block, &mut target);
            continue;
        };
        let block;
        (block, sequences) = sequences.split_at(count);
        copy.end += literals;
        copy.sequences(block, before, &mut target, 0)?;
        copy.finish(&mut target);
    }
    Some(())
}

/// Copies `group` to drafts, which are like the ones that `new` returns.
/// For each block, `refresh` adds the pieces that have become final to
/// `before`. The result is as that of [`write`].
pub(super) fn draft<'o>(
    group: &Group<'_>,
    place: Place,
    history: History<'_>,
    before: &mut Before<'o>,
    refresh: impl Fn(&mut Before<'o>),
    new: impl Fn() -> Draft,
) -> Option<Vec<Draft>> {
    let end = place.start + group.size;
    let new = |start| {
        let mut draft = new();
        draft.reset(start, end - start);
        draft
    };
    let mut drafts = Vec::new();
    let mut target = new(place.start);
    let mut copy = Copy::new(group, place, history, place.start);
    // Ends the draft, and starts the next one there.
    let mut cut = |copy: &mut Copy<'_>, target: &mut Draft| {
        copy.origin += mem::take(&mut copy.at);
        target.cut(copy.origin);
        drafts.push(mem::replace(target, new(copy.origin)));
    };
    let mut sequences = group.memory.sequences.as_slice();
    for block in &group.blocks {
        let Part::Compressed(count, literals) = *block else {
            copy.simple(block, &mut target);
            continue;
        };
        refresh(before);
        let mut block;
        (block, sequences) = sequences.split_at(count);
        copy.end += literals;
        loop {
            block = copy.sequences(block, before, &mut target, 0)?;
            let Some((&long, rest)) = block.split_first() else {
                break;
            };
            if long.match_len as usize <= LONGEST {
                cut(&mut copy, &mut target);
                continue;
            }
            // Parts of a match are matches with the same offset.
            block = rest;
            let mut part = long;
            let mut left = long.match_len;
            while left > 0 {
                let previous = (long.match_len - left) as usize;
                part.match_len = left.min(LONGEST as u32);
                left -= part.match_len;
                while !copy
                    .sequences(&[part], before, &mut target, previous)?
                    .is_empty()
                {
                    cut(&mut copy, &mut target);
                }
                part.literals = 0;
            }
        }
        copy.finish(&mut target);
    }
    target.end = end;
    target.last = true;
    drafts.push(target);
    Some(drafts)
}

/// How far a group is copied.
struct Copy<'a> {
    literals: &'a [u8],
    /// The next literal.
    from: usize,
    /// The end of the literals of the block.
    end: usize,
    /// The repeat offsets before the group.
    offsets: [u32; 3],
    history: History<'a>,
    /// The place of the target in the output.
    origin: usize,
    /// The place in the target.
    at: usize,
}

impl<'a> Copy<'a> {
    /// The start of `group`.
    fn new(group: &'a Group<'_>, place: Place, history: History<'a>, origin: usize) -> Self {
        Self {
            literals: &group.memory.literals,
            from: 0,
            end: 0,
            offsets: place.offsets,
            history,
            origin,
            at: place.start - origin,
        }
    }

    /// Copies a block that is not compressed.
    fn simple<T: Target>(&mut self, block: &Part<'_>, target: &mut T) {
        match *block {
            Part::Raw(bytes) => {
                target.write(self.at, bytes);
                self.at += bytes.len();
            }
            Part::Rle(byte, size) => {
                target.fill(self.at, byte, size);
                self.at += size;
            }
            Part::Compressed(..) => {}
        }
    }

    /// Copies sequences of a block. Returns those that are left if the
    /// target may not have room for the next one. For one part of a long
    /// match, `previous` is the length of the parts already copied. Only
    /// the start of the entire match has to be within the window.
    #[inline(always)]
    fn sequences<'s, T: Target>(
        &mut self,
        sequences: &'s [Sequence],
        before: &Before<'_>,
        target: &mut T,
        previous: usize,
    ) -> Option<&'s [Sequence]> {
        let (mut from, mut at) = (self.from, self.at);
        let mut left: &[Sequence] = &[];
        for (index, sequence) in sequences.iter().enumerate() {
            let literals = sequence.literals as usize;
            let len = sequence.match_len as usize;
            if !target.has_room(len) {
                left = &sequences[index..];
                break;
            }
            target.put(self.literals, from, at, literals);
            from += literals;
            at += literals;
            let offset = known_offset(sequence.offset, self.offsets) as usize;
            let start = self.origin + at - previous;
            if offset.wrapping_sub(1) >= self.history.window.min(start)
                && (offset == 0 || !self.history.allows(start, offset))
            {
                return None;
            }
            if offset <= at {
                target.copy(offset, at, len);
            } else {
                self.earlier(before, offset, target, at, len);
            }
            at += len;
        }
        (self.from, self.at) = (from, at);
        Some(left)
    }

    /// Copies the last literals of a block.
    fn finish<T: Target>(&mut self, target: &mut T) {
        let len = self.end - self.from;
        target.put(self.literals, self.from, self.at, len);
        self.from = self.end;
        self.at += len;
    }

    /// Copies a match that starts before the target.
    #[inline(always)]
    fn earlier<T: Target>(
        &self,
        before: &Before<'_>,
        offset: usize,
        target: &mut T,
        mut at: usize,
        mut len: usize,
    ) {
        // The dictionary ends at frame position zero. Its bytes are
        // final even when the bytes after them still need a draft.
        if offset > self.origin + at {
            let back = offset - (self.origin + at);
            let count = len.min(back);
            let dictionary = self.history.before;
            let first = dictionary.len() - back;
            target.write(at, &dictionary[first..first + count]);
            if count == len {
                return;
            }
            at += count;
            len -= count;
            if offset == at {
                target.copy(offset, at, len);
                return;
            }
        }
        let from = self.origin + at - offset;
        // What of it is before the target.
        let part = len.min(offset - at);
        let place = from % PIECE;
        match before.pieces.get(from / PIECE) {
            Some(piece) if place + part + SLACK <= PIECE => {
                target.put(*piece, place, at, part);
            }
            Some(_) => in_pieces(before, from, target, at, part),
            None => target.refer(from, at, part),
        }
        if part < len {
            target.copy(offset, at + part, len - part);
        }
    }
}

/// Copies `len` bytes of the output from `from` on, over the end of a
/// piece.
#[inline(never)]
fn in_pieces<T: Target>(before: &Before<'_>, from: usize, target: &mut T, at: usize, len: usize) {
    let mut done = 0;
    while done < len {
        let (index, place) = ((from + done) / PIECE, (from + done) % PIECE);
        let count = (len - done).min(PIECE - place);
        if let Some(piece) = before.pieces.get(index) {
            target.write(at + done, &piece[place..place + count]);
        } else {
            target.refer(from + done, at + done, count);
        }
        done += count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zstd::decode::parallel::target::Earlier;
    use crate::zstd::decode::sequences::FIRST_OFFSETS;

    #[test]
    fn a_match_from_the_dictionary_at_the_window_boundary() {
        let history = History {
            before: b"abcd",
            window: PIECE,
            later: false,
        };
        let place = Place {
            start: PIECE,
            offsets: FIRST_OFFSETS,
        };
        let mut group = Group::new(Memory::default());
        let len = LONGEST * 2;
        group.add(Part::Compressed(1, 0), len);
        group.literals(0);
        let offset = (PIECE + 4) as u32;
        group.memory.sequences.push(Sequence {
            literals: 0,
            offset,
            match_len: len as u32,
        });
        let first = &[7; PIECE];
        let before = Before {
            pieces: vec![first],
        };
        let mut direct = vec![0; len + SLACK];
        assert!(write(&group, place, history, PIECE, &before, &mut direct).is_some());
        assert_eq!(&direct[..4], b"abcd");
        assert_eq!(&direct[4..len], &first[..len - 4]);

        // Draft without knowing the frame's first piece. The match has
        // to be split, and the second part starts beyond the window.
        let mut missing = Before::default();
        let drafts =
            draft(&group, place, history, &mut missing, |_| {}, Draft::default).unwrap_or_default();
        assert_eq!(drafts.len(), 2);
        let earlier = Earlier::new(&before.pieces, &[]);
        let mut filled = vec![0; len];
        for draft in drafts {
            draft.find(&earlier, 0..draft.missing());
            draft.look_up(
                draft.start,
                &mut filled[draft.start - PIECE..draft.end - PIECE],
            );
        }
        assert_eq!(filled, &direct[..len]);

        let smaller = History {
            window: PIECE - 1,
            ..history
        };
        assert!(write(&group, place, smaller, PIECE, &before, &mut direct).is_none());
        group.memory.sequences[0].offset += 1;
        assert!(write(&group, place, history, PIECE, &before, &mut direct).is_none());
    }
}
