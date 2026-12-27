//! The `pool` command: a batch of queries for [`titanium_press::pool`].
//!
//! The batch on standard input has a header line for each query, followed by
//! its data:
//!
//! ```text
//! <compress | decompress> <format> <priority> <length of the data>
//! ```
//!
//! No query starts before all of them wait, so the order in which they start
//! depends on their priorities only. The replies on standard output are in
//! that order, each with a header line and its data, the result or the
//! message of the error:
//!
//! ```text
//! <number of the query, from 0> <ok | error> <length of the data>
//! ```
//!
//! With more than one query at a time, the order of the replies is only
//! about that of the starts: each query notes its own.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use titanium_press::deflate::{DecodeError, InflateOptions, Level};
use titanium_press::dictionary::PreparedDictionary;
use titanium_press::io::{DecodeReader, EncodeWriter};
use titanium_press::pool::{
    ContextDecoder, ContextEncoder, ContextPool, Decoding, Encoding, Pool, QueryOptions, QueryPool,
};
use titanium_press::{Format, dcb, dcz};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::runtime::Builder;
use tokio::task::{spawn, yield_now};

/// The part of the module that runs the batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Api {
    /// `Pool`, with whole inputs.
    High,
    /// `QueryPool` for the turn and `ContextPool` for the encoder or
    /// decoder, which works in the asynchronous adapters.
    Low,
}

/// The size of the pieces that the low-level queries write.
const PIECE: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Encode(Encoding),
    Decode(Decoding),
    EncodeDcb,
    DecodeDcb,
    EncodeDcz,
    DecodeDcz,
}

#[derive(Debug, PartialEq, Eq)]
struct Request {
    operation: Operation,
    priority: i64,
    data: Vec<u8>,
}

/// The numbers of the queries, in the order in which they started.
#[derive(Clone, Default)]
struct Starts(Arc<Mutex<Vec<usize>>>);

impl Starts {
    fn push(&self, number: usize) {
        self.lock().push(number);
    }

