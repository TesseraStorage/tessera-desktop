//! Upload and download queue. Jobs live in the database. Pause, cancel and
//! retry apply to those rows. A future sync loop enqueues the same jobs.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use futures_util::future::BoxFuture;
use rand::RngCore;
use tokio::sync::{watch, Notify};
use tokio_util::sync::CancellationToken;

use crate::balance::TransferGate;
use crate::catalog::{self, ObjectKind, ObjectRecord, Selection};
use crate::db::{self, Database, Direction, Job, JobStatus};
use crate::metadata::{self, FileMeta};
use crate::paths::{self, reject_upload_path};
use crate::pause::PauseGate;
use crate::store::{CatalogPage, CatalogProgress, CatalogProgressFn, ObjectStore, StoreError};

/// What to do when the destination folder already has that name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveChoice {
    Replace,
    KeepBoth,
}

/// A name that is already in the destination folder.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MoveConflict {
    pub name: String,
    pub folder: String,
    pub is_folder: bool,
}

fn join_dest(dest_dir: &str, name: &str) -> String {
    if dest_dir.is_empty() {
        name.to_string()
    } else {
        format!("{dest_dir}/{name}")
    }
}

fn path_taken(objects: &[ObjectRecord], path: &str) -> bool {
    objects.iter().any(|object| {
        matches!(object.kind, ObjectKind::File | ObjectKind::Folder)
            && (object.logical_path == path || object.logical_path.starts_with(&format!("{path}/")))
    })
}

fn source_is_folder(objects: &[ObjectRecord], source: &str) -> bool {
    objects.iter().any(|object| {
        object.kind == ObjectKind::Folder && object.logical_path == source
            || object.logical_path.starts_with(&format!("{source}/"))
    }) && !objects
        .iter()
        .any(|object| object.kind == ObjectKind::File && object.logical_path == source)
}

