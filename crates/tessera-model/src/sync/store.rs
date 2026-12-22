//! Object-store side of a sync run. Tests use an in-memory fake.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::pause::PauseGate;
use crate::store::ObjectStore;
use crate::metadata::FileMeta;

#[derive(Debug, Clone)]
pub struct PathInfo {
    pub object_id: String,
    pub path: String,
    pub sha256: String,
    pub size: i64,
    pub mtime: Option<DateTime<Utc>>,
    pub machine: String,
    pub updated: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct UploadRequest {
    pub local_path: PathBuf,
    pub rel_path: String,
    pub name: String,
    pub hash: String,
    pub size: i64,
    pub mtime: Option<DateTime<Utc>>,
    pub root: String,
    pub job_id: String,
}

#[derive(Debug, Clone)]
pub struct SyncEvent {
    pub key: String,
    pub deleted: bool,
    pub updated_at: Option<DateTime<Utc>>,
    pub info: Option<PathInfo>,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum SyncStoreError {
    #[error("{0}")]
    Message(String),
    #[error("payment required")]
    PaymentRequired,
    #[error("{ui}")]
    Remote {
        ui: String,
        raw: String,
        status: Option<u16>,
    },
}

impl SyncStoreError {
    pub fn from_store(err: crate::store::StoreError) -> Self {
        if err.is_payment_required() {
            return Self::PaymentRequired;
        }
        Self::Remote {
            ui: err.to_string(),
            raw: err.raw(),
            status: err.http_status(),
        }
    }

    pub fn raw(&self) -> String {
        match self {
            Self::Message(text) => text.clone(),
            Self::PaymentRequired => "payment required".into(),
            Self::Remote { raw, .. } => raw.clone(),
        }
    }

    pub fn is_auth(&self) -> bool {
        match self {
            Self::Remote { status, raw, .. } => {
                *status == Some(401)
                    || crate::store::http_status_from_text(raw) == Some(401)
                    || {
                        let lower = raw.to_lowercase();
                        lower.contains("unauthorized")
                            || lower.contains("http 401")
                            || lower.contains("not signed")
                    }
            }
            Self::Message(text) => {
                let lower = text.to_lowercase();
                lower.contains("sign in")
                    || lower.contains("unauthorized")
                    || lower.contains("401")
                    || lower.contains("not signed")
            }
            Self::PaymentRequired => false,
        }
    }

    pub fn is_payment_required(&self) -> bool {
        match self {
            Self::PaymentRequired => true,
            Self::Message(text) | Self::Remote { raw: text, .. } => {
                let lower = text.to_lowercase();
                lower.contains("402")
                    || lower.contains("insufficient balance")
                    || lower.contains("payment required")
                    || lower.contains("uploads are not possible")
                    || lower.contains("top up")
            }
        }
    }
}

#[async_trait]
pub trait SyncStore: Send + Sync {
    async fn upload(&self, req: UploadRequest) -> Result<PathInfo, SyncStoreError>;
    /// Upload two or more files together. The default path uploads each file on its own.
    async fn upload_batch(&self, reqs: &[UploadRequest]) -> Vec<Result<PathInfo, SyncStoreError>> {
        let mut out = Vec::with_capacity(reqs.len());
        for req in reqs {
            out.push(self.upload(req.clone()).await);
        }
        out
    }
    async fn download(&self, info: &PathInfo, dest: &Path) -> Result<i64, SyncStoreError>;
    async fn reattach(&self, from: &PathInfo, new_path: &str) -> Result<PathInfo, SyncStoreError>;
    async fn live_paths(&self) -> Result<HashMap<String, PathInfo>, SyncStoreError>;
    async fn object_events(
        &self,
        after: Option<DateTime<Utc>>,
        key: &str,
        limit: usize,
    ) -> Result<Vec<SyncEvent>, SyncStoreError>;
    /// Saved catalog plus its cursor, when the file list has already loaded.
    async fn catalog_snapshot(
        &self,
    ) -> Result<Option<(HashMap<String, PathInfo>, String)>, SyncStoreError> {
        Ok(None)
    }
    async fn download_cancellable(
        &self,
        info: &PathInfo,
        dest: &Path,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<i64, SyncStoreError> {
        if cancel.is_cancelled() {
            return Err(SyncStoreError::Message("cancelled".into()));
        }
        self.download(info, dest).await
    }
}

#[cfg(test)]
pub fn hash_bytes(content: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    if content.is_empty() {
        return crate::metadata::EMPTY_SENTINEL_SHA.to_string();
    }
    let mut hasher = Sha256::new();
    hasher.update(content);
    hex::encode(hasher.finalize())
}

/// In-memory store used by the shared scenario fixtures.
#[cfg(test)]
pub struct MemSyncStore {
    inner: std::sync::Mutex<MemInner>,
}

#[cfg(test)]
use std::sync::Mutex;

#[cfg(test)]
struct MemInner {
    objects: HashMap<String, MemObject>,
    by_path: HashMap<String, String>,
    blocked: bool,
    seq: u64,
    events: Vec<SyncEvent>,
    fail_list: bool,
    fail_list_auth: bool,
    fail_download: bool,
    short_batch: bool,
    catalog_cursor: Option<String>,
    list_calls: u32,
}

#[cfg(test)]
struct MemObject {
    info: PathInfo,
    content: Vec<u8>,
    deleted: bool,
}

#[cfg(test)]
impl MemSyncStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(MemInner {
                objects: HashMap::new(),
                by_path: HashMap::new(),
                blocked: false,
                seq: 0,
                events: Vec::new(),
                fail_list: false,
                fail_list_auth: false,
                fail_download: false,
                short_batch: false,
                catalog_cursor: None,
                list_calls: 0,
            }),
        }
    }

