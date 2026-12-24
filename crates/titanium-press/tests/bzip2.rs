//! bzip2 tests: streams of other encoders, one-shot, in pieces, on several
//! threads and through the I/O adapter, and streams of this crate.

#![allow(clippy::unwrap_used)]

use titanium_press::Format;
use titanium_press::bzip2::{DecodeOptions, Decoder, FormatError, Level, compress, decompress};
use titanium_press::deflate::{DecodeError, Status};
use titanium_press::stream::Decode;

/// The lines of `data/README.md`, each time with another encoder. That of
/// pbzip2 is a stream for each block.
const STREAMS: [(&str, &[u8]); 4] = [
    ("bzip2", include_bytes!("data/lines-bzip2.bz2")),
    ("lbzip2", include_bytes!("data/lines-lbzip2.bz2")),
    ("7-Zip", include_bytes!("data/lines-7zip.bz2")),
    ("pbzip2", include_bytes!("data/lines-pbzip2.bz2")),
];

fn lines() -> Vec<u8> {
    let line = |i: u32| format!("line {}\n", i * i % 1000).into_bytes();
    (0..40_000).flat_map(line).collect()
}

/// The first stream, and nothing after it.
fn one_stream() -> DecodeOptions {
    DecodeOptions {
        multi_stream: false,
        ..DecodeOptions::default()
    }
}

/// Decodes with calls of these sizes; returns the data and what was
/// consumed of the input when the decoder took no more.
fn drive<D: Decode>(decoder: &mut D, input: &[u8], piece: usize, room: usize) -> (Vec<u8>, usize) {
    let mut out = Vec::new();
    let mut buffer = vec![0; room];
    let mut pos = 0;
    loop {
        let end = input.len().min(pos + piece);
        let progress = decoder.decompress(&input[pos..end], &mut buffer).unwrap();
        pos += progress.consumed;
        out.extend_from_slice(&buffer[..progress.produced]);
        assert_eq!(decoder.total_out(), out.len() as u64);
        let is_done = progress.status == Status::Done;
        assert_eq!(decoder.is_done(), is_done);
        if is_done && (pos == input.len() || !decoder.accepts_input()) {
            return (out, pos);
        }
    }
}

#[test]
fn streams_of_other_encoders_decode() {
    let lines = lines();
    let mut decoder = Decoder::new();
    for (name, stream) in STREAMS {
        assert_eq!(Format::detect(stream), Some(Format::Bzip2));
        let data = decompress(stream, &DecodeOptions::default());
        assert!(data.as_ref() == Ok(&lines), "{name}");
        for (piece, room) in [(1, 60_000), (1000, 7), (stream.len(), lines.len())] {
            let (data, consumed) = drive(&mut decoder, stream, piece, room);
            assert!(data == lines, "{name} {piece} {room}");
            assert_eq!(consumed, stream.len());
            assert!(decoder.accepts_input());
            decoder.reset();
        }
    }
}

#[test]
fn a_decoder_can_stop_after_the_first_stream() {
    let lines = lines();
    for (name, stream) in STREAMS {
        let mut decoder = Decoder::with_options(one_stream());
        let (data, consumed) = drive(&mut decoder, stream, 100, 100_000);
        assert!(lines.starts_with(&data), "{name}");
        assert!(!decoder.accepts_input());
        let all = decompress(stream, &one_stream());
        if name == "pbzip2" {
            // What follows is a stream again.
            assert_eq!(all, Err(DecodeError::TrailingData));
            let rest = decompress(&stream[consumed..], &DecodeOptions::default()).unwrap();
            assert!([data, rest].concat() == lines);
        } else {
            assert!(all.as_ref() == Ok(&lines));
            assert!(data == lines && consumed == stream.len());
        }
    }
}

#[test]
fn streams_of_every_level_decode() {
    let lines = lines();
    for level in 1..=9 {
        let stream = compress(&lines, Level::new(level).unwrap());
        assert_eq!(Format::detect(&stream), Some(Format::Bzip2));
        let data = decompress(&stream, &DecodeOptions::default());
        assert!(data.as_ref() == Ok(&lines), "{level}");
    }
    // bzip2 needs more bytes at its default level, which is 9 as well.
    let [(_, bzip2), ..] = STREAMS;
    assert!(compress(&lines, Level::DEFAULT).len() < bzip2.len());
}

