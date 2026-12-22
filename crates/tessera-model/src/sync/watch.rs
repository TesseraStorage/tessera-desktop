//! Native folder notifications with debounce and a polling fallback.

use std::path::PathBuf;
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

use notify::{RecommendedWatcher, RecursiveMode, Watcher};

pub struct FolderWatch {
    _watcher: RecommendedWatcher,
    rx: Mutex<mpsc::Receiver<PathBuf>>,
}

fn ignored_watch_path(path: &std::path::Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.starts_with(".tessera-download-"))
        .unwrap_or(false)
}

impl FolderWatch {
    pub fn start(paths: &[PathBuf]) -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res: Result<notify::Event, notify::Error>| {
            let Ok(event) = res else {
                return;
            };
            for path in event.paths {
                if ignored_watch_path(&path) {
                    continue;
                }
                let _ = tx.send(path);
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

    pub fn wait_for_change(&self, timeout: Duration) -> Option<PathBuf> {
        let deadline = Instant::now() + timeout;
        let mut saw = None;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let rx = self.rx.lock().unwrap_or_else(|e| e.into_inner());
            match rx.recv_timeout(left.min(Duration::from_millis(400))) {
                Ok(path) => {
                    saw = Some(path);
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
const BACKOFF_MAX: Duration = Duration::from_secs(5 * 60);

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

/// Wait after repeated sync failures: 30s, 1m, 2m, then 5m.
pub fn failure_backoff(failures: u32, base: Duration) -> Duration {
    let start = if base.is_zero() { POLL_INTERVAL } else { base };
    match failures {
        0 | 1 => start,
        2 => start.saturating_mul(2).min(BACKOFF_MAX),
        3 => start.saturating_mul(4).min(BACKOFF_MAX),
        _ => BACKOFF_MAX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_failures_back_off_then_cap_at_five_minutes() {
        assert_eq!(failure_backoff(0, POLL_INTERVAL), Duration::from_secs(30));
        assert_eq!(failure_backoff(1, POLL_INTERVAL), Duration::from_secs(30));
        assert_eq!(failure_backoff(2, POLL_INTERVAL), Duration::from_secs(60));
        assert_eq!(failure_backoff(3, POLL_INTERVAL), Duration::from_secs(120));
        assert_eq!(failure_backoff(4, POLL_INTERVAL), Duration::from_secs(300));
        assert_eq!(failure_backoff(8, POLL_INTERVAL), Duration::from_secs(300));
    }

    #[test]
    fn download_temp_files_are_ignored() {
        assert!(ignored_watch_path(std::path::Path::new("/tmp/.tessera-download-1-notes.txt")));
        assert!(!ignored_watch_path(std::path::Path::new("/tmp/notes.txt")));
    }
}
