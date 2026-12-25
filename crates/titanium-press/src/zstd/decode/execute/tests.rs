//! The copies against single bytes, and the kernels against the portable loop:
//! every kernel that the processor supports must decode every frame, valid or
//! not, to the same output or error.

use std::cell::Cell;

use super::super::block::BlockDecoder;
use super::*;
use crate::zstd::frame::{BLOCK_HEADER, BLOCK_MAX, Block, BlockKind, Header, Parsed, read_header};
use crate::zstd::{
    DecodeOptions, Dictionary, Level, compress, decompress, decompress_with_dictionary,
};

thread_local! {
    /// The kernel for the decoders of this thread: `Some(None)` for the
    /// portable loop, and `None` for what the policy says. Per thread, so that
    /// tests that run at the same time do not share it, unlike the policy.
    pub(super) static FORCED: Cell<Option<Option<Kernel>>> = const { Cell::new(None) };
}

/// What the kernels did ([`counted`]).
#[derive(Clone, Copy, Default)]
struct Counts {
    /// The sequences that the kernel was asked for in its first call for each
    /// block, without the last one. The first call is the one before any
    /// literals are used, so the first sequence needs some.
    asked: usize,
    /// Those that they decoded in it.
    done: usize,
}

thread_local! {
    static COUNTED: Cell<(Option<Kernel>, Counts)> = const {
        Cell::new((None, Counts { asked: 0, done: 0 }))
    };
}

/// The kernel in `COUNTED`, with a count of what it does.
fn counted(
    reader: &mut Reader<'_>,
    progress: &mut Progress,
    literals: &[u8],
    out: &mut [u8],
    window: usize,
) -> Option<Sequence> {
    let (kernel, mut counts) = COUNTED.get();
    let (left, first) = (progress.left, progress.from == 0);
    let pending = kernel.unwrap()(reader, progress, literals, out, window);
    if first {
        counts.asked += left - 1;
        counts.done += left - progress.left;
    }
    COUNTED.set((kernel, counts));
    pending
}

/// Runs `f` with `kernel`, or with the portable loop.
fn with<T>(kernel: Option<Kernel>, f: impl FnOnce() -> T) -> T {
    FORCED.set(Some(kernel));
    let result = f();
    FORCED.set(None);
    result
}

/// Checks that all kernels do with `frame` what the portable loop does, and
/// returns that.
fn check(frame: &[u8], dictionary: Option<&Dictionary>) -> Result<Vec<u8>, DecodeError> {
    let options = DecodeOptions {
        // Damage must not make a frame of many gigabytes.
        max_output: Some(1 << 22),
        ..DecodeOptions::default()
    };
    let decode = || match dictionary {
        Some(dictionary) => decompress_with_dictionary(frame, &options, dictionary),
        None => decompress(frame, &options),
    };
    let expected = with(None, decode);
    for (backend, kernel) in accel::supported(CANDIDATES) {
        assert!(with(Some(kernel), decode) == expected, "{backend}");
    }
    expected
}

/// The blocks of `frame` as [`decode_and_execute`] decodes them, with another
/// window and `room` bytes for all output: where each of them ends, or
/// `None` if the block has to be decoded the other way, and the output. It
/// ends early if that does not work either.
fn blocks(frame: &[u8], window: usize, room: usize) -> (Vec<Option<usize>>, Vec<u8>) {
    let Parsed::Header(Header::Frame(header), mut at) = read_header(frame).unwrap() else {
        panic!("not a frame");
    };
    let history = History {
        before: &[],
        window,
        later: false,
    };
    let mut decoder = BlockDecoder::new();
    let (mut ends, mut out, mut to) = (Vec::new(), vec![0; room], 0);
    loop {
        let block = Block::read(*frame[at..].first_chunk().unwrap(), BLOCK_MAX).unwrap();
        at += BLOCK_HEADER;
        let payload = &frame[at..at + block.payload()];
        at += block.payload();
        let end = match block.kind {
            BlockKind::Raw if to + block.size <= room => {
                out[to..to + block.size].copy_from_slice(payload);
                Some(to + block.size)
            }
            BlockKind::Compressed => {
                let block = decoder.prepare(payload, header.block_max()).unwrap();
                let end = decoder.run(&block, &mut out, to, history);
                ends.push(end);
                end.or_else(|| {
                    let size = decoder.sequences(&block, header.block_max()).unwrap();
                    let out = out.get_mut(..to + size)?;
                    decoder.finish(&block, out, to, history).ok()?;
                    Some(to + size)
                })
            }
            _ => None,
        };
        to = end.unwrap_or(to);
        if block.last || end.is_none() {
            out.truncate(to);
            return (ends, out);
        }
    }
}

