//! LZ4 frames: titanium-press on one and on several threads, against the
//! same work without a joint, and on one thread against liblz4 (C) and
//! lz4_flex.

use std::io::{Read, Write};
use std::num::NonZeroUsize;
use std::path::Path;
use std::{env, process, ptr};

use lz4_flex::frame::{self, FrameDecoder, FrameEncoder, FrameInfo};
use lz4_sys as c;
use titanium_press::lz4::{self, BlockSize, DecodeOptions, EncodeOptions, Level};

use super::{Case, Output, Plan, Work, apart};
use crate::load;

const USAGE: &str = "usage: titanium-press-bench --lz4 N[,N]... \
    [--levels L[,L]...] [--frames SIZE[-linked][-content][,...]] \
    [--rounds N] [--peers] PATH...";

/// The input of one unit of the work without a joint.
const UNIT: usize = 1 << 20;

/// The kind of a frame: its name and the options for it.
struct Kind {
    name: String,
    options: EncodeOptions,
}

impl Kind {
    /// The kind called `name`: the size of the blocks, `-linked` if they
    /// are, and `-content` for a checksum of the content.
    fn new(name: &str) -> Option<Self> {
        let mut parts = name.split('-');
        let block_size = match parts.next()? {
            "64K" => BlockSize::KiB64,
            "256K" => BlockSize::KiB256,
            "1M" => BlockSize::MiB1,
            "4M" => BlockSize::MiB4,
            _ => return None,
        };
        let mut options = EncodeOptions {
            block_size,
            ..EncodeOptions::default()
        };
        for part in parts {
            match part {
                "linked" => options.linked_blocks = true,
                "content" => options.content_checksum = true,
                _ => return None,
            }
        }
        let name = name.into();
        Some(Self { name, options })
    }
}

pub(crate) fn run() {
    let mut threads = Vec::new();
    let mut levels = vec![1, 9];
    let mut kinds = "4M".to_owned();
    let mut rounds = 5;
    let mut peers = false;
    let mut paths = Vec::new();
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--lz4" => threads = numbers(args.next()),
            "--levels" => levels = numbers(args.next()),
            "--frames" => kinds = args.next().unwrap_or_else(|| usage()),
            "--rounds" => rounds = numbers(args.next())[0].max(1),
            "--peers" => peers = true,
            _ if arg.starts_with("--") => usage(),
            _ => paths.push(arg),
        }
    }
    let threads: Vec<NonZeroUsize> = threads.into_iter().filter_map(NonZeroUsize::new).collect();
    let levels: Vec<Level> = levels
        .into_iter()
        .filter_map(|l| Level::new(l.try_into().ok()?))
        .collect();
    let kinds: Option<Vec<Kind>> = kinds.split(',').map(Kind::new).collect();
    let kinds = kinds.unwrap_or_else(|| usage());
    if threads.is_empty() || paths.is_empty() {
        usage();
    }
    let plan = |threads| Plan {
        threads,
        levels: None,
        frame_sizes: Vec::new(),
        block_budgets: Vec::new(),
        rounds,
        paths: Vec::new(),
    };
    let (many, one) = (plan(threads), plan(vec![NonZeroUsize::MIN]));
    println!(
        "input,bytes,codec,operation,frame,level,compressed,threads,\
         call_ms,call_best_ms,apart_ms,apart_best_ms,rounds"
    );
    for path in &paths {
        let name = Path::new(path)
            .file_name()
            .map_or(path.clone(), |name| name.to_string_lossy().into_owned());
        let data: Vec<u8> = load(&[path.into()])
            .into_iter()
            .flat_map(|input| input.data)
            .collect();
        for kind in &kinds {
            for &level in &levels {
                let options = EncodeOptions {
                    level,
                    ..kind.options
                };
                let ours = ours(&data, &options);
                for (codec, operation, size, call, apart) in ours {
                    let case = case(&data, [codec, operation], (kind, level, size), call, apart);
                    many.measure(&name, &case);
                }
                if !peers {
                    continue;
                }
                for (codec, operation, size, call) in others(&data, &options) {
                    let case = case(&data, [codec, operation], (kind, level, size), call, None);
                    one.measure(&name, &case);
                }
            }
        }
    }
}

fn usage() -> ! {
    eprintln!("{USAGE}");
    process::exit(2)
}

fn numbers(list: Option<String>) -> Vec<usize> {
    let numbers = list.map(|list| list.split(',').map(str::parse).collect());
    match numbers {
        Some(Ok(numbers)) => numbers,
        _ => usage(),
    }
}

