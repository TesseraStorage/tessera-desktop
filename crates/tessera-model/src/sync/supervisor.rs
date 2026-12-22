//! Background folder sync: watch, poll, pause, and report status.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio_util::sync::CancellationToken;

use super::engine::{ProgressFn, SyncEngine, SyncPassError, SyncStep, SyncTransfer, TransferFn};
use super::persist::StoredRoot;
use super::store::{LiveSyncStore, SyncStore, SyncStoreError};
use super::watch::{failure_backoff, upload_backoff, FolderWatch, POLL_INTERVAL};
use crate::balance::TransferGate;
use crate::db::{now_stamp, Database, Direction, Job, JobStatus};
use crate::log::log_line;
use crate::store::ObjectStore;

const SAVED_LIST_ERROR: &str = "Tessera couldn't read its saved file list. Try again.";
const REACH_ERROR: &str = "Couldn't reach Tessera to check your files";
const PERMISSION_ERROR: &str = "Tessera doesn't have permission to read this folder";
const PARTIAL_ERROR: &str = "Some files couldn't be synced";
const SAVE_ERROR: &str = "Couldn't save this folder's sync. Try again.";
const SCAN_ERROR: &str = "Couldn't read this folder. Try again.";
const SIGN_IN_ERROR: &str = "Sign in to keep this folder in sync.";

#[derive(Debug, Clone, Serialize)]
pub struct SyncRoot {
    pub id: String,
    pub local_path: String,
    pub remote_prefix: String,
    pub mode: String,
    pub enabled: bool,
    pub paused: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncRootStatus {
    pub id: String,
    pub local_path: String,
    pub remote_name: String,
    pub mode: String,
    pub paused: bool,
    pub status: String,
    pub detail: String,
    pub done: u32,
    pub total: u32,
    #[serde(default)]
    pub failures: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncConflict {
    pub root_id: String,
    pub folder: String,
    pub original: String,
    pub copy: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    TwoWay,
    Backup,
    Pull,
}

impl SyncMode {
    pub fn parse(value: &str) -> Self {
        match value {
            "backup" => Self::Backup,
            "pull" => Self::Pull,
            _ => Self::TwoWay,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::TwoWay => "two-way",
            Self::Backup => "backup",
            Self::Pull => "pull",
        }
    }
}

struct RootGuard {
    lock: Arc<AsyncMutex<()>>,
    cancel: CancellationToken,
}

pub struct SyncSupervisor {
    db: Arc<Database>,
    store: Mutex<Option<Arc<dyn SyncStore>>>,
    machine: String,
    statuses: Arc<Mutex<HashMap<String, SyncRootStatus>>>,
    gate: Mutex<TransferGate>,
    stop: AtomicBool,
    wake: Notify,
    wake_pending: AtomicBool,
    running: AtomicBool,
    low_balance_failures: Mutex<u32>,
    sync_failures: Mutex<HashMap<String, u32>>,
    next_attempt_at: Mutex<HashMap<String, std::time::Instant>>,
    force_roots: Mutex<HashMap<String, bool>>,
    roots: Mutex<HashMap<String, RootGuard>>,
    hold: AtomicBool,
    restart: AtomicBool,
}

impl SyncSupervisor {
    pub fn new(db: Arc<Database>, machine: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            db,
            store: Mutex::new(None),
            machine: machine.into(),
            statuses: Arc::new(Mutex::new(HashMap::new())),
            gate: Mutex::new(TransferGate::default()),
            stop: AtomicBool::new(false),
            wake: Notify::new(),
            wake_pending: AtomicBool::new(false),
            running: AtomicBool::new(false),
            low_balance_failures: Mutex::new(0),
            sync_failures: Mutex::new(HashMap::new()),
            next_attempt_at: Mutex::new(HashMap::new()),
            force_roots: Mutex::new(HashMap::new()),
            roots: Mutex::new(HashMap::new()),
            hold: AtomicBool::new(false),
            restart: AtomicBool::new(false),
        })
    }

    fn request_wake(&self) {
        self.wake_pending.store(true, Ordering::SeqCst);
        self.wake.notify_one();
    }

    fn clear_wake(&self) {
        self.wake_pending.store(false, Ordering::SeqCst);
    }

    pub fn set_hold(&self, hold: bool) {
        let previous = self.hold.swap(hold, Ordering::SeqCst);
        if previous != hold {
            self.request_wake();
        }
    }

