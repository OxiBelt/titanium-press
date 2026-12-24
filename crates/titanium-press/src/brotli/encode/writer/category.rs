//! A category of symbols, literals, commands or distances, as the stream
//! holds it: divided into blocks and coded with some prefix codes.

use alloc::vec::Vec;

use super::bits::Bits;
use super::map::MapWriter;
use super::prefix::{Effort, PrefixCode};
use super::split::{Split, Switches};

/// Counts of the symbols of an alphabet, once for each row.
#[derive(Clone, Debug, Default)]
pub(super) struct Histograms {
    width: usize,
    counts: Vec<u32>,
}

impl Histograms {
    /// Makes `rows` rows of zeros for an alphabet of `width` symbols.
    pub(super) fn reset(&mut self, width: usize, rows: usize) {
        self.width = width;
        self.counts.clear();
        self.counts.resize(width * rows, 0);
    }

    /// The number of symbols of the alphabet.
    pub(super) const fn width(&self) -> usize {
        self.width
    }

    pub(super) const fn len(&self) -> usize {
        self.counts.len() / self.width
    }

    pub(super) fn row(&self, row: usize) -> &[u32] {
        &self.counts[row * self.width..][..self.width]
    }

    pub(super) fn row_mut(&mut self, row: usize) -> &mut [u32] {
        &mut self.counts[row * self.width..][..self.width]
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = &[u32]> {
        self.counts.chunks_exact(self.width)
    }
}

/// Scratch memory to describe categories.
#[derive(Clone, Debug, Default)]
pub(super) struct Tools {
    pub(super) prefix: PrefixCode,
    map: MapWriter,
}

/// The coded form of a category.
#[derive(Clone, Debug, Default)]
pub(super) struct Category {
    pub(super) split: Split,
    pub(super) switches: Switches,
    /// The number of the prefix code for each context of each type. Empty
    /// for commands, which have a prefix code for each type.
    pub(super) map: Vec<u8>,
    /// The number of prefix codes and the context map, for the header.
    pub(super) map_bits: Bits,
    /// The descriptions of the prefix codes.
    pub(super) trees: Bits,
    /// The packed codes, for one prefix code after the other.
    pub(super) codes: Vec<u32>,
    /// The bits of all symbols without their extra bits.
    symbol_bits: u64,
}

impl Category {
    /// Codes the category with its `split` and its `map`. `histograms` has
    /// a row for each prefix code.
    pub(super) fn code(&mut self, histograms: &Histograms, effort: Effort, tools: &mut Tools) {
        let prefix = &mut tools.prefix;
        self.switches.set(&self.split, prefix);
        self.map_bits.clear();
        if !self.map.is_empty() {
            tools
                .map
                .write(&self.map, histograms.len(), prefix, &mut self.map_bits);
        }
        self.trees.clear();
        self.codes.clear();
        self.codes.resize(histograms.width() * histograms.len(), 0);
        self.symbol_bits = 0;
        for (counts, codes) in histograms
            .rows()
            .zip(self.codes.chunks_exact_mut(histograms.width()))
        {
            prefix.build(counts, effort);
            prefix.write(&mut self.trees);
            prefix.codes(codes);
            self.symbol_bits += prefix.body_bits();
        }
    }

    /// The bits of the symbols and the switches between their blocks.
    pub(super) const fn body_bits(&self) -> u64 {
        self.symbol_bits + self.switches.bits
    }

    /// The bits of all that belongs to the category but the extra bits of
    /// its symbols.
    pub(super) const fn bits(&self) -> u64 {
        self.switches.header.len() + self.map_bits.len() + self.trees.len() + self.body_bits()
    }
}
