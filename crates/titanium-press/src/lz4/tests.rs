//! Tests of the frame decoders against frames that are built here, whose
//! data is known, and against a few of the `lz4` tool.

use super::block::{MAX_CODE, MAX_DISTANCE, MIN_MATCH};
use super::*;
use crate::checksum::Xxh32;
use crate::deflate::{DecodeError, Status};

/// A small generator of numbers that look random.
#[derive(Clone)]
pub(super) struct Random(pub(super) u64);

impl Random {
    pub(super) fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 16) % n as u64) as usize
    }
}

/// Writes frames and keeps their data.
#[derive(Clone, Default)]
pub(super) struct Frames {
    pub(super) stream: Vec<u8>,
    pub(super) data: Vec<u8>,
    header: Header,
    /// Where the output of the frame and the bytes of the block start.
    start: usize,
    block: Vec<u8>,
    block_start: usize,
}

impl Frames {
    pub(super) fn begin(&mut self, header: Header) {
        let flags = [
            (true, 6),
            (!header.linked_blocks, 5),
            (header.block_checksums, 4),
            (header.content_size.is_some(), 3),
            (header.content_checksum, 2),
        ];
        let flg = flags.iter().map(|&(set, bit)| u8::from(set) << bit).sum();
        let mut descriptor = vec![flg, header.block_size.code() << 4];
        if let Some(size) = header.content_size {
            descriptor.extend_from_slice(&size.to_le_bytes());
        }
        self.descriptor(&descriptor);
        self.header = header;
        self.start = self.data.len();
        self.block_start = self.start;
    }

    /// Writes the magic number, the descriptor and its checksum.
    fn descriptor(&mut self, descriptor: &[u8]) {
        self.stream.extend_from_slice(&[0x04, 0x22, 0x4D, 0x18]);
        self.stream.extend_from_slice(descriptor);
        let checksum = Xxh32::checksum(descriptor);
        self.stream.push((checksum >> 8) as u8);
    }

    fn length(&mut self, mut rest: usize) {
        while rest >= 255 {
            self.block.push(255);
            rest -= 255;
        }
        self.block.push(rest as u8);
    }

    /// Adds a sequence to the block, the last one without a match.
    pub(super) fn sequence(&mut self, literals: &[u8], copy: Option<(usize, usize)>) {
        let run = literals.len();
        let code = copy.map_or(0, |(_, len)| len - MIN_MATCH);
        self.block
            .push((run.min(MAX_CODE) << 4 | code.min(MAX_CODE)) as u8);
        if run >= MAX_CODE {
            self.length(run - MAX_CODE);
        }
        self.block.extend_from_slice(literals);
        self.data.extend_from_slice(literals);
        let Some((distance, len)) = copy else { return };
        self.block
            .extend_from_slice(&(distance as u16).to_le_bytes());
        if code >= MAX_CODE {
            self.length(code - MAX_CODE);
        }
        for _ in 0..len {
            let byte = self.data.get(self.data.len().wrapping_sub(distance));
            self.data.push(byte.copied().unwrap_or(0));
        }
    }

    pub(super) fn end_block(&mut self) {
        let block = core::mem::take(&mut self.block);
        self.write_block(block.len() as u32, &block);
    }

    /// Adds a block of stored data.
    pub(super) fn stored(&mut self, data: &[u8]) {
        self.data.extend_from_slice(data);
        self.write_block(data.len() as u32 | 1 << 31, data);
    }

    fn write_block(&mut self, size: u32, bytes: &[u8]) {
        self.stream.extend_from_slice(&size.to_le_bytes());
        self.stream.extend_from_slice(bytes);
        if self.header.block_checksums {
            let checksum = Xxh32::checksum(bytes);
            self.stream.extend_from_slice(&checksum.to_le_bytes());
        }
        self.block_start = self.data.len();
    }

    pub(super) fn end(&mut self) {
        self.stream.extend_from_slice(&[0; 4]);
        if self.header.content_checksum {
            let checksum = Xxh32::checksum(&self.data[self.start..]);
            self.stream.extend_from_slice(&checksum.to_le_bytes());
        }
    }

    fn skippable(&mut self, kind: u8, data: &[u8]) {
        self.stream
            .extend_from_slice(&[0x50 | kind, 0x2A, 0x4D, 0x18]);
        self.stream
            .extend_from_slice(&(data.len() as u32).to_le_bytes());
        self.stream.extend_from_slice(data);
    }