    pub fn attach_store(&self, store: Arc<dyn ObjectStore>) {
        *self.store.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(
            LiveSyncStore::with_catalog(store, self.machine.clone(), Arc::clone(&self.db)),
        ));
    }

    pub fn attach_sync_store(&self, store: Arc<dyn SyncStore>) {
        *self.store.lock().unwrap_or_else(|e| e.into_inner()) = Some(store);
    }

    pub fn detach_store(&self) {
        *self.store.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn clear_statuses(&self) {
        self.statuses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub fn set_gate(&self, gate: TransferGate) {
        let mut current = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        if *current == gate {
            return;
        }
        *current = gate;
        drop(current);
        self.request_wake();
    }

    pub fn start(self: &Arc<Self>) {
        self.stop.store(false, Ordering::SeqCst);
        self.reset_cancelled_roots();
        if self.running.swap(true, Ordering::SeqCst) {
            self.restart.store(true, Ordering::SeqCst);
            self.request_wake();
            return;
        }
        let this = Arc::clone(self);
        tokio::spawn(async move { this.run_loop().await });
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.restart.store(false, Ordering::SeqCst);
        self.request_wake();
        let guards = self.roots.lock().unwrap_or_else(|e| e.into_inner());
        for guard in guards.values() {
            guard.cancel.cancel();
        }
    }

    fn reset_cancelled_roots(&self) {
        let mut roots = self.roots.lock().unwrap_or_else(|e| e.into_inner());
        for guard in roots.values_mut() {
            if guard.cancel.is_cancelled() {
                guard.cancel = CancellationToken::new();
            }
        }
    }

    fn root_guard(&self, id: &str) -> RootGuard {
        let mut roots = self.roots.lock().unwrap_or_else(|e| e.into_inner());
        let entry = roots.entry(id.to_string()).or_insert_with(|| RootGuard {
            lock: Arc::new(AsyncMutex::new(())),
            cancel: CancellationToken::new(),
        });
        if entry.cancel.is_cancelled() {
            entry.cancel = CancellationToken::new();
        }
        RootGuard {
            lock: Arc::clone(&entry.lock),
            cancel: entry.cancel.clone(),
        }
    }

    fn mark_force(&self, id: &str) {
        self.force_roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string(), true);
        self.next_attempt_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }

    fn due(&self, id: &str) -> bool {
        if self
            .force_roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .copied()
            .unwrap_or(false)
        {
            return true;
        }
        match self
            .next_attempt_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
        {
            Some(at) => std::time::Instant::now() >= *at,
            None => true,
        }
    }

    fn root_exists(&self, id: &str) -> bool {
        self.db
            .list_sync_roots()
            .ok()
            .map(|roots| roots.iter().any(|r| r.id == id))
            .unwrap_or(false)
    }

    pub fn list_roots(&self) -> Result<Vec<SyncRoot>, String> {
        Ok(self
            .db
            .list_sync_roots()
            .map_err(|_| SAVED_LIST_ERROR.to_string())?
            .into_iter()
            .map(|r| SyncRoot {
                id: r.id,
                local_path: r.local_path,
                remote_prefix: r.remote_prefix,
                mode: r.mode,
                enabled: r.enabled,
                paused: r.paused,
            })
            .collect())
    }

    pub fn statuses(&self) -> Vec<SyncRootStatus> {
        let roots = self.db.list_sync_roots().unwrap_or_default();
        let cached = self.statuses.lock().unwrap_or_else(|e| e.into_inner());
        let gate = self.gate.lock().unwrap_or_else(|e| e.into_inner()).clone();
        roots
            .into_iter()
            .map(|root| {
                if let Some(status) = cached.get(&root.id) {
                    let mut status = status.clone();
                    status.paused = root.paused;
                    return status;
                }
                default_status(&root, &gate)
            })
            .collect()
    }

    pub fn conflicts(&self) -> Vec<SyncConflict> {
        let roots = self.db.list_sync_roots().unwrap_or_default();
        self.db
            .list_sync_conflicts()
            .unwrap_or_default()
            .into_iter()
            .map(|(root_id, original, copy)| {
                let folder = roots
                    .iter()
                    .find(|r| r.id == root_id)
                    .map(|r| folder_label(&r.local_path))
                    .unwrap_or_else(|| "Synced folder".into());
                SyncConflict {
                    root_id,
                    folder,
                    original,
                    copy,
                }
            })
            .collect()
    }

    pub fn add_root(
        &self,
        local_path: String,
        remote_prefix: String,
        mode: String,
    ) -> Result<SyncRoot, String> {
        let local = PathBuf::from(&local_path);
        if !local.is_dir() {
            return Err("Choose a folder on this computer.".into());
        }
        if let Err(err) = std::fs::read_dir(&local) {
            if err.kind() == std::io::ErrorKind::PermissionDenied {
                return Err(format!("{PERMISSION_ERROR}."));
            }
        }
        let remote = remote_prefix.trim().trim_matches('/').replace('\\', "/");
        if remote.is_empty() {
            return Err("Enter a name for the folder on Tessera.".into());
        }
        if remote.contains('/') || remote.contains('\\') {
            return Err("Folder names can't contain / or \\.".into());
        }
        let existing = self
            .db
            .list_sync_roots()
            .map_err(|_| SAVED_LIST_ERROR.to_string())?;
        for root in &existing {
            if paths_equal(&root.local_path, &local_path) {
                return Err("That folder is already being kept in sync.".into());
            }
            if folders_overlap(&root.local_path, &local_path) {
                return Err(
                    "That folder overlaps another folder that's already being kept in sync.".into(),
                );
            }
            if remote_names_equal(&root.remote_prefix, &remote) {
                return Err("A folder with that name on Tessera is already being kept in sync.".into());
            }
        }
        let id = format!("{:x}", rand_id());
        let stored = StoredRoot {
            id: id.clone(),
            local_path: local_path.clone(),
            remote_prefix: remote.clone(),
            enabled: true,
            paused: false,
            mode: SyncMode::parse(&mode).as_str().into(),
            conflict_policy: "keep-both".into(),
            delete_remote: false,
            created_at: now_stamp(),
            last_sync: None,
            adopt: String::new(),
        };
        self.db
            .insert_sync_root(&stored)
            .map_err(|_| SAVED_LIST_ERROR.to_string())?;
        let _ = self.root_guard(&id);
        log_line("A folder was added to sync.");
        self.mark_force(&id);
        self.request_wake();
        Ok(SyncRoot {
            id,
            local_path,
            remote_prefix: remote,
            mode: stored.mode,
            enabled: true,
            paused: false,
        })
    }

    pub fn remove_root(&self, id: &str) -> Result<(), String> {
        if let Some(guard) = self
            .roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id)
        {
            guard.cancel.cancel();
        }
        self.db
            .delete_sync_root(id)
            .map_err(|_| SAVED_LIST_ERROR.to_string())?;
        self.statuses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        self.clear_failures(id);
        self.request_wake();
        Ok(())
    }

    pub fn set_paused(&self, id: &str, paused: bool) -> Result<(), String> {
        self.db
            .update_sync_root_flags(id, None, Some(paused), None)
            .map_err(|_| SAVED_LIST_ERROR.to_string())?;
        if let Ok(roots) = self.db.list_sync_roots() {
            if let Some(root) = roots.into_iter().find(|r| r.id == id) {
                if paused {
                    self.set_status(&root, "Paused", "Sync is paused for this folder.", 0, 0, &[]);
                } else {
                    self.set_status(
                        &root,
                        "Syncing",
                        "Waiting for the first sync.",
                        0,
                        0,
                        &[],
                    );
                    self.mark_force(id);
                }
            }
        }
        self.request_wake();
        Ok(())
    }

    pub fn dismiss_conflict(&self, root_id: &str, original: &str) -> Result<(), String> {
        self.db
            .dismiss_sync_conflict(root_id, original)
            .map_err(|_| "Couldn't check this folder's sync. Try again.".to_string())
    }

    pub fn reset_retry_wait(&self, id: Option<&str>) {
        {
            let mut failures = self
                .sync_failures
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match id {
                Some(id) => {
                    failures.remove(id);
                }
                None => failures.clear(),
            }
        }
        *self
            .low_balance_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = 0;
        self.request_wake();
    }

    pub async fn sync_now(&self, id: Option<&str>) -> Result<(), String> {
        self.sync_due(id, false).await
    }

    async fn sync_due(&self, id: Option<&str>, force_all: bool) -> Result<(), String> {
        let roots = self
            .db
            .list_sync_roots()
            .map_err(|_| SAVED_LIST_ERROR.to_string())?;
        for root in roots {
            if let Some(want) = id {
                if root.id != want {
                    continue;
                }
            }
            if !root.enabled {
                continue;
            }
            if !force_all && id.is_none() && !self.due(&root.id) {
                continue;
            }
            self.sync_root(&root).await;
            self.force_roots
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&root.id);
        }
        Ok(())
    }

    pub async fn sync_now_from_user(&self, id: Option<&str>) -> Result<(), String> {
        if let Some(id) = id {
            if let Ok(roots) = self.db.list_sync_roots() {
                if let Some(root) = roots.into_iter().find(|root| root.id == id) {
                    if root.paused {
                        return Err("Resume this folder before syncing.".into());
                    }
                }
            }
            self.mark_force(id);
        } else if let Ok(roots) = self.db.list_sync_roots() {
            for root in roots {
                if !root.paused {
                    self.mark_force(&root.id);
                }
            }
        }
        self.reset_retry_wait(id);
        self.sync_due(id, true).await
    }

    async fn run_loop(self: Arc<Self>) {
        let mut watch: Option<FolderWatch> = None;
        let mut watched: Vec<std::path::PathBuf> = Vec::new();
        while !self.stop.load(Ordering::SeqCst) {
            let roots = self.db.list_sync_roots().unwrap_or_default();
            let paths: Vec<_> = roots
                .iter()
                .filter(|r| r.enabled && !r.paused)
                .map(|r| std::path::PathBuf::from(&r.local_path))
                .collect();
            if watch.is_none() || watched != paths {
                watch = FolderWatch::start(&paths);
                watched = paths;
            }
            let wait = self.retry_wait();
            let mut changed: Option<std::path::PathBuf> = None;
            if self.wake_pending.swap(false, Ordering::SeqCst) {
                // A wake arrived while the last pass was running.
            } else if let Some(current) = watch.take() {
                let waiter = std::sync::Arc::new(current);
                let waiter_for_wait = std::sync::Arc::clone(&waiter);
                tokio::select! {
                    _ = self.wake.notified() => {}
                    path = tokio::task::spawn_blocking(move || {
                        waiter_for_wait.wait_for_change(wait)
                    }) => {
                        changed = path.ok().flatten();
                    }
                }
                watch = std::sync::Arc::try_unwrap(waiter).ok();
            } else {
                tokio::select! {
                    _ = self.wake.notified() => {}
                    _ = tokio::time::sleep(wait) => {}
                }
            }
            self.clear_wake();
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            if let Some(path) = changed {
                if let Ok(roots) = self.db.list_sync_roots() {
                    for root in roots {
                        if path.starts_with(&root.local_path) {
                            self.mark_force(&root.id);
                        }
                    }
                }
            }
            let _ = self.sync_now(None).await;
        }
        self.running.store(false, Ordering::SeqCst);
        if self.restart.swap(false, Ordering::SeqCst) && !self.stop.load(Ordering::SeqCst) {
            self.start();
        }
    }

    async fn sync_root(&self, root: &StoredRoot) {
        let guard = self.root_guard(&root.id);
        let _lock = guard.lock.lock().await;
        if guard.cancel.is_cancelled() || !self.root_exists(&root.id) {
            return;
        }
        if root.paused {
            self.set_status(root, "Paused", "Sync is paused for this folder.", 0, 0, &[]);
            return;
        }
        if self.hold.load(Ordering::SeqCst) {
            return;
        }
        let Some(store) = self.store.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            self.set_status(root, "Needs attention", SIGN_IN_ERROR, 0, 0, &[]);
            return;
        };
        self.set_status(root, "Syncing", "Syncing this folder…", 0, 0, &[]);
        let state = match self.db.load_sync_state(&root.id) {
            Ok(state) => state,
            Err(err) => {
                log_line(&format!("Sync saving step failed: {err}"));
                self.note_failure(&root.id);
                self.set_status(
                    root,
                    "Needs attention",
                    "Couldn't read this folder's saved sync. Try again.",
                    0,
                    0,
                    &[],
                );
                return;
            }
        };
        let gate = self.gate.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut engine = SyncEngine::new(root.config(), state, store.as_ref(), self.machine.clone());
        engine.balance_blocked = !gate.can_upload;
        engine.progress = Some(self.progress_callback(root));
        engine.transfer = Some(self.transfer_callback(root));
        engine.cancel = guard.cancel.clone();
        let db = Arc::clone(&self.db);
        engine.on_listed = Some(Arc::new(move |state| {
            let _ = db.save_sync_state(state);
        }));
        let listed_at = std::time::Instant::now();
        match engine.sync_once().await {
            Ok(result) => {
                if guard.cancel.is_cancelled() || !self.root_exists(&root.id) {
                    return;
                }
                if !result.errors.is_empty() {
                    for err in &result.errors {
                        log_line(&format!("Sync applying step: {err}"));
                    }
                }
                if let Err(err) = self.db.save_sync_state(&engine.state) {
                    log_line(&format!("Sync saving step failed: {err}"));
                    self.note_failure(&root.id);
                    self.set_status(root, "Needs attention", SAVE_ERROR, 0, 0, &[]);
                    return;
                }
                if result.errors.is_empty() {
                    if let Err(err) = self.db.update_sync_root_flags(
                        &root.id,
                        None,
                        None,
                        Some(&now_stamp()),
                    ) {
                        log_line(&format!("Sync saving step failed: {err}"));
                    }
                }
                if result.uploads_paused {
                    let mut failures = self
                        .low_balance_failures
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    *failures = failures.saturating_add(1);
                    self.set_status(
                        root,
                        "Needs attention",
                        "Uploads paused until you top up. Downloads still work.",
                        0,
                        0,
                        &[],
                    );
                } else if !result.errors.is_empty() {
                    self.note_failure(&root.id);
                    let failures = if result.failures.is_empty() {
                        vec![PARTIAL_ERROR.to_string()]
                    } else {
                        result.failures.clone()
                    };
                    self.set_status(root, "Needs attention", PARTIAL_ERROR, 0, 0, &failures);
                } else {
                    *self
                        .low_balance_failures
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = 0;
                    self.clear_failures(&root.id);
                    let total = result.uploaded + result.downloaded + result.moved;
                    if total > 0 {
                        self.set_status(root, "Up to date", "Up to date", total, total, &[]);
                    } else {
                        self.set_status(root, "Up to date", "Up to date", 0, 0, &[]);
                    }
                    log_line("Folder sync finished.");
                }
            }
            Err(err) => {
                if guard.cancel.is_cancelled() || !self.root_exists(&root.id) {
                    return;
                }
                self.note_failure(&root.id);
                let detail = plain_pass_error(&err);
                let elapsed = listed_at.elapsed().as_secs();
                log_line(&format!(
                    "Sync {} step failed after {elapsed}s: {}",
                    step_name(err.step),
                    err.source.raw()
                ));
                self.set_status(root, "Needs attention", &detail, 0, 0, &[]);
            }
        }
    }

    fn progress_callback(&self, root: &StoredRoot) -> ProgressFn {
        let statuses = Arc::clone(&self.statuses);
        let db = Arc::clone(&self.db);
        let root_id = root.id.clone();
        let local_path = root.local_path.clone();
        let remote_name = root.remote_prefix.clone();
        let mode = root.mode.clone();
        let paused = root.paused;
        Arc::new(move |done, total| {
            let exists = db
                .list_sync_roots()
                .ok()
                .map(|roots| roots.iter().any(|r| r.id == root_id))
                .unwrap_or(false);
            if !exists {
                return;
            }
            let detail = if total > 0 {
                format!("{done} of {total} files")
            } else {
                "Syncing this folder…".into()
            };
            statuses
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    root_id.clone(),
                    SyncRootStatus {
                        id: root_id.clone(),
                        local_path: local_path.clone(),
                        remote_name: remote_name.clone(),
                        mode: mode.clone(),
                        paused,
                        status: "Syncing".into(),
                        detail,
                        done,
                        total,
                        failures: Vec::new(),
                    },
                );
        })
    }

    fn transfer_callback(&self, root: &StoredRoot) -> TransferFn {
        let db = Arc::clone(&self.db);
        let root_id = root.id.clone();
        Arc::new(move |event: SyncTransfer| {
            record_transfer_job(&db, &root_id, &event);
        })
    }

    fn note_failure(&self, id: &str) {
        let mut failures = self
            .sync_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let count = failures.entry(id.to_string()).or_insert(0);
        *count = count.saturating_add(1);
        let wait = failure_backoff(*count, POLL_INTERVAL);
        drop(failures);
        self.next_attempt_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string(), std::time::Instant::now() + wait);
    }

    fn clear_failures(&self, id: &str) {
        self.sync_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        self.next_attempt_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }

    #[cfg(test)]
    fn failure_count(&self, id: &str) -> u32 {
        self.sync_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .copied()
            .unwrap_or(0)
    }

    fn retry_wait(&self) -> Duration {
        let roots = self.db.list_sync_roots().unwrap_or_default();
        let failures = self
            .sync_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut wait: Option<Duration> = None;
        let attempts = self
            .next_attempt_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let forced = self
            .force_roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let now = std::time::Instant::now();
        for root in roots.iter().filter(|root| root.enabled && !root.paused) {
            if forced.get(&root.id).copied().unwrap_or(false) {
                return POLL_INTERVAL.min(self.low_balance_wait());
            }
            if let Some(at) = attempts.get(&root.id) {
                if now >= *at {
                    return POLL_INTERVAL.min(self.low_balance_wait());
                }
                let left = at.saturating_duration_since(now);
                wait = Some(wait.map(|current| current.min(left)).unwrap_or(left));
            } else {
                let count = failures.get(&root.id).copied().unwrap_or(0);
                if count == 0 {
                    return self.low_balance_wait();
                }
                let folder_wait = failure_backoff(count, POLL_INTERVAL);
                wait = Some(wait.map(|current| current.min(folder_wait)).unwrap_or(folder_wait));
            }
        }
        wait.unwrap_or_else(|| self.low_balance_wait())
            .max(Duration::from_millis(200))
    }

    fn low_balance_wait(&self) -> Duration {
        let low = *self
            .low_balance_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if low > 0 {
            upload_backoff(POLL_INTERVAL, low)
        } else {
            POLL_INTERVAL
        }
    }

    fn set_status(
        &self,
        root: &StoredRoot,
        status: &str,
        detail: &str,
        done: u32,
        total: u32,
        failures: &[String],
    ) {
        if !self.root_exists(&root.id) {
            return;
        }
        self.statuses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                root.id.clone(),
                SyncRootStatus {
                    id: root.id.clone(),
                    local_path: root.local_path.clone(),
                    remote_name: root.remote_prefix.clone(),
                    mode: root.mode.clone(),
                    paused: root.paused,
                    status: status.into(),
                    detail: detail.into(),
                    done,
                    total,
                    failures: failures.to_vec(),
                },
            );
    }
}

