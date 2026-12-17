//! Lookahead past the playhead. A seek cancels the previous window so those
//! slabs are not fetched.

use std::sync::{Arc, Mutex};

use tokio_util::sync::CancellationToken;

use crate::cache::{CacheError, SlabCache, SlabKey};
use crate::source::{RangeSource, SourceError};

pub struct Prefetcher {
    window: u32,
    state: Mutex<State>,
}

struct State {
    cancel: CancellationToken,
    playhead: Option<(String, u32)>,
}

impl Prefetcher {
    pub fn new(window: u32) -> Self {
        Self {
            window,
            state: Mutex::new(State {
                cancel: CancellationToken::new(),
                playhead: None,
            }),
        }
    }

    pub fn note(
        &self,
        object_id: &str,
        slab: u32,
        slab_count: u32,
        cache: Arc<SlabCache>,
        source: Arc<dyn RangeSource>,
    ) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state
            .playhead
            .as_ref()
            .is_some_and(|(id, at)| id == object_id && *at == slab)
            && !state.cancel.is_cancelled()
        {
            return;
        }
        state.cancel.cancel();
        state.cancel = CancellationToken::new();
        state.playhead = Some((object_id.to_string(), slab));
        let cancel = state.cancel.clone();
        drop(state);

        if self.window == 0 {
            return;
        }
        for ahead in 1..=self.window {
            let index = slab as usize + ahead as usize;
            if index >= slab_count as usize {
                break;
            }
            let source = Arc::clone(&source);
            let cache = Arc::clone(&cache);
            let cancel = cancel.clone();
            let object_id = object_id.to_string();
            tokio::spawn(async move {
                let key = SlabKey {
                    object_id,
                    index: index as u32,
                };
                let _ = cache
                    .get_or_load(key, &cancel, |token| {
                        let source = Arc::clone(&source);
                        async move {
                            source
                                .read_slab(index, &token)
                                .await
                                .map_err(|err| match err {
                                    SourceError::Cancelled => CacheError::Cancelled,
                                    other => CacheError::Load(other.to_string()),
                                })
                        }
                    })
                    .await;
            });
        }
    }

    pub fn cancel_all(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.cancel.cancel();
        state.playhead = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use bytes::Bytes;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    struct Slow {
        len: u64,
        started: Arc<tokio::sync::Notify>,
        dropped: Arc<AtomicBool>,
        slow_index: usize,
    }

    #[async_trait]
    impl RangeSource for Slow {
        fn len(&self) -> u64 {
            self.len
        }
        fn bounds(&self) -> Vec<u64> {
            crate::range_math::bounds_for_len(self.len, 10)
        }
        async fn read_slab(
            &self,
            index: usize,
            cancel: &CancellationToken,
        ) -> Result<Bytes, SourceError> {
            if index == self.slow_index {
                self.started.notify_one();
                struct Mark(Arc<AtomicBool>);
                impl Drop for Mark {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::SeqCst);
                    }
                }
                let mark = Mark(Arc::clone(&self.dropped));
                tokio::select! {
                    _ = cancel.cancelled() => {
                        drop(mark);
                        return Err(SourceError::Cancelled);
                    }
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {}
                }
                drop(mark);
            }
            Ok(Bytes::from(vec![index as u8; 10]))
        }
    }

    #[tokio::test]
    async fn seek_cancels_the_previous_lookahead() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(SlabCache::new(dir.path(), 10_000, 10_000).unwrap());
        let started = Arc::new(tokio::sync::Notify::new());
        let dropped = Arc::new(AtomicBool::new(false));
        let source = Arc::new(Slow {
            len: 100,
            started: Arc::clone(&started),
            dropped: Arc::clone(&dropped),
            slow_index: 1,
        });
        let prefetch = Prefetcher::new(1);
        prefetch.note("movie", 0, 10, Arc::clone(&cache), source.clone());
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .expect("prefetch started");
        prefetch.note("movie", 5, 10, Arc::clone(&cache), source);
        tokio::time::timeout(Duration::from_secs(2), async {
            while !dropped.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("old prefetch dropped");
        assert!(cache
            .get(&SlabKey {
                object_id: "movie".into(),
                index: 1
            })
            .unwrap()
            .is_none());
    }
}
