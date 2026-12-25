//! xz: the units have the length of the encoder's segments, and each of
//! them is a stream of its own.

use std::num::{NonZeroU16, NonZeroUsize};

use titanium_press::xz::{
    DecodeOptions, EncodeOptions, Level, compress_parallel_with, compress_with, decompress,
    decompress_parallel,
};

use super::Codec;

#[derive(Default)]
pub(super) struct Xz;

impl Codec for Xz {
    const EXTENSION: &'static str = "xz";
    const LEVELS: &'static [i32] = &[1, 6];
    type Level = EncodeOptions;

    fn level(level: i32) -> Option<EncodeOptions> {
        let level = Level::new(level.try_into().ok()?)?;
        Some(EncodeOptions {
            level,
            ..EncodeOptions::default()
        })
    }

    fn with_block_budget(options: EncodeOptions, budget: u16) -> Option<EncodeOptions> {
        let block_budget = NonZeroU16::new(budget);
        Some(EncodeOptions {
            block_budget,
            ..options
        })
    }

    fn compress(data: &[u8], options: EncodeOptions, threads: Option<NonZeroUsize>) -> Vec<u8> {
        match threads {
            Some(threads) => compress_parallel_with(data, &options, threads),
            None => compress_with(data, &options),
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

    fn unit(_: EncodeOptions) -> usize {
        1 << 20
    }

    fn compress_unit(&mut self, _: &[u8], unit: &[u8], options: EncodeOptions) -> Vec<u8> {
        compress_with(unit, &options)
    }

    fn decompress_unit(&mut self, stream: &[u8], _: usize) -> Vec<u8> {
        Self::decompress(stream, None)
    }
}