fn record_transfer_job(db: &Database, root_id: &str, event: &SyncTransfer) {
    let id = super::sync_transfer_job_id(root_id, &event.path);
    if !event.done {
        let job = Job {
            id: id.clone(),
            direction: if event.upload {
                Direction::Upload
            } else {
                Direction::Download
            },
            remote_path: event.remote_path.clone(),
            local_path: event.local_path.to_string_lossy().into_owned(),
            object_id: None,
            sha256: None,
            bytes_done: 0,
            bytes_total: event.size.max(0),
            status: JobStatus::Running,
            error: None,
            created_at: now_stamp(),
            updated_at: now_stamp(),
        };
        if db.job(&id).ok().flatten().is_some() {
            let _ = db.set_job_status(&id, JobStatus::Running, None);
            let _ = db.set_progress(&id, 0, event.size.max(0));
        } else {
            let _ = db.insert_job(&job);
        }
        return;
    }
    let _ = db.set_progress(&id, event.size.max(0), event.size.max(0));
    if event.ok {
        let _ = db.set_job_status(&id, JobStatus::Done, None);
    } else {
        let _ = db.set_job_status(&id, JobStatus::Failed, Some(PARTIAL_ERROR));
    }
}

fn default_status(root: &StoredRoot, gate: &TransferGate) -> SyncRootStatus {
    let (status, detail) = if root.paused {
        ("Paused", "Sync is paused for this folder.")
    } else if !gate.can_upload {
        (
            "Needs attention",
            "Uploads paused until you top up. Downloads still work.",
        )
    } else {
        ("Waiting", "Waiting for the first sync.")
    };
    SyncRootStatus {
        id: root.id.clone(),
        local_path: root.local_path.clone(),
        remote_name: root.remote_prefix.clone(),
        mode: root.mode.clone(),
        paused: root.paused,
        status: status.into(),
        detail: detail.into(),
        done: 0,
        total: 0,
        failures: Vec::new(),
    }
}

