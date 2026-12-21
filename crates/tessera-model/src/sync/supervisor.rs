//! Background folder sync: watch, poll, pause, and report status.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio_util::sync::CancellationToken;

use super::engine::{SyncEngine, LOW_BALANCE_PAUSE};
use super::persist::StoredRoot;
use super::store::{LiveSyncStore, SyncStore};
use super::watch::{upload_backoff, FolderWatch, POLL_INTERVAL};
use crate::balance::TransferGate;
use crate::db::{now_stamp, Database};
use crate::store::ObjectStore;

const SAVED_LIST_ERROR: &str = "Tessera couldn't read its saved file list. Try again.";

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
    statuses: Mutex<HashMap<String, SyncRootStatus>>,
    gate: Mutex<TransferGate>,
    stop: AtomicBool,
    wake: Notify,
    running: AtomicBool,
    low_balance_failures: Mutex<u32>,
    roots: Mutex<HashMap<String, RootGuard>>,
    hold: AtomicBool,
}

impl SyncSupervisor {
    pub fn new(db: Arc<Database>, machine: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            db,
            store: Mutex::new(None),
            machine: machine.into(),
            statuses: Mutex::new(HashMap::new()),
            gate: Mutex::new(TransferGate::default()),
            stop: AtomicBool::new(false),
            wake: Notify::new(),
            running: AtomicBool::new(false),
            low_balance_failures: Mutex::new(0),
            roots: Mutex::new(HashMap::new()),
            hold: AtomicBool::new(false),
        })
    }

    pub fn set_hold(&self, hold: bool) {
        self.hold.store(hold, Ordering::SeqCst);
        self.wake.notify_waiters();
    }

    pub fn attach_store(&self, store: Arc<dyn ObjectStore>) {
        *self.store.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Arc::new(LiveSyncStore::new(store, self.machine.clone())));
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
        *self.gate.lock().unwrap_or_else(|e| e.into_inner()) = gate;
        self.wake.notify_waiters();
    }

    pub fn start(self: &Arc<Self>) {
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        self.stop.store(false, Ordering::SeqCst);
        let this = Arc::clone(self);
        tokio::spawn(async move { this.run_loop().await });
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.wake.notify_waiters();
        let guards = self.roots.lock().unwrap_or_else(|e| e.into_inner());
        for guard in guards.values() {
            guard.cancel.cancel();
        }
    }

    fn root_guard(&self, id: &str) -> RootGuard {
        let mut roots = self.roots.lock().unwrap_or_else(|e| e.into_inner());
        let entry = roots.entry(id.to_string()).or_insert_with(|| RootGuard {
            lock: Arc::new(AsyncMutex::new(())),
            cancel: CancellationToken::new(),
        });
        RootGuard {
            lock: Arc::clone(&entry.lock),
            cancel: entry.cancel.clone(),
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
        let local = std::path::PathBuf::from(&local_path);
        if !local.is_dir() {
            return Err("Choose a folder on this computer.".into());
        }
        let remote = remote_prefix.trim().trim_matches('/').replace('\\', "/");
        if remote.is_empty() {
            return Err("Enter a name for the folder on Tessera.".into());
        }
        if remote.contains('/') || remote.contains('\\') {
            return Err("Folder names can't contain / or \\.".into());
        }
        if self
            .db
            .list_sync_roots()
            .map_err(|_| SAVED_LIST_ERROR.to_string())?
            .iter()
            .any(|r| r.local_path == local_path)
        {
            return Err("That folder is already being kept in sync.".into());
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
        self.wake.notify_waiters();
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
        self.wake.notify_waiters();
        Ok(())
    }

    pub fn set_paused(&self, id: &str, paused: bool) -> Result<(), String> {
        self.db
            .update_sync_root_flags(id, None, Some(paused), None)
            .map_err(|_| SAVED_LIST_ERROR.to_string())?;
        if let Ok(roots) = self.db.list_sync_roots() {
            if let Some(root) = roots.into_iter().find(|r| r.id == id) {
                if paused {
                    self.set_status(&root, "Paused", "Sync is paused for this folder.", 0, 0);
                } else {
                    self.set_status(&root, "Up to date", "Up to date", 0, 0);
                }
            }
        }
        self.wake.notify_waiters();
        Ok(())
    }

    pub fn dismiss_conflict(&self, root_id: &str, original: &str) -> Result<(), String> {
        self.db
            .dismiss_sync_conflict(root_id, original)
            .map_err(|_| "Couldn't check this folder's sync. Try again.".to_string())
    }

    pub async fn sync_now(&self, id: Option<&str>) -> Result<(), String> {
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
            self.sync_root(&root).await;
        }
        Ok(())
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
            let failures = *self
                .low_balance_failures
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let wait = if failures > 0 {
                upload_backoff(POLL_INTERVAL, failures)
            } else {
                POLL_INTERVAL
            };
            if let Some(current) = watch.take() {
                let waiter = std::sync::Arc::new(current);
                let waiter_for_wait = std::sync::Arc::clone(&waiter);
                tokio::select! {
                    _ = self.wake.notified() => {}
                    _ = tokio::task::spawn_blocking(move || {
                        waiter_for_wait.wait_for_change(wait);
                    }) => {}
                }
                watch = std::sync::Arc::try_unwrap(waiter).ok();
            } else {
                tokio::select! {
                    _ = self.wake.notified() => {}
                    _ = tokio::time::sleep(wait) => {}
                }
            }
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            let _ = self.sync_now(None).await;
        }
        self.running.store(false, Ordering::SeqCst);
    }

    async fn sync_root(&self, root: &StoredRoot) {
        let guard = self.root_guard(&root.id);
        let _lock = guard.lock.lock().await;
        if guard.cancel.is_cancelled() || !self.root_exists(&root.id) {
            return;
        }
        if root.paused {
            self.set_status(root, "Paused", "Sync is paused for this folder.", 0, 0);
            return;
        }
        if self.hold.load(Ordering::SeqCst) {
            return;
        }
        let Some(store) = self.store.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            self.set_status(root, "Needs attention", "Sign in to keep this folder in sync.", 0, 0);
            return;
        };
        self.set_status(root, "Syncing", "Syncing this folder…", 0, 0);
        let state = match self.db.load_sync_state(&root.id) {
            Ok(state) => state,
            Err(_) => {
                self.set_status(
                    root,
                    "Needs attention",
                    "Couldn't read the saved sync state. Try again.",
                    0,
                    0,
                );
                return;
            }
        };
        let gate = self.gate.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut engine = SyncEngine::new(root.config(), state, store.as_ref(), self.machine.clone());
        engine.balance_blocked = !gate.can_upload;
        match engine.sync_once().await {
            Ok(result) => {
                if guard.cancel.is_cancelled() || !self.root_exists(&root.id) {
                    return;
                }
                let _ = self.db.save_sync_state(&engine.state);
                let _ = self.db.update_sync_root_flags(
                    &root.id,
                    None,
                    None,
                    Some(&now_stamp()),
                );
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
                    );
                } else if !result.errors.is_empty() {
                    self.set_status(
                        root,
                        "Needs attention",
                        "Some files could not be synced. Try again.",
                        0,
                        0,
                    );
                } else {
                    *self
                        .low_balance_failures
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = 0;
                    let total = result.uploaded + result.downloaded + result.moved;
                    if total > 0 {
                        self.set_status(root, "Up to date", "Up to date", total, total);
                    } else {
                        self.set_status(root, "Up to date", "Up to date", 0, 0);
                    }
                }
            }
            Err(_) => {
                if guard.cancel.is_cancelled() || !self.root_exists(&root.id) {
                    return;
                }
                self.set_status(
                    root,
                    "Needs attention",
                    "Couldn't sync this folder. Try again.",
                    0,
                    0,
                );
            }
        }
        let _ = LOW_BALANCE_PAUSE;
        let _ = Duration::from_secs(0);
    }

    fn set_status(&self, root: &StoredRoot, status: &str, detail: &str, done: u32, total: u32) {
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
                },
            );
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
        ("Up to date", "Up to date")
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
