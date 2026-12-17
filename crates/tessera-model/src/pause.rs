use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Cooperative pause for a transfer. The running task awaits
/// [`PauseGate::wait_if_paused`] between chunks. Resume wakes it.
#[derive(Debug)]
pub struct PauseGate {
    paused: AtomicBool,
    notify: Notify,
}

impl Default for PauseGate {
    fn default() -> Self {
        Self::new()
    }
}

impl PauseGate {
    pub fn new() -> Self {
        Self {
            paused: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub async fn wait_if_paused(&self, cancel: &CancellationToken) {
        loop {
            if cancel.is_cancelled() || !self.is_paused() {
                return;
            }
            tokio::select! {
                _ = self.notify.notified() => {}
                _ = cancel.cancelled() => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    #[tokio::test]
    async fn resume_unblocks_a_paused_wait() {
        let gate = Arc::new(PauseGate::new());
        let cancel = CancellationToken::new();
        gate.pause();
        let waiting = {
            let gate = Arc::clone(&gate);
            let cancel = cancel.clone();
            tokio::spawn(async move { gate.wait_if_paused(&cancel).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiting.is_finished());
        gate.resume();
        tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("resume")
            .unwrap();
    }
}
