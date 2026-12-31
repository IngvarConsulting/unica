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

pub(crate) enum StdioWriter {
    Pipe(PipeWriter),
    Redirected(ConfirmedStdout),
}

impl StdioWriter {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(match unica_bootstrap::NonblockingStdoutPipe::open()? {
            Some(pipe) => Self::Pipe(PipeWriter { pipe, retry: None }),
            None => Self::Redirected(ConfirmedStdout::default()),
        })
    }
}

impl AsyncWrite for StdioWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Pipe(writer) => Pin::new(writer).poll_write(cx, bytes),
            Self::Redirected(writer) => Pin::new(writer).poll_write(cx, bytes),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Pipe(writer) => Pin::new(writer).poll_flush(cx),
            Self::Redirected(writer) => Pin::new(writer).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}

pub(crate) struct PipeWriter {
    pipe: unica_bootstrap::NonblockingStdoutPipe,
    retry: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl AsyncWrite for PipeWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Some(retry) = &mut self.retry {
            ready!(retry.as_mut().poll(cx));
        }
        match self.pipe.write(bytes) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let retry = self.retry.get_or_insert_with(|| {
                    Box::pin(tokio::time::sleep(std::time::Duration::from_millis(1)))
                });
                retry
                    .as_mut()
                    .reset(tokio::time::Instant::now() + std::time::Duration::from_millis(1));
                let _ = retry.as_mut().poll(cx);
                Poll::Pending
            }
            result => {
                self.retry = None;
                Poll::Ready(result)
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        // Bytes have already been handed to the kernel pipe.
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}
