//! Shared pieces of the DEFLATE, zlib and gzip harnesses: the encoders of
//! the three containers behind one type, decoder options read from the
//! fuzz input, and a driver that runs a streaming decoder over input and
//! output split into fuzzed pieces, which also serves the harnesses of
//! Brotli, xz and LZ4.

use titanium_press::deflate::{
    DecodeError, Deflater, HistoryPolicy, InflateOptions, Inflater, Level, Progress, Status,
    WindowTransfer,
};
use titanium_press::{brotli, gzip, lz4, xz, zlib};

use crate::input::Input;
use crate::split;

/// The output limit of a harness that chose no smaller one. A DEFLATE
/// stream expands at most about 1032 times, so only a stream of at most
/// [`MAX_UNLIMITED`] bytes, which cannot decode to much more, is decoded
/// without a limit. This keeps every run fast.
pub(crate) const MAX_OUTPUT: u64 = 1 << 20;

/// The longest stream decoded without an output limit.
pub(crate) const MAX_UNLIMITED: usize = 1024;

/// Longer compressed streams are not decoded: the harness returns early.
pub(crate) const MAX_STREAM: usize = 1 << 16;

/// Decoded data up to this size is encoded again and must decode back.
pub(crate) const MAX_REENCODE: usize = 1 << 16;

/// The streaming decoders, as the driver uses them.
pub(crate) trait Decode {
    fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError>;
    fn total_out(&self) -> u64;
    fn is_done(&self) -> bool;
}

impl Decode for Inflater {
    fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        Inflater::decompress(self, input, output)
    }
    fn total_out(&self) -> u64 {
        Inflater::total_out(self)
    }
    fn is_done(&self) -> bool {
        Inflater::is_done(self)
    }
}

impl Decode for zlib::Decoder {
    fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        zlib::Decoder::decompress(self, input, output)
    }
    fn total_out(&self) -> u64 {
        zlib::Decoder::total_out(self)
    }
    fn is_done(&self) -> bool {
        zlib::Decoder::is_done(self)
    }
}

impl Decode for gzip::Decoder {
    fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        gzip::Decoder::decompress(self, input, output)
    }
    fn total_out(&self) -> u64 {
        gzip::Decoder::total_out(self)
    }
    fn is_done(&self) -> bool {
        gzip::Decoder::is_done(self)
    }
}

impl Decode for brotli::Decoder {
    fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        brotli::Decoder::decompress(self, input, output)
    }
    fn total_out(&self) -> u64 {
        brotli::Decoder::total_out(self)
    }
    fn is_done(&self) -> bool {
        brotli::Decoder::is_done(self)
    }
}

impl Decode for xz::Decoder {
    fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        xz::Decoder::decompress(self, input, output)
    }
    fn total_out(&self) -> u64 {
        xz::Decoder::total_out(self)
    }
    fn is_done(&self) -> bool {
        xz::Decoder::is_done(self)
    }
}

impl Decode for lz4::Decoder {
    fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        lz4::Decoder::decompress(self, input, output)
    }
    fn total_out(&self) -> u64 {
        lz4::Decoder::total_out(self)
    }
    fn is_done(&self) -> bool {
        lz4::Decoder::is_done(self)
    }
}

/// An encoder of one of the three containers.
#[derive(Clone)]
pub(crate) enum Encoder {
    Raw(Deflater),
    Zlib(zlib::Encoder),
    Gzip(gzip::Encoder),
}

impl Encoder {
    pub(crate) fn write(&mut self, input: &[u8], output: &mut Vec<u8>) {
        match self {
            Self::Raw(e) => e.write(input, output),
            Self::Zlib(e) => e.write(input, output),
            Self::Gzip(e) => e.write(input, output),
        }
    }

    pub(crate) fn flush(&mut self, output: &mut Vec<u8>) {
        match self {
            Self::Raw(e) => e.flush(output),
            Self::Zlib(e) => e.flush(output),
            Self::Gzip(e) => e.flush(output),
        }
    }

    pub(crate) fn finish(self, output: &mut Vec<u8>) {
        match self {
            Self::Raw(e) => e.finish(output),
            Self::Zlib(e) => e.finish(output),
            Self::Gzip(e) => e.finish(output),
        }
    }

    pub(crate) fn total_in(&self) -> u64 {
        match self {
            Self::Raw(e) => e.total_in(),
            Self::Zlib(e) => e.total_in(),
            Self::Gzip(e) => e.total_in(),
        }
    }
}

/// Decoder options from the next bytes of `input`: the history policy,
/// the window transfer and an output limit, which is at most
/// [`MAX_OUTPUT`], or none for a stream of at most [`MAX_UNLIMITED`]
/// bytes (`stream_len` bounds the stream's length).
pub(crate) fn inflate_options(input: &mut Input<'_>, stream_len: usize) -> InflateOptions {
    let history = *input.pick(&[
        HistoryPolicy::Eager,
        HistoryPolicy::Powers,
        HistoryPolicy::Minimax,
        HistoryPolicy::Terminal,
    ]);
    let transfer = *input.pick(&[WindowTransfer::Compact, WindowTransfer::Every]);
    let max_output = match input.choose(4) {
        0 if stream_len <= MAX_UNLIMITED => None,
        1 => Some(u64::from(input.byte())),
        2 => Some(u64::from(input.u16())),
        _ => Some(MAX_OUTPUT),
    };
    InflateOptions {
        max_output,
        history,
        transfer,
    }
}