fn folder_label(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Folder".into())
}

fn rand_id() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);
    nanos ^ 0x9e37_79b9_7f4a_7c15
}

fn step_name(step: SyncStep) -> &'static str {
    match step {
        SyncStep::Listing => "listing",
        SyncStep::Scanning => "scanning",
        SyncStep::Applying => "applying",
    }
}

fn plain_pass_error(err: &SyncPassError) -> String {
    match err.step {
        SyncStep::Scanning => {
            let text = err.source.to_string();
            if text.contains("permission") {
                PERMISSION_ERROR.into()
            } else if text.contains("no longer") {
                "That folder is no longer on this computer.".into()
            } else {
                SCAN_ERROR.into()
            }
        }
        SyncStep::Listing | SyncStep::Applying => {
            if err.source.is_auth() || is_auth_error(&err.source) {
                SIGN_IN_ERROR.into()
            } else {
                REACH_ERROR.into()
            }
        }
    }
}

fn is_auth_error(err: &SyncStoreError) -> bool {
    let lower = err.to_string().to_lowercase();
    lower.contains("sign in")
        || lower.contains("unauthorized")
        || lower.contains("not signed")
        || lower.contains("401")
        || lower.contains("session")
}

fn normalize_local(path: &str) -> PathBuf {
    let raw = PathBuf::from(path);
    raw.canonicalize().unwrap_or(raw)
}