/// Checks that all kernels do with the blocks of `frame` what the portable
/// loop does, and returns where they end. A whole decoder would hide it if
/// they fail without need.
fn check_blocks(frame: &[u8], window: usize, room: usize) -> Vec<Option<usize>> {
    let expected = with(None, || blocks(frame, window, room));
    for (backend, kernel) in accel::supported(CANDIDATES) {
        let actual = with(Some(kernel), || blocks(frame, window, room));
        assert_eq!(actual.0, expected.0, "{backend} {window} {room}");
        assert!(actual.1 == expected.1, "{backend} {window} {room}");
    }
    expected.0
}

/// A small generator (xorshift64).
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % limit
    }

    fn noise(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.below(256) as u8).collect()
    }
}

/// Literals and matches of all kinds of lengths, many of them short and close.
fn mixed(random: &mut Random, len: usize) -> Vec<u8> {
    let mut out = random.noise(40);
    while out.len() < len {
        let literals = [0, 0, 3, 17, 40, 200][random.below(6)];
        let literals = random.below(literals + 1);
        out.extend(random.noise(literals));
        let most = [8, 20, 60, out.len()][random.below(4)].min(out.len());
        let offset = random.below(most) + 1;
        let count = [6, 20, 40, 300][random.below(4)];
        for _ in 0..random.below(count) + 4 {
            out.push(out[out.len() - offset]);
        }
    }
    out
}

#[test]
fn kernels_decode_like_the_portable_loop() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    // Miri is slow, so it gets one round.
    for round in 0..if cfg!(miri) { 1 } else { 60 } {
        let len = [3_000, 300, 60_000, 200_000][round % 4];
        let data = mixed(&mut random, len);
        for level in [-20, -1, 1, 3] {
            let frame = compress(&data, Level::new(level).unwrap());
            assert!(check(&frame, None).as_ref() == Ok(&data), "{round} {level}");
            // With all the room that the copies need, and with less.
            check_blocks(&frame, 1 << 30, data.len() + SLACK);
            check_blocks(&frame, 1 << 30, data.len() + SLACK - 1);
            check_blocks(&frame, 1 << 30, data.len() / 2);
            for _ in 0..4 {
                let mut bad = frame.clone();
                for _ in 0..=random.below(3) {
                    let at = random.below(bad.len());
                    bad[at] ^= 1 << random.below(8);
                }
                let _ = check(&bad, None);
            }
        }
    }
}

#[test]
fn kernels_do_almost_all_of_a_block() {
    let mut random = Random(5);
    let len = if cfg!(miri) { 12_000 } else { 100_000 };
    let data = mixed(&mut random, len);
    let frame = compress(&data, Level::new(1).unwrap());
    for (backend, kernel) in accel::supported(CANDIDATES) {
        COUNTED.set((Some(kernel), Counts::default()));
        let (ends, out) = with(Some(counted), || {
            blocks(&frame, 1 << 30, data.len() + SLACK)
        });
        assert!(!ends.contains(&None) && out == data, "{backend}");
        let Counts { asked, done } = COUNTED.get().1;
        // The rest is in the last 45 bytes of the bits.
        assert!(
            done <= asked && done + 60 > asked,
            "{backend} {done} {asked}"
        );
        assert!(asked > 100, "{asked}");
    }
}

#[test]
#[cfg_attr(miri, ignore = "too slow")]
fn kernels_read_many_extra_bits() {
    // More than 31 for the first sequence of the second block, and enough
    // sequences after it.
    let mut random = Random(7);
    let mut data = random.noise(192_000);
    data.extend_from_within(60_000..110_000);
    data.extend(mixed(&mut random, 15_000));
    for level in [-1, 1, 5] {
        let frame = compress(&data, Level::new(level).unwrap());
        assert!(check(&frame, None).as_ref() == Ok(&data), "{level}");
        check_blocks(&frame, 1 << 30, data.len() + SLACK);
    }
}

