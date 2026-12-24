//! The Brotli encoder, which is not complete yet.
//!
//! The input is divided into segments. For each of them the [`finder`] makes
//! [`command::Command`]s at levels 0 to 9, and [`optimal`] at levels 10 and
//! 11. The [`writer`] puts them into one meta-block.

mod command;
mod finder;
// It becomes public with the encoder.
#[allow(unreachable_pub)]
mod level;
mod optimal;
mod parse;
mod words;
mod writer;
