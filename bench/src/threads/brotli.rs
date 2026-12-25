//! Brotli: the units have the length of the encoder's segments, and each of
//! them is a stream of its own.

use std::num::NonZeroUsize;

use titanium_press::brotli::{
    DecodeOptions, Level, compress, compress_parallel, decompress, decompress_parallel,
};

use super::Codec;

#[derive(Default)]
pub(super) struct Brotli;

impl Codec for Brotli {
    const EXTENSION: &'static str = "br";
    const LEVELS: &'static [i32] = &[1, 6];
    type Level = Level;

    fn level(level: i32) -> Option<Level> {
        Level::new(level.try_into().ok()?)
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

    fn unit(_: Level) -> usize {
        1 << 20
    }

    fn compress_unit(&mut self, _: &[u8], unit: &[u8], level: Level) -> Vec<u8> {
        compress(unit, level)
    }

    fn decompress_unit(&mut self, stream: &[u8], _: usize) -> Vec<u8> {
        Self::decompress(stream, None)
    }
}