    pub fn set_blocked(&self, blocked: bool) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).blocked = blocked;
    }

    pub fn set_fail_list(&self, fail: bool) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).fail_list = fail;
    }

    pub fn set_fail_list_auth(&self, fail: bool) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).fail_list_auth = fail;
    }

    pub fn set_catalog_cursor(&self, cursor: Option<String>) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).catalog_cursor = cursor;
    }

    pub fn list_calls(&self) -> u32 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).list_calls
    }

    pub fn set_fail_download(&self, fail: bool) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).fail_download = fail;
    }

    pub fn set_short_batch(&self, short: bool) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).short_batch = short;
    }

    pub fn put(&self, remote_path: &str, content: &str, machine: &str, mtime: DateTime<Utc>) -> PathInfo {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.put_locked(remote_path, content.as_bytes(), machine, mtime)
    }

    pub fn content_at(&self, remote_path: &str) -> Option<String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let id = inner.by_path.get(remote_path)?;
        let obj = inner.objects.get(id)?;
        if obj.deleted {
            return None;
        }
        Some(String::from_utf8_lossy(&obj.content).into_owned())
    }

    pub fn live_contains(&self, needle: &str) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.by_path.keys().any(|p| p.contains(needle))
    }

    pub fn has_trash(&self) -> bool {
        self.live_contains(".tessera-trash/")
    }

    pub fn push_replace(&self, paths: &[PathInfo]) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.events.clear();
        inner.events.push(SyncEvent {
            key: "replace:".into(),
            deleted: false,
            updated_at: None,
            info: None,
        });
        for info in paths {
            inner.events.push(SyncEvent {
                key: info.object_id.clone(),
                deleted: false,
                updated_at: info.updated,
                info: Some(info.clone()),
            });
        }
    }
}

#[cfg(test)]
impl MemInner {
    fn put_locked(
        &mut self,
        remote_path: &str,
        content: &[u8],
        machine: &str,
        mtime: DateTime<Utc>,
    ) -> PathInfo {
        self.seq += 1;
        let hash = hash_bytes(content);
        let id = format!("{:064x}", self.seq);
        let info = PathInfo {
            object_id: id.clone(),
            path: remote_path.to_string(),
            sha256: hash,
            size: content.len() as i64,
            mtime: Some(mtime),
            machine: machine.to_string(),
            updated: Some(mtime),
        };
        if let Some(old) = self.by_path.get(remote_path).cloned() {
            if let Some(obj) = self.objects.get_mut(&old) {
                obj.deleted = true;
            }
        }
        self.objects.insert(
            id.clone(),
            MemObject {
                info: info.clone(),
                content: content.to_vec(),
                deleted: false,
            },
        );
        self.by_path.insert(remote_path.to_string(), id);
        self.events.push(SyncEvent {
            key: info.object_id.clone(),
            deleted: false,
            updated_at: info.updated,
            info: Some(info.clone()),
        });
        info
    }
}

