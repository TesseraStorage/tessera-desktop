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
        Ok(Self {
            dir,
            max_bytes: AtomicU64::new(max_bytes.max(1)),
            block_size: block_size.max(1),
            inner: Mutex::new(Inner {
                used: 0,
                order: VecDeque::new(),
                items: HashMap::new(),
            }),
        })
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