#[test]
fn kernels_reject_matches_before_the_window() {
    let mut random = Random(11);
    let mut data = random.noise(3_000);
    // One far match, then enough close ones that do not reach it.
    data.extend_from_within(..100);
    data.extend(random.noise(500));
    for _ in 0..60 {
        data.extend(random.noise(10));
        let at = data.len() - 100 - random.below(400);
        data.extend_from_within(at..at + 30);
    }
    let frame = compress(&data, Level::new(3).unwrap());
    let room = data.len() + SLACK;
    assert_eq!(check_blocks(&frame, 3_000, room), [Some(data.len())]);
    assert_eq!(check_blocks(&frame, 2_999, room), [None]);
}

#[test]
#[cfg_attr(miri, ignore = "too slow")]
fn kernels_decode_with_a_dictionary() {
    let dictionary = include_bytes!("../../../../tests/data/zstd/dictionary");
    let frame = include_bytes!("../../../../tests/data/zstd/with-dictionary.zst");
    let dictionary = Dictionary::new(dictionary).unwrap();
    assert!(check(frame, Some(&dictionary)).is_ok());
}

/// Executes one byte at a time.
fn simple(sequences: &[Sequence], literals: &[u8], before: &[u8], out: &mut Vec<u8>) {
    let mut literals = literals.iter();
    for sequence in sequences {
        out.extend(literals.by_ref().take(sequence.literals as usize));
        for _ in 0..sequence.match_len {
            let (at, offset) = (out.len(), sequence.offset as usize);
            out.push(if offset <= at {
                out[at - offset]
            } else {
                before[before.len() + at - offset]
            });
        }
    }
    out.extend(literals);
}

#[test]
fn copies_do_what_single_bytes_do() {
    let literals: Vec<u8> = (0..4000u32).map(|i| ((i * i) >> 3) as u8).collect();
    let before: Vec<u8> = (0..500u32).map(|i| (i * 7 + 13) as u8).collect();
    let lens = [0, 1, 5, 15, 16, 17, 33, 95, 96, 97, 130];
    let offsets = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 31, 40, 100, 200, 400,
    ];
    for (turn, &offset) in offsets.iter().enumerate() {
        for match_len in 3..140 {
            let sequences: Vec<Sequence> = (0..12)
                .map(|i| Sequence {
                    literals: lens[(turn + match_len as usize + i) % lens.len()],
                    match_len: if i % 3 == 0 { 3 + i as u32 } else { match_len },
                    offset: if i % 4 == 1 { 1 + i as u32 } else { offset },
                })
                .collect();
            let count: u32 = sequences.iter().map(|sequence| sequence.literals).sum();
            let count = count as usize + 9;
            let mut expected = Vec::new();
            simple(&sequences, &literals[..count], &before, &mut expected);
            // With and without room after either side.
            for (more, slack) in [(0, 0), (0, SLACK), (SLACK, 0), (SLACK, SLACK), (9, 7)] {
                let mut out = vec![0; expected.len() + slack];
                let history = History {
                    before: &before,
                    window: 1 << 20,
                    later: false,
                };
                execute(
                    &sequences,
                    &literals[..count + more],
                    count,
                    &mut out,
                    0,
                    history,
                )
                .unwrap();
                assert_eq!(out[..expected.len()], expected, "{offset} {match_len}");
            }
        }
    }
}

#[test]
fn matches_stay_within_the_window() {
    let run = |at: u32, offset: u32, before: &[u8], later: bool| {
        let sequence = Sequence {
            literals: at,
            match_len: 3,
            offset,
        };
        let history = History {
            before,
            window: 100,
            later,
        };
        let literals = [7; 200];
        let mut out = [0; 300];
        execute(&[sequence], &literals, at as usize, &mut out, 0, history)
    };
    let far = Err(DecodeError::DistanceTooFarBack);
    // At the start of a frame: all of the output, then the window.
    assert_eq!(run(50, 50, &[], false), Ok(()));
    assert_eq!(run(50, 51, &[], false), far);
    assert_eq!(run(150, 100, &[], false), Ok(()));
    assert_eq!(run(150, 101, &[], false), far);
    // A dictionary is in reach until more than a window is done.
    let dictionary = [1; 60];
    assert_eq!(run(50, 110, &dictionary, false), Ok(()));
    assert_eq!(run(50, 111, &dictionary, false), far);
    assert_eq!(run(100, 160, &dictionary, false), Ok(()));
    assert_eq!(run(101, 101, &dictionary, false), far);
    // Later in the frame there is always a window.
    assert_eq!(run(50, 100, &dictionary, true), Ok(()));
    assert_eq!(run(50, 101, &dictionary, true), far);
    // Not reached: a window that is not all there is still no panic.
    assert_eq!(run(10, 100, &dictionary, true), far);
}