#[cfg(test)]
#[async_trait]
impl SyncStore for MemSyncStore {
    async fn upload(&self, req: UploadRequest) -> Result<PathInfo, SyncStoreError> {
        let data = std::fs::read(&req.local_path).map_err(|e| SyncStoreError::Message(e.to_string()))?;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.blocked {
            return Err(SyncStoreError::PaymentRequired);
        }
        let mtime = req.mtime.unwrap_or_else(Utc::now);
        Ok(inner.put_locked(&req.rel_path, &data, "testhost", mtime))
    }

    async fn upload_batch(&self, reqs: &[UploadRequest]) -> Vec<Result<PathInfo, SyncStoreError>> {
        if self.inner.lock().unwrap_or_else(|e| e.into_inner()).short_batch {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(reqs.len());
        for req in reqs {
            out.push(self.upload(req.clone()).await);
        }
        out
    }

    async fn download(&self, info: &PathInfo, dest: &Path) -> Result<i64, SyncStoreError> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let obj = inner
            .objects
            .get(&info.object_id)
            .ok_or_else(|| SyncStoreError::Message("object not found".into()))?;
        if obj.deleted {
            return Err(SyncStoreError::Message("object not found".into()));
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| SyncStoreError::Message(e.to_string()))?;
        }
        std::fs::write(dest, &obj.content).map_err(|e| SyncStoreError::Message(e.to_string()))?;
        if inner.fail_download {
            return Err(SyncStoreError::Message("download failed".into()));
        }
        if let Some(mtime) = info.mtime {
            let sys = std::time::SystemTime::from(mtime);
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .open(dest)
                .and_then(|f| f.set_modified(sys));
        }
        Ok(obj.content.len() as i64)
    }

    async fn reattach(&self, from: &PathInfo, new_path: &str) -> Result<PathInfo, SyncStoreError> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut obj = inner
            .objects
            .get(&from.object_id)
            .cloned()
            .ok_or_else(|| SyncStoreError::Message("object not found".into()))?;
        if obj.deleted {
            return Err(SyncStoreError::Message("object not found".into()));
        }
        if inner.by_path.get(&obj.info.path) == Some(&from.object_id) {
            inner.by_path.remove(&obj.info.path);
        }
        obj.info.path = new_path.to_string();
        obj.info.updated = Some(Utc::now());
        inner.by_path.insert(new_path.to_string(), from.object_id.clone());
        inner.objects.insert(from.object_id.clone(), obj.clone());
        Ok(obj.info)
    }

    async fn live_paths(&self) -> Result<HashMap<String, PathInfo>, SyncStoreError> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.list_calls = inner.list_calls.saturating_add(1);
        if inner.fail_list_auth {
            return Err(SyncStoreError::Remote {
                ui: "Couldn't load your files. Try again.".into(),
                raw: "HTTP 401 unauthorized".into(),
                status: Some(401),
            });
        }
        if inner.fail_list {
            return Err(SyncStoreError::Message(
                "connection refused while listing files".into(),
            ));
        }
        let mut out = HashMap::new();
        for (path, id) in &inner.by_path {
            if let Some(obj) = inner.objects.get(id) {
                if !obj.deleted {
                    out.insert(path.clone(), obj.info.clone());
                }
            }
        }
        Ok(out)
    }

    async fn catalog_snapshot(
        &self,
    ) -> Result<Option<(HashMap<String, PathInfo>, String)>, SyncStoreError> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(cursor) = inner.catalog_cursor.clone() else {
            return Ok(None);
        };
        let mut out = HashMap::new();
        for (path, id) in &inner.by_path {
            if let Some(obj) = inner.objects.get(id) {
                if !obj.deleted {
                    out.insert(path.clone(), obj.info.clone());
                }
            }
        }
        Ok(Some((out, cursor)))
    }

    async fn object_events(
        &self,
        _after: Option<DateTime<Utc>>,
        _key: &str,
        _limit: usize,
    ) -> Result<Vec<SyncEvent>, SyncStoreError> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(inner.events.clone())
    }
}

