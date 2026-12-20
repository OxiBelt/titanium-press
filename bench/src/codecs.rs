//! The implementations under test, behind one small interface.
//!
//! Every decoder is checked against the original data before it is timed;
//! a mismatch stops the run.

use std::io::Read;

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use libdeflater::{CompressionLvl, Compressor, Decompressor};
use titanium_press::deflate::{self, InflateOptions, Inflater, Level};
use titanium_press::{gzip, zlib};

/// A container format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wrap {
    Raw,
    Zlib,
    Gzip,
}

impl Wrap {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Raw => "deflate",
            Self::Zlib => "zlib",
            Self::Gzip => "gzip",
        }
    }
}

/// The compressors: name and function.
pub(crate) type CompressFn = fn(&[u8], u8, Wrap) -> Vec<u8>;

pub(crate) const COMPRESSORS: &[(&str, CompressFn)] = &[
    ("titanium-press", tp_compress),
    ("zlib-rs", zrs_compress),
    ("miniz_oxide", miniz_compress),
    ("libdeflate", ld_compress),
];

fn tp_compress(data: &[u8], level: u8, wrap: Wrap) -> Vec<u8> {
    let level = Level::new(level).unwrap_or_default();
    match wrap {
        Wrap::Raw => deflate::deflate(data, level),
        Wrap::Zlib => zlib::compress(data, level),
        Wrap::Gzip => gzip::compress(data, level),
    }
}

fn zrs_compress(data: &[u8], level: u8, wrap: Wrap) -> Vec<u8> {
    let level = Compression::new(u32::from(level));
    match wrap {
        Wrap::Raw | Wrap::Zlib => {
            let mut c = Compress::new(level, wrap == Wrap::Zlib);
            let mut out = Vec::with_capacity(data.len() + data.len() / 1000 + 64);
            loop {
                let before = c.total_in() as usize;
                let status = c.compress_vec(&data[before..], &mut out, FlushCompress::Finish);
                match status {
                    Ok(Status::StreamEnd) => return out,
                    Ok(_) => out.reserve(out.capacity().max(4096)),
                    Err(e) => panic!("zlib-rs compress: {e}"),
                }
            }
        }
        Wrap::Gzip => {
            let mut e = flate2::read::GzEncoder::new(data, level);
            let mut out = Vec::new();
            e.read_to_end(&mut out).expect("zlib-rs gzip");
            out
        }
    }
}

fn miniz_compress(data: &[u8], level: u8, wrap: Wrap) -> Vec<u8> {
    match wrap {
        Wrap::Raw => miniz_oxide::deflate::compress_to_vec(data, level),
        Wrap::Zlib => miniz_oxide::deflate::compress_to_vec_zlib(data, level),
        // miniz_oxide has no gzip writer; flate2's is a thin wrapper.
        Wrap::Gzip => Vec::new(),
    }
}

fn ld_compress(data: &[u8], level: u8, wrap: Wrap) -> Vec<u8> {
    let lvl = CompressionLvl::new(i32::from(level.max(1))).expect("libdeflate level");
    let mut c = Compressor::new(lvl);
    let bound = match wrap {
        Wrap::Raw => c.deflate_compress_bound(data.len()),
        Wrap::Zlib => c.zlib_compress_bound(data.len()),
        Wrap::Gzip => c.gzip_compress_bound(data.len()),
    };
    let mut out = vec![0; bound];
    let n = match wrap {
        Wrap::Raw => c.deflate_compress(data, &mut out),
        Wrap::Zlib => c.zlib_compress(data, &mut out),
        Wrap::Gzip => c.gzip_compress(data, &mut out),
    }
    .expect("libdeflate compress");
    out.truncate(n);
    out
}

/// One-shot decoders. `size` is the known decoded size; decoders that
/// need it (libdeflate) or can use it (the `*-sized` modes) get it.
pub(crate) type DecompressFn = fn(&[u8], usize, Wrap) -> Option<Vec<u8>>;

/// One-shot decoding into a growing buffer, without the size.
pub(crate) const ONE_SHOT: &[(&str, DecompressFn)] = &[
    ("titanium-press", tp_one_shot),
    ("zlib-rs", zrs_one_shot),
    ("miniz_oxide", miniz_one_shot),
];

/// Decoding into a buffer of the known size, in one call.
pub(crate) const SIZED: &[(&str, DecompressFn)] = &[
    ("titanium-press", tp_sized),
    ("zlib-rs", zrs_sized),
    ("miniz_oxide", miniz_sized),
    ("libdeflate", ld_sized),
];

fn tp_one_shot(input: &[u8], _size: usize, wrap: Wrap) -> Option<Vec<u8>> {
    let o = InflateOptions::default();
    match wrap {
        Wrap::Raw => deflate::inflate(input, &o).ok(),
        Wrap::Zlib => zlib::decompress(input, &o).ok(),
        Wrap::Gzip => gzip::decompress(input, &o).ok(),
    }
}

fn tp_sized(input: &[u8], size: usize, wrap: Wrap) -> Option<Vec<u8>> {
    let mut out = vec![0; size];
    let progress = match wrap {
        Wrap::Raw => Inflater::new().decompress(input, &mut out),
        Wrap::Zlib => zlib::Decoder::new().decompress(input, &mut out),
        Wrap::Gzip => gzip::Decoder::new().decompress(input, &mut out),
    }
    .ok()?;
    (progress.produced == size).then_some(out)
}

