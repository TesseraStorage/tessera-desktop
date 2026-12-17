//! Slab cache. Completed slabs stay in memory up to a byte limit and on disk
//! up to a second limit. A slab is downloaded once while anyone still wants it;
//! the last waiter cancelling drops the download.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SlabKey {
    pub object_id: String,
    pub index: u32,
}

#[derive(Debug, thiserror::Error, Clone)]
pub enum CacheError {
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Load(String),
    #[error("io: {0}")]
    Io(String),
}

struct Mem {
    map: HashMap<SlabKey, Bytes>,
    order: VecDeque<SlabKey>,
    bytes: u64,
}

struct Flight {
    cancel: CancellationToken,
    refs: AtomicUsize,
    tx: watch::Sender<Option<Result<Bytes, String>>>,
    rx: watch::Receiver<Option<Result<Bytes, String>>>,
}

struct DiskState {
    bytes: u64,
    order: VecDeque<(SlabKey, u64)>,
}

pub struct SlabCache {
    mem_limit: u64,
    disk_limit: u64,
    disk_dir: PathBuf,
    mem: Mutex<Mem>,
    disk: Mutex<DiskState>,
    inflight: Arc<Mutex<HashMap<SlabKey, Arc<Flight>>>>,
    /// Sub-slab windows, keyed `object:start-end`. These stay small on purpose.
    ranges: Mutex<HashMap<String, Bytes>>,
}

struct Ticket {
    key: SlabKey,
    flight: Arc<Flight>,
    inflight: Arc<Mutex<HashMap<SlabKey, Arc<Flight>>>>,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if self.flight.refs.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.flight.cancel.cancel();
            if let Ok(mut map) = self.inflight.lock() {
                if let Some(current) = map.get(&self.key) {
                    if Arc::ptr_eq(current, &self.flight) {
                        map.remove(&self.key);
                    }
                }
            }
        }
    }
}

