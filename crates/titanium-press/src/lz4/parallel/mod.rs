//! One call on several threads (feature `std`).
//!
//! The threads live only as long as the call. The output is always that of
//! the serial function: the number of threads changes only the time.

mod ahead;
mod decode;
mod encode;
mod plan;
mod scan;

#[cfg(test)]
pub(super) use decode::decode;
pub use decode::decompress_parallel;
pub use encode::compress_parallel;