fn paths_equal(a: &str, b: &str) -> bool {
    let left = normalize_local(a);
    let right = normalize_local(b);
    if cfg!(windows) || cfg!(target_os = "macos") {
        left.to_string_lossy().eq_ignore_ascii_case(&right.to_string_lossy())
    } else {
        left == right
    }
}

fn folders_overlap(a: &str, b: &str) -> bool {
    let left = normalize_local(a);
    let right = normalize_local(b);
    is_parent_of(&left, &right) || is_parent_of(&right, &left)
}

fn is_parent_of(parent: &Path, child: &Path) -> bool {
    child.starts_with(parent) && child != parent
}

fn remote_names_equal(a: &str, b: &str) -> bool {
    if cfg!(windows) || cfg!(target_os = "macos") {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::store::MemSyncStore;
    use std::fs;
    use std::sync::Arc;

    fn setup() -> (tempfile::TempDir, Arc<Database>, Arc<SyncSupervisor>, Arc<MemSyncStore>) {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Database::open(&dir.path().join("library.db")).unwrap());
        let supervisor = SyncSupervisor::new(Arc::clone(&db), "testhost");
        let store = Arc::new(MemSyncStore::new());
        supervisor.attach_sync_store(store.clone());
        (dir, db, supervisor, store)
    }

    #[test]
    fn overlapping_and_duplicate_remote_folders_are_rejected() {
        let (dir, _db, supervisor, _store) = setup();
        let parent = dir.path().join("Parent");
        let child = parent.join("Child");
        fs::create_dir_all(&child).unwrap();
        supervisor
            .add_root(parent.to_string_lossy().into(), "Parent".into(), "two-way".into())
            .unwrap();
        let overlap = supervisor
            .add_root(child.to_string_lossy().into(), "Child".into(), "two-way".into())
            .unwrap_err();
        assert!(overlap.contains("overlaps"));
        let other = dir.path().join("Other");
        fs::create_dir_all(&other).unwrap();
        let dup = supervisor
            .add_root(other.to_string_lossy().into(), "Parent".into(), "backup".into())
            .unwrap_err();
        assert!(dup.to_lowercase().contains("already"));
    }

    #[tokio::test]
    async fn spaces_in_folder_and_file_names_sync() {
        let (dir, _db, supervisor, store) = setup();
        let local = dir.path().join("Incorporation Docs");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("board notes.txt"), b"hello").unwrap();
        let root = supervisor
            .add_root(
                local.to_string_lossy().into(),
                "Incorporation Docs".into(),
                "two-way".into(),
            )
            .unwrap();
        supervisor.sync_now(Some(&root.id)).await.unwrap();
        let status = supervisor.statuses().into_iter().find(|s| s.id == root.id).unwrap();
        assert_eq!(status.status, "Up to date");
        assert!(store.live_contains("Incorporation Docs/board notes.txt"));
    }

    #[tokio::test]
    async fn unreadable_root_folder_is_reported_in_plain_language() {
        let (dir, _db, supervisor, _store) = setup();
        let local = dir.path().join("Private");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("secret.txt"), b"nope").unwrap();
        let root = supervisor
            .add_root(
                local.to_string_lossy().into(),
                "Private".into(),
                "two-way".into(),
            )
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&local, fs::Permissions::from_mode(0o000)).unwrap();
            supervisor.sync_now(Some(&root.id)).await.unwrap();
            fs::set_permissions(&local, fs::Permissions::from_mode(0o755)).unwrap();
            let status = supervisor.statuses().into_iter().find(|s| s.id == root.id).unwrap();
            assert_eq!(status.status, "Needs attention");
            assert_eq!(status.detail, PERMISSION_ERROR);
            assert!(!status.detail.to_lowercase().contains("os error"));
        }
    }

    #[tokio::test]
    async fn expired_sign_in_asks_to_sign_in() {
        let (dir, _db, supervisor, store) = setup();
        let local = dir.path().join("Docs");
        fs::create_dir_all(&local).unwrap();
        let root = supervisor
            .add_root(local.to_string_lossy().into(), "Docs".into(), "two-way".into())
            .unwrap();
        store.set_fail_list_auth(true);
        supervisor.sync_now(Some(&root.id)).await.unwrap();
        let status = supervisor.statuses().into_iter().find(|s| s.id == root.id).unwrap();
        assert_eq!(status.detail, SIGN_IN_ERROR);
    }

    #[tokio::test]
    async fn listing_failure_does_not_show_raw_errors() {
        let (dir, db, supervisor, store) = setup();
        let local = dir.path().join("Docs");
        fs::create_dir_all(&local).unwrap();
        let root = supervisor
            .add_root(local.to_string_lossy().into(), "Docs".into(), "two-way".into())
            .unwrap();
        store.set_fail_list(true);
        supervisor.sync_now(Some(&root.id)).await.unwrap();
        let status = supervisor.statuses().into_iter().find(|s| s.id == root.id).unwrap();
        assert_eq!(status.detail, REACH_ERROR);
        let saved = db.load_sync_state(&root.id).unwrap();
        assert!(saved.cursor.is_zero());
    }

    #[tokio::test]
    async fn partial_file_errors_do_not_advance_the_cursor() {
        let (dir, db, supervisor, store) = setup();
        let local = dir.path().join("Docs");
        fs::create_dir_all(&local).unwrap();
        store.put("Docs/keep.txt", "keep", "testhost", chrono::Utc::now());
        store.put("Docs/missing.txt", "gone", "testhost", chrono::Utc::now());
        store.set_fail_download(true);
        let root = supervisor
            .add_root(local.to_string_lossy().into(), "Docs".into(), "pull".into())
            .unwrap();
        supervisor.sync_now(Some(&root.id)).await.unwrap();
        let after = db.load_sync_state(&root.id).unwrap();
        let status = supervisor.statuses().into_iter().find(|s| s.id == root.id).unwrap();
        assert_eq!(status.status, "Needs attention");
        assert_eq!(status.detail, PARTIAL_ERROR);
        assert!(!status.failures.is_empty());
        assert!(!after.cursor.is_zero() || after.remote.is_empty());
        store.set_fail_download(false);
        supervisor.sync_now(Some(&root.id)).await.unwrap();
        let retried = supervisor.statuses().into_iter().find(|s| s.id == root.id).unwrap();
        assert_eq!(retried.status, "Up to date");
    }

    #[tokio::test]
    async fn failed_download_cleans_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemSyncStore::new();
        store.put("Docs/notes.txt", "hello", "testhost", chrono::Utc::now());
        store.set_fail_download(true);
        let mut engine = SyncEngine::new(
            crate::sync::engine::SyncConfig {
                id: "root".into(),
                local_path: dir.path().to_path_buf(),
                remote_prefix: "Docs".into(),
                conflict_policy: "keep-both".into(),
                mode: "two-way".into(),
                delete_remote: false,
            },
            crate::sync::state::SyncState::new("root"),
            &store,
            "testhost".into(),
        );
        let result = engine.sync_once().await.unwrap();
        assert!(!result.errors.is_empty());
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tessera-download-"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[tokio::test]
    async fn progress_reports_done_and_total() {
        let (dir, _db, supervisor, _store) = setup();
        let local = dir.path().join("Docs");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("a.txt"), b"a").unwrap();
        fs::write(local.join("b.txt"), b"b").unwrap();
        let seen: Arc<Mutex<Vec<(u32, u32)>>> = Arc::new(Mutex::new(Vec::new()));
        let root = supervisor
            .add_root(local.to_string_lossy().into(), "Docs".into(), "backup".into())
            .unwrap();
        supervisor.sync_now(Some(&root.id)).await.unwrap();
        let status = supervisor.statuses().into_iter().find(|s| s.id == root.id).unwrap();
        assert_eq!(status.status, "Up to date");
        assert_eq!(status.done, 2);
        assert_eq!(status.total, 2);
        let _ = seen;
    }

    #[tokio::test]
    async fn sync_uploads_appear_as_transfer_jobs() {
        let (dir, db, supervisor, _store) = setup();
        let local = dir.path().join("Docs");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("a.txt"), b"a").unwrap();
        let root = supervisor
            .add_root(local.to_string_lossy().into(), "Docs".into(), "backup".into())
            .unwrap();
        supervisor.sync_now(Some(&root.id)).await.unwrap();
        let jobs = db.jobs().unwrap();
        assert!(jobs.iter().any(|job| job.id.starts_with("sync-") && job.remote_path.contains("a.txt")));
    }

    #[test]
    fn user_sync_now_resets_backoff() {
        let (_dir, _db, supervisor, _store) = setup();
        supervisor.note_failure("docs");
        supervisor.note_failure("docs");
        supervisor.note_failure("photos");
        assert_eq!(supervisor.failure_count("docs"), 2);
        assert_eq!(supervisor.failure_count("photos"), 1);
        supervisor.reset_retry_wait(Some("docs"));
        assert_eq!(supervisor.failure_count("docs"), 0);
        assert_eq!(supervisor.failure_count("photos"), 1);
    }

    #[tokio::test]
    async fn packed_sync_failures_do_not_leave_transfer_rows_running() {
        async fn assert_no_running(label: &str, prepare: impl FnOnce(&MemSyncStore, &std::path::Path)) {
            let (dir, db, supervisor, store) = setup();
            let local = dir.path().join("Docs");
            fs::create_dir_all(&local).unwrap();
            fs::write(local.join("a.txt"), b"aaaa").unwrap();
            fs::write(local.join("b.txt"), b"bbbb").unwrap();
            prepare(&store, &local);
            let root = supervisor
                .add_root(local.to_string_lossy().into(), "Docs".into(), "backup".into())
                .unwrap();
            supervisor.sync_now(Some(&root.id)).await.unwrap();
            let jobs = db.jobs().unwrap();
            let running: Vec<_> = jobs
                .iter()
                .filter(|job| job.id.starts_with("sync-") && job.status == JobStatus::Running)
                .collect();
            assert!(
                running.is_empty(),
                "{label} left transfer rows running: {running:?}"
            );
        }

        assert_no_running("low-balance pause", |store, _local| {
            store.set_blocked(true);
        })
        .await;
        assert_no_running("whole-batch error", |store, _local| {
            store.set_short_batch(true);
        })
        .await;
    }

    #[tokio::test]
    async fn failing_folder_does_not_slow_another_healthy_folder() {
        let (dir, _db, supervisor, _store) = setup();
        let healthy = dir.path().join("Healthy");
        let failing = dir.path().join("Failing");
        fs::create_dir_all(&healthy).unwrap();
        fs::create_dir_all(&failing).unwrap();
        fs::write(healthy.join("ok.txt"), b"ok").unwrap();
        fs::write(failing.join("bad.txt"), b"bad").unwrap();
        let healthy_root = supervisor
            .add_root(healthy.to_string_lossy().into(), "Healthy".into(), "backup".into())
            .unwrap();
        let failing_root = supervisor
            .add_root(failing.to_string_lossy().into(), "Failing".into(), "backup".into())
            .unwrap();
        supervisor.sync_now(Some(&healthy_root.id)).await.unwrap();
        assert_eq!(supervisor.failure_count(&healthy_root.id), 0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&failing, fs::Permissions::from_mode(0o000)).unwrap();
            supervisor.sync_now(Some(&failing_root.id)).await.unwrap();
            fs::set_permissions(&failing, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(supervisor.failure_count(&failing_root.id) > 0);
            assert_eq!(supervisor.failure_count(&healthy_root.id), 0);
            assert_eq!(supervisor.retry_wait(), crate::sync::watch::POLL_INTERVAL);
            fs::write(healthy.join("later.txt"), b"later").unwrap();
            supervisor.sync_now(Some(&healthy_root.id)).await.unwrap();
            let status = supervisor
                .statuses()
                .into_iter()
                .find(|s| s.id == healthy_root.id)
                .unwrap();
            assert_eq!(status.status, "Up to date");
            supervisor.sync_now_from_user(Some(&failing_root.id)).await.unwrap();
            assert_eq!(supervisor.failure_count(&failing_root.id), 0);
            assert_eq!(supervisor.failure_count(&healthy_root.id), 0);
        }
    }
}