fn zrs_one_shot(input: &[u8], _size: usize, wrap: Wrap) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    match wrap {
        Wrap::Raw => flate2::read::DeflateDecoder::new(input).read_to_end(&mut out),
        Wrap::Zlib => flate2::read::ZlibDecoder::new(input).read_to_end(&mut out),
        Wrap::Gzip => flate2::read::MultiGzDecoder::new(input).read_to_end(&mut out),
    }
    .ok()?;
    Some(out)
}

fn zrs_sized(input: &[u8], size: usize, wrap: Wrap) -> Option<Vec<u8>> {
    if wrap == Wrap::Gzip {
        let mut out = Vec::with_capacity(size);
        flate2::read::GzDecoder::new(input)
            .read_to_end(&mut out)
            .ok()?;
        return Some(out);
    }
    let mut d = Decompress::new(wrap == Wrap::Zlib);
    let mut out = Vec::with_capacity(size);
    match d.decompress_vec(input, &mut out, FlushDecompress::Finish) {
        Ok(Status::StreamEnd) => Some(out),
        _ => None,
    }
}

fn miniz_one_shot(input: &[u8], _size: usize, wrap: Wrap) -> Option<Vec<u8>> {
    match wrap {
        Wrap::Raw => miniz_oxide::inflate::decompress_to_vec(input).ok(),
        Wrap::Zlib => miniz_oxide::inflate::decompress_to_vec_zlib(input).ok(),
        Wrap::Gzip => None,
    }
}

fn miniz_sized(input: &[u8], size: usize, wrap: Wrap) -> Option<Vec<u8>> {
    if wrap == Wrap::Gzip {
        return None;
    }
    let mut out = vec![0; size];
    let n = miniz_oxide::inflate::decompress_slice_iter_to_slice(
        &mut out,
        std::iter::once(input),
        wrap == Wrap::Zlib,
        false,
    )
    .ok()?;
    (n == size).then_some(out)
}

fn ld_sized(input: &[u8], size: usize, wrap: Wrap) -> Option<Vec<u8>> {
    let mut out = vec![0; size];
    let mut d = Decompressor::new();
    let n = match wrap {
        Wrap::Raw => d.deflate_decompress(input, &mut out),
        Wrap::Zlib => d.zlib_decompress(input, &mut out),
        Wrap::Gzip => d.gzip_decompress(input, &mut out),
    }
    .ok()?;
    (n == size).then_some(out)
}

/// Streaming raw DEFLATE decoding through the output buffer `buf`, as a
/// reader of a large stream would; `sink` sees every produced piece.
/// Returns the number of bytes produced.
pub(crate) type StreamFn = fn(&[u8], &mut [u8], &mut dyn FnMut(&[u8])) -> Option<usize>;

pub(crate) const STREAMING: &[(&str, StreamFn)] = &[
    ("titanium-press", tp_stream),
    ("zlib-rs", zrs_stream),
    ("miniz_oxide", miniz_stream),
];

fn tp_stream(input: &[u8], buf: &mut [u8], sink: &mut dyn FnMut(&[u8])) -> Option<usize> {
    tp_stream_with(input, buf, InflateOptions::default(), sink)
}

/// The streaming titanium-press decoder with explicit options (the
/// history experiments).
pub(crate) fn tp_stream_with(
    input: &[u8],
    buf: &mut [u8],
    options: InflateOptions,
    sink: &mut dyn FnMut(&[u8]),
) -> Option<usize> {
    let mut inflater = Inflater::with_options(options);
    let (mut pos, mut total) = (0, 0);
    loop {
        let p = inflater.decompress(&input[pos..], buf).ok()?;
        pos += p.consumed;
        total += p.produced;
        sink(&buf[..p.produced]);
        match p.status {
            deflate::Status::Done => return Some(total),
            deflate::Status::NeedsOutput => {}
            _ => return None,
        }
    }
}

fn zrs_stream(input: &[u8], buf: &mut [u8], sink: &mut dyn FnMut(&[u8])) -> Option<usize> {
    let mut d = Decompress::new(false);
    let mut total = 0;
    loop {
        let (i, o) = (d.total_in() as usize, d.total_out());
        let status = d.decompress(&input[i..], buf, FlushDecompress::None).ok()?;
        let produced = (d.total_out() - o) as usize;
        total += produced;
        sink(&buf[..produced]);
        if status == Status::StreamEnd {
            return Some(total);
        }
        if produced == 0 && d.total_in() as usize == i {
            return None;
        }
    }
}

fn miniz_stream(input: &[u8], buf: &mut [u8], sink: &mut dyn FnMut(&[u8])) -> Option<usize> {
    use miniz_oxide::inflate::stream::{InflateState, inflate};
    use miniz_oxide::{DataFormat, MZFlush, MZStatus};
    let mut state = InflateState::new_boxed(DataFormat::Raw);
    let (mut pos, mut total) = (0, 0);
    loop {
        let r = inflate(&mut state, &input[pos..], buf, MZFlush::None);
        pos += r.bytes_consumed;
        total += r.bytes_written;
        sink(&buf[..r.bytes_written]);
        match r.status {
            Ok(MZStatus::StreamEnd) => return Some(total),
            Ok(_) if r.bytes_consumed + r.bytes_written > 0 => {}
            _ => return None,
        }
    }
}
