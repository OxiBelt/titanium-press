//! The serial decoder that the threads take turns to move.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::mem;

use super::BLOCK;
use super::state::{Job, Run, Source};
use crate::deflate::inflate::{Core, Status};
use crate::deflate::planes::{History, Planes};
use crate::deflate::window::Window;
use crate::deflate::{DecodeError, HistoryPolicy, WindowTransfer};

/// The serial decoder.
pub(super) struct Front<'o> {
    pub(super) core: Core,
    /// Its position in the input.
    pub(super) ip: usize,
    pub(super) next: Next,
    /// The window here, or at the start of the chain that the front is in.
    pub(super) history: Arc<History>,
    /// The length of the output so far.
    pub(super) len: usize,
    /// The room for the output from here on.
    pub(super) rest: &'o mut [u8],
}

/// Where the front goes on.
#[derive(Clone, Copy)]
pub(super) enum Next {
    /// In the chain of the part that starts there.
    Chain(usize),
    /// After a marker: with the chain that starts there, if one does.
    Marker,
    /// Without a chain.
    Here,
}

/// Where a piece of the output goes.
pub(super) enum Place<'o> {
    /// Into the vector for all of the output.
    There(&'o mut [u8]),
    /// Into a vector of its own, of this length, because the other one is
    /// too short.
    Alone(Vec<u8>, usize),
}

impl<'o> Front<'o> {
    /// A decoder at the start of a stream.
    pub(super) fn new(ceiling: usize, dict: Option<&[u8]>) -> Self {
        let mut history = History::new();
        history.push(dict.unwrap_or_default());
        Self {
            core: Core::new(ceiling),
            ip: 0,
            next: Next::Here,
            history: Arc::new(history),
            len: 0,
            rest: &mut [],
        }
    }

    /// Decodes `most` bytes of output, or up to the end of the stream or of
    /// a block for which `stop` returns true: it takes the decoder, its
    /// position in the input and the length of the new output. Returns
    /// whether the stream ended, and the output.
    ///
    /// A block has no longest length. Without `most`, a single one could
    /// keep the other threads waiting for all of the output.
    pub(super) fn decode(
        &mut self,
        input: &[u8],
        limit: usize,
        most: usize,
        mut stop: impl FnMut(&Core, usize, usize) -> bool,
    ) -> Result<(bool, Place<'o>), DecodeError> {
        let ceiling = self.core.ceiling;
        let mut window = Window::new(ceiling, HistoryPolicy::Eager, WindowTransfer::Compact);
        window.preset(self.history.window());
        let room = limit - self.len;
        let most = most.min(room);
        // The output, once it does not fit the vector for all of it.
        let mut alone: Option<Vec<u8>> = None;
        let mut op = 0;
        let done = loop {
            let there = self.rest.len().min(most);
            let out = match &mut alone {
                Some(out) => &mut out[..],
                None => &mut self.rest[..there],
            };
            match self.core.step(input, &mut self.ip, out, &mut op, &window)? {
                Some(Status::Done) => break true,
                Some(Status::NeedsInput) => return Err(DecodeError::Truncated),
                Some(Status::NeedsOutput) if op >= room => return Err(DecodeError::OutputLimit),
                Some(Status::NeedsOutput) if op >= most => break false,
                Some(Status::NeedsOutput) => {
                    let mut longer = match alone.take() {
                        Some(bytes) => bytes,
                        None => self.rest[..op].to_vec(),
                    };
                    longer.resize((2 * op).max(BLOCK).min(most), 0);
                    alone = Some(longer);
                }
                None if self.core.is_between_blocks() && stop(&self.core, self.ip, op) => {
                    break false;
                }
                None => {}
            }
        };
        self.len += op;
        let place = match alone {
            Some(mut bytes) => {
                bytes.truncate(op);
                Arc::make_mut(&mut self.history).push(&bytes);
                // What follows has to stay behind it.
                self.rest = &mut [];
                Place::Alone(bytes, op)
            }
            None => {
                Arc::make_mut(&mut self.history).push(&self.rest[..op]);
                self.place(op)
            }
        };
        Ok((done, place))
    }

    /// The history after `planes`, which refer to this one, in `fresh` if
    /// there is one.
    pub(super) fn history_after(&self, planes: &Planes, fresh: Option<History>) -> Arc<History> {
        let mut history = fresh.unwrap_or_else(History::new);
        history.follow(&self.history, planes);
        Arc::new(history)
    }

    /// Moves over `run`, but for the history. Returns the job for the
    /// output.
    pub(super) fn jump(&mut self, mut run: Run, next: Next) -> Job<'o> {
        let len = run.scratch.planes.len();
        mem::swap(&mut self.core, &mut run.scratch.core);
        self.ip = run.input.end;
        self.next = next;
        self.len += len;
        Job {
            owner: run.owner,
            place: self.place(len),
            source: Source::Run(run.scratch, Arc::clone(&self.history)),
        }
    }

    /// The place of the next `len` bytes of the output.
    fn place(&mut self, len: usize) -> Place<'o> {
        let rest = mem::take(&mut self.rest);
        if len > rest.len() {
            // What follows has to stay behind it.
            return Place::Alone(Vec::new(), len);
        }
        let (place, rest) = rest.split_at_mut(len);
        self.rest = rest;
        Place::There(place)
    }
}

impl Place<'_> {
    pub(super) fn into_bytes(self) -> Vec<u8> {
        match self {
            Self::There(place) => place.to_vec(),
            Self::Alone(bytes, _) => bytes,
        }
    }
}