#[cfg(test)]
mod upload_job_id_tests {
    use super::*;
    use crate::catalog::{ObjectKind, ObjectRecord};
    use crate::store::{ObjectStore, PackedFile, StoreError};
    use crate::sync::store::LiveSyncStore;
    use crate::PauseGate;
    use std::collections::{HashMap, HashSet};
    use std::fs;
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use tokio_util::sync::CancellationToken;

    fn expected_job_id(root_id: &str, local_rel_path: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(local_rel_path.as_bytes());
        format!("sync-{root_id}-{}", &hex::encode(hasher.finalize())[..16])
    }

    struct RecordingStore {
        inner: Mutex<RecordingInner>,
    }

    struct RecordingInner {
        objects: HashMap<String, ObjectRecord>,
        job_ids: Vec<String>,
        packed_job_ids: Vec<String>,
        places: HashMap<String, Vec<(f64, f64)>>,
        seq: u64,
    }

    impl RecordingStore {
        fn new() -> Self {
            Self {
                inner: Mutex::new(RecordingInner {
                    objects: HashMap::new(),
                    job_ids: Vec::new(),
                    packed_job_ids: Vec::new(),
                    places: HashMap::new(),
                    seq: 0,
                }),
            }
        }

        fn job_ids(&self) -> Vec<String> {
            self.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .job_ids
                .clone()
        }