    fn lock(&self) -> MutexGuard<'_, Vec<usize>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An input of `Pool`, which notes when its query reads it.
struct Input {
    number: usize,
    data: Vec<u8>,
    starts: Starts,
}

impl AsRef<[u8]> for Input {
    fn as_ref(&self) -> &[u8] {
        self.starts.push(self.number);
        &self.data
    }
}

/// Runs the batch of `input` and writes the replies to `output`.
pub(crate) fn run(
    api: Api,
    options: QueryOptions,
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> io::Result<()> {
    let batch = read_batch(input)?;
    let runtime = Builder::new_multi_thread()
        .worker_threads(options.max_running.get())
        .build()?;
    for (number, result) in runtime.block_on(run_batch(api, options, batch))? {
        let (status, data) = match result {
            Ok(data) => ("ok", data),
            Err(message) => ("error", message.into_bytes()),
        };
        writeln!(output, "{number} {status} {}", data.len())?;
        output.write_all(&data)?;
    }
    output.flush()
}

type Reply = (usize, Result<Vec<u8>, String>);

async fn run_batch(api: Api, options: QueryOptions, batch: Vec<Request>) -> io::Result<Vec<Reply>> {
    let dictionary = crate::dictionary()?.prepare();
    let queries = QueryPool::new(options);
    let contexts = ContextPool::default();
    let starts = Starts::default();

    // Holds the queries back until all of them wait.
    let mut held = Vec::new();
    for _ in 0..options.max_running.get() {
        held.push(queries.acquire(0).await.map_err(io::Error::other)?);
    }
    let mut tasks = Vec::new();
    for (number, request) in batch.into_iter().enumerate() {
        let pool = Pool::with_pools(queries.clone(), contexts.clone());
        tasks.push(match api {
            Api::High => spawn(high(
                pool,
                request,
                number,
                starts.clone(),
                dictionary.clone(),
            )),
            Api::Low => spawn(low(
                pool,
                request,
                number,
                starts.clone(),
                dictionary.clone(),
            )),
        });
        // One after another, or equal priorities would have no fixed order.
        while queries.waiting() <= number {
            yield_now().await;
        }
    }
    drop(held);

    let mut results = Vec::new();
    for task in tasks {
        results.push(Some(task.await.map_err(io::Error::other)?));
    }
    let starts = starts.lock();
    let replies: Vec<Reply> = (starts.iter())
        .filter_map(|&number| Some((number, results[number].take()?)))
        .collect();
    // Also if a query was noted twice.
    if starts.len() != results.len() || replies.len() != results.len() {
        return Err(io::Error::other(format!(
            "{} of {} queries started, {} times in all",
            replies.len(),
            results.len(),
            starts.len(),
        )));
    }
    Ok(replies)
}

async fn high(
    pool: Pool,
    request: Request,
    number: usize,
    starts: Starts,
    dictionary: PreparedDictionary,
) -> Result<Vec<u8>, String> {
    let Request {
        operation,
        priority,
        data,
    } = request;
    let input = Input {
        number,
        data,
        starts,
    };
    match operation {
        Operation::Encode(encoding) => pool.encode(encoding, input, priority),
        Operation::Decode(decoding) => pool.decode(decoding, input, priority),
        Operation::EncodeDcb => {
            pool.encode_dcb(dictionary, dcb::EncodeOptions::default(), input, priority)
        }
        Operation::DecodeDcb => pool.decode_dcb(
            dictionary.dictionary().clone(),
            dcb::DecodeOptions::default(),
            input,
            priority,
        ),
        Operation::EncodeDcz => {
            pool.encode_dcz(dictionary, dcz::EncodeOptions::default(), input, priority)
        }
        Operation::DecodeDcz => pool.decode_dcz(
            dictionary.dictionary().clone(),
            dcz::DecodeOptions::default(),
            input,
            priority,
        ),
    }
    .await
    .map_err(|error| error.to_string())
}

async fn low(
    pool: Pool,
    request: Request,
    number: usize,
    starts: Starts,
    dictionary: PreparedDictionary,
) -> Result<Vec<u8>, String> {
    let permit = pool.queries().acquire(request.priority).await;
    let _permit = permit.map_err(|error| error.to_string())?;
    starts.push(number);
    let contexts = pool.contexts();
    let data = &request.data;
    match request.operation {
        Operation::Encode(encoding) => encode(contexts.encoder(encoding), data).await,
        Operation::Decode(decoding) => decode(contexts.decoder(decoding), data).await,
        Operation::EncodeDcb => {
            let encoder = contexts.dcb_encoder(dictionary, dcb::EncodeOptions::default());
            encode(encoder.map_err(|e| e.to_string())?, data).await
        }
        Operation::DecodeDcb => {
            let decoder = contexts.dcb_decoder(
                dictionary.dictionary().clone(),
                dcb::DecodeOptions::default(),
            );
            decode(decoder.map_err(|e| e.to_string())?, data).await
        }
        Operation::EncodeDcz => {
            let encoder = contexts.dcz_encoder(dictionary, dcz::EncodeOptions::default());
            encode(encoder.map_err(|e| e.to_string())?, data).await
        }
        Operation::DecodeDcz => {
            let decoder = contexts.dcz_decoder(
                dictionary.dictionary().clone(),
                dcz::DecodeOptions::default(),
            );
            decode(decoder.map_err(|e| e.to_string())?, data).await
        }
    }
    .map_err(|error| error.to_string())
}

async fn encode(encoder: ContextEncoder, data: &[u8]) -> io::Result<Vec<u8>> {
    let mut writer = EncodeWriter::new(Vec::new(), encoder);
    for piece in data.chunks(PIECE) {
        AsyncWriteExt::write_all(&mut writer, piece).await?;
    }
    writer.shutdown().await?;
    Ok(writer.into_inner())
}

async fn decode(decoder: ContextDecoder, data: &[u8]) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut reader = DecodeReader::new(data, decoder);
    AsyncReadExt::read_to_end(&mut reader, &mut output).await?;
    // As in the `decompress` command.
    if !reader.into_inner().is_empty() {
        return Err(DecodeError::TrailingData.into());
    }
    Ok(output)
}

fn read_batch(input: &mut dyn Read) -> io::Result<Vec<Request>> {
    let mut input = BufReader::new(input);
    let mut batch = Vec::new();
    let mut header = String::new();
    while input.read_line(&mut header)? > 0 {
        let invalid = || {
            let message = format!("query {}: bad header {header:?}", batch.len());
            io::Error::new(io::ErrorKind::InvalidData, message)
        };
        let (operation, priority, len) = parse_header(&header).ok_or_else(invalid)?;
        let mut data = Vec::new();
        (&mut input).take(len).read_to_end(&mut data)?;
        if data.len() as u64 != len {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        batch.push(Request {
            operation,
            priority,
            data,
        });
        header.clear();
    }
    Ok(batch)
}

fn parse_header(header: &str) -> Option<(Operation, i64, u64)> {
    let fields: Vec<&str> = header.strip_suffix('\n')?.split(' ').collect();
    let [operation, format, priority, len] = fields[..] else {
        return None;
    };
    let (level, options) = (Level::DEFAULT, InflateOptions::default());
    let operation = match (operation, format.parse().ok()?) {
        ("compress", Format::Dcb) => Operation::EncodeDcb,
        ("decompress", Format::Dcb) => Operation::DecodeDcb,
        ("compress", Format::Dcz) => Operation::EncodeDcz,
        ("decompress", Format::Dcz) => Operation::DecodeDcz,
        ("compress", Format::Gzip) => Operation::Encode(Encoding::Gzip(level)),
        ("compress", Format::Zlib) => Operation::Encode(Encoding::Zlib(level)),
        ("decompress", Format::Gzip) => Operation::Decode(Decoding::Gzip(options)),
        ("decompress", Format::Zlib) => Operation::Decode(Decoding::Zlib(options)),
        _ => return None,
    };
    Some((operation, priority.parse().ok()?, len.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use titanium_press::pool::PriorityOrder;
    use titanium_press::{gzip, zlib};

    use super::*;

    fn options(order: PriorityOrder, running: usize) -> QueryOptions {
        QueryOptions {
            max_running: NonZeroUsize::new(running).unwrap(),
            order,
            ..QueryOptions::default()
        }
    }

    /// Runs `queries`, each an operation with its format, a priority and the
    /// data, and parses the replies.
    fn replies(
        api: Api,
        options: QueryOptions,
        queries: &[(&str, i64, &[u8])],
    ) -> Vec<(usize, String, Vec<u8>)> {
        let mut input = Vec::new();
        for (operation, priority, data) in queries {
            writeln!(input, "{operation} {priority} {}", data.len()).unwrap();
            input.extend_from_slice(data);
        }
        let mut output = Vec::new();
        run(api, options, &mut &input[..], &mut output).unwrap();

        let mut rest = &output[..];
        let mut replies = Vec::new();
        while !rest.is_empty() {
            let mut header = String::new();
            rest.read_line(&mut header).unwrap();
            let fields: Vec<&str> = header.trim_end().split(' ').collect();
            let (data, next) = rest.split_at(fields[2].parse().unwrap());
            replies.push((
                fields[0].parse().unwrap(),
                fields[1].to_owned(),
                data.to_vec(),
            ));
            rest = next;
        }
        replies
    }

    /// Longer than a piece and than the buffers of the adapters.
    fn sample() -> Vec<u8> {
        (0..300_000u32)
            .map(|i| ((i % 251) ^ (i / 1000)) as u8)
            .collect()
    }

    #[test]
    fn replies_are_in_the_order_of_the_priorities() {
        let priorities = [0, 5, -3, 5, i64::MAX, i64::MIN, 0];
        for api in [Api::High, Api::Low] {
            for (order, expected) in [
                (PriorityOrder::Descending, [4, 1, 3, 0, 6, 2, 5]),
                (PriorityOrder::Ascending, [5, 2, 0, 6, 1, 3, 4]),
            ] {
                let queries = priorities.map(|priority| ("compress gzip", priority, &b"x"[..]));
                let numbers: Vec<_> = (replies(api, options(order, 1), &queries).iter())
                    .map(|reply| reply.0)
                    .collect();
                assert_eq!(numbers, expected, "{api:?} {order:?}");
            }
        }
    }

    #[test]
    fn results_are_those_of_the_one_shot_functions() {
        let data = sample();
        let gzip = gzip::compress(&data, Level::DEFAULT);
        let zlib = zlib::compress(&data, Level::DEFAULT);
        let mut trailing = zlib.clone();
        trailing.push(0);
        let empty = zlib::compress(b"", Level::DEFAULT);
        let queries = [
            ("compress gzip", 0, &data[..]),
            ("decompress gzip", 1, &gzip),
            ("compress zlib", 0, &data),
            ("decompress zlib", -1, &zlib),
            ("compress zlib", 7, b""),
            ("decompress zlib", 0, &zlib[..zlib.len() - 1]),
            ("decompress zlib", 0, &trailing),
        ];
        let truncated = DecodeError::Truncated.to_string();
        let trailing = DecodeError::TrailingData.to_string();
        let expected: [(&str, &[u8]); 7] = [
            ("ok", &gzip),
            ("ok", &data),
            ("ok", &zlib),
            ("ok", &data),
            ("ok", &empty),
            ("error", truncated.as_bytes()),
            ("error", trailing.as_bytes()),
        ];
        for api in [Api::High, Api::Low] {
            for running in [1, 4] {
                let mut replies =
                    replies(api, options(PriorityOrder::Ascending, running), &queries);
                replies.sort();
                assert_eq!(replies.len(), expected.len());
                for (i, (number, status, data)) in replies.iter().enumerate() {
                    assert_eq!(*number, i);
                    assert_eq!(status, expected[i].0, "{api:?} {i}");
                    assert!(data == expected[i].1, "{api:?} {i}");
                }
            }
        }
    }

    #[test]
    fn the_formats_of_the_capabilities_work_both_ways() {
        let mut formats = 0;
        for name in (crate::CAPABILITIES.iter()).filter_map(|name| name.strip_prefix("pool:")) {
            let compress = format!("compress {name}");
            let dictionary = crate::dictionary().unwrap();
            let data = &dictionary.bytes()[512..65536 - 512];
            for api in [Api::High, Api::Low] {
                let replied = replies(api, QueryOptions::default(), &[(&compress, 0, data)]);
                let format: Format = name.parse().unwrap();
                assert_eq!(Format::detect(&replied[0].2), Some(format));
                if matches!(format, Format::Dcb | Format::Dcz) {
                    assert!(replied[0].2.len() < data.len() / 8);
                }
                let decompress = format!("decompress {name}");
                let queries = [(&*decompress, 0, &replied[0].2[..])];
                let replied = replies(api, QueryOptions::default(), &queries);
                assert_eq!(replied, [(0, "ok".to_owned(), data.to_vec())]);
            }
            formats += 1;
        }
        assert!(formats > 0);
    }

    #[test]
    fn an_empty_batch_has_no_replies() {
        for api in [Api::High, Api::Low] {
            assert_eq!(replies(api, QueryOptions::default(), &[]), []);
        }
    }

    #[test]
    fn bad_batches_are_refused() {
        for bad in [
            "compress gzip 0",
            "compress gzip 0 1",
            "compress gzip 0 2\nx",
            "compress gzip 0 0 0\n",
            "compress gzip high 0\n",
            "compress gzip 0 -1\n",
            "compress zstd 0 0\n",
            "copy gzip 0 0\n",
            "\n",
        ] {
            let mut output = Vec::new();
            let result = run(
                Api::High,
                QueryOptions::default(),
                &mut bad.as_bytes(),
                &mut output,
            );
            assert!(result.is_err(), "{bad:?}");
            assert_eq!(output, b"");
        }
    }
}
