//! Compression on several threads.
//!
//! What the serial encoder writes for a segment depends on the segment, on
//! its place and on the window in front of it, but not on what it wrote for
//! others, and it ends at a byte boundary ([`Coder`]). So the threads write
//! the segments at the same time, and the output is that of the serial
//! encoder.
//!
//! A job is a number of segments in a row. The threads take the jobs in
//! order and write each one into a buffer of its own. The place of its
//! output is known once all jobs in front of it are done. The thread that
//! finds this out gives the places away and copies the output of these jobs,
//! outside the lock and while the others compress on. So there is no step
//! at the end that joins the output.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::num::NonZeroUsize;
use core::ops::Range;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use super::segment::{Coder, Layout, SEGMENT_OVERHEAD};
use super::{Level, compress_with};
use crate::brotli::marker::Marker;
use crate::deflate::parallel::{lock, on_threads};

/// Compresses `input` into a Brotli stream on up to `threads` threads, one
/// of which is the calling one.
///
/// The stream is the same as that of [`compress`](super::compress) for any
/// number of threads. More threads than processors save no more time. Input
/// of up to 1 MiB takes the time of one thread. Each thread needs tables of
/// its own, as large as those of an [`Encoder`](super::Encoder), and room
/// for the output of its part.
///
/// ```
/// use std::thread::available_parallelism;
/// use titanium_press::brotli::{Level, compress, compress_parallel};
///
/// let input = b"hello, hello ".repeat(200_000);
/// let threads = available_parallelism()?;
/// let stream = compress_parallel(&input, Level::FASTEST, threads);
/// assert!(stream == compress(&input, Level::FASTEST));
/// # Ok::<(), std::io::Error>(())
/// ```
#[must_use]
pub fn compress_parallel(input: &[u8], level: Level, threads: NonZeroUsize) -> Vec<u8> {
    let layout = Layout::new(level);
    if threads.get() == 1 || input.len() <= layout.segment {
        return compress_with(Coder::new(level), input);
    }
    let job = job_len(input.len(), &layout, threads.get());
    compress_jobs(input, level, layout, threads.get(), job)
}

/// The input of a job when `threads` threads compress `len` bytes: a number
/// of segments that is a power of two.
///
/// At the start of a job, a thread first has to enter the window in front
/// of it into its tables, which takes some fraction of the time for a
/// segment. Longer jobs save this, but then some threads have nothing to do
/// for longer at the end. The sum of both is the least where the square of
/// the segments in a job is about that of the segments for each thread,
/// times twice this fraction.
pub(super) fn job_len(len: usize, layout: &Layout, threads: usize) -> usize {
    let per_thread = len / layout.segment / threads.max(1);
    let segments = per_thread.max(1).isqrt();
    layout.segment << segments.ilog2()
}

/// The output, in which every piece gets the place behind the one before.
struct Places<'a> {
    /// The job whose piece gets the next place.
    next: usize,
    /// The output from that place on.
    rest: &'a mut [u8],
    /// The pieces of later jobs that are already done.
    waiting: BTreeMap<usize, Piece>,
    /// The bytes since the start of the stripe that the next job is in, or
    /// starts.
    stripe: usize,
}

/// The output of a job.
struct Piece {
    bytes: Vec<u8>,
    /// Where the marker behind the last stripe of the job ends, if the job
    /// ends with a stripe.
    marker: Option<usize>,
}

impl<'a> Places<'a> {
    /// Takes note of the piece of a job and returns the pieces whose place
    /// this settles, to be copied there.
    fn settle(&mut self, job: usize, piece: Piece) -> Vec<(&'a mut [u8], Vec<u8>)> {
        self.waiting.insert(job, piece);
        let mut settled = Vec::new();
        while let Some(Piece { mut bytes, marker }) = self.waiting.remove(&self.next) {
            self.next += 1;
            if let Some(end) = marker {
                // The coder did not know the jobs in front of it.
                Marker::lengthen_stripe(&mut bytes[..end], self.stripe);
                self.stripe = 0;
            } else {
                self.stripe += bytes.len();
            }
            let (place, rest) = core::mem::take(&mut self.rest).split_at_mut(bytes.len());
            self.rest = rest;
            settled.push((place, bytes));
        }
        settled
    }
}

/// Compresses `input` in jobs of `job_len` bytes, which has to be a multiple
/// of the length of a segment, and of that of a stripe or a divisor of it.
pub(super) fn compress_jobs(
    input: &[u8],
    level: Level,
    layout: Layout,
    threads: usize,
    job_len: usize,
) -> Vec<u8> {
    debug_assert!(job_len.is_multiple_of(layout.segment));
    debug_assert!(job_len.is_multiple_of(layout.stripe) || layout.stripe.is_multiple_of(job_len));
    let segments = input.len().div_ceil(layout.segment);
    // The part of it that stays empty is never touched, so it takes no
    // memory where the system hands out zeroed pages on demand.
    let mut output = vec![0; input.len() + segments * SEGMENT_OVERHEAD];
    let room = output.len();
    let places = Mutex::new(Places {
        next: 0,
        rest: &mut output,
        waiting: BTreeMap::new(),
        stripe: 0,
    });
    let jobs = input.len().div_ceil(job_len);
    let next = AtomicUsize::new(0);
    on_threads(threads.min(jobs), || {
        let mut coder = None;
        let mut buffers = Vec::new();
        loop {
            let job = next.fetch_add(1, Ordering::Relaxed);
            if job >= jobs {
                break;
            }
            let coder = coder.get_or_insert_with(|| Coder::with_layout(level, layout));
            let start = job * job_len;
            let range = start..input.len().min(start + job_len);
            let bytes = buffers.pop().unwrap_or_default();
            let piece = compress_job(coder, input, range, bytes);
            let settled = lock(&places).settle(job, piece);
            for (place, mut bytes) in settled {
                place.copy_from_slice(&bytes);
                bytes.clear();
                buffers.push(bytes);
            }
        }
    });
    let left = lock(&places).rest.len();
    drop(places);
    output.truncate(room - left);
    output
}

/// Compresses the segments of `input` in `range` into the empty vector
/// `bytes`. The coder may have written jobs in front of this one.
fn compress_job(coder: &mut Coder, input: &[u8], range: Range<usize>, mut bytes: Vec<u8>) -> Piece {
    coder.start_job();
    if range.start == 0 {
        coder.start(Some(input.len()), &mut bytes);
    }
    let end = range.end;
    coder.segments(input, range, &mut bytes);
    let stripe = coder.layout().stripe;
    let marker = if end == input.len() {
        // Behind the marker is the end of the stream, in one byte.
        (end > stripe).then(|| bytes.len() - 1)
    } else {
        end.is_multiple_of(stripe).then_some(bytes.len())
    };
    Piece { bytes, marker }
}
