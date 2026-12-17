use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use pin_project::pin_project;
use tessera_model::PauseGate;
use tokio::io::{AsyncRead, ReadBuf};
use tokio_util::sync::CancellationToken;

#[pin_project]
pub struct GatedReader<R> {
    #[pin]
    inner: R,
    pause: Arc<PauseGate>,
    cancel: CancellationToken,
    done: u64,
    total: u64,
    progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
    waiting: bool,
}

impl<R> GatedReader<R> {
    pub fn new(
        inner: R,
        pause: Arc<PauseGate>,
        cancel: CancellationToken,
        total: u64,
        progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
    ) -> Self {
        Self {
            inner,
            pause,
            cancel,
            done: 0,
            total,
            progress,
            waiting: false,
        }
    }
}

impl<R: AsyncRead> AsyncRead for GatedReader<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.project();
        if this.cancel.is_cancelled() {
            return Poll::Ready(Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled")));
        }
        if this.pause.is_paused() {
            if !*this.waiting {
                *this.waiting = true;
                let waker = cx.waker().clone();
                let pause = Arc::clone(this.pause);
                let cancel = this.cancel.clone();
                tokio::spawn(async move {
                    pause.wait_if_paused(&cancel).await;
                    waker.wake();
                });
            }
            return Poll::Pending;
        }
        *this.waiting = false;
        let before = buf.filled().len();
        match this.inner.poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                let n = buf.filled().len() - before;
                *this.done += n as u64;
                (this.progress)(*this.done, *this.total);
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}