/// `movie.mp4` becomes `movie (2).mp4`. A name with no extension becomes `name (2)`.
fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(index) if index > 0 => (&name[..index], &name[index..]),
        _ => (name, ""),
    };
    for number in 2..10_000 {
        let candidate = format!("{stem} ({number}){ext}");
        if !taken(&candidate) {
            return candidate;
        }
    }
    format!("{stem} (2){ext}")
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("{0}")]
    Store(#[from] StoreError),
    #[error("{0}")]
    Db(#[from] crate::db::DbError),
    #[error("{0}")]
    Path(#[from] paths::PathError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Meta(#[from] metadata::MetaError),
    #[error("That file isn't on Tessera anymore.")]
    NotFound(String),
    #[error("{0}")]
    Blocked(String),
}

/// Storage calls in flight for trash, empty trash, and move.
const BULK_LIMIT: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkTick {
    pub key: String,
    pub removed: bool,
    pub done: u32,
    pub total: u32,
}

/// Optional progress hook. The window uses it to update the list while work runs.
#[derive(Clone)]
pub struct BulkProgress {
    hook: Arc<dyn Fn(BulkTick) + Send + Sync>,
}

impl BulkProgress {
    pub fn none() -> Self {
        Self {
            hook: Arc::new(|_| {}),
        }
    }

    pub fn on(hook: impl Fn(BulkTick) + Send + Sync + 'static) -> Self {
        Self {
            hook: Arc::new(hook),
        }
    }

    fn tick(&self, tick: BulkTick) {
        (self.hook)(tick);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkReport {
    pub failed: Vec<String>,
    pub done: u32,
    pub total: u32,
}

struct WorkGroup {
    remaining: AtomicUsize,
    failed: AtomicBool,
}

enum StoreOp {
    Trash(String),
    Delete(String),
}

struct StoreJob {
    report_as: String,
    op: StoreOp,
}

struct MoveStep {
    report_as: String,
    object: ObjectRecord,
    remote: String,
    new_logical: String,
}

fn note_group(
    groups: &HashMap<String, WorkGroup>,
    key: &str,
    ok: bool,
    finished: &AtomicU32,
    progress: &BulkProgress,
    total: u32,
    failed_keys: &Mutex<Vec<String>>,
) {
    let Some(group) = groups.get(key) else {
        return;
    };
    if !ok {
        group.failed.store(true, Ordering::SeqCst);
    }
    let left = group.remaining.fetch_sub(1, Ordering::SeqCst) - 1;
    if left == 0 {
        let removed = !group.failed.load(Ordering::SeqCst);
        if !removed {
            failed_keys
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .push(key.to_string());
        }
        let done = finished.fetch_add(1, Ordering::SeqCst) + 1;
        progress.tick(BulkTick {
            key: key.to_string(),
            removed,
            done,
            total,
        });
    }
}

fn collapse_roots(paths: &[String]) -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    for source in paths {
        let source = source.trim_matches('/').to_string();
        if source.is_empty() {
            continue;
        }
        if roots
            .iter()
            .any(|root| source == *root || source.starts_with(&format!("{root}/")))
        {
            continue;
        }
        roots.retain(|root| !root.starts_with(&format!("{source}/")));
        roots.push(source);
    }
    roots
}

struct Control {
    pause: Arc<PauseGate>,
    cancel: CancellationToken,
    started: AtomicBool,
}

type GateRefresh = Arc<dyn Fn() -> BoxFuture<'static, Option<TransferGate>> + Send + Sync>;
type RefreshWait = watch::Receiver<Option<Result<(), String>>>;

struct RefreshSlot {
    id: u64,
    rx: RefreshWait,
}

struct RefreshLeaderGuard {
    flight: Arc<Mutex<Option<RefreshSlot>>>,
    db: Arc<Database>,
    id: u64,
    gate_gen: u64,
    tx: watch::Sender<Option<Result<(), String>>>,
    finished: bool,
}

impl RefreshLeaderGuard {
    fn finish(&mut self, result: &Result<(), EngineError>) {
        if self.finished {
            return;
        }
        self.finished = true;
        let shared = result.as_ref().map(|_| ()).map_err(|err| err.to_string());
        let _ = self.tx.send(Some(shared));
        self.clear_slot();
        self.db.catalog_gate().end(self.gate_gen);
    }

    fn clear_slot(&self) {
        let mut slot = self.flight.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().map(|current| current.id) == Some(self.id) {
            *slot = None;
        }
    }
}

impl Drop for RefreshLeaderGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let _ = self.tx.send(Some(Err(
            "Couldn't load your files. Try again.".into(),
        )));
        self.clear_slot();
        self.db.catalog_gate().end(self.gate_gen);
        self.finished = true;
    }
}

pub struct Engine {
    db: Arc<Database>,
    store: Arc<dyn ObjectStore>,
    controls: Mutex<std::collections::HashMap<String, Arc<Control>>>,
    gate: Mutex<TransferGate>,
    /// Re-reads the account before a transfer. `None` leaves the cached gate.
    gate_refresh: Mutex<Option<GateRefresh>>,
    machine: String,
    notify: Notify,
    stop: CancellationToken,
    parallel: Mutex<usize>,
    /// In-flight catalog catch-up. Concurrent callers join this instead of starting another listing.
    refresh_flight: Arc<Mutex<Option<RefreshSlot>>>,
    refresh_ids: AtomicU64,
    catalog_progress: Mutex<Option<CatalogProgressFn>>,
    /// When set, queued uploads wait so Optimize storage can rewrite files.
    hold_uploads: AtomicBool,
}

impl Engine {
    pub fn new(
        db: Arc<Database>,
        store: Arc<dyn ObjectStore>,
        machine: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            store,
            controls: Mutex::new(std::collections::HashMap::new()),
            gate: Mutex::new(TransferGate::default()),
            gate_refresh: Mutex::new(None),
            machine: machine.into(),
            notify: Notify::new(),
            stop: CancellationToken::new(),
            parallel: Mutex::new(3),
            refresh_flight: Arc::new(Mutex::new(None)),
            refresh_ids: AtomicU64::new(1),
            catalog_progress: Mutex::new(None),
            hold_uploads: AtomicBool::new(false),
        })
    }

    pub fn set_hold_uploads(&self, hold: bool) {
        self.hold_uploads.store(hold, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// How many uploads or downloads may run at once. Clamped to 1..=8.
    pub fn set_parallel(&self, n: u32) {
        let n = n.clamp(1, 8) as usize;
        *self.parallel.lock().unwrap_or_else(|e| e.into_inner()) = n;
    }

    pub fn set_gate(&self, gate: TransferGate) {
        *self.gate.lock().unwrap_or_else(|e| e.into_inner()) = gate;
    }

    /// Called before each upload and download. A `None` result keeps the
    /// cached gate, so a failed account lookup does not invent a new block.
    pub fn set_gate_refresh<F, Fut>(&self, refresh: F)
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<TransferGate>> + Send + 'static,
    {
        let refresh = Arc::new(refresh);
        let boxed: GateRefresh = Arc::new(move || {
            let refresh = Arc::clone(&refresh);
            Box::pin(async move { refresh().await })
        });
        *self.gate_refresh.lock().unwrap_or_else(|e| e.into_inner()) = Some(boxed);
    }

    pub fn gate(&self) -> TransferGate {
        self.gate.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    async fn reload_gate(&self) {
        let refresh = self
            .gate_refresh
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(refresh) = refresh {
            if let Some(gate) = refresh().await {
                self.set_gate(gate);
            }
        }
    }

    pub fn start(self: &Arc<Self>) {
        let engine = Arc::clone(self);
        tokio::spawn(async move { engine.run_loop().await });
    }

    pub fn stop(&self) {
        self.stop.cancel();
        self.notify.notify_waiters();
    }

    pub fn jobs(&self) -> Result<Vec<Job>, EngineError> {
        Ok(self.db.jobs()?)
    }

    pub fn enqueue_upload(&self, local: &Path, remote: &str) -> Result<String, EngineError> {
        let remote = reject_upload_path(remote)?;
        self.enqueue_upload_path(local, remote)
    }

    /// Queue several uploads, then start them together so small files can share a batch.
    pub fn enqueue_uploads(&self, items: &[(PathBuf, String)]) -> Result<Vec<String>, EngineError> {
        let mut ids = Vec::with_capacity(items.len());
        for (local, remote) in items {
            let remote = reject_upload_path(remote)?;
            ids.push(self.enqueue_upload_path_quiet(local, remote)?);
        }
        self.notify.notify_one();
        Ok(ids)
    }

    /// Upload a thumbnail object. User paths still go through [`enqueue_upload`],
    /// which refuses reserved namespaces. Only `.tessera-thumbs/...` is allowed here.
    pub fn enqueue_thumb(&self, local: &Path, remote: &str) -> Result<String, EngineError> {
        let remote = paths::normalize_rel(remote)?;
        if !paths::is_namespace(&remote, paths::THUMB_PREFIX) {
            return Err(paths::PathError::Reserved(remote).into());
        }
        self.enqueue_upload_path(local, remote)
    }

    /// Create an empty folder by uploading a hidden placeholder object.
    /// The browser shows `logical` as a folder and hides the placeholder.
    /// `tessera list` still shows the placeholder path.
    pub fn create_folder(&self, logical: &str) -> Result<String, EngineError> {
        let logical = paths::reject_upload_path(logical)?;
        if self.db.object_by_path(&logical)?.is_some() {
            return Err(EngineError::Blocked(
                "A file with that name already exists.".into(),
            ));
        }
        let objects = self.db.objects()?;
        let exists = objects.iter().any(|object| {
            object.kind == catalog::ObjectKind::Folder && object.logical_path == logical
                || object.kind == catalog::ObjectKind::File
                    && object.logical_path.starts_with(&format!("{logical}/"))
        });
        if exists {
            return Err(EngineError::Blocked("That folder already exists.".into()));
        }
        let remote = paths::folder_marker_remote(&logical);
        let file = std::env::temp_dir().join(format!("tessera-folder-{}", uuid_like(&logical)));
        std::fs::write(&file, b"")?;
        self.enqueue_reserved(&file, &remote, paths::FOLDER_PREFIX)
    }

    /// Trash every file inside a folder and delete its placeholder objects.
    pub async fn remove_folder(self: &Arc<Self>, logical: &str) -> Result<(), EngineError> {
        let logical = logical.trim_matches('/').to_string();
        if logical.is_empty() {
            return Err(EngineError::NotFound(logical));
        }
        let report = self
            .discard_selection(&[], &[logical], BulkProgress::none())
            .await?;
        if report.failed.is_empty() {
            Ok(())
        } else {
            Err(EngineError::Blocked(
                "Couldn't move that folder to Trash. Try again.".into(),
            ))
        }
    }

    fn enqueue_reserved(
        &self,
        local: &Path,
        remote: &str,
        prefix: &str,
    ) -> Result<String, EngineError> {
        let remote = paths::normalize_rel(remote)?;
        if !paths::is_namespace(&remote, prefix) {
            return Err(paths::PathError::Reserved(remote).into());
        }
        self.enqueue_upload_path(local, remote)
    }

    fn enqueue_upload_path(&self, local: &Path, remote: String) -> Result<String, EngineError> {
        let id = self.enqueue_upload_path_quiet(local, remote)?;
        self.notify.notify_one();
        Ok(id)
    }

    fn enqueue_upload_path_quiet(&self, local: &Path, remote: String) -> Result<String, EngineError> {
        let total = std::fs::metadata(local)
            .map(|m| i64::try_from(m.len()).unwrap_or(0))
            .unwrap_or(0);
        self.enqueue_quiet(Direction::Upload, remote, local.to_path_buf(), total, None)
    }

    pub fn enqueue_download(&self, remote: &str, local: &Path) -> Result<String, EngineError> {
        let object = self
            .db
            .object_by_path(remote)?
            .ok_or_else(|| EngineError::NotFound(remote.into()))?;
        self.enqueue(
            Direction::Download,
            object.logical_path,
            local.to_path_buf(),
            object.size,
            Some(object.object_id),
        )
    }

    pub fn enqueue_downloads(
        &self,
        selections: &[Selection],
        dest: &Path,
    ) -> Result<Vec<String>, EngineError> {
        let objects = self.db.objects()?;
        let plan = catalog::plan_downloads(&objects, selections, dest);
        let mut ids = Vec::new();
        for (remote, local) in plan {
            if let Some(parent) = local.parent() {
                std::fs::create_dir_all(parent)?;
            }
            ids.push(self.enqueue_download(&remote, &local)?);
        }
        Ok(ids)
    }

    fn enqueue(
        &self,
        direction: Direction,
        remote: String,
        local: PathBuf,
        total: i64,
        object_id: Option<String>,
    ) -> Result<String, EngineError> {
        let id = new_id();
        let now = db::now_stamp();
        let job = Job {
            id: id.clone(),
            direction,
            remote_path: remote,
            local_path: local.to_string_lossy().to_string(),
            object_id,
            sha256: None,
            bytes_done: 0,
            bytes_total: total.max(0),
            status: JobStatus::Queued,
            error: None,
            created_at: now.clone(),
            updated_at: now,
        };
        self.db.insert_job(&job)?;
        self.controls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id.clone(),
                Arc::new(Control {
                    pause: Arc::new(PauseGate::new()),
                    cancel: CancellationToken::new(),
                    started: AtomicBool::new(false),
                }),
            );
        self.notify.notify_one();
        Ok(id)
    }

    fn enqueue_quiet(
        &self,
        direction: Direction,
        remote: String,
        local: PathBuf,
        total: i64,
        object_id: Option<String>,
    ) -> Result<String, EngineError> {
        let id = new_id();
        let now = db::now_stamp();
        let job = Job {
            id: id.clone(),
            direction,
            remote_path: remote,
            local_path: local.to_string_lossy().to_string(),
            object_id,
            sha256: None,
            bytes_done: 0,
            bytes_total: total.max(0),
            status: JobStatus::Queued,
            error: None,
            created_at: now.clone(),
            updated_at: now,
        };
        self.db.insert_job(&job)?;
        self.controls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id.clone(),
                Arc::new(Control {
                    pause: Arc::new(PauseGate::new()),
                    cancel: CancellationToken::new(),
                    started: AtomicBool::new(false),
                }),
            );
        Ok(id)
    }

    pub fn pause(&self, id: &str) -> Result<(), EngineError> {
        let Some(job) = self.db.job(id)? else {
            return Err(EngineError::NotFound(id.into()));
        };
        if matches!(
            job.status,
            JobStatus::Queued | JobStatus::Running | JobStatus::Finishing
        ) {
            if let Some(control) = self
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(id)
            {
                control.pause.pause();
            }
            self.db.set_job_status(id, JobStatus::Paused, None)?;
        }
        Ok(())
    }

    pub fn resume(&self, id: &str) -> Result<(), EngineError> {
        let Some(job) = self.db.job(id)? else {
            return Err(EngineError::NotFound(id.into()));
        };
        if job.status != JobStatus::Paused {
            return Ok(());
        }
        let started = self
            .controls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .is_some_and(|c| c.started.load(Ordering::SeqCst));
        if let Some(control) = self
            .controls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
        {
            control.pause.resume();
        }
        if started {
            self.db.set_job_status(id, JobStatus::Running, None)?;
        } else {
            self.db.set_job_status(id, JobStatus::Queued, None)?;
            self.notify.notify_one();
        }
        Ok(())
    }

    pub fn cancel(&self, id: &str) -> Result<(), EngineError> {
        if self.db.job(id)?.is_none() {
            return Err(EngineError::NotFound(id.into()));
        }
        if let Some(control) = self
            .controls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
        {
            control.cancel.cancel();
            control.pause.resume();
        }
        self.db.set_job_status(id, JobStatus::Cancelled, None)?;
        Ok(())
    }

    /// Drop a transfer from the list. A running transfer is cancelled first.
    pub fn dismiss(&self, id: &str) -> Result<(), EngineError> {
        if self.db.job(id)?.is_none() {
            return Err(EngineError::NotFound(id.into()));
        }
        if let Some(control) = self
            .controls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id)
        {
            control.cancel.cancel();
            control.pause.resume();
        }
        self.db.delete_job(id)?;
        Ok(())
    }

    /// Remove finished, failed, and cancelled transfers. Active ones stay.
    pub fn clear_finished(&self) -> Result<usize, EngineError> {
        Ok(self.db.delete_finished_jobs()?)
    }

    pub fn retry(&self, id: &str) -> Result<(), EngineError> {
        let Some(job) = self.db.job(id)? else {
            return Err(EngineError::NotFound(id.into()));
        };
        if !matches!(job.status, JobStatus::Failed | JobStatus::Cancelled) {
            return Ok(());
        }
        let control = Arc::new(Control {
            pause: Arc::new(PauseGate::new()),
            cancel: CancellationToken::new(),
            started: AtomicBool::new(false),
        });
        if let Some(previous) = self
            .controls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string(), control)
        {
            // The failed attempt may still be inside a host call. Cancel it
            // so it cannot keep the job looking busy, and drop its pause so
            // the cancelled read can leave.
            previous.cancel.cancel();
            previous.pause.resume();
        }
        self.db.set_progress(id, 0, job.bytes_total)?;
        self.db.set_job_status(id, JobStatus::Queued, None)?;
        self.notify.notify_one();
        Ok(())
    }

    pub fn set_catalog_progress(&self, progress: CatalogProgressFn) {
        *self
            .catalog_progress
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(progress);
    }

    fn emit_catalog_progress(&self, loaded: usize, page: usize, done: bool) {
        if let Some(progress) = self
            .catalog_progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            progress(CatalogProgress { loaded, page, done });
        }
    }

    pub async fn refresh(&self) -> Result<(), EngineError> {
        loop {
            let waiting = {
                let slot = self
                    .refresh_flight
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                slot.as_ref().map(|current| (current.id, current.rx.clone()))
            };
            if let Some((id, mut rx)) = waiting {
                loop {
                    if let Some(result) = rx.borrow().clone() {
                        return result.map_err(|message| {
                            EngineError::Store(StoreError::Message(message))
                        });
                    }
                    if rx.changed().await.is_err() {
                        let mut slot = self
                            .refresh_flight
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if slot.as_ref().map(|current| current.id) == Some(id) {
                            *slot = None;
                        }
                        break;
                    }
                }
                continue;
            }
            let (tx, rx) = watch::channel(None);
            let id = self.refresh_ids.fetch_add(1, Ordering::SeqCst);
            {
                let mut slot = self
                    .refresh_flight
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if slot.is_some() {
                    continue;
                }
                *slot = Some(RefreshSlot { id, rx });
            }
            let gate_gen = self.db.catalog_gate().begin();
            let mut guard = RefreshLeaderGuard {
                flight: Arc::clone(&self.refresh_flight),
                db: Arc::clone(&self.db),
                id,
                gate_gen,
                tx,
                finished: false,
            };
            let result = self.refresh_once().await;
            guard.finish(&result);
            return result;
        }
    }

    async fn refresh_once(&self) -> Result<(), EngineError> {
        let result = self.refresh_pages().await;
        let loaded = self.db.objects().map(|rows| rows.len()).unwrap_or(0);
        self.emit_catalog_progress(loaded, 0, true);
        result
    }

    async fn refresh_pages(&self) -> Result<(), EngineError> {
        let cursor = self.db.meta("objects_cursor")?;
        let start_ids: HashSet<String> = self
            .db
            .objects()?
            .into_iter()
            .map(|row| row.object_id)
            .collect();
        let full_listing = Arc::new(AtomicBool::new(
            cursor.as_deref().map(str::trim).unwrap_or("").is_empty(),
        ));
        let seen_live = Arc::new(Mutex::new(HashSet::<String>::new()));
        let db = Arc::clone(&self.db);
        let progress = self
            .catalog_progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let seen_for_page = Arc::clone(&seen_live);
        let full_for_page = Arc::clone(&full_listing);
        let on_page = Arc::new(move |page: CatalogPage| {
            if page.full {
                full_for_page.store(true, Ordering::SeqCst);
            }
            db.apply_remote_changes(page.upserts.clone(), &page.deleted)
                .map_err(|err| StoreError::Message(err.to_string()))?;
            {
                let mut live = seen_for_page.lock().unwrap_or_else(|e| e.into_inner());
                for id in &page.deleted {
                    live.remove(id);
                }
                for row in &page.upserts {
                    live.insert(row.object_id.clone());
                }
            }
            if let Some(progress) = &progress {
                let loaded = db.objects().map(|rows| rows.len()).unwrap_or(page.loaded);
                progress(CatalogProgress {
                    loaded,
                    page: page.page,
                    done: false,
                });
            }
            Ok(())
        });
        let next = self
            .store
            .stream_catalog(cursor, on_page)
            .await
            .map_err(|err| {
                crate::log::log_line(&format!("File list refresh failed: {}", err.raw()));
                EngineError::Store(StoreError::remote(
                    crate::store::plain_list_error(&err.raw()),
                    err.raw(),
                ))
            })?;
        if full_listing.load(Ordering::SeqCst) {
            let live = seen_live.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let extras: Vec<String> = start_ids
                .into_iter()
                .filter(|id| !live.contains(id))
                .collect();
            if !extras.is_empty() {
                self.db.apply_remote_changes(Vec::new(), &extras)?;
            }
        }
        if let Some(cursor) = next {
            self.db.set_meta("objects_cursor", &cursor)?;
        }
        Ok(())
    }

    pub async fn trash(&self, logical_path: &str) -> Result<(), EngineError> {
        let current = self
            .db
            .object_by_path(logical_path)?
            .ok_or_else(|| EngineError::NotFound(logical_path.into()))?;
        let dest = paths::trash_remote_path(&current.sha256, &current.logical_path);
        self.rewrite_to(&current, &dest).await
    }

    pub async fn restore_trash(&self, object_id: &str) -> Result<(), EngineError> {
        let object = self
            .db
            .object_by_id(object_id)?
            .ok_or_else(|| EngineError::NotFound(object_id.into()))?;
        let dest = reject_upload_path(&object.logical_path)?;
        self.rewrite_to(&object, &dest).await
    }

    /// Names that are already in `dest_dir` for these items. Nothing is moved.
    pub fn move_conflicts(
        &self,
        sources: &[String],
        dest_dir: &str,
    ) -> Result<Vec<MoveConflict>, EngineError> {
        let dest_dir = dest_dir.trim_matches('/').to_string();
        let objects = self.db.objects()?;
        let mut conflicts = Vec::new();
        for source in collapse_roots(sources) {
            let name = paths::base_name(&source);
            if name.is_empty() {
                continue;
            }
            let target = join_dest(&dest_dir, name);
            if target == source {
                continue;
            }
            if path_taken(&objects, &target) {
                conflicts.push(MoveConflict {
                    name: name.to_string(),
                    folder: dest_dir.clone(),
                    is_folder: source_is_folder(&objects, &source),
                });
            }
        }
        Ok(conflicts)
    }

    /// Move files and folders into `dest_dir`. A folder moves with everything
    /// under it. The storage object is rewritten in place, the same call rename
    /// uses, so the bytes stay where they are. Several rewrites run at once.
    /// `Replace` moves the item already in that folder to Trash first.
    /// `KeepBoth` gives the moved item a free name such as `name (2).ext`.
    pub async fn move_into(
        self: &Arc<Self>,
        sources: &[String],
        dest_dir: &str,
        choice: MoveChoice,
        progress: BulkProgress,
    ) -> Result<BulkReport, EngineError> {
        let dest_dir = dest_dir.trim_matches('/').to_string();
        let roots = collapse_roots(sources);
        if choice == MoveChoice::Replace {
            let objects = self.db.objects()?;
            for source in &roots {
                let name = paths::base_name(source);
                let target = join_dest(&dest_dir, name);
                if target != *source && path_taken(&objects, &target) {
                    self.clear_destination(&target).await?;
                }
            }
        }
        let objects = self.db.objects()?;
        let mut claimed: HashSet<String> = HashSet::new();
        let mut plan: Vec<(String, ObjectRecord, String)> = Vec::new();
        for source in &roots {
            let mut name = paths::base_name(source).to_string();
            if name.is_empty() || name == "." || name == ".." {
                return Err(EngineError::Blocked("That name cannot be moved.".into()));
            }
            let mut new_root = join_dest(&dest_dir, &name);
            if claimed.contains(&new_root)
                || (choice == MoveChoice::KeepBoth && path_taken(&objects, &new_root))
            {
                name = free_name(&name, |candidate| {
                    let path = join_dest(&dest_dir, candidate);
                    path_taken(&objects, &path) || claimed.contains(&path)
                });
                new_root = join_dest(&dest_dir, &name);
            }
            claimed.insert(new_root.clone());
            if new_root == *source || new_root.starts_with(&format!("{source}/")) {
                return Err(EngineError::Blocked(
                    "A folder cannot be moved into itself.".into(),
                ));
            }
            let related: Vec<ObjectRecord> = objects
                .iter()
                .filter(|object| {
                    matches!(object.kind, ObjectKind::File | ObjectKind::Folder)
                        && (object.logical_path == *source
                            || object.logical_path.starts_with(&format!("{source}/")))
                })
                .cloned()
                .collect();
            if related.is_empty() {
                return Err(EngineError::NotFound(source.clone()));
            }
            for object in related {
                let rest = object
                    .logical_path
                    .strip_prefix(source.as_str())
                    .unwrap_or("")
                    .to_string();
                plan.push((source.clone(), object, format!("{new_root}{rest}")));
            }
        }

        let mut step_counts: HashMap<String, usize> = HashMap::new();
        let mut chains: Vec<Vec<MoveStep>> = Vec::new();
        let mut dest_index: HashMap<String, usize> = HashMap::new();
        for (report_as, object, new_logical) in plan {
            if let Some(existing) = self.db.object_by_path(&new_logical)? {
                if existing.object_id == object.object_id {
                    continue;
                }
                if choice != MoveChoice::Replace {
                    return Err(EngineError::Blocked(
                        "Something with that name is already in that folder.".into(),
                    ));
                }
            } else if choice != MoveChoice::Replace && path_taken(&objects, &new_logical) {
                return Err(EngineError::Blocked(
                    "Something with that name is already in that folder.".into(),
                ));
            }
            let remote = match object.kind {
                ObjectKind::Folder => paths::folder_marker_remote(&new_logical),
                ObjectKind::File => reject_upload_path(&new_logical)?,
                _ => continue,
            };
            *step_counts.entry(report_as.clone()).or_default() += 1;
            let step = MoveStep {
                report_as,
                object,
                remote: remote.clone(),
                new_logical,
            };
            if let Some(index) = dest_index.get(&remote) {
                chains[*index].push(step);
            } else {
                dest_index.insert(remote, chains.len());
                chains.push(vec![step]);
            }
        }
        let empty_ok: Vec<String> = roots
            .iter()
            .filter(|source| !step_counts.contains_key(*source))
            .cloned()
            .collect();
        let total = roots.len() as u32;
        Ok(self
            .run_move_chains(chains, step_counts, empty_ok, progress, total)
            .await)
    }

    pub async fn move_path(&self, from: &str, to: &str) -> Result<(), EngineError> {
        let to = reject_upload_path(to)?;
        let from = from.trim_matches('/').to_string();
        if from.is_empty() || from == to {
            return Ok(());
        }
        let objects = self.db.objects()?;
        if path_taken(&objects, &to) {
            return Err(EngineError::Blocked(
                "Something with that name is already in that folder.".into(),
            ));
        }
        if let Some(current) = self.db.object_by_path(&from)? {
            return self.rewrite_to(&current, &to).await;
        }
        if !source_is_folder(&objects, &from) {
            return Err(EngineError::NotFound(from));
        }
        let related: Vec<ObjectRecord> = objects
            .into_iter()
            .filter(|object| {
                matches!(object.kind, ObjectKind::File | ObjectKind::Folder)
                    && (object.logical_path == from
                        || object.logical_path.starts_with(&format!("{from}/")))
            })
            .collect();
        if related.is_empty() {
            return Err(EngineError::NotFound(from));
        }
        for object in related {
            let rest = object
                .logical_path
                .strip_prefix(from.as_str())
                .unwrap_or("")
                .to_string();
            let new_logical = format!("{to}{rest}");
            let remote = match object.kind {
                ObjectKind::Folder => paths::folder_marker_remote(&new_logical),
                ObjectKind::File => reject_upload_path(&new_logical)?,
                _ => continue,
            };
            self.rewrite_to(&object, &remote).await?;
        }
        Ok(())
    }

    pub async fn restore_version(&self, object_id: &str) -> Result<(), EngineError> {
        let object = self
            .db
            .object_by_id(object_id)?
            .ok_or_else(|| EngineError::NotFound(object_id.into()))?;
        let dest = reject_upload_path(&object.logical_path)?;
        self.rewrite_to(&object, &dest).await
    }

    pub async fn delete_permanent(&self, object_id: &str) -> Result<(), EngineError> {
        let mut pause = Duration::from_millis(200);
        let mut pending: Option<StoreError> = None;
        for attempt in 0..3 {
            match self.store.delete(object_id).await {
                Ok(()) => {
                    pending = None;
                    break;
                }
                Err(err) => {
                    let text = err.to_string();
                    if crate::store::delete_already_gone(&text) {
                        pending = None;
                        break;
                    }
                    let again = attempt < 2 && crate::store::delete_should_retry(&text);
                    pending = Some(err);
                    if again {
                        tokio::time::sleep(pause).await;
                        pause = (pause * 2).min(Duration::from_secs(2));
                        continue;
                    }
                    break;
                }
            }
        }
        if let Some(err) = pending {
            match self.store.object_present(object_id).await {
                Ok(false) => {}
                _ => {
                    return Err(EngineError::Store(StoreError::Message(
                        crate::store::plain_delete_error(&err.to_string()),
                    )));
                }
            }
        }
        self.db.delete_object_row(object_id)?;
        Ok(())
    }

    /// Move files to Trash and remove folders. Up to [`BULK_LIMIT`] storage
    /// calls run at once. `failed` lists the selected paths that did not finish.
    /// Trash still means a metadata move under `.tessera-trash`, not a permanent delete.
    pub async fn discard_selection(
        self: &Arc<Self>,
        files: &[String],
        folders: &[String],
        progress: BulkProgress,
    ) -> Result<BulkReport, EngineError> {
        let objects = self.db.objects()?;
        let folder_roots = collapse_roots(folders);
        let mut file_paths: Vec<String> = files
            .iter()
            .map(|path| path.trim_matches('/').to_string())
            .filter(|path| !path.is_empty())
            .collect();
        file_paths.sort();
        file_paths.dedup();
        file_paths.retain(|path| {
            !folder_roots
                .iter()
                .any(|folder| path == folder || path.starts_with(&format!("{folder}/")))
        });

        let mut jobs = Vec::new();
        let mut groups = Vec::new();
        for folder in &folder_roots {
            groups.push(folder.clone());
            let mut seen_files = HashSet::new();
            for object in &objects {
                let under = object.logical_path == *folder
                    || object.logical_path.starts_with(&format!("{folder}/"));
                if !under {
                    continue;
                }
                match object.kind {
                    ObjectKind::File => {
                        if seen_files.insert(object.logical_path.clone()) {
                            jobs.push(StoreJob {
                                report_as: folder.clone(),
                                op: StoreOp::Trash(object.logical_path.clone()),
                            });
                        }
                    }
                    ObjectKind::Folder => jobs.push(StoreJob {
                        report_as: folder.clone(),
                        op: StoreOp::Delete(object.object_id.clone()),
                    }),
                    _ => {}
                }
            }
        }
        for path in &file_paths {
            groups.push(path.clone());
            if objects
                .iter()
                .any(|object| object.kind == ObjectKind::File && object.logical_path == *path)
            {
                jobs.push(StoreJob {
                    report_as: path.clone(),
                    op: StoreOp::Trash(path.clone()),
                });
            }
        }
        let empty_ok: Vec<String> = groups
            .iter()
            .filter(|key| !jobs.iter().any(|job| job.report_as == **key))
            .cloned()
            .collect();
        let total = groups.len() as u32;
        Ok(self.run_jobs(jobs, empty_ok, progress, total).await)
    }

    /// Permanently delete everything in Trash. Up to [`BULK_LIMIT`] deletes run at once.
    pub async fn empty_trash(
        self: &Arc<Self>,
        progress: BulkProgress,
    ) -> Result<BulkReport, EngineError> {
        let ids: Vec<String> = catalog::trash_entries(&self.db.objects()?)
            .into_iter()
            .map(|object| object.object_id)
            .collect();
        let total = ids.len() as u32;
        let jobs = ids
            .into_iter()
            .map(|id| StoreJob {
                report_as: id.clone(),
                op: StoreOp::Delete(id),
            })
            .collect();
        Ok(self.run_jobs(jobs, Vec::new(), progress, total).await)
    }

    async fn run_op(&self, op: StoreOp) -> Result<(), EngineError> {
        match op {
            StoreOp::Trash(path) => match self.trash(&path).await {
                Err(EngineError::NotFound(_)) => Ok(()),
                other => other,
            },
            StoreOp::Delete(id) => self.delete_permanent(&id).await,
        }
    }

    async fn clear_destination(self: &Arc<Self>, path: &str) -> Result<(), EngineError> {
        let objects = self.db.objects()?;
        let folder = objects.iter().any(|object| {
            object.kind == ObjectKind::Folder && object.logical_path == path
                || object.logical_path.starts_with(&format!("{path}/"))
        });
        if folder {
            return self.remove_folder(path).await;
        }
        if objects
            .iter()
            .any(|object| object.kind == ObjectKind::File && object.logical_path == path)
        {
            match self.trash(path).await {
                Err(EngineError::NotFound(_)) => Ok(()),
                other => other,
            }
        } else {
            Ok(())
        }
    }

    async fn move_step(&self, step: &MoveStep) -> Result<(), EngineError> {
        if let Some(existing) = self.db.object_by_path(&step.new_logical)? {
            if existing.object_id == step.object.object_id {
                return Ok(());
            }
            if existing.kind != ObjectKind::File {
                return Err(EngineError::Blocked(
                    "Something with that name is already in that folder.".into(),
                ));
            }
            match self.trash(&existing.logical_path).await {
                Err(EngineError::NotFound(_)) => {}
                Err(err) => return Err(err),
                Ok(()) => {}
            }
        }
        self.rewrite_to(&step.object, &step.remote).await
    }

    async fn run_jobs(
        self: &Arc<Self>,
        jobs: Vec<StoreJob>,
        empty_ok: Vec<String>,
        progress: BulkProgress,
        total: u32,
    ) -> BulkReport {
        let job_keys: HashSet<String> = jobs.iter().map(|job| job.report_as.clone()).collect();
        let mut empties: Vec<String> = empty_ok
            .into_iter()
            .filter(|key| !job_keys.contains(key))
            .collect();
        empties.sort();
        empties.dedup();
        let groups = Arc::new(work_groups(jobs.iter().map(|job| job.report_as.clone())));
        let finished = Arc::new(AtomicU32::new(0));
        let failed_keys = Arc::new(Mutex::new(Vec::<String>::new()));
        for key in empties {
            let done = finished.fetch_add(1, Ordering::SeqCst) + 1;
            progress.tick(BulkTick {
                key,
                removed: true,
                done,
                total,
            });
        }
        let sem = Arc::new(tokio::sync::Semaphore::new(BULK_LIMIT));
        let mut tasks = tokio::task::JoinSet::new();
        for job in jobs {
            let engine = Arc::clone(self);
            let sem = Arc::clone(&sem);
            let groups = Arc::clone(&groups);
            let finished = Arc::clone(&finished);
            let progress = progress.clone();
            let failed_keys = Arc::clone(&failed_keys);
            tasks.spawn(async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    return;
                };
                let StoreJob { report_as, op } = job;
                let ok = engine.run_op(op).await.is_ok();
                note_group(
                    &groups,
                    &report_as,
                    ok,
                    &finished,
                    &progress,
                    total,
                    &failed_keys,
                );
            });
        }
        while tasks.join_next().await.is_some() {}
        finish_report(&failed_keys, &finished, total)
    }

    async fn run_move_chains(
        self: &Arc<Self>,
        chains: Vec<Vec<MoveStep>>,
        step_counts: HashMap<String, usize>,
        empty_ok: Vec<String>,
        progress: BulkProgress,
        total: u32,
    ) -> BulkReport {
        let groups = Arc::new(
            step_counts
                .into_iter()
                .map(|(key, count)| {
                    (
                        key,
                        WorkGroup {
                            remaining: AtomicUsize::new(count),
                            failed: AtomicBool::new(false),
                        },
                    )
                })
                .collect::<HashMap<_, _>>(),
        );
        let finished = Arc::new(AtomicU32::new(0));
        let failed_keys = Arc::new(Mutex::new(Vec::<String>::new()));
        for key in empty_ok {
            let done = finished.fetch_add(1, Ordering::SeqCst) + 1;
            progress.tick(BulkTick {
                key,
                removed: true,
                done,
                total,
            });
        }
        let sem = Arc::new(tokio::sync::Semaphore::new(BULK_LIMIT));
        let mut tasks = tokio::task::JoinSet::new();
        for chain in chains {
            let engine = Arc::clone(self);
            let sem = Arc::clone(&sem);
            let groups = Arc::clone(&groups);
            let finished = Arc::clone(&finished);
            let progress = progress.clone();
            let failed_keys = Arc::clone(&failed_keys);
            tasks.spawn(async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    return;
                };
                let mut blocked = false;
                for step in chain {
                    let ok = if blocked {
                        false
                    } else {
                        match engine.move_step(&step).await {
                            Ok(()) => true,
                            Err(_) => {
                                blocked = true;
                                false
                            }
                        }
                    };
                    note_group(
                        &groups,
                        &step.report_as,
                        ok,
                        &finished,
                        &progress,
                        total,
                        &failed_keys,
                    );
                }
            });
        }
        while tasks.join_next().await.is_some() {}
        finish_report(&failed_keys, &finished, total)
    }

    async fn rewrite_to(&self, object: &ObjectRecord, new_remote: &str) -> Result<(), EngineError> {
        let updated = self.store.rewrite(object, new_remote).await?;
        self.db.upsert_object(updated)?;
        Ok(())
    }

    fn claim_group(&self) -> Vec<Job> {
        let jobs = self.db.jobs().unwrap_or_default();
        let hold_uploads = self.hold_uploads.load(Ordering::SeqCst);
        let queued: Vec<Job> = jobs
            .into_iter()
            .filter(|job| job.status == JobStatus::Queued)
            .filter(|job| !(hold_uploads && job.direction == Direction::Upload))
            .collect();
        let Some(first) = queued.first().cloned() else {
            return Vec::new();
        };
        let mut group = vec![first.clone()];
        if first.direction == Direction::Upload
            && crate::pack::is_packable(first.bytes_total.max(0) as u64)
            && paths::desktop_visible(&first.remote_path)
        {
            let mut used = first.bytes_total.max(0) as u64;
            for job in queued.into_iter().skip(1) {
                if job.direction != Direction::Upload
                    || !crate::pack::is_packable(job.bytes_total.max(0) as u64)
                    || !paths::desktop_visible(&job.remote_path)
                {
                    break;
                }
                let size = job.bytes_total.max(0) as u64;
                if used.saturating_add(size) > crate::paths::SLAB_BYTES {
                    break;
                }
                used = used.saturating_add(size);
                group.push(job);
            }
        }
        if group.len() < 2 {
            group.truncate(1);
        }
        for job in &group {
            let _ = self.db.set_job_status(&job.id, JobStatus::Running, None);
        }
        group
    }

    async fn run_loop(self: Arc<Self>) {
        let mut inflight = tokio::task::JoinSet::new();
        loop {
            if self.stop.is_cancelled() {
                inflight.abort_all();
                return;
            }
            let limit = *self.parallel.lock().unwrap_or_else(|e| e.into_inner());
            while inflight.len() < limit {
                let group = self.claim_group();
                if group.is_empty() {
                    break;
                }
                let engine = Arc::clone(&self);
                inflight.spawn(async move {
                    engine.execute_group(group).await;
                });
            }
            if inflight.is_empty() {
                tokio::select! {
                    _ = self.notify.notified() => {}
                    _ = self.stop.cancelled() => return,
                }
            } else {
                tokio::select! {
                    _ = self.notify.notified() => {}
                    _ = inflight.join_next() => {}
                    _ = self.stop.cancelled() => {
                        inflight.abort_all();
                        return;
                    }
                }
            }
        }
    }

    async fn execute_group(&self, jobs: Vec<Job>) {
        if jobs.len() >= 2 && jobs.iter().all(|job| job.direction == Direction::Upload) {
            self.execute_packed(jobs).await;
            return;
        }
        if let Some(job) = jobs.into_iter().next() {
            self.execute(job).await;
        }
    }

    async fn execute_packed(&self, jobs: Vec<Job>) {
        let mut prepared = Vec::new();
        for job in &jobs {
            let Some(control) = self
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&job.id)
                .cloned()
            else {
                continue;
            };
            if control.cancel.is_cancelled() {
                self.finish_attempt(&job.id, &control, JobStatus::Cancelled, None);
                continue;
            }
            control.started.store(true, Ordering::SeqCst);
            prepared.push((job.clone(), control));
        }
        prepared.retain(|(job, control)| {
            if control.cancel.is_cancelled() {
                self.finish_attempt(&job.id, control, JobStatus::Cancelled, None);
                false
            } else {
                true
            }
        });
        if prepared.len() < 2 {
            for (job, _) in prepared {
                self.execute(job).await;
            }
            return;
        }
        let cancel = CancellationToken::new();
        let pause = Arc::new(PauseGate::new());
        for (_, control) in &prepared {
            if control.pause.is_paused() {
                pause.pause();
            }
        }
        let watch_cancel = cancel.clone();
        let watch_pause = Arc::clone(&pause);
        let controls: Vec<Arc<Control>> = prepared.iter().map(|(_, control)| Arc::clone(control)).collect();
        let watcher = tokio::spawn(async move {
            loop {
                if controls.iter().all(|control| control.cancel.is_cancelled()) {
                    watch_cancel.cancel();
                    watch_pause.resume();
                    return;
                }
                if controls
                    .iter()
                    .filter(|control| !control.cancel.is_cancelled())
                    .all(|control| !control.pause.is_paused())
                {
                    watch_pause.resume();
                } else {
                    watch_pause.pause();
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        let result = self.run_packed_uploads(&prepared, &pause, &cancel).await;
        watcher.abort();
        for (job, control) in &prepared {
            if control.cancel.is_cancelled() {
                let uploaded = self
                    .db
                    .jobs()
                    .ok()
                    .and_then(|jobs| jobs.into_iter().find(|row| row.id == job.id))
                    .map(|row| row.status == JobStatus::Finishing || row.bytes_done >= row.bytes_total)
                    .unwrap_or(false);
                if result.is_ok() && uploaded {
                    self.finish_attempt(&job.id, control, JobStatus::Done, None);
                } else {
                    self.finish_attempt(&job.id, control, JobStatus::Cancelled, None);
                }
                continue;
            }
            match &result {
                Ok(()) => self.finish_attempt(&job.id, control, JobStatus::Done, None),
                Err(err) => {
                    let text = match err {
                        EngineError::Blocked(message) => crate::store::plain_blocked(message),
                        _ => crate::store::plain_upload_error(&err.to_string()),
                    };
                    self.finish_attempt(&job.id, control, JobStatus::Failed, Some(text));
                }
            }
        }
    }

    async fn run_packed_uploads(
        &self,
        prepared: &[(Job, Arc<Control>)],
        pause: &Arc<PauseGate>,
        cancel: &CancellationToken,
    ) -> Result<(), EngineError> {
        self.reload_gate().await;
        let gate = self.gate();
        let total: u64 = prepared
            .iter()
            .map(|(job, _)| job.bytes_total.max(0) as u64)
            .sum();
        if let Some(reason) = gate.upload_block_reason(total) {
            return Err(EngineError::Blocked(reason));
        }
        let mut files = Vec::new();
        let mut hashed_rows = Vec::new();
        for (job, control) in prepared {
            if control.cancel.is_cancelled() {
                continue;
            }
            let _ = self.db.set_progress(&job.id, 0, job.bytes_total);
            let local = PathBuf::from(&job.local_path);
            let hashed = metadata::hash_for_upload(&local)?;
            let modified = std::fs::metadata(&local)?.modified().ok();
            let mtime = modified
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|d| {
                    chrono::DateTime::<Utc>::from_timestamp(d.as_secs() as i64, d.subsec_nanos())
                })
                .unwrap_or_else(Utc::now);
            let meta = FileMeta {
                name: paths::base_name(&job.remote_path).to_string(),
                path: job.remote_path.clone(),
                sha256: hashed.sha256.clone(),
                size: hashed.size,
                mode: "0644".into(),
                mtime,
                machine: self.machine.clone(),
                root: String::new(),
            };
            files.push(crate::store::PackedFile {
                job_id: job.id.clone(),
                local,
                meta: meta.clone(),
            });
            hashed_rows.push((hashed, meta));
        }
        if files.is_empty() {
            return Ok(());
        }
        let active: Vec<&Job> = prepared
            .iter()
            .filter(|(_, control)| !control.cancel.is_cancelled())
            .map(|(job, _)| job)
            .collect();
        let db = Arc::clone(&self.db);
        let ids: Vec<String> = active.iter().map(|job| job.id.clone()).collect();
        let sizes: Vec<u64> = active
            .iter()
            .map(|job| job.bytes_total.max(0) as u64)
            .collect();
        let progress = Arc::new(move |done: u64, _total: u64| {
            let mut left = done;
            for (id, size) in ids.iter().zip(sizes.iter()) {
                let part = left.min(*size);
                let _ = db.set_progress(id, part as i64, *size as i64);
                if *size > 0 && part >= *size {
                    let _ = db.set_status_if(id, JobStatus::Running, JobStatus::Finishing);
                }
                left = left.saturating_sub(*size);
            }
        });
        let records = self
            .store
            .upload_packed(&files, progress, Arc::clone(pause), cancel)
            .await
            .map_err(map_store)?;
        if records.len() != files.len() {
            return Err(EngineError::Blocked(
                "The upload could not finish. Try again.".into(),
            ));
        }
        for ((job, (hashed, _)), mut record) in
            active.iter().zip(hashed_rows).zip(records)
        {
            record.local_sha256 = Some(hashed.sha256);
            record.local_size = Some(hashed.size);
            record.local_path = Some(job.local_path.clone());
            record.kind = ObjectKind::File;
            record.logical_path = job.remote_path.clone();
            self.db.upsert_object(record)?;
            let _ = self.db.set_progress(
                &job.id,
                hashed.size.max(0),
                hashed.size.max(0),
            );
        }
        Ok(())
    }

    async fn execute(&self, job: Job) {
        let Some(control) = self
            .controls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&job.id)
            .cloned()
        else {
            return;
        };
        if control.cancel.is_cancelled() {
            self.finish_attempt(&job.id, &control, JobStatus::Cancelled, None);
            return;
        }
        control.started.store(true, Ordering::SeqCst);
        if control.pause.is_paused() {
            control.pause.wait_if_paused(&control.cancel).await;
        }
        if control.cancel.is_cancelled() {
            self.finish_attempt(&job.id, &control, JobStatus::Cancelled, None);
            return;
        }
        if self.still_current(&job.id, &control) {
            let _ = self.db.set_job_status(&job.id, JobStatus::Running, None);
        }
        let result = match job.direction {
            Direction::Upload => self.run_upload(&job, &control).await,
            Direction::Download => self.run_download(&job, &control).await,
        };
        if control.cancel.is_cancelled() {
            self.finish_attempt(&job.id, &control, JobStatus::Cancelled, None);
            return;
        }
        match result {
            Ok(()) => self.finish_attempt(&job.id, &control, JobStatus::Done, None),
            Err(err) => {
                let text = match &err {
                    EngineError::Blocked(message) => crate::store::plain_blocked(message),
                    _ => match job.direction {
                        Direction::Upload => crate::store::plain_upload_error(&err.to_string()),
                        Direction::Download => crate::store::plain_window_error(&err.to_string()),
                    },
                };
                self.finish_attempt(&job.id, &control, JobStatus::Failed, Some(text))
            }
        }
    }

    fn still_current(&self, id: &str, control: &Arc<Control>) -> bool {
        self.controls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .is_some_and(|live| Arc::ptr_eq(live, control))
    }

    fn finish_attempt(
        &self,
        id: &str,
        control: &Arc<Control>,
        status: JobStatus,
        error: Option<String>,
    ) {
        if !self.still_current(id, control) {
            return;
        }
        let _ = self.db.set_job_status(id, status, error.as_deref());
    }

    async fn run_upload(&self, job: &Job, control: &Control) -> Result<(), EngineError> {
        self.reload_gate().await;
        let gate = self.gate();
        let size = u64::try_from(job.bytes_total.max(0)).unwrap_or(0);
        if let Some(reason) = gate.upload_block_reason(size) {
            return Err(EngineError::Blocked(reason));
        }
        // A retry keeps the previous attempt's byte count until the new
        // attempt reports progress. Clear it before hashing so the window
        // does not sit at a full bar while this attempt has not started.
        let _ = self.db.set_progress(&job.id, 0, job.bytes_total);
        let local = PathBuf::from(&job.local_path);
        let hashed = metadata::hash_for_upload(&local)?;
        let modified = std::fs::metadata(&local)?.modified().ok();
        let mtime = modified
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|d| {
                chrono::DateTime::<Utc>::from_timestamp(d.as_secs() as i64, d.subsec_nanos())
            })
            .unwrap_or_else(Utc::now);
        let meta = FileMeta {
            name: paths::base_name(&job.remote_path).to_string(),
            path: job.remote_path.clone(),
            sha256: hashed.sha256.clone(),
            size: hashed.size,
            mode: "0644".into(),
            mtime,
            machine: self.machine.clone(),
            root: String::new(),
        };
        let db = Arc::clone(&self.db);
        let id = job.id.clone();
        let progress = Arc::new(move |done: u64, total: u64| {
            let _ = db.set_progress(&id, done as i64, total as i64);
            // The bar counts bytes read from the file. After that, the pieces
            // are still being stored and the file record is saved.
            if total > 0 && done >= total {
                let _ = db.set_status_if(&id, JobStatus::Running, JobStatus::Finishing);
            }
        });
        let mut record = self
            .store
            .upload(
                &job.id,
                &local,
                &meta,
                progress,
                Arc::clone(&control.pause),
                &control.cancel,
            )
            .await
            .map_err(map_store)?;
        record.local_sha256 = Some(hashed.sha256);
        record.local_size = Some(hashed.size);
        if let Some(logical) = paths::logical_from_folder_marker(&job.remote_path) {
            record.kind = ObjectKind::Folder;
            record.logical_path = logical;
            record.local_path = None;
        } else {
            record.local_path = Some(job.local_path.clone());
            record.kind = ObjectKind::File;
            record.logical_path = job.remote_path.clone();
        }
        self.db.upsert_object(record)?;
        let _ = self.db.set_progress(
            &job.id,
            hashed.size.max(0) as i64,
            hashed.size.max(0) as i64,
        );
        Ok(())
    }

    async fn run_download(&self, job: &Job, control: &Control) -> Result<(), EngineError> {
        self.reload_gate().await;
        let gate = self.gate();
        if let Some(reason) = gate.download_block_reason() {
            return Err(EngineError::Blocked(reason));
        }
        let object = self
            .db
            .object_by_path(&job.remote_path)?
            .ok_or_else(|| EngineError::NotFound(job.remote_path.clone()))?;
        let dest = PathBuf::from(&job.local_path);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Arc::clone(&self.db);
        let id = job.id.clone();
        let progress = Arc::new(move |done: u64, total: u64| {
            let _ = db.set_progress(&id, done as i64, total as i64);
        });
        self.store
            .download(
                &object,
                &dest,
                progress,
                Arc::clone(&control.pause),
                &control.cancel,
            )
            .await
            .map_err(map_store)?;
        if object.size == 0 {
            let _ = std::fs::write(&dest, b"");
        }
        let hashed = metadata::hash_for_upload(&dest)?;
        let stamp = db::now_stamp();
        self.db.set_local(
            &object.object_id,
            &dest,
            &hashed.sha256,
            hashed.size,
            &stamp,
        )?;
        Ok(())
    }
}