/// What to measure for `data`. The name fills the columns of the table from
/// the codec to the compressed size.
fn case<'a>(
    data: &[u8],
    [codec, operation]: [&str; 2],
    (kind, level, size): (&Kind, Level, usize),
    call: Work<'a>,
    apart: Option<Work<'a>>,
) -> Case<'a> {
    let (kind, level) = (&kind.name, level.get());
    Case {
        name: format!("{codec},{operation},{kind},{level},{size}"),
        bytes: data.len(),
        call,
        apart,
    }
}

type Ours<'a> = (&'a str, &'a str, usize, Work<'a>, Option<Work<'a>>);

/// Compression and decompression by titanium-press.
fn ours<'a>(data: &'a [u8], options: &EncodeOptions) -> [Ours<'a>; 2] {
    let options = *options;
    let decoding = DecodeOptions::default();
    let frame = lz4::compress(data, &options);
    assert!(lz4::decompress(&frame, &decoding).as_deref() == Ok(data));
    let many = NonZeroUsize::MIN.saturating_add(3);
    assert!(lz4::compress_parallel(data, &options, many) == frame);
    assert!(lz4::decompress_parallel(&frame, &decoding, many).as_deref() == Ok(data));
    let size = frame.len();
    let units: Vec<Vec<u8>> = (data.chunks(UNIT))
        .map(|unit| lz4::compress(unit, &options))
        .collect();
    let compress =
        move |threads| -> Output { Box::new(lz4::compress_parallel(data, &options, threads)) };
    let compress_apart = move |threads| {
        apart(threads, data.len().div_ceil(UNIT), |(), unit| {
            let rest = &data[unit * UNIT..];
            lz4::compress(&rest[..rest.len().min(UNIT)], &options)
        })
    };
    let decompress = move |threads| -> Output {
        let out = lz4::decompress_parallel(&frame, &decoding, threads);
        Box::new(out.expect("decode the frame"))
    };
    let decompress_apart = move |threads| {
        apart(threads, units.len(), |(), unit| {
            lz4::decompress(&units[unit], &decoding).expect("decode a unit")
        })
    };
    let codec = "titanium-press";
    [
        (
            codec,
            "compress",
            size,
            Box::new(compress),
            Some(Box::new(compress_apart)),
        ),
        (
            codec,
            "decompress",
            size,
            Box::new(decompress),
            Some(Box::new(decompress_apart)),
        ),
    ]
}

type Other<'a> = (&'a str, &'a str, usize, Work<'a>);

/// Compression by the other codecs with the same options, and decompression
/// of what titanium-press gives. lz4_flex has one level, like level 1.
fn others<'a>(data: &'a [u8], options: &EncodeOptions) -> Vec<Other<'a>> {
    let options = *options;
    let frame = lz4::compress(data, &options);
    let size = frame.len();
    let mut works: Vec<Other<'a>> = Vec::new();

    let out = c_compress(data, &options);
    assert!(lz4::decompress(&out, &DecodeOptions::default()).as_deref() == Ok(data));
    let compress = move |_| -> Output { Box::new(c_compress(data, &options)) };
    works.push(("liblz4", "compress", out.len(), Box::new(compress)));
    if options.level == Level::new(1).expect("a level") {
        let out = flex_compress(data, &options);
        assert!(lz4::decompress(&out, &DecodeOptions::default()).as_deref() == Ok(data));
        let compress = move |_| -> Output { Box::new(flex_compress(data, &options)) };
        works.push(("lz4_flex", "compress", out.len(), Box::new(compress)));
    }

    let len = data.len();
    assert!(c_decompress(&frame, len) == data);
    assert!(flex_decompress(&frame, len) == data);
    let copy = frame.clone();
    let decompress = move |_| -> Output { Box::new(c_decompress(&copy, len)) };
    works.push(("liblz4", "decompress", size, Box::new(decompress)));
    let decompress = move |_| -> Output { Box::new(flex_decompress(&frame, len)) };
    works.push(("lz4_flex", "decompress", size, Box::new(decompress)));
    works
}

/// `code`, unless it stands for an error of liblz4.
fn checked(code: usize) -> usize {
    // SAFETY: the function looks at the number only.
    assert!(unsafe { c::LZ4F_isError(code) } == 0, "liblz4: {code:#x}");
    code
}