    /// Adds `count` blocks of random sequences.
    fn random_blocks(&mut self, random: &mut Random, count: usize) {
        for _ in 0..count {
            if random.below(6) == 0 {
                let len = random.below(3000);
                let data: Vec<u8> = (0..len).map(|_| random.below(256) as u8).collect();
                self.stored(&data);
                continue;
            }
            for _ in 0..random.below(300) {
                let literals = random_len(random, 0);
                let literals: Vec<u8> = (0..literals).map(|_| random.below(5) as u8).collect();
                let from = if self.header.linked_blocks {
                    self.start
                } else {
                    self.block_start
                };
                let len = random_len(random, MIN_MATCH);
                let made = self.data.len() + literals.len() - from;
                let room = self.header.block_size.bytes() + self.block_start - self.data.len();
                if made == 0 || literals.len() + len + 100 > room {
                    continue;
                }
                let near = [1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 40];
                let distance = match random.below(4) {
                    0 => near[random.below(near.len())],
                    1 => MAX_DISTANCE - random.below(3),
                    _ => 1 + random.below(made),
                };
                self.sequence(&literals, Some((distance.min(made).min(MAX_DISTANCE), len)));
            }
            let rest: Vec<u8> = (0..random.below(40)).map(|i| i as u8).collect();
            self.sequence(&rest, None);
            self.end_block();
        }
    }
}

/// Mostly a short length, now and then one of several bytes.
fn random_len(random: &mut Random, least: usize) -> usize {
    least
        + match random.below(20) {
            0 => random.below(1200),
            1 => [14, 15, 16, 269, 270, 271][random.below(6)],
            2..6 => random.below(40),
            _ => random.below(15),
        }
}

/// Headers with every option.
fn headers() -> impl Iterator<Item = Header> {
    (0..16).map(|bits| Header {
        block_size: BlockSize::KiB64,
        linked_blocks: bits & 1 != 0,
        block_checksums: bits & 2 != 0,
        content_checksum: bits & 4 != 0,
        content_size: (bits & 8 != 0).then_some(0),
    })
}

fn decode(stream: &[u8]) -> Result<Vec<u8>, DecodeError> {
    decompress(stream, &DecodeOptions::default())
}

/// Decodes with the streaming decoder in pieces of these sizes, and gives
/// the result that the one-shot decoder should have.
fn decode_split(
    stream: &[u8],
    options: DecodeOptions,
    input: usize,
    output: usize,
) -> Result<Vec<u8>, DecodeError> {
    let mut decoder = Decoder::with_options(options);
    let mut data = Vec::new();
    let mut out = vec![0; output];
    let mut ip = 0;
    loop {
        let end = stream.len().min(ip + input);
        let progress = match decoder.decompress(&stream[ip..end], &mut out) {
            Ok(progress) => progress,
            Err(error) => {
                let again = decoder.decompress(&stream[ip..end], &mut out);
                assert_eq!(again, Err(error.clone()));
                return Err(error);
            }
        };
        ip += progress.consumed;
        data.extend_from_slice(&out[..progress.produced]);
        assert_eq!(decoder.total_out(), data.len() as u64);
        match progress.status {
            Status::NeedsOutput => assert_eq!(progress.produced, output),
            Status::NeedsInput => assert_eq!(ip, end),
            Status::Done => assert!(decoder.is_done()),
        }
        if progress.status != Status::NeedsOutput && ip == stream.len() {
            return if decoder.is_done() {
                Ok(data)
            } else {
                Err(DecodeError::Truncated)
            };
        }
        if !decoder.accepts_input() {
            return Err(DecodeError::TrailingData);
        }
    }
}

/// Checks that jobs of several lengths on several threads give `expected`.
#[cfg(feature = "std")]
fn check_jobs(stream: &[u8], options: DecodeOptions, expected: &Result<Vec<u8>, DecodeError>) {
    for (threads, job_room) in [(2, 1), (3, 5000), (2, 100_000)] {
        let result = parallel::decode(stream, &options, threads, job_room);
        assert!(result == *expected, "jobs of {job_room} bytes");
    }
}

#[cfg(not(feature = "std"))]
fn check_jobs(_: &[u8], _: DecodeOptions, _: &Result<Vec<u8>, DecodeError>) {}