        fn packed_job_ids(&self) -> Vec<String> {
            self.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .packed_job_ids
                .clone()
        }

        fn places_for(&self, job_id: &str) -> Vec<(f64, f64)> {
            self.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .places
                .get(job_id)
                .cloned()
                .unwrap_or_default()
        }

        fn record_upload(&self, job_id: &str, meta: &crate::metadata::FileMeta) -> ObjectRecord {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.seq += 1;
            let seq = inner.seq;
            inner.job_ids.push(job_id.to_string());
            inner
                .places
                .entry(job_id.to_string())
                .or_default()
                .push((seq as f64, seq as f64 + 1.0));
            let record = ObjectRecord {
                object_id: format!("{:064x}", seq),
                remote_path: meta.path.clone(),
                logical_path: meta.path.clone(),
                sha256: meta.sha256.clone(),
                size: meta.size,
                mtime: Some(meta.mtime.to_rfc3339()),
                remote_updated: chrono::Utc::now().to_rfc3339(),
                kind: ObjectKind::File,
                version: 1,
                local_path: None,
                local_sha256: None,
                local_size: None,
                local_mtime: None,
            };
            inner.objects.insert(record.object_id.clone(), record.clone());
            record
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for RecordingStore {
        async fn upload(
            &self,
            job_id: &str,
            _local: &Path,
            meta: &crate::metadata::FileMeta,
            _progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
            _pause: Arc<PauseGate>,
            _cancel: &CancellationToken,
        ) -> Result<ObjectRecord, StoreError> {
            Ok(self.record_upload(job_id, meta))
        }

        async fn upload_packed(
            &self,
            files: &[PackedFile],
            progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
            pause: Arc<PauseGate>,
            cancel: &CancellationToken,
        ) -> Result<Vec<ObjectRecord>, StoreError> {
            {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                for file in files {
                    inner.packed_job_ids.push(file.job_id.clone());
                }
            }
            let mut out = Vec::with_capacity(files.len());
            for file in files {
                out.push(
                    self.upload(
                        &file.job_id,
                        &file.local,
                        &file.meta,
                        Arc::clone(&progress),
                        Arc::clone(&pause),
                        cancel,
                    )
                    .await?,
                );
            }
            Ok(out)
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
            Ok(self
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .objects
                .values()
                .cloned()
                .collect())
        }

        async fn object_present(&self, object_id: &str) -> Result<bool, StoreError> {
            Ok(self
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .objects
                .contains_key(object_id))
        }

        async fn rewrite(
            &self,
            object: &ObjectRecord,
            new_remote_path: &str,
        ) -> Result<ObjectRecord, StoreError> {
            let mut updated = object.clone();
            updated.remote_path = new_remote_path.to_string();
            updated.logical_path = new_remote_path.to_string();
            self.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .objects
                .insert(updated.object_id.clone(), updated.clone());
            Ok(updated)
        }

        async fn delete(&self, object_id: &str) -> Result<(), StoreError> {
            self.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .objects
                .remove(object_id);
            Ok(())
        }

        async fn open_source(
            &self,
            _object: &ObjectRecord,
        ) -> Result<Arc<dyn crate::source::RangeSource>, StoreError> {
            Err(StoreError::Message("unused".into()))
        }
    }

    fn setup_live() -> (
        tempfile::TempDir,
        Arc<Database>,
        Arc<SyncSupervisor>,
        Arc<RecordingStore>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Database::open(&dir.path().join("library.db")).unwrap());
        let supervisor = SyncSupervisor::new(Arc::clone(&db), "testhost");
        let store = Arc::new(RecordingStore::new());
        supervisor.attach_store(store.clone());
        (dir, db, supervisor, store)
    }

    fn job_ids_in_db(db: &Database) -> HashSet<String> {
        db.jobs().unwrap().into_iter().map(|job| job.id).collect()
    }