#[cfg(test)]
impl Clone for MemObject {
    fn clone(&self) -> Self {
        Self {
            info: self.info.clone(),
            content: self.content.clone(),
            deleted: self.deleted,
        }
    }
}

/// Production adapter over the desktop [`ObjectStore`].
pub struct LiveSyncStore {
    store: std::sync::Arc<dyn ObjectStore>,
    machine: String,
    db: Option<std::sync::Arc<crate::db::Database>>,
}

impl LiveSyncStore {
    #[allow(dead_code)]
    pub fn new(store: std::sync::Arc<dyn ObjectStore>, machine: impl Into<String>) -> Self {
        Self {
            store,
            machine: machine.into(),
            db: None,
        }
    }

    pub fn with_catalog(
        store: std::sync::Arc<dyn ObjectStore>,
        machine: impl Into<String>,
        db: std::sync::Arc<crate::db::Database>,
    ) -> Self {
        Self {
            store,
            machine: machine.into(),
            db: Some(db),
        }
    }

    fn path_info(&self, record: crate::catalog::ObjectRecord) -> PathInfo {
        PathInfo {
            object_id: record.object_id,
            path: record.remote_path,
            sha256: record.sha256,
            size: record.size,
            mtime: record.mtime.as_deref().and_then(parse_time),
            machine: self.machine.clone(),
            updated: parse_time(&record.remote_updated),
        }
    }
}

#[async_trait]
impl SyncStore for LiveSyncStore {
    async fn upload(&self, req: UploadRequest) -> Result<PathInfo, SyncStoreError> {
        let meta = FileMeta {
            name: req.name,
            path: req.rel_path.clone(),
            sha256: req.hash,
            size: req.size,
            mode: "0644".into(),
            mtime: req.mtime.unwrap_or_else(Utc::now),
            machine: self.machine.clone(),
            root: req.root,
        };
        let pause = std::sync::Arc::new(PauseGate::new());
        let cancel = tokio_util::sync::CancellationToken::new();
        let record = self
            .store
            .upload(
                &req.job_id,
                &req.local_path,
                &meta,
                std::sync::Arc::new(|_, _| {}),
                pause,
                &cancel,
            )
            .await
            .map_err(SyncStoreError::from_store)?;
        Ok(self.path_info(record))
    }

    async fn upload_batch(&self, reqs: &[UploadRequest]) -> Vec<Result<PathInfo, SyncStoreError>> {
        let sizes: Vec<u64> = reqs.iter().map(|req| req.size.max(0) as u64).collect();
        let batches = crate::pack::plan_upload_batches(&sizes);
        let mut out: Vec<Result<PathInfo, SyncStoreError>> = (0..reqs.len())
            .map(|_| Err(SyncStoreError::Message("upload did not finish".into())))
            .collect();
        for batch in batches {
            match batch {
                crate::pack::UploadBatch::Single(index) => {
                    out[index] = self.upload(reqs[index].clone()).await;
                }
                crate::pack::UploadBatch::Packed(indexes) => {
                    let files: Vec<crate::store::PackedFile> = indexes
                        .iter()
                        .map(|index| {
                            let req = &reqs[*index];
                            crate::store::PackedFile {
                                job_id: req.job_id.clone(),
                                local: req.local_path.clone(),
                                meta: FileMeta {
                                    name: req.name.clone(),
                                    path: req.rel_path.clone(),
                                    sha256: req.hash.clone(),
                                    size: req.size,
                                    mode: "0644".into(),
                                    mtime: req.mtime.unwrap_or_else(Utc::now),
                                    machine: self.machine.clone(),
                                    root: req.root.clone(),
                                },
                            }
                        })
                        .collect();
                    let pause = std::sync::Arc::new(PauseGate::new());
                    let cancel = tokio_util::sync::CancellationToken::new();
                    match self
                        .store
                        .upload_packed(
                            &files,
                            std::sync::Arc::new(|_, _| {}),
                            pause,
                            &cancel,
                        )
                        .await
                    {
                        Ok(records) if records.len() == indexes.len() => {
                            for (slot, record) in indexes.iter().zip(records) {
                                out[*slot] = Ok(self.path_info(record));
                            }
                        }
                        Ok(_) => {
                            for index in indexes {
                                out[index] = Err(SyncStoreError::Message(
                                    "The upload could not finish. Try again.".into(),
                                ));
                            }
                        }
                        Err(err) => {
                            let mapped = if err.is_payment_required() {
                                SyncStoreError::PaymentRequired
                            } else {
                                SyncStoreError::Message(err.to_string())
                            };
                            for index in indexes {
                                out[index] = Err(mapped.clone());
                            }
                        }
                    }
                }
            }
        }
        out
    }