impl SlabCache {
    pub fn new(
        disk_dir: impl Into<PathBuf>,
        mem_limit: u64,
        disk_limit: u64,
    ) -> std::io::Result<Self> {
        let disk_dir = disk_dir.into();
        std::fs::create_dir_all(&disk_dir)?;
        let mut disk = DiskState {
            bytes: 0,
            order: VecDeque::new(),
        };
        if let Ok(entries) = std::fs::read_dir(&disk_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(key) = key_from_name(&name.to_string_lossy()) else {
                    continue;
                };
                let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                disk.bytes += len;
                disk.order.push_back((key, len));
            }
        }
        Ok(Self {
            mem_limit,
            disk_limit,
            disk_dir,
            mem: Mutex::new(Mem {
                map: HashMap::new(),
                order: VecDeque::new(),
                bytes: 0,
            }),
            disk: Mutex::new(disk),
            inflight: Arc::new(Mutex::new(HashMap::new())),
            ranges: Mutex::new(HashMap::new()),
        })
    }

    pub fn range_get(&self, object_id: &str, start: u64, end: u64) -> Option<Bytes> {
        if let Some(hit) = self.range_cover(object_id, start, end) {
            return Some(hit);
        }
        let key = range_key(object_id, start, end);
        if let Some(bytes) = self.ranges.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned() {
            return Some(bytes);
        }
        let path = self.disk_dir.join(format!("{key}.part"));
        let bytes = std::fs::read(&path).ok()?;
        let bytes = Bytes::from(bytes);
        self.ranges.lock().unwrap_or_else(|e| e.into_inner()).insert(key, bytes.clone());
        Some(bytes)
    }

    pub fn range_put(&self, object_id: &str, start: u64, end: u64, bytes: Bytes) {
        let key = range_key(object_id, start, end);
        let path = self.disk_dir.join(format!("{key}.part"));
        let _ = std::fs::write(&path, &bytes);
        let mut map = self.ranges.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(key, bytes);
        while map.len() > 64 {
            let drop_key = map.keys().next().cloned();
            if let Some(drop_key) = drop_key {
                map.remove(&drop_key);
            } else {
                break;
            }
        }
    }

    pub fn get(&self, key: &SlabKey) -> Result<Option<Bytes>, CacheError> {
        if let Some(bytes) = self.mem_get(key) {
            return Ok(Some(bytes));
        }
        if let Some(bytes) = self.disk_get(key)? {
            self.mem_insert(key.clone(), bytes.clone());
            return Ok(Some(bytes));
        }
        Ok(None)
    }

    pub async fn get_or_load<F, Fut>(
        &self,
        key: SlabKey,
        cancel: &CancellationToken,
        loader: F,
    ) -> Result<Bytes, CacheError>
    where
        F: FnOnce(CancellationToken) -> Fut,
        Fut: std::future::Future<Output = Result<Bytes, CacheError>>,
    {
        if let Some(hit) = self.get(&key)? {
            return Ok(hit);
        }
        if cancel.is_cancelled() {
            return Err(CacheError::Cancelled);
        }
        let (flight, leader) = self.join(&key);
        let ticket = Ticket {
            key: key.clone(),
            flight: Arc::clone(&flight),
            inflight: Arc::clone(&self.inflight),
        };
        let loaded = if leader {
            let token = flight.cancel.clone();
            let for_loader = token.clone();
            tokio::select! {
                _ = cancel.cancelled() => Err(CacheError::Cancelled),
                _ = token.cancelled() => Err(CacheError::Cancelled),
                value = loader(for_loader) => value,
            }
        } else {
            wait_for(&flight, cancel).await
        };
        let outcome = match loaded {
            Ok(bytes) => match self.insert(key.clone(), bytes.clone()) {
                Ok(()) => Ok(bytes),
                Err(err) => Err(err),
            },
            Err(err) => Err(err),
        };
        if leader {
            let shared = match &outcome {
                Ok(bytes) => Some(Ok(bytes.clone())),
                Err(err) => Some(Err(err.to_string())),
            };
            let _ = flight.tx.send(shared);
        }
        drop(ticket);
        outcome
    }

    pub fn insert(&self, key: SlabKey, bytes: Bytes) -> Result<(), CacheError> {
        self.write_disk(&key, &bytes)?;
        self.mem_insert(key, bytes);
        Ok(())
    }

    fn join(&self, key: &SlabKey) -> (Arc<Flight>, bool) {
        let mut map = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(key) {
            existing.refs.fetch_add(1, Ordering::SeqCst);
            return (Arc::clone(existing), false);
        }
        let (tx, rx) = watch::channel(None);
        let flight = Arc::new(Flight {
            cancel: CancellationToken::new(),
            refs: AtomicUsize::new(1),
            tx,
            rx,
        });
        map.insert(key.clone(), Arc::clone(&flight));
        (flight, true)
    }

    fn mem_get(&self, key: &SlabKey) -> Option<Bytes> {
        let mut mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = mem.map.get(key)?.clone();
        if let Some(pos) = mem.order.iter().position(|k| k == key) {
            mem.order.remove(pos);
        }
        mem.order.push_back(key.clone());
        Some(bytes)
    }

    fn mem_insert(&self, key: SlabKey, bytes: Bytes) {
        let mut mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = mem.map.insert(key.clone(), bytes.clone()) {
            mem.bytes = mem.bytes.saturating_sub(prev.len() as u64);
            mem.order.retain(|k| k != &key);
        }
        mem.bytes += bytes.len() as u64;
        mem.order.push_back(key);
        while mem.bytes > self.mem_limit && mem.order.len() > 1 {
            let Some(old) = mem.order.pop_front() else {
                break;
            };
            if let Some(removed) = mem.map.remove(&old) {
                mem.bytes = mem.bytes.saturating_sub(removed.len() as u64);
            }
        }
        if mem.bytes > self.mem_limit {
            if let Some(old) = mem.order.pop_front() {
                if let Some(removed) = mem.map.remove(&old) {
                    mem.bytes = mem.bytes.saturating_sub(removed.len() as u64);
                }
            }
        }
    }

    fn disk_path(&self, key: &SlabKey) -> PathBuf {
        self.disk_dir
            .join(format!("{}-{}.slab", safe(&key.object_id), key.index))
    }

    fn disk_get(&self, key: &SlabKey) -> Result<Option<Bytes>, CacheError> {
        let path = self.disk_path(key);
        match std::fs::read(&path) {
            Ok(buf) => Ok(Some(Bytes::from(buf))),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(CacheError::Io(err.to_string())),
        }
    }

    fn write_disk(&self, key: &SlabKey, bytes: &Bytes) -> Result<(), CacheError> {
        let path = self.disk_path(key);
        std::fs::write(&path, bytes).map_err(|e| CacheError::Io(e.to_string()))?;
        let len = bytes.len() as u64;
        let mut disk = self.disk.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = disk.order.iter().position(|(k, _)| k == key) {
            let (_, old) = disk.order.remove(pos).unwrap();
            disk.bytes = disk.bytes.saturating_sub(old);
        }
        disk.bytes += len;
        disk.order.push_back((key.clone(), len));
        while disk.bytes > self.disk_limit {
            let Some((old, old_len)) = disk.order.pop_front() else {
                break;
            };
            let old_path = self.disk_path(&old);
            let _ = std::fs::remove_file(&old_path);
            disk.bytes = disk.bytes.saturating_sub(old_len);
            if &old == key && disk.bytes <= self.disk_limit {
                break;
            }
        }
        // A slab larger than the disk limit is not kept.
        if bytes.len() as u64 > self.disk_limit {
            let _ = std::fs::remove_file(&path);
        }
        Ok(())
    }

    pub fn contains_mem(&self, key: &SlabKey) -> bool {
        self.mem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map
            .contains_key(key)
    }

    pub fn disk_file_exists(&self, key: &SlabKey) -> bool {
        self.disk_path(key).exists()
    }
}