#[test]
fn damaged_streams_are_errors() {
    let [(_, stream), ..] = STREAMS;
    let decode = |stream: &[u8]| decompress(stream, &DecodeOptions::default());
    for len in [0, 1, 4, 10, 14, 1000, stream.len() - 1] {
        assert_eq!(decode(&stream[..len]), Err(DecodeError::Truncated));
    }
    let changed = |at: usize| {
        let mut stream = stream.to_vec();
        stream[at] ^= 1;
        decode(&stream)
    };
    let invalid = |error| Err(DecodeError::Bzip2(error));
    assert_eq!(changed(1), invalid(FormatError::InvalidHeader));
    assert_eq!(changed(4), invalid(FormatError::InvalidBlockHeader));
    // The checksum of the first block, and that of the stream.
    for at in [10, stream.len() - 2] {
        assert!(matches!(
            changed(at),
            Err(DecodeError::ChecksumMismatch { .. })
        ));
    }
}

#[cfg(feature = "std")]
#[test]
fn a_reader_leaves_what_follows_the_first_stream() {
    use std::io::{ErrorKind, Read};
    use titanium_press::io::DecodeReader;

    let lines = lines();
    let [(_, stream), .., (_, streams)] = STREAMS;
    let mut data = Vec::new();
    let mut reader = DecodeReader::new(streams, Decoder::new());
    reader.read_to_end(&mut data).unwrap();
    assert!(data == lines);

    let input = [stream, b"rest"].concat();
    let decoder = Decoder::with_options(one_stream());
    let mut reader = DecodeReader::new(&input[..], decoder);
    data.clear();
    reader.read_to_end(&mut data).unwrap();
    assert!(data == lines);
    assert_eq!(reader.into_inner(), b"rest");

    for (input, kind) in [
        (&input[..], ErrorKind::InvalidData),
        (&input[..1000], ErrorKind::UnexpectedEof),
    ] {
        let mut reader = DecodeReader::new(input, Decoder::new());
        let error = reader.read_to_end(&mut data).unwrap_err();
        assert_eq!(error.kind(), kind);
    }
}

#[cfg(feature = "std")]
#[test]
fn several_threads_give_the_result_of_one() {
    use std::num::NonZeroUsize;
    use titanium_press::bzip2::decompress_parallel;

    // An input of 48 blocks.
    let input = STREAMS.map(|(_, stream)| stream.repeat(3)).concat();
    let data = lines().repeat(12);
    let options = DecodeOptions::default();
    assert!(decompress(&input, &options).as_ref() == Ok(&data));
    let limit = |max| DecodeOptions {
        max_output: Some(max),
        ..options
    };
    let mut inputs = vec![
        (input.clone(), options),
        (input.clone(), limit(data.len() as u64)),
        (input.clone(), limit(data.len() as u64 - 1)),
        (input.clone(), limit(1_000_000)),
        (input.clone(), one_stream()),
        (input[..input.len() - 1].to_vec(), options),
    ];
    for at in [5, 14, 5000, 66_666] {
        let mut damaged = input.clone();
        damaged[at] ^= 4;
        inputs.push((damaged, options));
    }
    for (i, (input, options)) in inputs.iter().enumerate() {
        let one = decompress(input, options);
        for threads in [2, 5] {
            let threads = NonZeroUsize::new(threads).unwrap();
            let several = decompress_parallel(input, options, threads);
            assert!(several == one, "{i} {threads}");
        }
    }
}

#[cfg(feature = "std")]
#[test]
fn what_a_writer_compresses_reads_back() {
    use std::io::{Read, Write};
    use titanium_press::bzip2::Encoder;
    use titanium_press::io::{DecodeReader, EncodeWriter};

    let lines = lines();
    let mut writer = EncodeWriter::new(Vec::new(), Encoder::new(Level::FASTEST));
    let (first, second) = lines.split_at(100_000);
    writer.write_all(first).unwrap();
    writer.flush().unwrap();
    // All data so far is in the sink.
    let options = DecodeOptions::default();
    assert!(decompress(writer.get_ref(), &options).unwrap() == first);
    writer.write_all(second).unwrap();
    let stream = writer.finish().unwrap();

    let mut data = Vec::new();
    let mut reader = DecodeReader::new(&stream[..], Decoder::new());
    reader.read_to_end(&mut data).unwrap();
    assert!(data == lines);
}