fn c_compress(data: &[u8], options: &EncodeOptions) -> Vec<u8> {
    let flag = |set| {
        if set {
            c::BlockChecksum::BlockChecksumEnabled
        } else {
            c::BlockChecksum::NoBlockChecksum
        }
    };
    let preferences = c::LZ4FPreferences {
        frame_info: c::LZ4FFrameInfo {
            block_size_id: match options.block_size {
                BlockSize::KiB64 => c::BlockSize::Max64KB,
                BlockSize::KiB256 => c::BlockSize::Max256KB,
                BlockSize::MiB1 => c::BlockSize::Max1MB,
                BlockSize::MiB4 => c::BlockSize::Max4MB,
            },
            block_mode: if options.linked_blocks {
                c::BlockMode::Linked
            } else {
                c::BlockMode::Independent
            },
            content_checksum_flag: if options.content_checksum {
                c::ContentChecksum::ChecksumEnabled
            } else {
                c::ContentChecksum::NoChecksum
            },
            frame_type: c::FrameType::Frame,
            content_size: data.len() as u64,
            dict_id: 0,
            block_checksum_flag: flag(options.block_checksums),
        },
        compression_level: options.level.get().into(),
        auto_flush: 0,
        favor_dec_speed: 0,
        reserved: [0; 3],
    };
    let mut context = c::LZ4FCompressionContext(ptr::null_mut());
    // SAFETY: the pointers and lengths are those of the live `data` and of
    // the free room of `out`. The context is used between its creation and
    // its release only, and `set_len` counts bytes that liblz4 has written.
    unsafe {
        checked(c::LZ4F_createCompressionContext(
            &mut context,
            c::LZ4F_VERSION,
        ));
        // The header takes at most 19 bytes.
        let room = 19 + checked(c::LZ4F_compressBound(data.len(), &preferences));
        let mut out = Vec::<u8>::with_capacity(room);
        let to = out.as_mut_ptr();
        let mut len = checked(c::LZ4F_compressBegin(context, to, room, &preferences));
        len += checked(c::LZ4F_compressUpdate(
            context,
            to.add(len),
            room - len,
            data.as_ptr(),
            data.len(),
            ptr::null(),
        ));
        len += checked(c::LZ4F_compressEnd(
            context,
            to.add(len),
            room - len,
            ptr::null(),
        ));
        out.set_len(len);
        checked(c::LZ4F_freeCompressionContext(context));
        out
    }
}

/// Decodes a frame of `len` bytes.
fn c_decompress(frame: &[u8], len: usize) -> Vec<u8> {
    let mut context = c::LZ4FDecompressionContext(ptr::null_mut());
    let mut out = Vec::<u8>::with_capacity(len);
    // SAFETY: as in `c_compress`.
    unsafe {
        checked(c::LZ4F_createDecompressionContext(
            &mut context,
            c::LZ4F_VERSION,
        ));
        let (mut read, mut written) = (0, 0);
        loop {
            let (mut to, mut from) = (len - written, frame.len() - read);
            let hint = checked(c::LZ4F_decompress(
                context,
                out.as_mut_ptr().add(written),
                &mut to,
                frame.as_ptr().add(read),
                &mut from,
                ptr::null(),
            ));
            (read, written) = (read + from, written + to);
            if hint == 0 {
                break;
            }
            assert!(from + to > 0, "liblz4 is stuck");
        }
        assert_eq!((read, written), (frame.len(), len));
        out.set_len(len);
        checked(c::LZ4F_freeDecompressionContext(context));
    }
    out
}

fn flex_compress(data: &[u8], options: &EncodeOptions) -> Vec<u8> {
    let info = FrameInfo::new()
        .block_size(match options.block_size {
            BlockSize::KiB64 => frame::BlockSize::Max64KB,
            BlockSize::KiB256 => frame::BlockSize::Max256KB,
            BlockSize::MiB1 => frame::BlockSize::Max1MB,
            BlockSize::MiB4 => frame::BlockSize::Max4MB,
        })
        .block_mode(if options.linked_blocks {
            frame::BlockMode::Linked
        } else {
            frame::BlockMode::Independent
        })
        .block_checksums(options.block_checksums)
        .content_checksum(options.content_checksum)
        .content_size(Some(data.len() as u64));
    let mut encoder = FrameEncoder::with_frame_info(info, Vec::new());
    encoder.write_all(data).expect("compress with lz4_flex");
    encoder.finish().expect("compress with lz4_flex")
}

/// Decodes a frame of `len` bytes.
fn flex_decompress(frame: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    (FrameDecoder::new(frame).read_to_end(&mut out)).expect("decode with lz4_flex");
    out
}