/// Checks that every way to decode `stream` gives `expected`.
fn check(stream: &[u8], options: DecodeOptions, expected: &Result<Vec<u8>, DecodeError>) {
    assert!(decompress(stream, &options) == *expected);
    check_jobs(stream, options, expected);
    for (input, output) in [
        (1, 100_000),
        (usize::MAX / 2, 1),
        (7, 13),
        (4096, 300),
        (usize::MAX / 2, 70_000),
    ] {
        assert!(decode_split(stream, options, input, output) == *expected);
    }
}

#[test]
fn random_frames_decode_to_their_data() {
    let mut random = Random(0x1234_5678_9ABC_DEF1);
    let mut far = 0;
    for mut header in headers().chain(headers()) {
        // The content size is known only after the blocks.
        let mut blocks = Frames {
            header,
            ..Frames::default()
        };
        blocks.random_blocks(&mut random.clone(), 12);
        header.content_size = header.content_size.map(|_| blocks.data.len() as u64);
        let mut frames = Frames::default();
        frames.begin(header);
        frames.random_blocks(&mut random, 12);
        frames.end();
        far += usize::from(frames.data.len() > MAX_DISTANCE);
        assert_eq!(frames.data, blocks.data);
        let data = Ok(frames.data);
        check(&frames.stream, DecodeOptions::default(), &data);
        let mut decoder = Decoder::new();
        let _ = decoder.decompress(&frames.stream, &mut []);
        assert_eq!(decoder.header(), Some(&header));
    }
    assert!(far > 5, "{far}");
}

/// Three frames, one of them empty, with skippable frames around them.
fn several_frames() -> Frames {
    let mut random = Random(77);
    let mut frames = Frames::default();
    frames.skippable(3, b"before");
    for (i, header) in headers().skip(3).step_by(3).take(3).enumerate() {
        frames.begin(Header {
            content_size: None,
            ..header
        });
        frames.random_blocks(&mut random, 2 * (i % 2));
        frames.end();
        frames.skippable(15, &[0; 9][..i * 4]);
    }
    frames
}

#[test]
fn frames_follow_each_other() {
    let Frames {
        mut stream, data, ..
    } = several_frames();
    let all = DecodeOptions::default();
    check(&stream, all, &Ok(data));
    // Only skippable frames: no data.
    check(&stream[..14], all, &Ok(Vec::new()));
    stream.push(0x05);
    check(&stream, all, &Err(DecodeError::TrailingData));
    // Not even the start of a magic number.
    *stream.last_mut().unwrap() = 0x50;
    stream.push(0x2B);
    check(&stream, all, &Err(DecodeError::TrailingData));
}

#[test]
fn one_frame_only() {
    let one = DecodeOptions {
        multi_frame: false,
        ..DecodeOptions::default()
    };
    let mut frames = Frames::default();
    frames.skippable(0, b"xyz");
    frames.begin(Header::default());
    frames.sequence(b"data", None);
    frames.end_block();
    frames.end();
    check(&frames.stream, one, &Ok(b"data".to_vec()));
    let len = frames.stream.len();
    frames.stream.extend_from_slice(b"rest");
    check(&frames.stream, one, &Err(DecodeError::TrailingData));
    let mut decoder = Decoder::with_options(one);
    let progress = decoder.decompress(&frames.stream, &mut [0; 9]).unwrap();
    assert_eq!((progress.consumed, progress.status), (len, Status::Done));
    assert!(decoder.is_done() && !decoder.accepts_input());
    decoder.reset();
    assert!(decoder.accepts_input() && decoder.header().is_none());
    assert_eq!(decoder.total_out(), 0);
}

#[test]
fn every_prefix_is_truncated_and_every_limit_is_exact() {
    let frames = several_frames();
    // The ends of frames, where a prefix is complete.
    let mut decoder = Decoder::new();
    let mut out = vec![0; frames.data.len()];
    let mut op = 0;
    for (at, byte) in frames.stream.iter().enumerate().take(4000) {
        let expected = decode(&frames.stream[..at]);
        assert_eq!(expected.is_ok(), decoder.is_done() && at > 0, "{at}");
        if at % 5 == 0 {
            check_jobs(&frames.stream[..at], DecodeOptions::default(), &expected);
        }
        let progress = decoder.decompress(&[*byte], &mut out[op..]).unwrap();
        op += progress.produced;
    }
    let len = frames.data.len();
    for limit in (0..40)
        .chain(len - 20..len + 3)
        .chain((0..len).step_by(997))
    {
        let options = DecodeOptions {
            max_output: Some(limit as u64),
            ..DecodeOptions::default()
        };
        let expected = if limit < len {
            Err(DecodeError::OutputLimit)
        } else {
            Ok(frames.data.clone())
        };
        assert!(decompress(&frames.stream, &options) == expected, "{limit}");
        assert!(decode_split(&frames.stream, options, 100, 333) == expected);
        check_jobs(&frames.stream, options, &expected);
    }
}

