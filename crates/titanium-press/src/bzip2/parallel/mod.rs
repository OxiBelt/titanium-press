//! One call on several threads (feature `std`).
//!
//! The threads live only as long as the call. The result is always that of
//! the serial function: the number of threads changes only the time.

mod decode;
mod finder;

pub use decode::decompress_parallel;
