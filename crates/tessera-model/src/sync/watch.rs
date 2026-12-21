//! Native folder notifications with debounce and a polling fallback.

use std::path::PathBuf;
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

use notify::{RecommendedWatcher, RecursiveMode, Watcher};

pub struct FolderWatch {
    _watcher: RecommendedWatcher,
    rx: Mutex<mpsc::Receiver<()>>,
}

impl FolderWatch {
    pub fn start(paths: &[PathBuf]) -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res: Result<notify::Event, notify::Error>| {
            if res.is_ok() {
                let _ = tx.send(());
            }
        })
        .ok()?;
        for path in paths {
            let _ = watcher.watch(path, RecursiveMode::Recursive);
        }
        Some(Self {
            _watcher: watcher,
            rx: Mutex::new(rx),
        })
    }

    pub fn wait_for_change(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut saw = false;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let rx = self.rx.lock().unwrap_or_else(|e| e.into_inner());
            match rx.recv_timeout(left.min(Duration::from_millis(400))) {
                Ok(()) => {
                    saw = true;
                    // Debounce a burst of writes, but never wait forever.
                    let debounce_until = Instant::now() + Duration::from_millis(400);
                    while Instant::now() < debounce_until {
                        let left = debounce_until.saturating_duration_since(Instant::now());
                        if rx.recv_timeout(left.min(Duration::from_millis(50))).is_err() {
                            break;
                        }
                    }
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        saw
    }
}

pub const POLL_INTERVAL: Duration = Duration::from_secs(30);

pub fn upload_backoff(base: Duration, failures: u32) -> Duration {
    let mut wait = if base.is_zero() {
        POLL_INTERVAL
    } else {
        base
    };
    for _ in 0..failures {
        wait = wait.saturating_mul(2);
        if wait >= Duration::from_secs(15 * 60) {
            return Duration::from_secs(15 * 60);
        }
    }
    wait
}
