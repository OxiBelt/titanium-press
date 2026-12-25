//! Zstandard: the units have the length of a segment. A thread goes on with
//! its frame from unit to unit, so it has some data before each as well.

use std::num::{NonZeroU64, NonZeroUsize};

use titanium_press::zstd::{
    DecodeOptions, EncodeOptions, Encoder, Level, compress_parallel_with, compress_with,
    decompress, decompress_parallel,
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
    const LEVELS: &'static [i32] = &[1, 3, 9];
    type Level = EncodeOptions;

    fn level(level: i32) -> Option<EncodeOptions> {
        Level::new(level).map(EncodeOptions::from)
    }

    fn with_frame_size(options: EncodeOptions, size: u64) -> Option<EncodeOptions> {
        let frame_size = NonZeroU64::new(size);
        Some(EncodeOptions {
            frame_size,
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

    fn unit(options: EncodeOptions) -> usize {
        match options.level.get() {
            16..=19 => 1 << 20,
            9..=15 => 4 << 20,
            _ => 2 << 20,
        }
    }

    fn compress_unit(&mut self, _: &[u8], unit: &[u8], options: EncodeOptions) -> Vec<u8> {
        let mut out = Vec::new();
        let encoder = self.encoder.get_or_insert_with(|| {
            let builder = Encoder::builder().frame_size(options.frame_size);
            builder.build(options.level)
        });
        encoder.write(unit, &mut out);
        encoder.flush(&mut out);
        out
    }

    fn decompress_unit(&mut self, stream: &[u8], _: usize) -> Vec<u8> {
        Self::decompress(stream, None)
    }
}
