//! The Brotli encoder, which is not complete yet.
//!
//! The [`writer`] makes a meta-block of [`command::Command`]s.

mod command;
// It becomes public with the encoder.
#[allow(unreachable_pub)]
mod level;
mod writer;