    async fn download(&self, info: &PathInfo, dest: &Path) -> Result<i64, SyncStoreError> {
        let record = crate::catalog::ObjectRecord {
            object_id: info.object_id.clone(),
            remote_path: info.path.clone(),
            logical_path: info.path.clone(),
            sha256: info.sha256.clone(),
            size: info.size,
            mtime: info.mtime.map(|t| t.to_rfc3339()),
            remote_updated: info
                .updated
                .map(|t| t.to_rfc3339())
                .unwrap_or_else(|| Utc::now().to_rfc3339()),
            kind: crate::catalog::ObjectKind::File,
            version: 1,
            local_path: None,
            local_sha256: None,
            local_size: None,
            local_mtime: None,
        };
        let pause = std::sync::Arc::new(PauseGate::new());
        let cancel = tokio_util::sync::CancellationToken::new();
        self.store
            .download(&record, dest, std::sync::Arc::new(|_, _| {}), pause, &cancel)
            .await
            .map_err(SyncStoreError::from_store)?;
        if let Some(mtime) = info.mtime {
            let sys = std::time::SystemTime::from(mtime);
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .open(dest)
                .and_then(|f| f.set_modified(sys));
        }
        Ok(info.size)
    }

    async fn download_cancellable(
        &self,
        info: &PathInfo,
        dest: &Path,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<i64, SyncStoreError> {
        let record = crate::catalog::ObjectRecord {
            object_id: info.object_id.clone(),
            remote_path: info.path.clone(),
            logical_path: info.path.clone(),
            sha256: info.sha256.clone(),
            size: info.size,
            mtime: info.mtime.map(|t| t.to_rfc3339()),
            remote_updated: info
                .updated
                .map(|t| t.to_rfc3339())
                .unwrap_or_else(|| Utc::now().to_rfc3339()),
            kind: crate::catalog::ObjectKind::File,
            version: 1,
            local_path: None,
            local_sha256: None,
            local_size: None,
            local_mtime: None,
        };
        let pause = std::sync::Arc::new(PauseGate::new());
        self.store
            .download(&record, dest, std::sync::Arc::new(|_, _| {}), pause, cancel)
            .await
            .map_err(SyncStoreError::from_store)?;
        if cancel.is_cancelled() {
            let _ = std::fs::remove_file(dest);
            return Err(SyncStoreError::Message("cancelled".into()));
        }
        if let Some(mtime) = info.mtime {
            let sys = std::time::SystemTime::from(mtime);
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .open(dest)
                .and_then(|f| f.set_modified(sys));
        }
        Ok(info.size)
    }

    async fn reattach(&self, from: &PathInfo, new_path: &str) -> Result<PathInfo, SyncStoreError> {
        let record = crate::catalog::ObjectRecord {
            object_id: from.object_id.clone(),
            remote_path: from.path.clone(),
            logical_path: from.path.clone(),
            sha256: from.sha256.clone(),
            size: from.size,
            mtime: from.mtime.map(|t| t.to_rfc3339()),
            remote_updated: from
                .updated
                .map(|t| t.to_rfc3339())
                .unwrap_or_else(|| Utc::now().to_rfc3339()),
            kind: crate::catalog::ObjectKind::File,
            version: 1,
            local_path: None,
            local_sha256: None,
            local_size: None,
            local_mtime: None,
        };
        let updated = self
            .store
            .rewrite(&record, new_path)
            .await
            .map_err(SyncStoreError::from_store)?;
        Ok(PathInfo {
            object_id: updated.object_id,
            path: updated.remote_path,
            sha256: updated.sha256,
            size: updated.size,
            mtime: updated.mtime.as_deref().and_then(parse_time),
            machine: self.machine.clone(),
            updated: parse_time(&updated.remote_updated),
        })
    }

    async fn live_paths(&self) -> Result<HashMap<String, PathInfo>, SyncStoreError> {
        let rows = self
            .store
            .list_objects()
            .await
            .map_err(SyncStoreError::from_store)?;
        Ok(newest_files(rows, &self.machine))
    }

    async fn catalog_snapshot(
        &self,
    ) -> Result<Option<(HashMap<String, PathInfo>, String)>, SyncStoreError> {
        let Some(db) = &self.db else {
            return Ok(None);
        };
        let snapshot = |db: &crate::db::Database| -> Result<Option<(HashMap<String, PathInfo>, String)>, SyncStoreError> {
            let Some(cursor) = db
                .meta("objects_cursor")
                .map_err(|err| SyncStoreError::Message(err.to_string()))?
            else {
                return Ok(None);
            };
            if cursor.trim().is_empty() {
                return Ok(None);
            }
            let rows = db
                .objects()
                .map_err(|err| SyncStoreError::Message(err.to_string()))?;
            Ok(Some((newest_files(rows, &self.machine), cursor)))
        };
        if let Some(found) = snapshot(db)? {
            return Ok(Some(found));
        }
        if db.catalog_gate().is_active() {
            db.catalog_gate().wait_until_idle().await;
            return snapshot(db);
        }
        Ok(None)
    }

    async fn object_events(
        &self,
        _after: Option<DateTime<Utc>>,
        key: &str,
        _limit: usize,
    ) -> Result<Vec<SyncEvent>, SyncStoreError> {
        let cursor = catalog_cursor(_after, key);
        let batch = self
            .store
            .sync_catalog(cursor)
            .await
            .map_err(SyncStoreError::from_store)?;
        let mut events = Vec::new();
        if let Some(rows) = batch.replace {
            events.push(SyncEvent {
                key: "replace:".into(),
                deleted: false,
                updated_at: None,
                info: None,
            });
            for row in rows {
                events.push(event_from_record(row, false));
            }
            if let Some(token) = batch.cursor {
                events.push(SyncEvent {
                    key: token,
                    deleted: false,
                    updated_at: None,
                    info: None,
                });
            }
        } else {
            for row in batch.upserts {
                events.push(event_from_record(row, false));
            }
            for id in batch.deleted {
                events.push(SyncEvent {
                    key: id,
                    deleted: true,
                    updated_at: Some(Utc::now()),
                    info: None,
                });
            }
            if let Some(token) = batch.cursor {
                events.push(SyncEvent {
                    key: token,
                    deleted: false,
                    updated_at: None,
                    info: None,
                });
            }
        }
        Ok(events)
    }
}

fn newest_files(
    rows: Vec<crate::catalog::ObjectRecord>,
    machine: &str,
) -> HashMap<String, PathInfo> {
    let mut out: HashMap<String, PathInfo> = HashMap::new();
    for row in rows {
        if row.kind != crate::catalog::ObjectKind::File {
            continue;
        }
        let path = super::paths::remote_slash(&row.remote_path);
        let info = PathInfo {
            object_id: row.object_id,
            path: path.clone(),
            sha256: row.sha256,
            size: row.size,
            mtime: row.mtime.as_deref().and_then(parse_time),
            machine: machine.to_string(),
            updated: parse_time(&row.remote_updated),
        };
        match out.get(&path) {
            Some(prev)
                if prev.updated > info.updated
                    || (prev.updated == info.updated && prev.object_id >= info.object_id) => {}
            _ => {
                out.insert(path, info);
            }
        }
    }
    out
}

fn catalog_cursor(after: Option<DateTime<Utc>>, key: &str) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    if key.contains(' ') {
        return Some(key.to_string());
    }
    after.map(|stamp| {
        format!(
            "{} {}",
            stamp.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            key
        )
    })
}

