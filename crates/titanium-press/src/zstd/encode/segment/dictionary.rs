//! Independent blocks with a shared raw dictionary.
//!
//! Each block is a segment. Its local parser sees only block bytes and
//! starts without repeat offsets. This keeps the match finders, including
//! their load bounds, independent of the dictionary. A second pass combines
//! local matches and dictionary matches and assigns new repeat codes.

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::super::Level;
use super::super::matches::Found;
use super::{Finder, Offsets, Parse, Part, Segments, Strategy};
use crate::dictionary::PreparedDictionary;
use crate::zstd::frame::Frame;

#[derive(Clone, Debug)]
pub(crate) struct DictionaryBlocks {
    frame: Frame,
    level: Level,
    segments: Option<Box<Segments>>,
    merged: Parse,
}

impl DictionaryBlocks {
    pub(crate) fn frame_limit(size: Option<core::num::NonZeroU64>) -> u64 {
        super::super::frame_limit(size)
    }

    pub(crate) const fn new(level: Level, window: u64, checksum: bool) -> Self {
        Self {
            frame: Frame {
                window,
                content_size: None,
                checksum,
                dictionary: 0,
            },
            level,
            segments: None,
            merged: Parse::new(),
        }
    }

    pub(crate) fn size(&self) -> usize {
        self.frame.block_max()
    }

    pub(crate) fn header(&self, size: Option<u64>, output: &mut Vec<u8>) {
        Frame {
            content_size: size,
            ..self.frame
        }
        .write_header(output);
    }

    /// Writes one block at `position` in a frame. On cancellation the
    /// caller discards the incomplete result.
    pub(crate) fn write(
        &mut self,
        data: &[u8],
        position: u64,
        dictionary: &PreparedDictionary,
        last: bool,
        output: &mut Vec<u8>,
        cancel: &dyn Fn() -> bool,
    ) -> bool {
        debug_assert!(data.len() <= self.size());
        if cancel() {
            return false;
        }
        // No local match reaches outside the segment. In particular the
        // tree search needs tables only as large as for a short input.
        let mut config = self.level.config().for_len(data.len());
        config.history = config.history.min(self.size());
        if self.segments.as_ref().is_some_and(|s| s.config != config) {
            self.segments = None;
        }
        let segments = self
            .segments
            .get_or_insert_with(|| Box::new(Segments::new(config)));
        if !segments.local(data, cancel) || cancel() {
            return false;
        }
        let local = &segments.parse;
        let parse = if position < self.frame.window {
            // At most 64 MiB of output and 128 MiB of raw dictionary, so
            // offsets plus three fit the sequence writer's u32.
            let step = 1 + self.level.get().min(0).unsigned_abs() as usize;
            combine(
                data,
                position as usize,
                self.frame.window as usize,
                dictionary,
                step,
                local,
                &mut self.merged,
            );
            &self.merged
        } else {
            local
        };
        if cancel() {
            return false;
        }
        segments.writer.reset(position == 0);
        // A trial compressed block can exceed the raw bound before
        // the writer discards it. Keep the trial separate if doubling
        // the caller's vector would exceed the allocation limit.
        let separate = output.capacity() > isize::MAX as usize / 2;
        let mut trial = Vec::new();
        segments.writer.write(
            if separate { &mut trial } else { output },
            data,
            parse.literals(),
            parse.sequences(),
            last,
            config.effort,
        );
        if separate {
            output.extend_from_slice(&trial);
        }
        !cancel()
    }
}

impl Segments {
    /// Parses one block as a complete segment, even for a finder that
    /// normally retains the history from previous segments.
    fn local(&mut self, data: &[u8], cancel: &dyn Fn() -> bool) -> bool {
        let parse = &mut self.parse;
        parse.start(data.len());
        parse.offsets = Offsets::UNKNOWN;
        if data.len() < 8 {
            parse.push_literals(data, 0, data.len());
            return true;
        }
        self.finder.start(&self.config, data, 0, None, 0);
        let part = Part {
            data,
            start: 0,
            end: data.len(),
            window: data.len(),
            whole: true,
        };
        match (&mut self.finder, &self.config.strategy) {
            (Finder::Pairs(finder), Strategy::Pairs { depths, rounds, .. }) => {
                let (blocks, found) = finder.search(part, *depths, rounds);
                blocks.independent(part, rounds, &found, parse, cancel)
            }
            (Finder::Trees(finder), Strategy::Trees(trees)) => {
                let (blocks, found) = finder.search(part, 0);
                blocks.independent(part, &trees.rounds, &found, parse, cancel)
            }
            (finder, _) => {
                finder.parse(&self.config, data, 0, 0, parse);
                true
            }
        }
    }
}

