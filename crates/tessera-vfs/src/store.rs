//! Object-store surface the virtual filesystem needs.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::SystemTime;

use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use crate::error::{Result, VfsError};
use crate::path::trash_path;

#[derive(Debug, Clone)]
pub struct VfsObject {
    pub id: String,
    pub path: String,
    pub sha256: String,
    pub size: i64,
    pub mtime: SystemTime,
}

pub trait VfsStore: Send + Sync {
    fn list(&self) -> Result<Vec<VfsObject>>;
    fn read_range(&self, obj: &VfsObject, offset: u64, length: u64) -> Result<Vec<u8>>;
    fn upload(&self, path: &str, data: &[u8], mtime: SystemTime) -> Result<VfsObject>;
    fn reattach(&self, obj: &VfsObject, new_path: &str) -> Result<VfsObject>;
    fn trash(&self, obj: &VfsObject) -> Result<()>;
}

struct MemObj {
    info: VfsObject,
    content: Vec<u8>,
}

/// In-memory store for tests and protocol checks.
pub struct MemStore {
    inner: Mutex<MemInner>,
    blocked: AtomicBool,
    uploads: AtomicUsize,
    reads: AtomicUsize,
    fail_paths: Mutex<std::collections::HashSet<String>>,
}

struct MemInner {
    objects: HashMap<String, MemObj>,
    by_path: HashMap<String, String>,
    seq: u64,
}

impl MemStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(MemInner {
                objects: HashMap::new(),
                by_path: HashMap::new(),
                seq: 0,
            }),
            blocked: AtomicBool::new(false),
            uploads: AtomicUsize::new(0),
            reads: AtomicUsize::new(0),
            fail_paths: Mutex::new(std::collections::HashSet::new()),
        }
    }

    pub fn put(&self, path: &str, content: &str) -> VfsObject {
        self.put_bytes(path, content.as_bytes())
    }

    pub fn put_bytes(&self, path: &str, content: &[u8]) -> VfsObject {
        let mut inner = self.inner.lock();
        inner.put(path, content, SystemTime::now())
    }

    pub fn content(&self, path: &str) -> Option<Vec<u8>> {
        let inner = self.inner.lock();
        let id = inner.by_path.get(path)?;
        inner.objects.get(id).map(|o| o.content.clone())
    }

    pub fn paths(&self) -> Vec<String> {
        let inner = self.inner.lock();
        let mut out: Vec<String> = inner.by_path.keys().cloned().collect();
        out.sort();
        out
    }

    pub fn set_blocked(&self, blocked: bool) {
        self.blocked.store(blocked, Ordering::SeqCst);
    }

    pub fn upload_count(&self) -> usize {
        self.uploads.load(Ordering::SeqCst)
    }

    pub fn read_count(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    pub fn fail_uploads_for(&self, path: &str) {
        self.fail_paths.lock().insert(path.to_string());
    }

    pub fn remove(&self, path: &str) {
        let mut inner = self.inner.lock();
        if let Some(id) = inner.by_path.remove(path) {
            inner.objects.remove(&id);
        }
    }
}

impl Default for MemStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MemInner {
    fn put(&mut self, path: &str, content: &[u8], mtime: SystemTime) -> VfsObject {
        self.seq += 1;
        let sha = hex::encode(Sha256::digest(content));
        let id = format!("{:064x}", self.seq);
        let info = VfsObject {
            id: id.clone(),
            path: path.to_string(),
            sha256: sha,
            size: content.len() as i64,
            mtime,
        };
        if let Some(prev) = self.by_path.remove(path) {
            self.objects.remove(&prev);
        }
        self.objects.insert(
            id.clone(),
            MemObj {
                info: info.clone(),
                content: content.to_vec(),
            },
        );
        self.by_path.insert(path.to_string(), id);
        info
    }
}

impl VfsStore for MemStore {
    fn list(&self) -> Result<Vec<VfsObject>> {
        let inner = self.inner.lock();
        Ok(inner.objects.values().map(|o| o.info.clone()).collect())
    }

    fn read_range(&self, obj: &VfsObject, offset: u64, length: u64) -> Result<Vec<u8>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let inner = self.inner.lock();
        let stored = inner.objects.get(&obj.id).ok_or(VfsError::NotFound)?;
        let start = offset as usize;
        if start >= stored.content.len() {
            return Ok(Vec::new());
        }
        let end = (start + length as usize).min(stored.content.len());
        Ok(stored.content[start..end].to_vec())
    }

    fn upload(&self, path: &str, data: &[u8], mtime: SystemTime) -> Result<VfsObject> {
        if self.blocked.load(Ordering::SeqCst) {
            return Err(VfsError::Message("HTTP 402 insufficient balance".into()));
        }
        if self.fail_paths.lock().contains(path) {
            return Err(VfsError::Message("upload failed for this file".into()));
        }
        self.uploads.fetch_add(1, Ordering::SeqCst);
        let mut inner = self.inner.lock();
        Ok(inner.put(path, data, mtime))
    }

    fn reattach(&self, obj: &VfsObject, new_path: &str) -> Result<VfsObject> {
        if self.blocked.load(Ordering::SeqCst) {
            return Err(VfsError::Message("HTTP 402 insufficient balance".into()));
        }
        let mut inner = self.inner.lock();
        let mut stored = inner.objects.remove(&obj.id).ok_or(VfsError::NotFound)?;
        inner.by_path.remove(&stored.info.path);
        if let Some(prev) = inner.by_path.remove(new_path) {
            inner.objects.remove(&prev);
        }
        stored.info.path = new_path.to_string();
        stored.info.mtime = SystemTime::now();
        let info = stored.info.clone();
        inner.by_path.insert(new_path.to_string(), info.id.clone());
        inner.objects.insert(info.id.clone(), stored);
        Ok(info)
    }

    fn trash(&self, obj: &VfsObject) -> Result<()> {
        if self.blocked.load(Ordering::SeqCst) {
            return Err(VfsError::Message("HTTP 402 insufficient balance".into()));
        }
        let dest = trash_path(&obj.sha256, &obj.path);
        self.reattach(obj, &dest)?;
        Ok(())
    }
}

pub fn hash_bytes(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}