fn event_from_record(row: crate::catalog::ObjectRecord, deleted: bool) -> SyncEvent {
    SyncEvent {
        key: row.object_id.clone(),
        deleted,
        updated_at: parse_time(&row.remote_updated),
        info: Some(PathInfo {
            object_id: row.object_id,
            path: super::paths::remote_slash(&row.remote_path),
            sha256: row.sha256,
            size: row.size,
            mtime: row.mtime.as_deref().and_then(parse_time),
            machine: String::new(),
            updated: parse_time(&row.remote_updated),
        }),
    }
}

fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

#[cfg(test)]
mod catalog_wait_tests {
    use super::*;
    use crate::catalog::{ObjectKind, ObjectRecord};
    use crate::db::Database;
    use crate::store::{ObjectStore, StoreError};
    use crate::PauseGate;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    struct CountingStore {
        lists: AtomicUsize,
    }

    #[async_trait]
    impl ObjectStore for CountingStore {
        async fn upload(
            &self,
            _job_id: &str,
            _local: &Path,
            _meta: &crate::metadata::FileMeta,
            _progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
            _pause: Arc<PauseGate>,
            _cancel: &CancellationToken,
        ) -> Result<ObjectRecord, StoreError> {
            Err(StoreError::Message("unused".into()))
        }
        async fn download(
            &self,
            _object: &ObjectRecord,
            _dest: &Path,
            _progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
            _pause: Arc<PauseGate>,
            _cancel: &CancellationToken,
        ) -> Result<(), StoreError> {
            Err(StoreError::Message("unused".into()))
        }
        async fn list_objects(&self) -> Result<Vec<ObjectRecord>, StoreError> {
            self.lists.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }
        async fn object_present(&self, _object_id: &str) -> Result<bool, StoreError> {
            Ok(false)
        }
        async fn rewrite(
            &self,
            object: &ObjectRecord,
            _new_remote_path: &str,
        ) -> Result<ObjectRecord, StoreError> {
            Ok(object.clone())
        }
        async fn delete(&self, _object_id: &str) -> Result<(), StoreError> {
            Ok(())
        }
        async fn open_source(
            &self,
            _object: &ObjectRecord,
        ) -> Result<Arc<dyn crate::source::RangeSource>, StoreError> {
            Err(StoreError::Message("unused".into()))
        }
    }