/// A frame of independent 64 KiB blocks with one block.
fn one_block(build: impl FnOnce(&mut Frames)) -> Vec<u8> {
    let mut frames = Frames::default();
    frames.begin(Header {
        block_size: BlockSize::KiB64,
        ..Header::default()
    });
    build(&mut frames);
    frames.end();
    frames.stream
}

#[test]
fn malformed_frames_are_errors() {
    let raw = |bytes: &[u8]| one_block(|f| f.write_block(bytes.len() as u32, bytes));
    let descriptor = |bytes: &[u8]| {
        let mut frames = Frames::default();
        frames.descriptor(bytes);
        frames.stream.extend_from_slice(&[0; 4]);
        frames.stream
    };
    let sized = |size: u64| {
        let mut frames = Frames::default();
        frames.begin(Header {
            content_size: Some(size),
            ..Header::default()
        });
        frames.stored(b"12345");
        frames.end();
        frames.stream
    };
    let mut wrong = Frames::default();
    wrong.begin(Header {
        block_checksums: true,
        content_checksum: true,
        ..Header::default()
    });
    wrong.stored(b"12345");
    wrong.end();
    let flip = |at: usize| {
        let mut stream = wrong.stream.clone();
        let at = if at > 1000 {
            stream.len() - (usize::MAX - at) - 1
        } else {
            at
        };
        stream[at] ^= 1;
        stream
    };
    let hash = Xxh32::checksum(b"12345");
    let mismatch = DecodeError::ChecksumMismatch {
        expected: hash ^ 1,
        actual: hash,
    };
    let many = BlockSize::KiB64.bytes();
    let long = |len: usize| {
        let mut bytes = vec![255; 1 + (len - 15) / 255];
        bytes[0] = 0xF0;
        bytes.push(((len - 15) % 255) as u8);
        bytes.resize(bytes.len() + len, b'x');
        bytes
    };
    use FormatError::*;
    let cases: Vec<(Vec<u8>, DecodeError)> = vec![
        (b"\x03".to_vec(), NotLz4.into()),
        (b"\x04\x22\x4D\x19".to_vec(), NotLz4.into()),
        // A legacy frame.
        (b"\x02\x21\x4C\x18".to_vec(), NotLz4.into()),
        (descriptor(&[0x20, 0x70]), UnsupportedVersion.into()),
        (descriptor(&[0xA0, 0x70]), UnsupportedVersion.into()),
        (descriptor(&[0x62, 0x70]), ReservedBits.into()),
        (descriptor(&[0x60, 0xF0]), ReservedBits.into()),
        (descriptor(&[0x60, 0x71]), ReservedBits.into()),
        (descriptor(&[0x60, 0x30]), InvalidBlockSize.into()),
        (
            descriptor(&[0x61, 0x70, 0x78, 0x56, 0x34, 0x12]),
            DecodeError::DictionaryRequired { id: 0x1234_5678 },
        ),
        (
            sized(4),
            ContentSizeMismatch {
                expected: 4,
                actual: 5,
            }
            .into(),
        ),
        (
            sized(1 << 60),
            ContentSizeMismatch {
                expected: 1 << 60,
                actual: 5,
            }
            .into(),
        ),
        // The stored bytes, their checksum and that of the content.
        (
            flip(12),
            DecodeError::ChecksumMismatch {
                expected: hash,
                actual: Xxh32::checksum(b"13345"),
            },
        ),
        (flip(16), mismatch.clone()),
        (flip(usize::MAX - 3), mismatch),
        (
            one_block(|f| f.stored(&vec![0; many + 1])),
            BlockTooLong.into(),
        ),
        (raw(&vec![0; many + 1]), BlockTooLong.into()),
        // Ends after a token, a literal length, inside of literals, after
        // literals and a byte of a distance, after a distance, a match
        // length and a match.
        (raw(&[0x10]), UnfinishedBlock.into()),
        (raw(&[0xF0]), UnfinishedBlock.into()),
        (raw(&[0xF0, 255]), UnfinishedBlock.into()),
        (raw(&[0xF0, 0, 1, 2]), UnfinishedBlock.into()),
        (raw(&[0x20, 1]), UnfinishedBlock.into()),
        (raw(&[0x10, 1, 1]), UnfinishedBlock.into()),
        (raw(&[0x1F, 1, 1, 0]), UnfinishedBlock.into()),
        (raw(&[0x1F, 1, 1, 0, 255]), UnfinishedBlock.into()),
        (raw(&[0x10, 1, 1, 0]), UnfinishedBlock.into()),
        (raw(&[0x10, 1, 0, 0, 0]), ZeroDistance.into()),
        (raw(&[0x00, 1, 0, 0]), DecodeError::DistanceTooFarBack),
        (raw(&[0x10, 1, 2, 0, 0]), DecodeError::DistanceTooFarBack),
        // One byte too many in a run and in a match.
        (raw(&long(many)[..many]), UnfinishedBlock.into()),
        (
            one_block(|f| {
                f.sequence(b"x", Some((1, many)));
                f.sequence(b"", None);
                f.end_block();
            }),
            BlockTooLarge.into(),
        ),
        (
            one_block(|f| {
                f.sequence(b"x", Some((1, many - 8)));
                f.sequence(b"12345678", None);
                f.end_block();
            }),
            BlockTooLarge.into(),
        ),
    ];
    for (stream, error) in cases {
        check(&stream, DecodeOptions::default(), &Err(error));
    }
    // A full block is no error, nor is an empty one.
    let full = one_block(|f| {
        f.sequence(b"x", Some((1, many - 8)));
        f.sequence(b"1234567", None);
        f.end_block();
        f.stored(b"");
        f.sequence(b"", None);
        f.end_block();
    });
    assert_eq!(decode(&full).unwrap().len(), many);
}

