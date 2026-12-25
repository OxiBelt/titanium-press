//! bzip2: the units have the length of a block, 24 bytes less than the format
//! allows. One whose runs make it longer takes a second block for the rest.

use std::num::NonZeroUsize;

use titanium_press::bzip2::{
    DecodeOptions, Decoder, Encoder, Level, compress, compress_parallel, decompress,
    decompress_parallel,
};
use titanium_press::deflate::Status;

use super::Codec;

/// The states that a thread keeps from unit to unit, as those of a call do.
#[derive(Default)]
pub(super) struct Bzip2 {
    encoder: Option<Encoder>,
    decoder: Decoder,
}

impl Codec for Bzip2 {
    const EXTENSION: &'static str = "bz2";
    const LEVELS: &'static [i32] = &[1, 9];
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

    fn unit(level: Level) -> usize {
        100_000 * usize::from(level.get()) - 24
    }

    fn compress_unit(&mut self, _: &[u8], unit: &[u8], level: Level) -> Vec<u8> {
        let mut out = Vec::new();
        let encoder = self.encoder.get_or_insert_with(|| Encoder::new(level));
        encoder.write(unit, &mut out);
        encoder.flush(&mut out);
        out
    }

    fn decompress_unit(&mut self, stream: &[u8], len: usize) -> Vec<u8> {
        let mut out = vec![0; len];
        self.decoder.reset();
        let progress = self.decoder.decompress(stream, &mut out);
        assert_eq!(progress.expect("decode a unit").status, Status::Done);
        out
    }
}
