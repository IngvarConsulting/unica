//! Observes frame delivery independently of the SDK's final flush.
use crate::manual_calls::ManualCall;
use std::future::Future;
use std::io::{self, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{ready, Context, Poll};
use tokio::io::AsyncWrite;
use tokio::task::JoinHandle;

tokio::task_local! {
    pub(crate) static RESPONSE_OWNER: Option<Arc<ManualCall>>;
}

pub(crate) struct FrameWriter<W>(pub(crate) W);

impl<W: AsyncWrite + Unpin> AsyncWrite for FrameWriter<W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let owner = RESPONSE_OWNER.try_with(Clone::clone).ok().flatten();
        let mut write = || Pin::new(&mut self.0).poll_write(cx, bytes);
        match owner {
            // The SDK encodes each JSON-RPC frame with a final newline.
            // Its tiny inline parse-error frame may share the buffer.
            Some(owner) if bytes.last() == Some(&b'\n') => {
                owner.observe_frame_write(bytes.len(), write)
            }
            _ => write(),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

/// Tokio stdout acknowledges buffering before its blocking write completes.
/// Report writes only after stdout has accepted the bytes.
#[derive(Default)]
pub(crate) struct ConfirmedStdout {
    writing: Option<JoinHandle<io::Result<usize>>>,
    flushing: Option<JoinHandle<io::Result<()>>>,
}

impl AsyncWrite for ConfirmedStdout {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let pending = self.writing.get_or_insert_with(|| {
            // Bound each blocking handoff. The SDK keeps the rest of the frame.
            let chunk = bytes[..bytes.len().min(64 * 1024)].to_vec();
            let owner = (chunk.len() == bytes.len() && chunk.last() == Some(&b'\n'))
                .then(|| RESPONSE_OWNER.try_with(Clone::clone).ok().flatten())
                .flatten();
            tokio::task::spawn_blocking(move || {
                io::stdout().lock().write_all(&chunk)?;
                if let Some(owner) = owner {
                    owner.frame_written();
                }
                Ok(chunk.len())
            })
        });
        let result = ready!(Pin::new(pending).poll(cx));
        self.writing = None;
        Poll::Ready(result.map_err(io::Error::other).and_then(|result| result))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let pending = self
            .flushing
            .get_or_insert_with(|| tokio::task::spawn_blocking(|| io::stdout().lock().flush()));
        let result = ready!(Pin::new(pending).poll(cx));
        self.flushing = None;
        Poll::Ready(result.map_err(io::Error::other).and_then(|result| result))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}