    #[tokio::test]
    async fn folder_sync_waits_for_the_engine_catalog_instead_of_listing_again() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Database::open(&dir.path().join("library.db")).unwrap());
        let gate_gen = db.catalog_gate().begin();
        let store = Arc::new(CountingStore {
            lists: AtomicUsize::new(0),
        });
        let live = LiveSyncStore::with_catalog(store.clone(), "test", db.clone());
        let waiter = tokio::spawn(async move { live.catalog_snapshot().await });
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        assert_eq!(store.lists.load(Ordering::SeqCst), 0);
        db.upsert_object(ObjectRecord {
            object_id: "a".into(),
            remote_path: "notes.txt".into(),
            logical_path: "notes.txt".into(),
            sha256: "ab".repeat(32),
            size: 4,
            mtime: None,
            remote_updated: "2026-01-01T00:00:00Z".into(),
            kind: ObjectKind::File,
            version: 1,
            local_path: None,
            local_sha256: None,
            local_size: None,
            local_mtime: None,
        })
        .unwrap();
        db.set_meta("objects_cursor", "done-token").unwrap();
        db.catalog_gate().end(gate_gen);
        let snapshot = waiter.await.unwrap().unwrap().expect("seeded catalog");
        assert_eq!(snapshot.1, "done-token");
        assert!(snapshot.0.contains_key("notes.txt"));
        assert_eq!(store.lists.load(Ordering::SeqCst), 0);
    }
}
