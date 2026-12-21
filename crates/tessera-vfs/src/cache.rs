//! Bounded LRU disk cache for ranged reads.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    id: String,
    block: u64,
}

struct CacheEnt {
    size: u64,
}

pub struct DiskCache {
    dir: PathBuf,
    max_bytes: AtomicU64,
    block_size: u64,
    inner: Mutex<Inner>,
}

struct Inner {
    used: u64,
    order: VecDeque<CacheKey>,
    items: HashMap<CacheKey, CacheEnt>,
}

impl DiskCache {
    pub fn open(dir: impl AsRef<Path>, max_bytes: u64, block_size: u64) -> std::io::Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let cache = Self {
            dir,
            max_bytes: AtomicU64::new(max_bytes.max(1)),
            block_size: block_size.max(1),
            inner: Mutex::new(Inner {
                used: 0,
                order: VecDeque::new(),
                items: HashMap::new(),
            }),
        };
        cache.scan_existing();
        Ok(cache)
    }

    fn scan_existing(&self) {
        let mut inner = self.inner.lock();
        let Ok(prefixes) = fs::read_dir(&self.dir) else {
            return;
        };
        for prefix in prefixes.flatten() {
            let prefix_path = prefix.path();
            if !prefix_path.is_dir() {
                continue;
            }
            let Ok(blocks) = fs::read_dir(&prefix_path) else {
                continue;
            };
            for block in blocks.flatten() {
                let path = block.path();
                let Ok(meta) = fs::metadata(&path) else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let Some(block_name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let Ok(block_id) = block_name.parse::<u64>() else {
                    continue;
                };
                // Disk names are hashes, not object ids. Track by the on-disk
                // key so the LRU budget still counts persisted files.
                let id = format!(
                    "{}:{}",
                    prefix_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(""),
                    block_id
                );
                let key = CacheKey { id, block: block_id };
                if inner.items.contains_key(&key) {
                    continue;
                }
                inner.items.insert(
                    key.clone(),
                    CacheEnt {
                        size: meta.len(),
                    },
                );
                inner.used += meta.len();
                inner.order.push_back(key);
            }
        }
        self.evict_locked(&mut inner);
    }

    pub fn block_size(&self) -> u64 {
        self.block_size
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes.load(Ordering::Relaxed)
    }

    pub fn set_max_bytes(&self, max_bytes: u64) {
        self.max_bytes.store(max_bytes.max(1), Ordering::Relaxed);
        let mut inner = self.inner.lock();
        self.evict_locked(&mut inner);
    }

    fn block_path(&self, key: &CacheKey) -> PathBuf {
        let sum = Sha256::digest(key.id.as_bytes());
        self.dir
            .join(hex::encode(&sum[..8]))
            .join(key.block.to_string())
    }

    pub fn get(&self, id: &str, block: u64) -> Option<Vec<u8>> {
        let mut inner = self.inner.lock();
        let key = CacheKey {
            id: id.to_string(),
            block,
        };
        if !inner.items.contains_key(&key) {
            return None;
        }
        match fs::read(self.block_path(&key)) {
            Ok(data) => {
                if let Some(pos) = inner.order.iter().position(|k| k == &key) {
                    inner.order.remove(pos);
                }
                inner.order.push_front(key);
                Some(data)
            }
            Err(_) => {
                self.remove_locked(&mut inner, &key);
                None
            }
        }
    }

    pub fn put(&self, id: &str, block: u64, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let key = CacheKey {
            id: id.to_string(),
            block,
        };
        let path = self.block_path(&key);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if fs::write(&path, data).is_err() {
            return;
        }
        let mut inner = self.inner.lock();
        if let Some(old_size) = inner.items.get(&key).map(|ent| ent.size) {
            inner.used = inner.used.saturating_sub(old_size);
            if let Some(ent) = inner.items.get_mut(&key) {
                ent.size = data.len() as u64;
            }
            inner.used += data.len() as u64;
            if let Some(pos) = inner.order.iter().position(|k| k == &key) {
                inner.order.remove(pos);
            }
            inner.order.push_front(key);
        } else {
            inner.items.insert(
                key.clone(),
                CacheEnt {
                    size: data.len() as u64,
                },
            );
            inner.used += data.len() as u64;
            inner.order.push_front(key);
        }
        self.evict_locked(&mut inner);
    }

    pub fn invalidate(&self, id: &str) {
        let mut inner = self.inner.lock();
        let keys: Vec<CacheKey> = inner
            .items
            .keys()
            .filter(|k| k.id == id)
            .cloned()
            .collect();
        for key in keys {
            self.remove_locked(&mut inner, &key);
        }
    }

    fn evict_locked(&self, inner: &mut Inner) {
        let max_bytes = self.max_bytes.load(Ordering::Relaxed);
        while inner.used > max_bytes && !inner.order.is_empty() {
            if let Some(key) = inner.order.pop_back() {
                self.remove_locked(inner, &key);
            }
        }
    }

    fn remove_locked(&self, inner: &mut Inner, key: &CacheKey) {
        if let Some(ent) = inner.items.remove(key) {
            inner.used = inner.used.saturating_sub(ent.size);
            inner.order.retain(|k| k != key);
            let _ = fs::remove_file(self.block_path(key));
        }
    }

    pub fn used(&self) -> u64 {
        self.inner.lock().used
    }

    pub fn wipe(&self) -> std::io::Result<()> {
        let mut inner = self.inner.lock();
        inner.items.clear();
        inner.order.clear();
        inner.used = 0;
        if self.dir.exists() {
            fs::remove_dir_all(&self.dir)?;
        }
        fs::create_dir_all(&self.dir)?;
        Ok(())
    }
}