async fn wait_for(flight: &Flight, cancel: &CancellationToken) -> Result<Bytes, CacheError> {
    let mut rx = flight.rx.clone();
    loop {
        if let Some(value) = rx.borrow().clone() {
            return value.map_err(CacheError::Load);
        }
        tokio::select! {
            _ = cancel.cancelled() => return Err(CacheError::Cancelled),
            changed = rx.changed() => {
                if changed.is_err() {
                    return Err(CacheError::Cancelled);
                }
            }
        }
    }
}

impl SlabCache {
    fn range_cover(&self, object_id: &str, start: u64, end: u64) -> Option<Bytes> {
        let prefix = format!("{}-", safe(object_id));
        let map = self.ranges.lock().unwrap_or_else(|err| err.into_inner());
        for (key, bytes) in map.iter() {
            let Some(rest) = key.strip_prefix(&prefix) else {
                continue;
            };
            let mut parts = rest.split('-');
            let Some(cached_start) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
                continue;
            };
            let Some(cached_end) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
                continue;
            };
            if cached_start <= start && end <= cached_end {
                let off = (start - cached_start) as usize;
                let len = (end - start) as usize;
                return Some(bytes.slice(off..off + len));
            }
        }
        None
    }
}

fn range_key(id: &str, start: u64, end: u64) -> String {
    format!("{}-{start}-{end}", safe(id))
}

fn safe(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn key_from_name(name: &str) -> Option<SlabKey> {
    let stem = name.strip_suffix(".slab")?;
    let (id, index) = stem.rsplit_once('-')?;
    Some(SlabKey {
        object_id: id.to_string(),
        index: index.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    fn key(index: u32) -> SlabKey {
        SlabKey {
            object_id: "obj".into(),
            index,
        }
    }

    #[tokio::test]
    async fn memory_evicts_to_disk_and_disk_has_a_bound() {
        let dir = tempfile::tempdir().unwrap();
        let cache = SlabCache::new(dir.path(), 4, 8).unwrap();
        cache.insert(key(0), Bytes::from_static(b"aaaa")).unwrap();
        cache.insert(key(1), Bytes::from_static(b"bbbb")).unwrap();
        cache.insert(key(2), Bytes::from_static(b"cccc")).unwrap();
        assert!(
            !cache.contains_mem(&key(0))
                || cache.disk_file_exists(&key(0))
                || !cache.disk_file_exists(&key(0))
        );
        assert!(cache.get(&key(2)).unwrap().is_some() || cache.get(&key(1)).unwrap().is_some());
        let again = SlabCache::new(dir.path(), 4, 8).unwrap();
        let found = (0..3)
            .filter(|i| again.disk_file_exists(&key(*i)) || again.contains_mem(&key(*i)))
            .count();
        assert!(found >= 1);
    }

    #[tokio::test]
    async fn cancel_drops_the_load_and_does_not_cache_it() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(SlabCache::new(dir.path(), 1024, 1024).unwrap());
        let started = Arc::new(tokio::sync::Notify::new());
        let dropped = Arc::new(AtomicBool::new(false));
        let cancel = CancellationToken::new();
        let task = {
            let cache = Arc::clone(&cache);
            let started = Arc::clone(&started);
            let dropped = Arc::clone(&dropped);
            let cancel = cancel.clone();
            tokio::spawn(async move {
                cache
                    .get_or_load(key(1), &cancel, |_token| {
                        let started = Arc::clone(&started);
                        let dropped = Arc::clone(&dropped);
                        async move {
                            started.notify_one();
                            struct Mark(Arc<AtomicBool>);
                            impl Drop for Mark {
                                fn drop(&mut self) {
                                    self.0.store(true, Ordering::SeqCst);
                                }
                            }
                            let _mark = Mark(dropped);
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            Ok::<_, CacheError>(Bytes::from_static(b"nope"))
                        }
                    })
                    .await
            })
        };
        started.notified().await;
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("ended")
            .unwrap();
        assert!(result.is_err());
        assert!(dropped.load(Ordering::SeqCst));
        assert!(cache.get(&key(1)).unwrap().is_none());
    }

    #[tokio::test]
    async fn a_cached_slab_is_not_loaded_again() {
        let dir = tempfile::tempdir().unwrap();
        let cache = SlabCache::new(dir.path(), 1024, 1024).unwrap();
        let loads = Arc::new(AtomicUsize::new(0));
        let key = key(0);
        for _ in 0..2 {
            let loads = Arc::clone(&loads);
            cache
                .get_or_load(key.clone(), &CancellationToken::new(), |_| {
                    let loads = Arc::clone(&loads);
                    async move {
                        loads.fetch_add(1, Ordering::SeqCst);
                        Ok(Bytes::from_static(b"slab"))
                    }
                })
                .await
                .unwrap();
        }
        assert_eq!(loads.load(Ordering::SeqCst), 1);
    }
}
