//! One call on several threads (feature `std`).
//!
//! The threads live only as long as the call. The output is always that of
//! the serial function: the number of threads changes only the time.

mod encode;

pub use encode::compress_parallel;
