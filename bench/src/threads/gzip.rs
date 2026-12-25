//! gzip: the units are the segments of the encoder, or a stream for each.

use std::num::NonZeroUsize;

use titanium_press::checksum::Crc32;
use titanium_press::deflate::{Deflater, InflateOptions, Level};
use titanium_press::gzip::{compress, compress_parallel, decompress, decompress_parallel};

use super::Codec;

#[derive(Default)]
pub(super) struct Gzip;

impl Codec for Gzip {
    const EXTENSION: &'static str = "gz";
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
        let options = InflateOptions::default();
        match threads {
            Some(threads) => decompress_parallel(stream, &options, threads),
            None => decompress(stream, &options),
        }
        .expect("decode the stream")
    }

    fn unit(_: Level) -> usize {
        Deflater::SEGMENT_LEN
    }

    fn compress_unit(&mut self, before: &[u8], unit: &[u8], level: Level) -> Vec<u8> {
        let mut out = Vec::new();
        let mut deflater = Deflater::for_segment(level, before);
        deflater.write(unit, &mut out);
        deflater.finish(&mut out);
        out.extend_from_slice(&Crc32::checksum(unit).to_le_bytes());
        out
    }

    fn decompress_unit(&mut self, stream: &[u8], _: usize) -> Vec<u8> {
        Self::decompress(stream, None)
    }
}