#[test]
fn matches_stay_in_their_history() {
    // A distance that leaves the block by a byte is an error only if the
    // blocks are independent, and one before the frame is always one.
    for linked_blocks in [false, true] {
        for distance in 1..=9 {
            let mut frames = Frames::default();
            for _ in 0..2 {
                let header = Header {
                    linked_blocks,
                    ..Header::default()
                };
                frames.begin(header);
                frames.stored(b"abcd");
                frames.sequence(b"efg", Some((distance, 20)));
                frames.sequence(b"", None);
                frames.end_block();
                frames.end();
            }
            let expected = if distance <= if linked_blocks { 7 } else { 3 } {
                Ok(frames.data)
            } else {
                Err(DecodeError::DistanceTooFarBack)
            };
            check(&frames.stream, DecodeOptions::default(), &expected);
        }
    }
}

#[test]
fn long_blocks_take_several_steps() {
    let mut random = Random(41);
    let data: Vec<u8> = (0..400_000).map(|_| random.below(256) as u8).collect();
    let mut frames = Frames::default();
    frames.begin(Header {
        block_size: BlockSize::MiB1,
        block_checksums: true,
        content_checksum: true,
        ..Header::default()
    });
    frames.stored(&data);
    frames.sequence(&data[..200_000], Some((MAX_DISTANCE, 300_000)));
    frames.sequence(&data[..70_000], Some((1, 200_000)));
    frames.sequence(b"12345", None);
    frames.end_block();
    frames.end();
    let expected = Ok(frames.data.clone());
    check(&frames.stream, DecodeOptions::default(), &expected);
    for limit in [131_071, 131_072, 131_073, 400_000, 531_072, 1_170_004] {
        let options = DecodeOptions {
            max_output: Some(limit),
            ..DecodeOptions::default()
        };
        check(&frames.stream, options, &Err(DecodeError::OutputLimit));
    }
}

#[test]
fn damaged_frames_give_the_same_result_in_any_split() {
    let mut random = Random(99);
    for header in headers() {
        let mut frames = Frames::default();
        frames.begin(header);
        frames.random_blocks(&mut random, 2);
        frames.end();
        for _ in 0..40 {
            let mut stream = frames.stream.clone();
            let at = random.below(stream.len());
            stream[at] = random.below(256) as u8;
            let expected = decode(&stream);
            check_jobs(&stream, DecodeOptions::default(), &expected);
            assert!(decode_split(&stream, DecodeOptions::default(), 60, 500) == expected);
            assert!(decode_split(&stream, DecodeOptions::default(), 5000, 70_000) == expected);
        }
    }
}