/// Resolves repeat codes against the local parse before any changes.
fn matches(local: &Parse) -> impl Iterator<Item = Found> + '_ {
    let mut offsets = Offsets::UNKNOWN;
    let mut end = 0;
    local.sequences().iter().map(move |sequence| {
        let at = end + sequence.literals as usize;
        let len = sequence.match_len as usize;
        end = at + len;
        let offset = match sequence.offset_value {
            value @ 1..=3 => offsets.choices(sequence.literals)[value as usize - 1],
            value => value - 3,
        };
        offsets.take(offset, sequence.literals as usize);
        Found {
            at,
            offset: offset as usize,
            len,
        }
    })
}

/// Interleaves the local matches with longer ones from the dictionary.
/// A dictionary match can cover several local matches or part of one.
/// Any remaining suffix still matches at the original distance.
fn combine(
    data: &[u8],
    position: usize,
    window: usize,
    dictionary: &PreparedDictionary,
    step: usize,
    local: &Parse,
    merged: &mut Parse,
) {
    merged.start(data.len());
    merged.offsets = if position == 0 {
        Offsets::FIRST
    } else {
        Offsets::UNKNOWN
    };
    let mut local = matches(local).peekable();
    let (mut from, mut at) = (0, 0);
    while at < data.len() {
        while local.peek().is_some_and(|m| m.at + m.len <= at) {
            local.next();
        }
        let mut len = 0;
        let mut offset = 0;
        let next = match local.peek() {
            Some(m) if m.at <= at => {
                len = m.at + m.len - at;
                offset = m.offset;
                m.at + m.len
            }
            Some(m) => m.at,
            None => data.len(),
        };
        // A miss compares a few bytes. At a hit, skip at least as many
        // bytes as were equal in any candidate. The index bounds the
        // number of candidates even for a dictionary of one repeated byte.
        if position + at < window && data.len() - at >= 6 {
            for start in dictionary.candidates(&data[at..]) {
                let source = &dictionary.bytes()[start..];
                let matched = source
                    .iter()
                    .zip(&data[at..])
                    .take_while(|(a, b)| a == b)
                    .count();
                if matched >= 6 && matched > len {
                    len = matched;
                    offset = position + at + source.len();
                }
            }
        }
        if len >= 3 {
            merged.push(data, from, at, offset, len);
            at += len;
            from = at;
        } else {
            at = next.min(at + step);
        }
    }
    merged.push_literals(data, from, data.len());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zstd::{DecodeOptions, Dictionary, decompress, decompress_with_dictionary};

    #[test]
    fn every_level_uses_raw_dictionary_matches() {
        // Unique four-byte words, starting with a trained dictionary's
        // magic. No part of these raw bytes should become entropy tables.
        let mut data = vec![0x37, 0xa4, 0x30, 0xec];
        for n in 0..4096u32 {
            data.extend_from_slice(&n.wrapping_mul(0x9e37_79b1).to_le_bytes());
        }
        let dict = PreparedDictionary::new(&data).unwrap();
        let raw = Dictionary::raw(&data);
        let opts = DecodeOptions::default();
        for number in [Level::MIN.get(), -17, -1].into_iter().chain(1..=22) {
            let level = Level::new(number).unwrap();
            let mut blocks = DictionaryBlocks::new(level, 1 << 20, false);
            let mut frame = Vec::new();
            blocks.header(None, &mut frame);
            assert!(blocks.write(&data, 0, &dict, true, &mut frame, &|| false));
            assert!(frame.len() < 64, "{number}");
            assert!(decompress(&frame, &opts).is_err(), "{number}");
            let decoded = decompress_with_dictionary(&frame, &opts, &raw);
            assert!(decoded.as_deref() == Ok(data.as_slice()), "{number}");
        }
    }

    #[test]
    fn references_stop_at_the_window_even_after_a_short_block() {
        let dict = PreparedDictionary::new(b"octagon and hexagon").unwrap();
        let mut blocks = DictionaryBlocks::new(Level::DEFAULT, 1024, false);
        let mut frame = Vec::new();
        blocks.header(None, &mut frame);
        let first = [99; 1000];
        let last = [&[1; 25][..], dict.bytes()].concat();
        blocks.write(&first, 0, &dict, false, &mut frame, &|| false);
        blocks.write(&last, 1000, &dict, true, &mut frame, &|| false);
        let decoded = decompress(&frame, &DecodeOptions::default()).unwrap();
        assert_eq!(decoded, [&first[..], &last].concat());
    }
}