    #[tokio::test]
    async fn single_sync_upload_records_the_transfer_row_id() {
        let (dir, db, supervisor, store) = setup_live();
        let local = dir.path().join("Docs");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("notes.txt"), b"hello").unwrap();
        let root = supervisor
            .add_root(local.to_string_lossy().into(), "Docs".into(), "two-way".into())
            .unwrap();
        supervisor.sync_now(Some(&root.id)).await.unwrap();

        let expected = expected_job_id(&root.id, "notes.txt");
        assert_eq!(store.job_ids(), vec![expected.clone()]);
        assert!(job_ids_in_db(&db).contains(&expected));
        assert!(!store.job_ids().iter().any(|id| id == "sync"));
        assert!(!store.places_for(&expected).is_empty());
        assert!(store.places_for("sync").is_empty());
    }

    #[tokio::test]
    async fn packed_sync_uploads_record_each_transfer_row_id() {
        let (dir, db, supervisor, store) = setup_live();
        let local = dir.path().join("Docs");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("one.txt"), b"one").unwrap();
        fs::write(local.join("two.txt"), b"two").unwrap();
        let root = supervisor
            .add_root(local.to_string_lossy().into(), "Docs".into(), "two-way".into())
            .unwrap();
        supervisor.sync_now(Some(&root.id)).await.unwrap();

        let expected: HashSet<_> = ["one.txt", "two.txt"]
            .into_iter()
            .map(|path| expected_job_id(&root.id, path))
            .collect();
        let packed: HashSet<_> = store.packed_job_ids().into_iter().collect();
        let recorded: HashSet<_> = store.job_ids().into_iter().collect();
        assert_eq!(packed, expected);
        assert_eq!(recorded, expected);
        assert_eq!(job_ids_in_db(&db), expected);
        for id in &expected {
            assert!(!store.places_for(id).is_empty());
        }
        assert!(store.places_for("sync").is_empty());
    }

    #[tokio::test]
    async fn large_sync_upload_records_the_transfer_row_id() {
        let (dir, db, supervisor, store) = setup_live();
        let local = dir.path().join("Docs");
        fs::create_dir_all(&local).unwrap();
        let large = vec![7u8; (crate::paths::SLAB_BYTES as usize) + 1];
        fs::write(local.join("clip.bin"), &large).unwrap();
        fs::write(local.join("notes.txt"), b"hello").unwrap();
        let root = supervisor
            .add_root(local.to_string_lossy().into(), "Docs".into(), "two-way".into())
            .unwrap();
        supervisor.sync_now(Some(&root.id)).await.unwrap();

        let large_id = expected_job_id(&root.id, "clip.bin");
        let small_id = expected_job_id(&root.id, "notes.txt");
        let recorded: HashSet<_> = store.job_ids().into_iter().collect();
        assert!(recorded.contains(&large_id));
        assert!(recorded.contains(&small_id));
        assert!(!recorded.contains("sync"));
        assert!(job_ids_in_db(&db).contains(&large_id));
        assert!(!store.places_for(&large_id).is_empty());
    }

    #[tokio::test]
    async fn nested_path_hashes_the_synced_folder_relative_path() {
        let (dir, db, supervisor, store) = setup_live();
        let local = dir.path().join("Incorporation Docs");
        fs::create_dir_all(local.join("Board")).unwrap();
        fs::write(local.join("Board").join("notes.txt"), b"hello").unwrap();
        let root = supervisor
            .add_root(
                local.to_string_lossy().into(),
                "Incorporation Docs".into(),
                "two-way".into(),
            )
            .unwrap();
        supervisor.sync_now(Some(&root.id)).await.unwrap();

        let expected = expected_job_id(&root.id, "Board/notes.txt");
        let wrong = expected_job_id(&root.id, "Incorporation Docs/Board/notes.txt");
        assert_ne!(expected, wrong);
        assert_eq!(store.job_ids(), vec![expected.clone()]);
        assert!(job_ids_in_db(&db).contains(&expected));
        assert!(!job_ids_in_db(&db).contains(&wrong));
    }

    #[tokio::test]
    async fn resyncing_the_same_path_reuses_the_transfer_row_id() {
        let (dir, db, supervisor, store) = setup_live();
        let local = dir.path().join("Docs");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("notes.txt"), b"hello").unwrap();
        let root = supervisor
            .add_root(local.to_string_lossy().into(), "Docs".into(), "two-way".into())
            .unwrap();
        supervisor.sync_now(Some(&root.id)).await.unwrap();
        fs::write(local.join("notes.txt"), b"hello again").unwrap();
        supervisor.sync_now(Some(&root.id)).await.unwrap();

        let expected = expected_job_id(&root.id, "notes.txt");
        assert_eq!(store.job_ids(), vec![expected.clone(), expected.clone()]);
        assert_eq!(job_ids_in_db(&db), HashSet::from([expected]));
    }

    #[tokio::test]
    async fn concurrent_sync_uploads_keep_distinct_places() {
        let store = Arc::new(RecordingStore::new());
        let live = LiveSyncStore::new(store.clone(), "testhost");
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("one.txt");
        let second = dir.path().join("two.txt");
        fs::write(&first, b"one").unwrap();
        fs::write(&second, b"two").unwrap();
        let first_id = expected_job_id("root-a", "one.txt");
        let second_id = expected_job_id("root-b", "two.txt");
        let first_req = crate::sync::store::UploadRequest {
            local_path: first,
            rel_path: "Docs/one.txt".into(),
            name: "one.txt".into(),
            hash: "aa".repeat(32),
            size: 3,
            mtime: None,
            root: "root-a".into(),
            job_id: first_id.clone(),
        };
        let second_req = crate::sync::store::UploadRequest {
            local_path: second,
            rel_path: "Photos/two.txt".into(),
            name: "two.txt".into(),
            hash: "bb".repeat(32),
            size: 3,
            mtime: None,
            root: "root-b".into(),
            job_id: second_id.clone(),
        };
        let (first_out, second_out) = tokio::join!(live.upload(first_req), live.upload(second_req));
        first_out.unwrap();
        second_out.unwrap();

        assert_eq!(
            store.job_ids().into_iter().collect::<HashSet<_>>(),
            HashSet::from([first_id.clone(), second_id.clone()])
        );
        assert_eq!(store.places_for(&first_id).len(), 1);
        assert_eq!(store.places_for(&second_id).len(), 1);
        assert_ne!(store.places_for(&first_id), store.places_for(&second_id));
        assert!(store.places_for("sync").is_empty());
    }
}