/// A compression level from the next byte of `input`.
pub(crate) fn level(input: &mut Input<'_>) -> Level {
    Level::new(input.byte() % 10).unwrap()
}

/// Runs `decoder` over `stream` cut into pieces by `in_sizes`, with output
/// slices whose sizes come from `out_sizes` (cycled, 0 standing for an
/// empty slice), and returns what it decoded or the error a one-shot
/// decoder gives for the same input: [`DecodeError::Truncated`] when the
/// input ends inside the stream and [`DecodeError::TrailingData`] when
/// bytes follow it.
///
/// Checks the streaming contract on the way: a call consumes and produces
/// no more than it was given, [`Status::NeedsInput`] consumes all input,
/// [`Status::NeedsOutput`] fills the output, an error is returned again by
/// the next call, the output never exceeds `max_output`, and
/// `total_out` counts the output.
pub(crate) fn decode_split<D: Decode + ?Sized>(
    decoder: &mut D,
    stream: &[u8],
    in_sizes: &[u8],
    out_sizes: &[u8],
    max_output: Option<u64>,
) -> Result<Vec<u8>, DecodeError> {
    let mut pieces = split(stream, in_sizes);
    if pieces.is_empty() {
        pieces.push(&[]);
    }
    let mut sizes = out_sizes.iter().map(|&s| usize::from(s)).cycle();
    let mut buffer = [0u8; 255];
    let mut out = Vec::new();
    let mut last_empty = false;
    let mut status = Status::NeedsInput;
    for piece in pieces {
        let mut rest = piece;
        loop {
            // An empty output slice is offered, but never twice in a row,
            // so that every second call can make progress.
            let mut size = sizes.next().unwrap_or(buffer.len());
            if size == 0 && last_empty {
                size = 1;
            }
            last_empty = size == 0;
            let result = decoder.decompress(rest, &mut buffer[..size]);
            let p = match result {
                Ok(p) => p,
                Err(error) => {
                    assert_eq!(
                        decoder.decompress(rest, &mut buffer).err(),
                        Some(error.clone())
                    );
                    check_limit(out.len(), max_output);
                    return Err(error);
                }
            };
            assert!(p.consumed <= rest.len() && p.produced <= size, "{p:?}");
            out.extend_from_slice(&buffer[..p.produced]);
            rest = &rest[p.consumed..];
            check_limit(out.len(), max_output);
            assert_eq!(decoder.total_out(), out.len() as u64);
            status = p.status;
            match status {
                Status::Done => {
                    assert!(decoder.is_done());
                    if !rest.is_empty() {
                        return Err(DecodeError::TrailingData);
                    }
                    break;
                }
                Status::NeedsInput => {
                    assert!(rest.is_empty(), "{p:?}");
                    break;
                }
                Status::NeedsOutput => assert_eq!(p.produced, size, "{p:?}"),
                _ => panic!("unknown status {p:?}"),
            }
        }
    }
    if status != Status::Done {
        assert!(!decoder.is_done());
        return Err(DecodeError::Truncated);
    }
    Ok(out)
}

fn check_limit(len: usize, max_output: Option<u64>) {
    if let Some(max) = max_output {
        assert!(len as u64 <= max, "{len} bytes over the limit of {max}");
    }
}

/// Checks that a one-shot and a streaming result agree, and that a
/// successful result respects the output limit.
pub(crate) fn check_agree(
    one_shot: &Result<Vec<u8>, DecodeError>,
    streaming: &Result<Vec<u8>, DecodeError>,
    max_output: Option<u64>,
) {
    match (one_shot, streaming) {
        (Ok(a), Ok(b)) => {
            assert!(a == b, "one-shot and streaming output differ");
            check_limit(a.len(), max_output);
        }
        (Err(a), Err(b)) => assert_eq!(a, b),
        (a, b) => panic!(
            "one-shot {:?} but streaming {:?}",
            a.as_ref().map(Vec::len),
            b.as_ref().map(Vec::len)
        ),
    }
}

/// Checks the output limit at its boundary for a stream that decodes to
/// `data`: `decode(limit)` gives `data` with a limit of exactly its length
/// and [`DecodeError::OutputLimit`] with one byte less.
pub(crate) fn check_limit_boundary(
    data: &[u8],
    decode: impl Fn(Option<u64>) -> Result<Vec<u8>, DecodeError>,
) {
    let len = data.len() as u64;
    assert_eq!(decode(Some(len)).as_deref(), Ok(data));
    if len > 0 {
        assert_eq!(decode(Some(len - 1)), Err(DecodeError::OutputLimit));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use titanium_press::deflate::deflate;

    #[test]
    fn driver_decodes_any_split() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i * i / 7) as u8).collect();
        let stream = deflate(&data, Level::DEFAULT);
        for (ins, outs) in [(&[][..], &[][..]), (&[1, 2, 3], &[0, 1, 7]), (&[0], &[255])] {
            let got = decode_split(&mut Inflater::new(), &stream, ins, outs, None);
            assert_eq!(got.as_deref(), Ok(&data[..]));
        }
        let mut extra = stream.clone();
        extra.push(0);
        let got = decode_split(&mut Inflater::new(), &extra, &[], &[], None);
        assert_eq!(got, Err(DecodeError::TrailingData));
        let got = decode_split(&mut Inflater::new(), &stream[..10], &[], &[], None);
        assert_eq!(got, Err(DecodeError::Truncated));
    }
}
