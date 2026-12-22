//! tokio's I/O traits for the adapters, over the same state machines as
//! the `std::io` ones.
//!
//! The underlying reader or writer has to be `Unpin` (as tokio's own
//! types are; `Box::pin` makes any other so), which keeps pin projection,
//! and with it `unsafe` code or another dependency, out of the crate.

use core::pin::Pin;
use core::task::{Context, Poll, ready};
use std::io;

use ::tokio::io::{AsyncBufRead, AsyncRead, AsyncWrite, ReadBuf};

use super::read::{DecodeReader, Next};
use super::write::EncodeWriter;
use crate::stream::{Decode, Encode};

impl<R, D> AsyncRead for DecodeReader<R, D>
where
    R: AsyncBufRead + Unpin,
    D: Decode + Unpin,
{
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let Self { inner, state } = self.get_mut();
        let mut inner = Pin::new(inner);
        let output = buf.initialize_unfilled();
        let read = loop {
            let (consumed, read) = match state.next() {
                Next::Fill => {
                    let input = ready!(inner.as_mut().poll_fill_buf(cx))?;
                    state.decode(Some(input), output)?
                }
                Next::Drain => state.decode(None, output)?,
                Next::End => return Poll::Ready(Ok(())),
            };
            inner.as_mut().consume(consumed);
            if let Some(read) = read {
                break read;
            }
        };
        buf.advance(read);
        Poll::Ready(Ok(()))
    }
}

impl<W: AsyncWrite + Unpin, E: Encode> EncodeWriter<W, E> {
    /// Writes the buffered output to the underlying writer.
    fn poll_send(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while !self.state.pending().is_empty() {
            let n = ready!(Pin::new(&mut self.inner).poll_write(cx, self.state.pending()))?;
            self.state.sent(n)?;
        }
        Poll::Ready(Ok(()))
    }
}

impl<W, E> AsyncWrite for EncodeWriter<W, E>
where
    W: AsyncWrite + Unpin,
    E: Encode + Unpin,
{
    /// Compresses at most 32 KiB of `buf`. Nothing of `buf` has been taken
    /// unless the result is `Ready(Ok(n))`.
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.state.must_send() {
            ready!(this.poll_send(cx))?;
        }
        Poll::Ready(this.state.write(buf))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.state.flush();
        ready!(this.poll_send(cx))?;
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    /// Ends the stream, writes all of it to the underlying writer and
    /// shuts that down.
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.state.finish();
        ready!(this.poll_send(cx))?;
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }
}
