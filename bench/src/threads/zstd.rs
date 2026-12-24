//! Zstandard: the units have the length of a segment. A thread goes on with
//! one frame from unit to unit, so it has some data before each as well.

use std::num::NonZeroUsize;

use titanium_press::zstd::{
    DecodeOptions, Encoder, Level, compress, compress_parallel, decompress, decompress_parallel,
};

use super::Codec;

/// The encoder that a thread keeps from unit to unit, as those of a call
/// do.
#[derive(Default)]
pub(super) struct Zstd {
    encoder: Option<Encoder>,
}

impl Codec for Zstd {
    const EXTENSION: &'static str = "zst";
    const LEVELS: &'static [usize] = &[1, 3, 9];
    type Level = Level;

    fn level(level: u8) -> Option<Level> {
        Level::new(level)
    }

    fn compress(data: &[u8], level: Level, threads: Option<NonZeroUsize>) -> Vec<u8> {
        match threads {
            Some(threads) => compress_parallel(data, level, threads),
            None => compress(data, level),
        }
    }

    fn decompress(stream: &[u8], threads: Option<NonZeroUsize>) -> Vec<u8> {
        let options = DecodeOptions::default();
        match threads {
            Some(threads) => decompress_parallel(stream, &options, threads),
            None => decompress(stream, &options),
        }
        .expect("decode the stream")
    }

    fn unit(level: Level) -> usize {
        if level.get() > 8 { 4 << 20 } else { 2 << 20 }
    }

    fn compress_unit(&mut self, _: &[u8], unit: &[u8], level: Level) -> Vec<u8> {
        let mut out = Vec::new();
        let encoder = self.encoder.get_or_insert_with(|| Encoder::new(level));
        encoder.write(unit, &mut out);
        encoder.flush(&mut out);
        out
    }

    fn decompress_unit(&mut self, stream: &[u8], _: usize) -> Vec<u8> {
        Self::decompress(stream, None)
    }
}