fn work_groups(keys: impl IntoIterator<Item = String>) -> HashMap<String, WorkGroup> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for key in keys {
        *counts.entry(key).or_default() += 1;
    }
    counts
        .into_iter()
        .map(|(key, count)| {
            (
                key,
                WorkGroup {
                    remaining: AtomicUsize::new(count),
                    failed: AtomicBool::new(false),
                },
            )
        })
        .collect()
}

fn finish_report(failed_keys: &Mutex<Vec<String>>, finished: &AtomicU32, total: u32) -> BulkReport {
    let mut failed = failed_keys
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .clone();
    failed.sort();
    failed.dedup();
    BulkReport {
        failed,
        done: finished.load(Ordering::SeqCst),
        total,
    }
}

fn map_store(err: StoreError) -> EngineError {
    if err.is_payment_required() {
        EngineError::Blocked(
            "Insufficient balance. Top up at https://tessera.storage/topup to continue.".into(),
        )
    } else {
        EngineError::Store(err)
    }
}

fn new_id() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn uuid_like(logical: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    logical.hash(&mut hasher);
    format!("{:x}", hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    struct MemStore {
        files: Mutex<HashMap<String, (ObjectRecord, Vec<u8>)>>,
        uploads: AtomicUsize,
        fail_uploads: AtomicUsize,
        started: Arc<Notify>,
        release: Arc<Notify>,
        op_delay: Mutex<Duration>,
        inflight: AtomicUsize,
        max_inflight: AtomicUsize,
        fail_rewrite: Mutex<HashSet<String>>,
        fail_delete: Mutex<HashSet<String>>,
        delete_calls: AtomicUsize,
        transient_deletes: AtomicUsize,
        forced_delete: Mutex<Option<String>>,
        report_missing: AtomicBool,
        fail_list: AtomicBool,
    }

    impl MemStore {
        fn new() -> Self {
            Self {
                files: Mutex::new(HashMap::new()),
                uploads: AtomicUsize::new(0),
                fail_uploads: AtomicUsize::new(0),
                started: Arc::new(Notify::new()),
                release: Arc::new(Notify::new()),
                op_delay: Mutex::new(Duration::ZERO),
                inflight: AtomicUsize::new(0),
                max_inflight: AtomicUsize::new(0),
                fail_rewrite: Mutex::new(HashSet::new()),
                fail_delete: Mutex::new(HashSet::new()),
                delete_calls: AtomicUsize::new(0),
                transient_deletes: AtomicUsize::new(0),
                forced_delete: Mutex::new(None),
                report_missing: AtomicBool::new(false),
                fail_list: AtomicBool::new(false),
            }
        }

        async fn occupy(&self) {
            let now = self.inflight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_inflight.fetch_max(now, Ordering::SeqCst);
            let delay = *self.op_delay.lock().unwrap();
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        }

        fn leave_op(&self) {
            self.inflight.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl ObjectStore for MemStore {
        async fn upload(
            &self,
            _job_id: &str,
            local: &Path,
            meta: &FileMeta,
            progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
            pause: Arc<PauseGate>,
            cancel: &CancellationToken,
        ) -> Result<ObjectRecord, StoreError> {
            self.uploads.fetch_add(1, Ordering::SeqCst);
            self.started.notify_one();
            if self.fail_uploads.load(Ordering::SeqCst) > 0 {
                self.fail_uploads.fetch_sub(1, Ordering::SeqCst);
                progress(meta.size.max(0) as u64, meta.size.max(0) as u64);
                return Err(StoreError::Message(
                    "queue error: no more hosts available".into(),
                ));
            }
            self.release.notified().await;
            pause.wait_if_paused(cancel).await;
            if cancel.is_cancelled() {
                return Err(StoreError::Cancelled);
            }
            let bytes = std::fs::read(local).map_err(|e| StoreError::Message(e.to_string()))?;
            progress(bytes.len() as u64, bytes.len() as u64);
            let (kind, logical) = catalog::classify(&meta.path);
            let record = ObjectRecord {
                object_id: format!("obj-{}", meta.sha256),
                remote_path: meta.path.clone(),
                logical_path: logical,
                sha256: meta.sha256.clone(),
                size: meta.size,
                mtime: Some(metadata::format_mtime(meta.mtime)),
                remote_updated: db::now_stamp(),
                kind,
                version: 1,
                local_path: None,
                local_sha256: None,
                local_size: None,
                local_mtime: None,
            };
            self.files
                .lock()
                .unwrap()
                .insert(record.object_id.clone(), (record.clone(), bytes));
            Ok(record)
        }

        async fn download(
            &self,
            object: &ObjectRecord,
            dest: &Path,
            progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
            _pause: Arc<PauseGate>,
            cancel: &CancellationToken,
        ) -> Result<(), StoreError> {
            if cancel.is_cancelled() {
                return Err(StoreError::Cancelled);
            }
            let bytes = self
                .files
                .lock()
                .unwrap()
                .get(&object.object_id)
                .map(|(_, b)| b.clone())
                .unwrap_or_default();
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).ok();
            }
            std::fs::write(dest, &bytes).map_err(|e| StoreError::Message(e.to_string()))?;
            progress(bytes.len() as u64, bytes.len() as u64);
            Ok(())
        }

        async fn list_objects(&self) -> Result<Vec<ObjectRecord>, StoreError> {
            if self.fail_list.load(Ordering::SeqCst) {
                return Err(StoreError::Message(
                    "app error: Api({\"error\":\"timeout\"})".into(),
                ));
            }
            Ok(self
                .files
                .lock()
                .unwrap()
                .values()
                .map(|(r, _)| r.clone())
                .collect())
        }

        async fn object_present(&self, object_id: &str) -> Result<bool, StoreError> {
            if self.report_missing.load(Ordering::SeqCst) {
                return Ok(false);
            }
            Ok(self.files.lock().unwrap().contains_key(object_id))
        }

        async fn rewrite(
            &self,
            object: &ObjectRecord,
            new_remote_path: &str,
        ) -> Result<ObjectRecord, StoreError> {
            self.occupy().await;
            let failed = self
                .fail_rewrite
                .lock()
                .unwrap()
                .contains(&object.logical_path);
            let result = if failed {
                Err(StoreError::Message("busy".into()))
            } else {
                let mut files = self.files.lock().unwrap();
                let (_, bytes) = files
                    .get(&object.object_id)
                    .cloned()
                    .ok_or_else(|| StoreError::Message("missing".into()))?;
                let (kind, logical) = catalog::classify(new_remote_path);
                let mut next = object.clone();
                next.remote_path = new_remote_path.to_string();
                next.logical_path = logical;
                next.kind = kind;
                next.remote_updated = db::now_stamp();
                files.insert(next.object_id.clone(), (next.clone(), bytes));
                Ok(next)
            };
            self.leave_op();
            result
        }

        async fn delete(&self, object_id: &str) -> Result<(), StoreError> {
            self.occupy().await;
            self.delete_calls.fetch_add(1, Ordering::SeqCst);
            let forced = self.forced_delete.lock().unwrap().clone();
            let transient = self.transient_deletes.load(Ordering::SeqCst);
            let result = if let Some(message) = forced {
                Err(StoreError::Message(message))
            } else if transient > 0 {
                self.transient_deletes.fetch_sub(1, Ordering::SeqCst);
                Err(StoreError::Message("operation timed out".into()))
            } else if self.fail_delete.lock().unwrap().contains(object_id) {
                Err(StoreError::Message("busy".into()))
            } else {
                self.files.lock().unwrap().remove(object_id);
                Ok(())
            };
            self.leave_op();
            result
        }

        async fn open_source(
            &self,
            _object: &ObjectRecord,
        ) -> Result<Arc<dyn crate::source::RangeSource>, StoreError> {
            Err(StoreError::Message("unused".into()))
        }
    }

    fn setup() -> (Arc<Engine>, Arc<MemStore>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Database::open(&dir.path().join("library.db")).unwrap());
        let store = Arc::new(MemStore::new());
        let engine = Engine::new(db, store.clone(), "test");
        engine.start();
        (engine, store, dir)
    }

    #[tokio::test]
    async fn upload_records_local_path_and_does_not_create_a_sync_root() {
        let (engine, store, dir) = setup();
        let file = dir.path().join("hello.txt");
        std::fs::write(&file, b"hello").unwrap();
        store.release.notify_one();
        let id = engine.enqueue_upload(&file, "notes/hello.txt").unwrap();
        wait_status(&engine, &id, JobStatus::Done).await;
        let object = engine
            .db
            .object_by_path("notes/hello.txt")
            .unwrap()
            .unwrap();
        assert_eq!(object.local_path.as_deref(), Some(file.to_str().unwrap()));
        assert_eq!(object.sha256.len(), 64);
        assert_eq!(engine.db.sync_root_count().unwrap(), 0);
        let dest = dir.path().join("out/hello.txt");
        let down = engine.enqueue_download("notes/hello.txt", &dest).unwrap();
        wait_status(&engine, &down, JobStatus::Done).await;
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello");
        let updated = engine.db.object_by_id(&object.object_id).unwrap().unwrap();
        assert_eq!(updated.local_path.as_deref(), Some(dest.to_str().unwrap()));
        engine.stop();
    }

    #[tokio::test]
    async fn empty_folder_is_a_hidden_placeholder() {
        let (engine, store, _dir) = setup();
        store.release.notify_one();
        let id = engine.create_folder("albums/vacation").unwrap();
        wait_status(&engine, &id, JobStatus::Done).await;
        let rows = engine.db.objects().unwrap();
        assert!(rows
            .iter()
            .all(|row| !crate::paths::desktop_visible(&row.remote_path)));
        assert!(rows
            .iter()
            .all(|row| crate::paths::cli_list_would_show(&row.remote_path)));
        let shown = catalog::browse(&rows, "albums", "", catalog::SortKey::Name);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].path, "albums/vacation");
        assert_eq!(shown[0].entry_kind, catalog::EntryKind::Folder);
        engine.remove_folder("albums").await.unwrap();
        assert!(engine.db.objects().unwrap().is_empty());
        engine.stop();
    }

    #[tokio::test]
    async fn move_into_rewrites_the_remote_path() {
        let (engine, store, dir) = setup();
        let file = dir.path().join("hello.txt");
        std::fs::write(&file, b"hello").unwrap();
        store.release.notify_one();
        let id = engine.enqueue_upload(&file, "notes/hello.txt").unwrap();
        wait_status(&engine, &id, JobStatus::Done).await;
        store.release.notify_one();
        let folder = engine.create_folder("archive").unwrap();
        wait_status(&engine, &folder, JobStatus::Done).await;
        engine
            .move_into(
                &["notes/hello.txt".into()],
                "archive",
                MoveChoice::Replace,
                BulkProgress::none(),
            )
            .await
            .unwrap();
        assert!(engine
            .db
            .object_by_path("notes/hello.txt")
            .unwrap()
            .is_none());
        let moved = engine
            .db
            .object_by_path("archive/hello.txt")
            .unwrap()
            .unwrap();
        assert_eq!(moved.remote_path, "archive/hello.txt");
        engine.dismiss(&id).unwrap();
        assert!(engine.db.job(&id).unwrap().is_none());
        engine.stop();
        engine.stop();
    }

    #[tokio::test]
    async fn move_path_renames_a_folder_and_the_files_inside_it() {
        let (engine, store, dir) = setup();
        let file = dir.path().join("hello.txt");
        std::fs::write(&file, b"hello").unwrap();
        store.release.notify_one();
        let id = engine.enqueue_upload(&file, "notes/hello.txt").unwrap();
        wait_status(&engine, &id, JobStatus::Done).await;
        engine.move_path("notes", "archive").await.unwrap();
        assert!(engine.db.object_by_path("notes/hello.txt").unwrap().is_none());
        let moved = engine.db.object_by_path("archive/hello.txt").unwrap().unwrap();
        assert_eq!(moved.logical_path, "archive/hello.txt");
        engine.stop();
    }

    #[tokio::test]
    async fn move_path_rejects_renaming_a_file_onto_an_existing_file() {
        let (engine, store, dir) = setup();
        let first = dir.path().join("a.txt");
        let second = dir.path().join("b.txt");
        std::fs::write(&first, b"aaa").unwrap();
        std::fs::write(&second, b"bbb").unwrap();
        store.release.notify_one();
        let id_a = engine.enqueue_upload(&first, "a.txt").unwrap();
        wait_status(&engine, &id_a, JobStatus::Done).await;
        store.release.notify_one();
        let id_b = engine.enqueue_upload(&second, "b.txt").unwrap();
        wait_status(&engine, &id_b, JobStatus::Done).await;

        let err = engine.move_path("a.txt", "b.txt").await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "Something with that name is already in that folder."
        );
        assert!(engine.db.object_by_path("a.txt").unwrap().is_some());
        assert!(engine.db.object_by_path("b.txt").unwrap().is_some());
        assert!(catalog::trash_entries(&engine.db.objects().unwrap()).is_empty());
        engine.stop();
    }

    #[tokio::test]
    async fn move_path_rejects_renaming_a_file_onto_an_existing_folder() {
        let (engine, store, dir) = setup();
        let file = dir.path().join("a.txt");
        let nested = dir.path().join("c.txt");
        std::fs::write(&file, b"aaa").unwrap();
        std::fs::write(&nested, b"ccc").unwrap();
        store.release.notify_one();
        let id_a = engine.enqueue_upload(&file, "a.txt").unwrap();
        wait_status(&engine, &id_a, JobStatus::Done).await;
        store.release.notify_one();
        let id_c = engine.enqueue_upload(&nested, "Docs/c.txt").unwrap();
        wait_status(&engine, &id_c, JobStatus::Done).await;

        let err = engine.move_path("a.txt", "Docs").await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "Something with that name is already in that folder."
        );
        assert!(engine.db.object_by_path("a.txt").unwrap().is_some());
        assert!(engine.db.object_by_path("Docs/c.txt").unwrap().is_some());
        assert!(engine.db.object_by_path("Docs").unwrap().is_none());
        assert!(catalog::trash_entries(&engine.db.objects().unwrap()).is_empty());
        engine.stop();
    }

    #[tokio::test]
    async fn move_path_allows_renaming_onto_a_name_that_is_only_in_trash() {
        let (engine, store, dir) = setup();
        let first = dir.path().join("a.txt");
        let second = dir.path().join("b.txt");
        std::fs::write(&first, b"aaa").unwrap();
        std::fs::write(&second, b"bbb").unwrap();
        store.release.notify_one();
        let id_a = engine.enqueue_upload(&first, "a.txt").unwrap();
        wait_status(&engine, &id_a, JobStatus::Done).await;
        store.release.notify_one();
        let id_b = engine.enqueue_upload(&second, "b.txt").unwrap();
        wait_status(&engine, &id_b, JobStatus::Done).await;

        engine.trash("b.txt").await.unwrap();
        assert!(engine.db.object_by_path("b.txt").unwrap().is_none());
        assert!(catalog::trash_entries(&engine.db.objects().unwrap())
            .iter()
            .any(|entry| entry.logical_path == "b.txt"));

        engine.move_path("a.txt", "b.txt").await.unwrap();
        assert!(engine.db.object_by_path("a.txt").unwrap().is_none());
        let renamed = engine.db.object_by_path("b.txt").unwrap().unwrap();
        assert_eq!(renamed.logical_path, "b.txt");
        engine.stop();
    }

    #[tokio::test]
    async fn pause_and_resume() {
        let (engine, store, dir) = setup();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"abcdef").unwrap();
        let started = store.started.notified();
        let id = engine.enqueue_upload(&file, "a.txt").unwrap();
        tokio::time::timeout(Duration::from_secs(2), started)
            .await
            .unwrap();
        engine.pause(&id).unwrap();
        store.release.notify_one();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            engine.db.job(&id).unwrap().unwrap().status,
            JobStatus::Paused
        );
        engine.resume(&id).unwrap();
        wait_status(&engine, &id, JobStatus::Done).await;
        engine.stop();
    }

    #[tokio::test]
    async fn retry_clears_a_full_bar_and_runs_the_upload_again() {
        let (engine, store, dir) = setup();
        store.fail_uploads.store(1, Ordering::SeqCst);
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"abcdef").unwrap();
        let id = engine.enqueue_upload(&file, "a.txt").unwrap();
        wait_status(&engine, &id, JobStatus::Failed).await;
        let failed = engine.db.job(&id).unwrap().unwrap();
        assert_eq!(
            failed.error.as_deref(),
            Some("The upload stalled before it could finish. Try again.")
        );
        assert!(failed.bytes_done > 0);
        assert_eq!(store.uploads.load(Ordering::SeqCst), 1);

        engine.retry(&id).unwrap();
        let started = tokio::time::Instant::now();
        loop {
            if store.uploads.load(Ordering::SeqCst) >= 2 {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "retry did not start a new upload"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let restarted = engine.db.job(&id).unwrap().unwrap();
        assert_eq!(restarted.bytes_done, 0);
        assert!(matches!(
            restarted.status,
            JobStatus::Queued | JobStatus::Running
        ));
        store.release.notify_one();
        wait_status(&engine, &id, JobStatus::Done).await;
        assert_eq!(store.uploads.load(Ordering::SeqCst), 2);
        engine.stop();
    }

    #[tokio::test]
    async fn insufficient_balance_fails_the_job_and_does_not_upload() {
        let (engine, store, dir) = setup();
        store.release.notify_one();
        let mut gate = TransferGate::default();
        gate.can_upload = false;
        gate.uploads_line =
            "Uploads: blocked until you top up. https://tessera.storage/topup".into();
        engine.set_gate(gate);
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"abcdef").unwrap();
        let id = engine.enqueue_upload(&file, "a.txt").unwrap();
        wait_status(&engine, &id, JobStatus::Failed).await;
        let job = engine.db.job(&id).unwrap().unwrap();
        assert!(job.error.unwrap().contains("top up"));
        assert_eq!(store.uploads.load(Ordering::SeqCst), 0);
        engine.stop();
    }

    #[tokio::test]
    async fn refresh_before_upload_clears_a_stale_validation_cap() {
        use crate::balance::gate_from_account;
        use crate::paths::SLAB_BYTES;

        let (engine, store, dir) = setup();
        store.release.notify_one();
        let stale = gate_from_account(&serde_json::json!({
            "balance_usd": "0.00",
            "readiness": {
                "state": "free_trial",
                "can_upload": true,
                "top_up_required": false,
                "free_trial": true
            }
        }));
        assert_eq!(stale.oversize_limit, Some(SLAB_BYTES));
        engine.set_gate(stale);
        engine.set_gate_refresh(|| async {
            Some(gate_from_account(&serde_json::json!({
                "balance_usd": "5.00",
                "readiness": {
                    "state": "funded",
                    "can_upload": true,
                    "can_download": true,
                    "top_up_required": false,
                    "free_trial": false
                }
            })))
        });
        let file = dir.path().join("movie.mp4");
        std::fs::write(&file, vec![1u8; (SLAB_BYTES as usize) + 1]).unwrap();
        let id = engine.enqueue_upload(&file, "Movies/clip.mp4").unwrap();
        wait_status(&engine, &id, JobStatus::Done).await;
        assert_eq!(store.uploads.load(Ordering::SeqCst), 1);
        assert!(engine.gate().oversize_limit.is_none());
        assert!(engine.gate().can_upload);
        engine.stop();
    }

    #[tokio::test]
    async fn failed_account_refresh_keeps_the_validation_cap() {
        use crate::balance::gate_from_account;
        use crate::paths::SLAB_BYTES;

        let (engine, store, dir) = setup();
        store.release.notify_one();
        engine.set_gate(gate_from_account(&serde_json::json!({
            "balance_usd": "0.00",
            "readiness": {
                "state": "free_trial",
                "can_upload": true,
                "top_up_required": false,
                "free_trial": true
            }
        })));
        engine.set_gate_refresh(|| async { None });
        let file = dir.path().join("movie.mp4");
        std::fs::write(&file, vec![1u8; (SLAB_BYTES as usize) + 1]).unwrap();
        let id = engine.enqueue_upload(&file, "Movies/clip.mp4").unwrap();
        wait_status(&engine, &id, JobStatus::Failed).await;
        let job = engine.db.job(&id).unwrap().unwrap();
        assert!(job.error.unwrap().contains("40 MB"));
        assert_eq!(store.uploads.load(Ordering::SeqCst), 0);
        engine.stop();
    }

    #[tokio::test]
    async fn cancel_and_retry() {
        let (engine, store, dir) = setup();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"abcdef").unwrap();
        let started = store.started.notified();
        let id = engine.enqueue_upload(&file, "a.txt").unwrap();
        tokio::time::timeout(Duration::from_secs(2), started)
            .await
            .unwrap();
        engine.cancel(&id).unwrap();
        store.release.notify_one();
        wait_status(&engine, &id, JobStatus::Cancelled).await;
        engine.retry(&id).unwrap();
        store.release.notify_one();
        wait_status(&engine, &id, JobStatus::Done).await;
        engine.stop();
    }

    fn sha_for(id: &str) -> String {
        let mut out = String::new();
        for byte in id.bytes() {
            out.push_str(&format!("{byte:02x}"));
        }
        out.push_str(&"0".repeat(64));
        out.truncate(64);
        out
    }

    fn seed_object(
        engine: &Engine,
        store: &MemStore,
        id: &str,
        remote: &str,
        logical: &str,
        kind: ObjectKind,
    ) {
        let record = ObjectRecord {
            object_id: id.to_string(),
            remote_path: remote.to_string(),
            logical_path: logical.to_string(),
            sha256: sha_for(id),
            size: 4,
            mtime: None,
            remote_updated: db::now_stamp(),
            kind,
            version: 1,
            local_path: None,
            local_sha256: None,
            local_size: None,
            local_mtime: None,
        };
        store
            .files
            .lock()
            .unwrap()
            .insert(record.object_id.clone(), (record.clone(), b"data".to_vec()));
        engine.db.upsert_object(record).unwrap();
    }

    fn seed_file(engine: &Engine, store: &MemStore, name: &str) {
        seed_object(engine, store, name, name, name, ObjectKind::File);
    }

    #[tokio::test]
    async fn delete_already_gone_counts_as_success() {
        let (engine, store, _dir) = setup();
        seed_file(&engine, &store, "gone-id");
        *store.forced_delete.lock().unwrap() = Some("object gone-id not found".into());
        engine.delete_permanent("gone-id").await.unwrap();
        assert!(engine.db.object_by_id("gone-id").unwrap().is_none());
        assert_eq!(store.delete_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn delete_retries_a_timeout_then_succeeds() {
        let (engine, store, _dir) = setup();
        seed_file(&engine, &store, "slow-id");
        store.transient_deletes.store(2, Ordering::SeqCst);
        engine.delete_permanent("slow-id").await.unwrap();
        assert!(engine.db.object_by_id("slow-id").unwrap().is_none());
        assert_eq!(store.delete_calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn delete_that_stays_missing_after_a_timeout_counts_as_success() {
        let (engine, store, _dir) = setup();
        seed_file(&engine, &store, "vanished");
        store.transient_deletes.store(5, Ordering::SeqCst);
        store.report_missing.store(true, Ordering::SeqCst);
        engine.delete_permanent("vanished").await.unwrap();
        assert!(engine.db.object_by_id("vanished").unwrap().is_none());
        assert_eq!(store.delete_calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn delete_failure_uses_its_own_sentence() {
        let (engine, store, _dir) = setup();
        seed_file(&engine, &store, "stuck");
        *store.forced_delete.lock().unwrap() =
            Some("app error: Status { status: 400, body: \"bad\" }".into());
        let err = engine.delete_permanent("stuck").await.unwrap_err();
        assert_eq!(err.to_string(), crate::store::DELETE_FAILED_MESSAGE);
        assert!(!err.to_string().contains("upload"));
        assert!(!err.to_string().contains("400"));
        assert_eq!(store.delete_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn refresh_failure_uses_its_own_sentence() {
        let (engine, store, _dir) = setup();
        store.fail_list.store(true, Ordering::SeqCst);
        let err = engine.refresh().await.unwrap_err();
        assert_eq!(err.to_string(), crate::store::LIST_FAILED_MESSAGE);
        assert!(!err.to_string().contains("upload"));
    }

    fn sample_record(id: &str, path: &str, updated: &str) -> ObjectRecord {
        ObjectRecord {
            object_id: id.into(),
            remote_path: path.into(),
            logical_path: path.into(),
            sha256: "ab".repeat(32),
            size: 4,
            mtime: None,
            remote_updated: updated.into(),
            kind: ObjectKind::File,
            version: 1,
            local_path: None,
            local_sha256: None,
            local_size: None,
            local_mtime: None,
        }
    }

    struct StreamStore {
        pages: Mutex<Vec<crate::store::CatalogPage>>,
        fail_on_page: Mutex<Option<usize>>,
        page_delay: Duration,
        stream_calls: AtomicUsize,
        list_calls: AtomicUsize,
        hold_after_first: Arc<Notify>,
        release_rest: Arc<Notify>,
        hold: AtomicBool,
    }

    impl StreamStore {
        fn new(pages: Vec<crate::store::CatalogPage>) -> Self {
            Self {
                pages: Mutex::new(pages),
                fail_on_page: Mutex::new(None),
                page_delay: Duration::ZERO,
                stream_calls: AtomicUsize::new(0),
                list_calls: AtomicUsize::new(0),
                hold_after_first: Arc::new(Notify::new()),
                release_rest: Arc::new(Notify::new()),
                hold: AtomicBool::new(false),
            }
        }
    }

    #[async_trait]
    impl ObjectStore for StreamStore {
        async fn upload(
            &self,
            _job_id: &str,
            _local: &Path,
            _meta: &FileMeta,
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
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            Ok(self
                .pages
                .lock()
                .unwrap()
                .iter()
                .flat_map(|page| page.upserts.clone())
                .collect())
        }

        async fn stream_catalog(
            &self,
            _cursor: Option<String>,
            on_page: crate::store::CatalogPageFn,
        ) -> Result<Option<String>, StoreError> {
            self.stream_calls.fetch_add(1, Ordering::SeqCst);
            let pages = self.pages.lock().unwrap().clone();
            let fail_on = *self.fail_on_page.lock().unwrap();
            let mut last_cursor = None;
            for (index, page) in pages.into_iter().enumerate() {
                if fail_on == Some(index + 1) {
                    return Err(StoreError::remote(
                        crate::store::LIST_FAILED_MESSAGE,
                        "timed out",
                    ));
                }
                if !self.page_delay.is_zero() {
                    tokio::time::sleep(self.page_delay).await;
                }
                last_cursor = page.cursor.clone().or(last_cursor);
                on_page(page)?;
                if index == 0 && self.hold.load(Ordering::SeqCst) {
                    self.hold_after_first.notify_one();
                    self.release_rest.notified().await;
                }
            }
            Ok(last_cursor)
        }

        async fn object_present(&self, _object_id: &str) -> Result<bool, StoreError> {
            Ok(true)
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

    fn page(
        n: usize,
        upserts: Vec<ObjectRecord>,
        deleted: Vec<String>,
        cursor: &str,
        done: bool,
        full: bool,
    ) -> crate::store::CatalogPage {
        crate::store::CatalogPage {
            loaded: upserts.len(),
            page: n,
            done,
            full,
            upserts,
            deleted,
            cursor: Some(cursor.into()),
        }
    }

    fn engine_with(store: Arc<StreamStore>) -> (Arc<Engine>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Database::open(&dir.path().join("library.db")).unwrap());
        let engine = Engine::new(db, store, "test");
        (engine, dir)
    }

    #[tokio::test]
    async fn catalog_pages_are_saved_before_the_listing_finishes() {
        let store = Arc::new(StreamStore::new(vec![
            page(
                1,
                vec![sample_record("a", "one.txt", "2026-01-01T00:00:00Z")],
                vec![],
                "c1",
                false,
                true,
            ),
            page(
                2,
                vec![sample_record("b", "two.txt", "2026-01-02T00:00:00Z")],
                vec![],
                "c2",
                true,
                true,
            ),
        ]));
        store.hold.store(true, Ordering::SeqCst);
        let (engine, _dir) = engine_with(store.clone());
        let refresher = engine.clone();
        let task = tokio::spawn(async move { refresher.refresh().await });
        store.hold_after_first.notified().await;
        let mid = engine.db.objects().unwrap();
        assert_eq!(mid.len(), 1);
        assert_eq!(mid[0].logical_path, "one.txt");
        assert!(engine.db.meta("objects_cursor").unwrap().is_none());
        store.release_rest.notify_one();
        task.await.unwrap().unwrap();
        let done = engine.db.objects().unwrap();
        assert_eq!(done.len(), 2);
        assert_eq!(
            engine.db.meta("objects_cursor").unwrap().as_deref(),
            Some("c2")
        );
    }

    #[tokio::test]
    async fn a_later_page_delete_and_recreate_keep_cursor_order() {
        let store = Arc::new(StreamStore::new(vec![
            page(
                1,
                vec![sample_record("a", "notes.txt", "2026-01-01T00:00:00Z")],
                vec![],
                "c1",
                false,
                true,
            ),
            page(2, vec![], vec!["a".into()], "c2", false, true),
            page(
                3,
                vec![sample_record("a", "notes.txt", "2026-01-03T00:00:00Z")],
                vec![],
                "c3",
                true,
                true,
            ),
        ]));
        let (engine, _dir) = engine_with(store);
        engine.refresh().await.unwrap();
        let rows = engine.db.objects().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].object_id, "a");
        assert_eq!(rows[0].remote_updated, "2026-01-03T00:00:00Z");
    }

    #[tokio::test]
    async fn interrupted_listing_does_not_save_the_cursor() {
        let store = Arc::new(StreamStore::new(vec![
            page(
                1,
                vec![sample_record("a", "one.txt", "2026-01-01T00:00:00Z")],
                vec![],
                "c1",
                false,
                true,
            ),
            page(
                2,
                vec![sample_record("b", "two.txt", "2026-01-02T00:00:00Z")],
                vec![],
                "c2",
                true,
                true,
            ),
        ]));
        *store.fail_on_page.lock().unwrap() = Some(2);
        let (engine, _dir) = engine_with(store);
        let err = engine.refresh().await.unwrap_err();
        assert_eq!(err.to_string(), crate::store::LIST_FAILED_MESSAGE);
        assert_eq!(engine.db.objects().unwrap().len(), 1);
        assert!(engine.db.meta("objects_cursor").unwrap().is_none());
    }

    #[tokio::test]
    async fn concurrent_refresh_calls_share_one_listing() {
        let store = Arc::new(StreamStore::new(vec![page(
            1,
            vec![sample_record("a", "one.txt", "2026-01-01T00:00:00Z")],
            vec![],
            "c1",
            true,
            true,
        )]));
        store.hold.store(true, Ordering::SeqCst);
        let (engine, _dir) = engine_with(store.clone());
        let first = engine.clone();
        let second = engine.clone();
        let a = tokio::spawn(async move { first.refresh().await });
        store.hold_after_first.notified().await;
        let b = tokio::spawn(async move { second.refresh().await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        store.release_rest.notify_waiters();
        a.await.unwrap().unwrap();
        b.await.unwrap().unwrap();
        assert_eq!(store.stream_calls.load(Ordering::SeqCst), 1);
        assert_eq!(store.list_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn dropped_leader_refresh_does_not_wedge_later_refreshes() {
        let store = Arc::new(StreamStore::new(vec![
            page(
                1,
                vec![sample_record("a", "one.txt", "2026-01-01T00:00:00Z")],
                vec![],
                "c1",
                false,
                true,
            ),
            page(
                2,
                vec![sample_record("b", "two.txt", "2026-01-02T00:00:00Z")],
                vec![],
                "c2",
                true,
                true,
            ),
        ]));
        store.hold.store(true, Ordering::SeqCst);
        let (engine, _dir) = engine_with(store.clone());
        let first = engine.clone();
        let task = tokio::spawn(async move { first.refresh().await });
        store.hold_after_first.notified().await;
        task.abort();
        let _ = task.await;
        assert!(
            !engine.db.catalog_gate().is_active(),
            "a dropped listing must release folder sync"
        );
        store.hold.store(false, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(2), engine.refresh())
            .await
            .expect("a later refresh must not spin after the leader was dropped")
            .unwrap();
        assert_eq!(engine.db.objects().unwrap().len(), 2);
        assert!(!engine.db.catalog_gate().is_active());
    }

    #[tokio::test]
    async fn unparsable_cursor_still_cleans_unseen_rows_after_a_full_listing() {
        let store = Arc::new(StreamStore::new(vec![page(
            1,
            vec![sample_record("keep", "keep.txt", "2026-01-02T00:00:00Z")],
            vec![],
            "c1",
            true,
            true,
        )]));
        let (engine, _dir) = engine_with(store);
        engine
            .db
            .upsert_object(sample_record("gone", "gone.txt", "2026-01-01T00:00:00Z"))
            .unwrap();
        engine.db.set_meta("objects_cursor", "%%%bad%%%").unwrap();
        engine.refresh().await.unwrap();
        let rows = engine.db.objects().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].object_id, "keep");
    }

    #[tokio::test]
    async fn discard_selection_overlaps_trashes_and_reports_one_failure() {
        let (engine, store, _dir) = setup();
        *store.op_delay.lock().unwrap() = Duration::from_millis(80);
        let names = [
            "a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt", "h.txt",
        ];
        for name in names {
            seed_file(&engine, &store, name);
        }
        store.fail_rewrite.lock().unwrap().insert("c.txt".into());
        let paths: Vec<String> = names.into_iter().map(str::to_string).collect();
        let started = std::time::Instant::now();
        let report = engine
            .discard_selection(&paths, &[], BulkProgress::none())
            .await
            .unwrap();
        let elapsed = started.elapsed();
        assert!(
            store.max_inflight.load(Ordering::SeqCst) > 1,
            "trashes ran one at a time"
        );
        assert!(store.max_inflight.load(Ordering::SeqCst) <= 6);
        assert!(
            elapsed < Duration::from_secs(2),
            "elapsed {elapsed:?}, expected overlapping calls"
        );
        assert_eq!(report.failed, vec!["c.txt".to_string()]);
        assert!(engine.db.object_by_path("c.txt").unwrap().is_some());
        assert!(engine.db.object_by_path("a.txt").unwrap().is_none());
        assert_eq!(
            catalog::trash_entries(&engine.db.objects().unwrap()).len(),
            7
        );
        engine.stop();
    }

    #[tokio::test]
    async fn discard_folder_overlaps_children() {
        let (engine, store, _dir) = setup();
        *store.op_delay.lock().unwrap() = Duration::from_millis(80);
        seed_object(
            &engine,
            &store,
            "folder-albums",
            &paths::folder_marker_remote("albums"),
            "albums",
            ObjectKind::Folder,
        );
        for name in ["one", "two", "three", "four", "five", "six"] {
            let logical = format!("albums/{name}.txt");
            seed_object(
                &engine,
                &store,
                &logical,
                &logical,
                &logical,
                ObjectKind::File,
            );
        }
        let started = std::time::Instant::now();
        let report = engine
            .discard_selection(&[], &["albums".into()], BulkProgress::none())
            .await
            .unwrap();
        assert!(report.failed.is_empty());
        assert!(store.max_inflight.load(Ordering::SeqCst) > 1);
        assert!(store.max_inflight.load(Ordering::SeqCst) <= 6);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(engine.db.objects().unwrap().iter().all(|object| {
            object.logical_path != "albums" && !object.logical_path.starts_with("albums/")
                || object.kind == ObjectKind::Trash
        }));
        engine.stop();
    }

    #[tokio::test]
    async fn empty_trash_deletes_together_and_keeps_the_failure() {
        let (engine, store, _dir) = setup();
        *store.op_delay.lock().unwrap() = Duration::from_millis(80);
        let mut ids = Vec::new();
        for name in ["a", "b", "c", "d", "e", "f", "g", "h"] {
            let id = format!("trash-{name}");
            let sha = sha_for(&id);
            let remote = paths::trash_remote_path(&sha, &format!("{name}.txt"));
            seed_object(
                &engine,
                &store,
                &id,
                &remote,
                &format!("{name}.txt"),
                ObjectKind::Trash,
            );
            ids.push(id);
        }
        let fail = ids[2].clone();
        store.fail_delete.lock().unwrap().insert(fail.clone());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        let started = std::time::Instant::now();
        let report = engine
            .empty_trash(BulkProgress::on(move |tick| {
                record.lock().unwrap().push(tick);
            }))
            .await
            .unwrap();
        assert!(store.max_inflight.load(Ordering::SeqCst) > 1);
        assert!(store.max_inflight.load(Ordering::SeqCst) <= 6);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(report.failed, vec![fail.clone()]);
        let left = catalog::trash_entries(&engine.db.objects().unwrap());
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].object_id, fail);
        let ticks = seen.lock().unwrap();
        assert_eq!(ticks.len(), 8);
        assert!(ticks.iter().any(|tick| tick.key == fail && !tick.removed));
        assert_eq!(ticks.iter().filter(|tick| tick.removed).count(), 7);
        engine.stop();
    }

    #[tokio::test]
    async fn move_into_overlaps_rewrites_and_reports_one_failure() {
        let (engine, store, _dir) = setup();
        *store.op_delay.lock().unwrap() = Duration::from_millis(80);
        let names = [
            "a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt", "h.txt",
        ];
        for name in names {
            seed_file(&engine, &store, name);
        }
        store.fail_rewrite.lock().unwrap().insert("c.txt".into());
        let paths: Vec<String> = names.into_iter().map(str::to_string).collect();
        let started = std::time::Instant::now();
        let report = engine
            .move_into(&paths, "box", MoveChoice::Replace, BulkProgress::none())
            .await
            .unwrap();
        assert!(store.max_inflight.load(Ordering::SeqCst) > 1);
        assert!(store.max_inflight.load(Ordering::SeqCst) <= 6);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(report.failed, vec!["c.txt".to_string()]);
        assert!(engine.db.object_by_path("c.txt").unwrap().is_some());
        assert!(engine.db.object_by_path("box/a.txt").unwrap().is_some());
        assert!(engine.db.object_by_path("a.txt").unwrap().is_none());
        engine.stop();
    }

    #[tokio::test]
    async fn a_same_name_move_can_replace_or_keep_both_without_an_upload() {
        let (engine, store, _dir) = setup();
        seed_object(&engine, &store, "root-z", "Z", "Z", ObjectKind::File);
        seed_object(
            &engine,
            &store,
            "movies-z",
            "Movies/Z",
            "Movies/Z",
            ObjectKind::File,
        );
        let conflicts = engine.move_conflicts(&["Z".into()], "Movies").unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].name, "Z");
        assert_eq!(conflicts[0].folder, "Movies");

        let kept = engine
            .move_into(
                &["Z".into()],
                "Movies",
                MoveChoice::KeepBoth,
                BulkProgress::none(),
            )
            .await
            .unwrap();
        assert!(kept.failed.is_empty());
        assert!(engine.db.object_by_path("Z").unwrap().is_none());
        assert!(engine.db.object_by_path("Movies/Z").unwrap().is_some());
        assert_eq!(
            engine
                .db
                .object_by_path("Movies/Z (2)")
                .unwrap()
                .unwrap()
                .object_id,
            "root-z"
        );
        assert!(engine
            .db
            .jobs()
            .unwrap()
            .iter()
            .all(|job| job.direction != crate::db::Direction::Upload));

        seed_object(&engine, &store, "root-z2", "Z", "Z", ObjectKind::File);
        let replaced = engine
            .move_into(
                &["Z".into()],
                "Movies",
                MoveChoice::Replace,
                BulkProgress::none(),
            )
            .await
            .unwrap();
        assert!(replaced.failed.is_empty());
        assert!(engine.db.object_by_path("Z").unwrap().is_none());
        assert_eq!(
            engine
                .db
                .object_by_path("Movies/Z")
                .unwrap()
                .unwrap()
                .object_id,
            "root-z2"
        );
        let trashed = catalog::trash_entries(&engine.db.objects().unwrap());
        assert!(trashed.iter().any(|entry| entry.object_id == "movies-z"));
        assert!(engine
            .move_conflicts(&["Movies/Z (2)".into()], "Movies")
            .unwrap()
            .is_empty());
        engine
            .move_into(
                &["Movies/Z (2)".into()],
                "",
                MoveChoice::Replace,
                BulkProgress::none(),
            )
            .await
            .unwrap();
        assert!(engine.db.object_by_path("Z (2)").unwrap().is_some());
        engine.stop();
    }

    #[tokio::test]
    async fn two_small_uploads_share_one_packed_batch() {
        let (engine, store, dir) = setup();
        let releaser = Arc::clone(&store);
        tokio::spawn(async move {
            loop {
                releaser.release.notify_waiters();
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&a, b"aaaa").unwrap();
        std::fs::write(&b, b"bbbb").unwrap();
        let ids = engine
            .enqueue_uploads(&[
                (a, "a.txt".into()),
                (b, "b.txt".into()),
            ])
            .unwrap();
        wait_status(&engine, &ids[0], JobStatus::Done).await;
        wait_status(&engine, &ids[1], JobStatus::Done).await;
        assert!(engine.db.object_by_path("a.txt").unwrap().is_some());
        assert!(engine.db.object_by_path("b.txt").unwrap().is_some());
        engine.stop();
    }

    #[tokio::test]
    async fn cancelling_one_packed_file_does_not_cancel_the_other() {
        let (engine, store, dir) = setup();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&a, b"aaaa").unwrap();
        std::fs::write(&b, b"bbbb").unwrap();
        let ids = engine
            .enqueue_uploads(&[(a, "a.txt".into()), (b, "b.txt".into())])
            .unwrap();
        store.started.notified().await;
        engine.cancel(&ids[0]).unwrap();
        let releaser = Arc::clone(&store);
        tokio::spawn(async move {
            loop {
                releaser.release.notify_waiters();
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        wait_status(&engine, &ids[1], JobStatus::Done).await;
        let first = engine.db.job(&ids[0]).unwrap().unwrap().status;
        assert!(first == JobStatus::Done || first == JobStatus::Cancelled);
        engine.stop();
    }

    #[tokio::test]
    async fn held_uploads_wait_until_optimize_releases_them() {
        let (engine, store, dir) = setup();
        engine.set_hold_uploads(true);
        let file = dir.path().join("held.txt");
        std::fs::write(&file, b"held").unwrap();
        let id = engine.enqueue_upload(&file, "held.txt").unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(engine.db.job(&id).unwrap().unwrap().status, JobStatus::Queued);
        engine.set_hold_uploads(false);
        store.release.notify_one();
        wait_status(&engine, &id, JobStatus::Done).await;
        engine.stop();
    }

    async fn wait_status(engine: &Engine, id: &str, want: JobStatus) {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if engine.db.job(id).ok().flatten().map(|j| j.status) == Some(want) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("job {id} did not become {want:?}: {:?}", engine.db.job(id)));
    }
}
