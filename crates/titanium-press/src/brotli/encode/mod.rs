//! The Brotli encoder.
//!
//! The input is divided into segments of the same length. For each of them
//! the parse makes [`command::Command`]s, and one meta-block holds them.

mod command;
mod finder;
mod level;
mod writer;
mod parse;
mod words;
mod optimal;

pub use level::Level;
