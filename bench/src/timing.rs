//! Repeated timing with a minimum duration, reporting the median.

use std::hint::black_box;
use std::time::{Duration, Instant};

/// How long and how often to repeat a measurement.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Budget {
    /// The least number of timed runs.
    pub(crate) min_runs: usize,
    /// The most timed runs.
    pub(crate) max_runs: usize,
    /// Keep running (up to `max_runs`) until this much time has passed.
    pub(crate) min_time: Duration,
}

/// The result of timing one operation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sample {
    /// The median duration of one run.
    pub(crate) median: Duration,
    /// The fastest run.
    pub(crate) best: Duration,
    /// How many runs were timed.
    pub(crate) runs: usize,
}

impl Sample {
    /// Throughput in MB/s (10^6 bytes) of `bytes` per median run.
    pub(crate) fn mb_per_s(&self, bytes: u64) -> f64 {
        bytes as f64 / self.median.as_secs_f64().max(1e-12) / 1e6
    }
}

/// Times `f` after one untimed warm-up run. `f` returns a value that is
/// passed to `black_box` so the work cannot be optimized away.
pub(crate) fn measure<T>(budget: Budget, mut f: impl FnMut() -> T) -> Sample {
    black_box(f());
    let mut times = Vec::new();
    let start = Instant::now();
    while times.len() < budget.min_runs
        || (times.len() < budget.max_runs && start.elapsed() < budget.min_time)
    {
        let t = Instant::now();
        black_box(f());
        times.push(t.elapsed());
    }
    times.sort_unstable();
    Sample {
        median: times[times.len() / 2],
        best: times[0],
        runs: times.len(),
    }
}
