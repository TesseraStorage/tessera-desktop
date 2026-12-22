//! Three-way folder reconciliation matching `tessera-cli` `docs/SYNC_SPEC.md`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Utc};

use super::ignore::Ignore;
use super::paths::{
    conflict_name, is_conflict_copy, is_reserved_sync_path, nfc_path, path_key, remote_slash,
    slash_rel, unsafe_path_reason,
};
use super::state::{EntryState, RemoteEntry, SyncState};
use super::store::{PathInfo, SyncStore, SyncStoreError, UploadRequest};
use super::trash::move_local_to_trash;
use crate::metadata::hash_for_upload;
use crate::paths::{short_hash, TRASH_PREFIX};

pub const MODE_TWO_WAY: &str = "two-way";
pub const MODE_BACKUP: &str = "backup";
pub const MODE_PULL: &str = "pull";
pub const POLICY_KEEP_BOTH: &str = "keep-both";
pub const LOW_BALANCE_PAUSE: &str =
    "Uploads paused: the account balance is too low. Downloads will continue. Top up, then sync again.";

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Upload,
    Download,
    DeleteLocal,
    DeleteRemote,
    ConflictLocal,
    ConflictRemote,
    TrashRemote,
    TrashLocal,
    Adopt,
    Move,
}

impl OpKind {
    #[cfg(test)]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Download => "download",
            Self::DeleteLocal => "delete-local",
            Self::DeleteRemote => "delete-remote",
            Self::ConflictLocal => "conflict-local",
            Self::ConflictRemote => "conflict-remote",
            Self::TrashRemote => "trash-remote",
            Self::TrashLocal => "trash-local",
            Self::Adopt => "adopt",
            Self::Move => "move",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Op {
    pub kind: OpKind,
    pub path: String,
    pub extra: String,
    #[allow(dead_code)]
    pub size: i64,
}

#[derive(Debug, Clone)]
pub struct LocalFile {
    #[allow(dead_code)]
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub size: i64,
    pub mtime: DateTime<Utc>,
    pub hash: String,
}

#[derive(Debug, Clone, Default)]
pub struct SyncResult {
    pub uploaded: u32,
    pub downloaded: u32,
    pub deleted: u32,
    pub moved: u32,
    pub adopted: u32,
    pub conflicts: u32,
    pub skipped: u32,
    pub uploads_paused: bool,
    pub pause_reason: String,
    pub errors: Vec<String>,
    pub failures: Vec<String>,
    #[allow(dead_code)]
    pub ops: Vec<Op>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncStep {
    Listing,
    Scanning,
    Applying,
}

#[derive(Debug, Clone)]
pub struct SyncPassError {
    pub step: SyncStep,
    pub source: SyncStoreError,
}

impl std::fmt::Display for SyncPassError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.source)
    }
}

pub type ProgressFn = std::sync::Arc<dyn Fn(u32, u32) + Send + Sync>;
pub type TransferFn = std::sync::Arc<dyn Fn(SyncTransfer) + Send + Sync>;
pub type ListedFn = std::sync::Arc<dyn Fn(&SyncState) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct SyncTransfer {
    pub path: String,
    pub remote_path: String,
    pub local_path: PathBuf,
    pub upload: bool,
    pub size: i64,
    pub done: bool,
    pub ok: bool,
    #[allow(dead_code)]
    pub error: String,
}

#[derive(Debug, Clone)]
pub struct SyncConfig {
    pub id: String,
    pub local_path: PathBuf,
    pub remote_prefix: String,
    pub conflict_policy: String,
    pub mode: String,
    pub delete_remote: bool,
}

pub struct SyncEngine<'a> {
    pub cfg: SyncConfig,
    pub state: SyncState,
    pub store: &'a dyn SyncStore,
    pub ignore: Ignore,
    pub machine: String,
    pub now: DateTime<Utc>,
    pub balance_blocked: bool,
    local: HashMap<String, LocalFile>,
    local_by_key: HashMap<String, String>,
    skipped_local: HashSet<String>,
    uploads_paused: bool,
    pause_reason: String,
    pub progress: Option<ProgressFn>,
    pub transfer: Option<TransferFn>,
    pub cancel: tokio_util::sync::CancellationToken,
    pub on_listed: Option<ListedFn>,
}

impl<'a> SyncEngine<'a> {
    pub fn new(cfg: SyncConfig, state: SyncState, store: &'a dyn SyncStore, machine: String) -> Self {
        let ignore = Ignore::new(&cfg.local_path, &[]);
        Self {
            cfg,
            state,
            store,
            ignore,
            machine,
            now: Utc::now(),
            balance_blocked: false,
            local: HashMap::new(),
            local_by_key: HashMap::new(),
            skipped_local: HashSet::new(),
            uploads_paused: false,
            pause_reason: String::new(),
            progress: None,
            transfer: None,
            cancel: tokio_util::sync::CancellationToken::new(),
            on_listed: None,
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub async fn sync_once(&mut self) -> Result<SyncResult, SyncPassError> {
        if self.cancelled() {
            return Err(SyncPassError {
                step: SyncStep::Listing,
                source: SyncStoreError::Message("cancelled".into()),
            });
        }
        self.refresh_remote().await.map_err(|source| SyncPassError {
            step: SyncStep::Listing,
            source,
        })?;
        if let Some(save) = &self.on_listed {
            save(&self.state);
        }
        self.scan_local().map_err(|err| SyncPassError {
            step: SyncStep::Scanning,
            source: scan_error(err),
        })?;
        self.mark_missing_local();
        self.state.prune_tombstones(self.now);
        let ops = self.plan();
        if ops.is_empty() {
            self.report_progress(0, 0);
            return Ok(SyncResult {
                ops,
                ..SyncResult::default()
            });
        }
        self.apply(ops).await.map_err(|source| SyncPassError {
            step: SyncStep::Applying,
            source,
        })
    }

    fn report_progress(&self, done: u32, total: u32) {
        if let Some(progress) = &self.progress {
            progress(done, total);
        }
    }

    fn report_transfer(&self, event: SyncTransfer) {
        if let Some(transfer) = &self.transfer {
            transfer(event);
        }
    }

    pub async fn refresh_remote(&mut self) -> Result<(), SyncStoreError> {
        if self.state.cursor.is_zero() {
            if let Some((live, token)) = self.store.catalog_snapshot().await? {
                self.apply_live_snapshot(&live);
                self.set_cursor_from_token(&token);
            } else {
                let live = self.store.live_paths().await?;
                let mut newest: Option<DateTime<Utc>> = None;
                let mut newest_key = String::new();
                for (path, info) in newest_live_paths(live) {
                    let remote = remote_slash(&path);
                    if let Some((rel, true)) =
                        Some(self.local_path_for_remote(&remote)).filter(|(_, ours)| *ours)
                    {
                        let mut info = info.clone();
                        info.path = rel.clone();
                        self.state.apply_remote_event(&rel, &info);
                    }
                    if let Some(updated) = info.updated {
                        if newest.map(|n| updated > n).unwrap_or(true) {
                            newest = Some(updated);
                            newest_key = composite_cursor(updated, &info.object_id);
                        }
                    }
                }
                self.state.cursor.after = newest;
                self.state.cursor.key = newest_key;
                return Ok(());
            }
        }

        let events = self
            .store
            .object_events(self.state.cursor.after, &self.state.cursor.key, 100)
            .await?;
        let mut last_key = self.state.cursor.key.clone();
        let mut last_at = self.state.cursor.after;
        let full_scan = events.iter().any(|ev| ev.key.starts_with("replace:"));
        if full_scan {
            let live: HashSet<String> = events
                .iter()
                .filter(|ev| !ev.deleted)
                .filter_map(|ev| ev.info.as_ref())
                .filter_map(|info| {
                    let (rel, ours) = self.local_path_for_remote(&remote_slash(&info.path));
                    ours.then_some(rel)
                })
                .collect();
            let known: Vec<String> = self.state.remote.keys().cloned().collect();
            for path in known {
                if !live.contains(&path) {
                    self.tombstone_remote_path(&path, Some(self.now));
                }
            }
        }
        for ev in events {
            if ev.key.starts_with("replace:") {
                continue;
            }
            if let Some(updated) = ev.updated_at {
                last_at = Some(updated);
                last_key = composite_cursor(updated, object_id_from_key(&ev.key));
            } else if !ev.key.is_empty() {
                last_key = ev.key.clone();
            }
            let ev_path = self.path_for_object_id(object_id_from_key(&ev.key));
            if ev.deleted {
                if !ev_path.is_empty() {
                    self.state.remote.insert(
                        ev_path,
                        RemoteEntry {
                            deleted: true,
                            updated: ev.updated_at,
                            ..RemoteEntry::default()
                        },
                    );
                }
                continue;
            }
            let Some(mut info) = ev.info else { continue };
            info.path = remote_slash(&info.path);
            let (rel, ours) = self.local_path_for_remote(&info.path);
            if !ev_path.is_empty() && (!ours || ev_path != rel) {
                self.tombstone_remote_path(&ev_path, ev.updated_at);
            }
            if !ours {
                continue;
            }
            info.path = rel.clone();
            self.state.apply_remote_event(&rel, &info);
        }
        self.state.cursor.after = last_at;
        self.state.cursor.key = last_key;
        Ok(())
    }

    pub fn scan_local(&mut self) -> std::io::Result<()> {
        self.local.clear();
        self.local_by_key.clear();
        self.skipped_local.clear();
        let root = self.cfg.local_path.clone();
        self.walk(&root, &root)?;
        Ok(())
    }

    fn skip_local(&mut self, rel: &str) {
        if !rel.is_empty() {
            self.skipped_local.insert(rel.to_string());
        }
    }

    fn is_skipped_local(&self, rel: &str) -> bool {
        if self.skipped_local.contains(rel) {
            return true;
        }
        self.skipped_local.iter().any(|prefix| {
            rel == prefix || rel.starts_with(&format!("{prefix}/"))
        })
    }

    fn walk(&mut self, root: &Path, dir: &Path) -> std::io::Result<()> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                if dir == root {
                    return Err(err);
                }
                if let Ok(rel) = dir.strip_prefix(root) {
                    self.skip_local(&slash_rel(&rel.to_string_lossy()));
                }
                return Ok(());
            }
            Err(err) if dir == root => return Err(err),
            Err(err) => return Err(err),
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            let path = entry.path();
            let rel = match path.strip_prefix(root) {
                Ok(rel) => slash_rel(&rel.to_string_lossy()),
                Err(_) => continue,
            };
            let ft = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };
            if ft.is_dir() {
                if is_reserved_sync_path(&rel) || self.ignore.ignored(&rel, true) {
                    continue;
                }
                self.walk(root, &path)?;
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            if is_reserved_sync_path(&rel) || self.ignore.ignored(&rel, false) {
                continue;
            }
            if unsafe_path_reason(&rel).is_some() {
                continue;
            }
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(_) => {
                    self.skip_local(&rel);
                    continue;
                }
            };
            let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
            let mtime = system_to_utc(meta.modified().unwrap_or(SystemTime::UNIX_EPOCH));
            let mut hash = String::new();
            if let Some(st) = self.entry_for(&rel) {
                if st.size == size && same_mtime(st.mtime, Some(mtime)) && !st.base_sha256.is_empty()
                {
                    hash = st.base_sha256.clone();
                }
            }
            if hash.is_empty() {
                hash = match hash_for_upload(&path) {
                    Ok(h) => h.sha256,
                    Err(_) => {
                        self.skip_local(&rel);
                        continue;
                    }
                };
            }
            let after = match fs::metadata(&path) {
                Ok(meta) => meta,
                Err(_) => {
                    self.skip_local(&rel);
                    continue;
                }
            };
            let after_size = i64::try_from(after.len()).unwrap_or(i64::MAX);
            let after_mtime = system_to_utc(after.modified().unwrap_or(SystemTime::UNIX_EPOCH));
            if after_size != size || !same_mtime(Some(mtime), Some(after_mtime)) {
                self.skip_local(&rel);
                continue;
            }
            let key = path_key(&rel);
            if let Some(prev) = self.local_by_key.get(&key) {
                if prev != &rel {
                    continue;
                }
            }
            self.local_by_key.insert(key, rel.clone());
            self.local.insert(
                rel.clone(),
                LocalFile {
                    rel_path: rel,
                    abs_path: path,
                    size,
                    mtime,
                    hash,
                },
            );
        }
        Ok(())
    }

    fn entry_for(&self, rel: &str) -> Option<&EntryState> {
        if let Some(st) = self.state.entries.get(rel) {
            return Some(st);
        }
        let want = path_key(rel);
        self.state
            .entries
            .iter()
            .find(|(p, _)| path_key(p) == want)
            .map(|(_, st)| st)
    }

    fn remote_for(&self, rel: &str) -> Option<&RemoteEntry> {
        if let Some(re) = self.state.remote.get(rel) {
            return Some(re);
        }
        let want = path_key(rel);
        self.state
            .remote
            .iter()
            .find(|(p, _)| path_key(p) == want)
            .map(|(_, re)| re)
    }

    fn local_file_for(&self, rel: &str) -> Option<&LocalFile> {
        if let Some(lf) = self.local.get(rel) {
            return Some(lf);
        }
        self.local_by_key
            .get(&path_key(rel))
            .and_then(|mapped| self.local.get(mapped))
    }

    pub fn mark_missing_local(&mut self) -> usize {
        let paths: Vec<String> = self.state.entries.keys().cloned().collect();
        let mut marked = 0;
        for p in paths {
            let (base, deleted) = {
                let st = match self.state.entries.get(&p) {
                    Some(st) => st,
                    None => continue,
                };
                (st.base_sha256.clone(), st.deleted_local)
            };
            if base.is_empty() || deleted {
                continue;
            }
            if self.local_file_for(&p).is_some() {
                continue;
            }
            if self.is_skipped_local(&p) {
                continue;
            }
            let abs = self
                .cfg
                .local_path
                .join(p.replace('/', std::path::MAIN_SEPARATOR_STR));
            if abs.exists() {
                continue;
            }
            if !self.state.remote.contains_key(&p)
                && self.remote_for(&p).is_none()
            {
                continue;
            }
            if let Some(st) = self.state.entries.get_mut(&p) {
                st.deleted_local = true;
                marked += 1;
            }
        }
        marked
    }

    fn changed_local(&self, p: &str, lf: &LocalFile) -> bool {
        match self.entry_for(p) {
            None => true,
            Some(st) if st.untracked => false,
            Some(st) if st.base_sha256.is_empty() => true,
            Some(st) => st.base_sha256 != lf.hash,
        }
    }

    fn changed_remote(&self, p: &str) -> bool {
        let Some(re) = self.remote_for(p) else {
            return false;
        };
        let Some(st) = self.entry_for(p) else {
            return !re.deleted;
        };
        if st.base_sha256.is_empty() {
            return true;
        }
        if re.deleted {
            return !st.deleted_remote;
        }
        if !st.object_id.is_empty() && st.object_id == re.object_id {
            return false;
        }
        true
    }

    pub fn plan(&mut self) -> Vec<Op> {
        let mut paths: HashSet<String> = HashSet::new();
        let add = |p: &str, paths: &mut HashSet<String>, local_by_key: &HashMap<String, String>| {
            if p.is_empty() {
                return;
            }
            if let Some(mapped) = local_by_key.get(&path_key(p)) {
                paths.insert(mapped.clone());
                return;
            }
            paths.insert(nfc_path(p));
        };
        for p in self.local.keys() {
            add(p, &mut paths, &self.local_by_key);
        }
        for (p, st) in &self.state.entries {
            if st.deleted_local || !st.base_sha256.is_empty() {
                add(p, &mut paths, &self.local_by_key);
            }
        }
        for (p, re) in &self.state.remote {
            if !re.deleted {
                add(p, &mut paths, &self.local_by_key);
            }
        }
        let mut ordered: Vec<String> = paths.into_iter().collect();
        ordered.sort();

        let mut ops = Vec::new();
        for p in ordered {
            if is_reserved_sync_path(&p) || p.contains(".tessera-versions/") {
                continue;
            }
            if self.is_skipped_local(&p) {
                continue;
            }
            if unsafe_path_reason(&p).is_some() {
                continue;
            }
            self.record_conflict_if_copy(&p);
            let has_local = self.local_file_for(&p).is_some();
            if !has_local && self.ignore.ignored(&p, false) {
                continue;
            }
            let lf = self.local_file_for(&p).cloned();
            let st = self
                .state
                .entries
                .get(&p)
                .cloned()
                .or_else(|| self.entry_for(&p).cloned());
            let re = self
                .state
                .remote
                .get(&p)
                .cloned()
                .or_else(|| self.remote_for(&p).cloned());
            let remote_live = re.as_ref().map(|r| !r.deleted).unwrap_or(false);
            let local_changed = lf
                .as_ref()
                .map(|lf| self.changed_local(&p, lf))
                .unwrap_or(false);
            let remote_changed = self.changed_remote(&p);

            if let (Some(lf), Some(re)) = (lf.as_ref(), re.as_ref()) {
                if remote_live && !re.sha256.is_empty() && re.sha256 == lf.hash && remote_changed {
                    ops.push(Op {
                        kind: OpKind::Adopt,
                        path: p,
                        extra: String::new(),
                        size: lf.size,
                    });
                    continue;
                }
            }

            match (has_local, remote_live) {
                (false, false) => {
                    if st.as_ref().map(|s| !s.base_sha256.is_empty()).unwrap_or(false) {
                        self.state.remove_entry(&p);
                    }
                }
                (true, false) => {
                    let lf = lf.unwrap();
                    if let Some(dest) = self.remote_dest_for_local(&p, &lf, st.as_ref()) {
                        let moved = self.moved_object_dest(&p, st.as_ref()).as_deref() == Some(dest.as_str());
                        let newer_than_delete = re.as_ref().map(|r| r.deleted).unwrap_or(false)
                            && local_changed
                            && self.strictly_newer_local(&lf, re.as_ref());
                        if moved || !newer_than_delete {
                            ops.push(Op {
                                kind: OpKind::DeleteLocal,
                                path: p,
                                extra: dest,
                                size: lf.size,
                            });
                            continue;
                        }
                    }
                    if re.as_ref().map(|r| r.deleted).unwrap_or(false) {
                        if local_changed && self.strictly_newer_local(&lf, re.as_ref()) {
                            ops.push(Op {
                                kind: OpKind::Upload,
                                path: p,
                                extra: String::new(),
                                size: lf.size,
                            });
                        } else {
                            ops.push(Op {
                                kind: OpKind::DeleteLocal,
                                path: p,
                                extra: String::new(),
                                size: lf.size,
                            });
                        }
                        continue;
                    }
                    if self.state.adopt == "remote" {
                        ops.push(Op {
                            kind: OpKind::DeleteLocal,
                            path: p,
                            extra: String::new(),
                            size: lf.size,
                        });
                        continue;
                    }
                    ops.push(Op {
                        kind: OpKind::Upload,
                        path: p,
                        extra: String::new(),
                        size: lf.size,
                    });
                }
                (false, true) => {
                    let re = re.unwrap();
                    if let Some(st) = st.as_ref() {
                        if !st.base_sha256.is_empty() {
                            if st.deleted_local {
                                ops.push(Op {
                                    kind: OpKind::DeleteRemote,
                                    path: p,
                                    extra: String::new(),
                                    size: re.size,
                                });
                            } else {
                                ops.push(Op {
                                    kind: OpKind::Download,
                                    path: p,
                                    extra: String::new(),
                                    size: re.size,
                                });
                            }
                            continue;
                        }
                    }
                    if st.is_none() && (remote_changed || self.state.adopt == "remote") {
                        match self.state.adopt.as_str() {
                            "local" => ops.push(Op {
                                kind: OpKind::Upload,
                                path: p.clone(),
                                extra: String::new(),
                                size: 0,
                            }),
                            "remote" => ops.push(Op {
                                kind: OpKind::Download,
                                path: p,
                                extra: String::new(),
                                size: re.size,
                            }),
                            _ => {
                                let lf_hash = lf.as_ref().map(|f| f.hash.as_str()).unwrap_or("");
                                if lf_hash.is_empty() {
                                    ops.push(Op {
                                        kind: OpKind::Download,
                                        path: p,
                                        extra: String::new(),
                                        size: re.size,
                                    });
                                } else if lf
                                    .as_ref()
                                    .map(|f| self.newer_local(f, Some(&re)))
                                    .unwrap_or(false)
                                {
                                    ops.push(Op {
                                        kind: OpKind::Upload,
                                        path: p,
                                        extra: String::new(),
                                        size: lf.as_ref().map(|f| f.size).unwrap_or(0),
                                    });
                                } else {
                                    ops.push(Op {
                                        kind: OpKind::Download,
                                        path: p,
                                        extra: String::new(),
                                        size: re.size,
                                    });
                                }
                            }
                        }
                        continue;
                    }
                    ops.push(Op {
                        kind: OpKind::Download,
                        path: p,
                        extra: String::new(),
                        size: re.size,
                    });
                }
                (true, true) => {
                    let lf = lf.unwrap();
                    let re = re.unwrap();
                    if self.state.adopt == "remote" && st.is_none() {
                        ops.push(Op {
                            kind: OpKind::Download,
                            path: p,
                            extra: String::new(),
                            size: re.size,
                        });
                        continue;
                    }
                    if !local_changed && !remote_changed {
                        continue;
                    }
                    if local_changed && !remote_changed {
                        ops.push(Op {
                            kind: OpKind::Upload,
                            path: p,
                            extra: String::new(),
                            size: lf.size,
                        });
                        continue;
                    }
                    if !local_changed && remote_changed {
                        ops.push(Op {
                            kind: OpKind::Download,
                            path: p,
                            extra: String::new(),
                            size: re.size,
                        });
                        continue;
                    }
                    if lf.hash == re.sha256 {
                        ops.push(Op {
                            kind: OpKind::Adopt,
                            path: p,
                            extra: String::new(),
                            size: lf.size,
                        });
                        continue;
                    }
                    let policy = if self.cfg.conflict_policy.is_empty() {
                        POLICY_KEEP_BOTH
                    } else {
                        self.cfg.conflict_policy.as_str()
                    };
                    match policy {
                        "local" => ops.push(Op {
                            kind: OpKind::Upload,
                            path: p,
                            extra: String::new(),
                            size: lf.size,
                        }),
                        "remote" => ops.push(Op {
                            kind: OpKind::Download,
                            path: p,
                            extra: String::new(),
                            size: re.size,
                        }),
                        "newest" => {
                            if self.newer_local(&lf, Some(&re)) {
                                ops.push(Op {
                                    kind: OpKind::Upload,
                                    path: p,
                                    extra: String::new(),
                                    size: lf.size,
                                });
                            } else {
                                ops.push(Op {
                                    kind: OpKind::Download,
                                    path: p,
                                    extra: String::new(),
                                    size: re.size,
                                });
                            }
                        }
                        _ => {
                            let device = if self.machine.is_empty() {
                                re.machine.clone()
                            } else {
                                self.machine.clone()
                            };
                            let conflict_path =
                                self.unique_conflict_path(&p, &conflict_name(&p, &device, self.now));
                            self.state.note_conflict(&p, &conflict_path);
                            ops.push(Op {
                                kind: OpKind::ConflictLocal,
                                path: p.clone(),
                                extra: conflict_path,
                                size: re.size,
                            });
                            ops.push(Op {
                                kind: OpKind::Upload,
                                path: p,
                                extra: String::new(),
                                size: lf.size,
                            });
                        }
                    }
                }
            }
        }
        let ops = self.refine_move_ops(ops);
        self.filter_ops_for_mode(ops)
    }

    fn filter_ops_for_mode(&self, ops: Vec<Op>) -> Vec<Op> {
        let mode = if self.cfg.mode.is_empty() {
            MODE_TWO_WAY
        } else {
            self.cfg.mode.as_str()
        };
        if mode == MODE_TWO_WAY {
            return ops;
        }
        ops.into_iter()
            .filter(|op| match mode {
                MODE_BACKUP => match op.kind {
                    OpKind::Download | OpKind::ConflictLocal | OpKind::Move => false,
                    OpKind::DeleteLocal | OpKind::TrashLocal => false,
                    OpKind::DeleteRemote | OpKind::TrashRemote => self.cfg.delete_remote,
                    _ => true,
                },
                MODE_PULL => !matches!(
                    op.kind,
                    OpKind::Upload | OpKind::ConflictRemote | OpKind::DeleteRemote | OpKind::TrashRemote
                ),
                _ => true,
            })
            .collect()
    }

    fn newer_local(&self, lf: &LocalFile, re: Option<&RemoteEntry>) -> bool {
        let Some(re) = re else { return true };
        let Some(remote) = re.mtime else { return true };
        lf.mtime.timestamp() >= remote.timestamp()
    }

    fn strictly_newer_local(&self, lf: &LocalFile, re: Option<&RemoteEntry>) -> bool {
        let Some(re) = re else { return true };
        if let Some(remote) = re.mtime {
            return lf.mtime.timestamp() > remote.timestamp();
        }
        if let Some(updated) = re.updated {
            return lf.mtime.timestamp() > updated.timestamp();
        }
        true
    }

    pub async fn apply(&mut self, ops: Vec<Op>) -> Result<SyncResult, SyncStoreError> {
        let mut res = SyncResult {
            ops: ops.clone(),
            ..SyncResult::default()
        };
        self.uploads_paused = false;
        self.pause_reason.clear();
        if self.balance_blocked {
            self.uploads_paused = true;
            self.pause_reason = LOW_BALANCE_PAUSE.into();
        }
        let upload_paths: Vec<String> = ops
            .iter()
            .filter(|op| op.kind == OpKind::Upload)
            .map(|op| op.path.clone())
            .collect();
        let pack_uploads = upload_paths.len() >= 2;
        let mut packed_done = false;
        let total = ops.len() as u32;
        let mut done = 0u32;
        self.report_progress(0, total);
        for op in &ops {
            if self.cancelled() {
                let _ = fs::remove_file(
                    self.cfg.local_path.join(format!(
                        ".tessera-download-{}-{}",
                        std::process::id(),
                        op.path.rsplit('/').next().unwrap_or("file")
                    )),
                );
                res.errors.push("Sync was stopped.".into());
                break;
            }
            if pack_uploads && op.kind == OpKind::Upload && packed_done {
                continue;
            }
            if self.uploads_paused && is_upload_op(op.kind) {
                res.skipped += 1;
                done = done.saturating_add(1);
                self.report_progress(done, total);
                continue;
            }
            if pack_uploads && op.kind == OpKind::Upload {
                if packed_done {
                    continue;
                }
                packed_done = true;
                let uploaded_before = res.uploaded;
                self.note_transfer_start_batch(&upload_paths);
                if let Err(err) = self.do_upload_batch(&upload_paths, &mut res).await {
                    if err.is_payment_required() {
                        self.uploads_paused = true;
                        self.pause_reason = LOW_BALANCE_PAUSE.into();
                        let finished = res.uploaded.saturating_sub(uploaded_before);
                        res.skipped += (upload_paths.len() as u32).saturating_sub(finished);
                        done = done.saturating_add(upload_paths.len() as u32);
                        self.report_progress(done.min(total), total);
                        continue;
                    }
                    res.errors.push(err.to_string());
                    res.failures.push("Some files couldn't be synced".into());
                }
                done = done.saturating_add(upload_paths.len() as u32);
                self.report_progress(done.min(total), total);
                continue;
            }
            self.note_transfer_start(op);
            if let Err(err) = self.apply_op(op, &mut res).await {
                if err.is_payment_required() {
                    self.uploads_paused = true;
                    self.pause_reason = LOW_BALANCE_PAUSE.into();
                    res.skipped += 1;
                    self.note_transfer_finish(op, false, &err.to_string());
                    done = done.saturating_add(1);
                    self.report_progress(done, total);
                    continue;
                }
                res.errors.push(format!("{}: {err}", op.path));
                res.failures.push(file_failure_line(&op.path));
                self.note_transfer_finish(op, false, &err.to_string());
            } else {
                self.note_transfer_finish(op, true, "");
            }
            done = done.saturating_add(1);
            self.report_progress(done, total);
        }
        res.uploads_paused = self.uploads_paused;
        res.pause_reason = self.pause_reason.clone();
        Ok(res)
    }

    fn note_transfer_start(&self, op: &Op) {
        if !matches!(op.kind, OpKind::Upload | OpKind::Download) {
            return;
        }
        let local = self
            .cfg
            .local_path
            .join(op.path.replace('/', std::path::MAIN_SEPARATOR_STR));
        self.report_transfer(SyncTransfer {
            path: op.path.clone(),
            remote_path: self.remote_path(&op.path),
            local_path: local,
            upload: op.kind == OpKind::Upload,
            size: op.size,
            done: false,
            ok: false,
            error: String::new(),
        });
    }

    fn note_transfer_start_batch(&self, paths: &[String]) {
        for path in paths {
            let size = self.local_file_for(path).map(|f| f.size).unwrap_or(0);
            self.note_transfer_start(&Op {
                kind: OpKind::Upload,
                path: path.clone(),
                extra: String::new(),
                size,
            });
        }
    }

    fn note_transfer_finish(&self, op: &Op, ok: bool, error: &str) {
        if !matches!(op.kind, OpKind::Upload | OpKind::Download) {
            return;
        }
        let local = self
            .cfg
            .local_path
            .join(op.path.replace('/', std::path::MAIN_SEPARATOR_STR));
        self.report_transfer(SyncTransfer {
            path: op.path.clone(),
            remote_path: self.remote_path(&op.path),
            local_path: local,
            upload: op.kind == OpKind::Upload,
            size: op.size,
            done: true,
            ok,
            error: error.to_string(),
        });
    }

    async fn apply_op(&mut self, op: &Op, res: &mut SyncResult) -> Result<(), SyncStoreError> {
        match op.kind {
            OpKind::Upload => self.do_upload(&op.path, res).await,
            OpKind::Download => self.do_download(&op.path, res).await,
            OpKind::DeleteLocal | OpKind::TrashLocal => self.do_delete_local(&op.path, res),
            OpKind::DeleteRemote | OpKind::TrashRemote => self.do_delete_remote(&op.path, res).await,
            OpKind::ConflictLocal => self.do_conflict_local(&op.path, &op.extra, res).await,
            OpKind::ConflictRemote => self.do_conflict_remote(&op.path, &op.extra, res).await,
            OpKind::Adopt => self.do_adopt(&op.path, &op.extra, res),
            OpKind::Move => self.do_move(&op.path, &op.extra, res),
        }
    }

    async fn do_upload(&mut self, p: &str, res: &mut SyncResult) -> Result<(), SyncStoreError> {
        let lf = self
            .local_file_for(p)
            .cloned()
            .ok_or_else(|| SyncStoreError::Message("local file disappeared".into()))?;
        let info = self
            .store
            .upload(UploadRequest {
                local_path: lf.abs_path.clone(),
                rel_path: self.remote_path(p),
                name: base_name(p).to_string(),
                hash: lf.hash.clone(),
                size: lf.size,
                mtime: Some(lf.mtime),
                root: self.cfg.id.clone(),
                job_id: super::sync_transfer_job_id(&self.cfg.id, p),
            })
            .await?;
        let ent = self.state.entry(p);
        ent.base_sha256 = lf.hash.clone();
        ent.object_id = info.object_id.clone();
        ent.remote_path = info.path.clone();
        ent.size = lf.size;
        ent.mtime = Some(lf.mtime);
        ent.deleted_local = false;
        ent.deleted_remote = false;
        self.state.apply_remote_event(p, &info);
        res.uploaded += 1;
        Ok(())
    }

    async fn do_upload_batch(
        &mut self,
        paths: &[String],
        res: &mut SyncResult,
    ) -> Result<(), SyncStoreError> {
        let mut reqs = Vec::new();
        let mut locals = Vec::new();
        for path in paths {
            let Some(lf) = self.local_file_for(path).cloned() else {
                res.errors.push(format!("{path}: local file disappeared"));
                res.failures.push(file_failure_line(path));
                self.note_transfer_finish(
                    &Op {
                        kind: OpKind::Upload,
                        path: path.clone(),
                        extra: String::new(),
                        size: 0,
                    },
                    false,
                    "local file disappeared",
                );
                continue;
            };
            reqs.push(UploadRequest {
                local_path: lf.abs_path.clone(),
                rel_path: self.remote_path(path),
                name: base_name(path).to_string(),
                hash: lf.hash.clone(),
                size: lf.size,
                mtime: Some(lf.mtime),
                root: self.cfg.id.clone(),
                job_id: super::sync_transfer_job_id(&self.cfg.id, path),
            });
            locals.push((path.clone(), lf));
        }
        if reqs.is_empty() {
            return Ok(());
        }
        let outcomes = self.store.upload_batch(&reqs).await;
        if outcomes.len() != reqs.len() {
            for (path, lf) in &locals {
                self.note_transfer_finish(
                    &Op {
                        kind: OpKind::Upload,
                        path: path.clone(),
                        extra: String::new(),
                        size: lf.size,
                    },
                    false,
                    "The upload could not finish. Try again.",
                );
            }
            return Err(SyncStoreError::Message(
                "The upload could not finish. Try again.".into(),
            ));
        }
        let mut first_error = None;
        for (index, ((path, lf), outcome)) in locals.iter().zip(outcomes).enumerate() {
            match outcome {
                Ok(info) => {
                    let ent = self.state.entry(path);
                    ent.base_sha256 = lf.hash.clone();
                    ent.object_id = info.object_id.clone();
                    ent.remote_path = info.path.clone();
                    ent.size = lf.size;
                    ent.mtime = Some(lf.mtime);
                    ent.deleted_local = false;
                    ent.deleted_remote = false;
                    self.state.apply_remote_event(path, &info);
                    res.uploaded += 1;
                    self.note_transfer_finish(
                        &Op {
                            kind: OpKind::Upload,
                            path: path.clone(),
                            extra: String::new(),
                            size: lf.size,
                        },
                        true,
                        "",
                    );
                }
                Err(err) => {
                    if err.is_payment_required() {
                        for (open_path, open_lf) in locals.iter().skip(index) {
                            self.note_transfer_finish(
                                &Op {
                                    kind: OpKind::Upload,
                                    path: open_path.clone(),
                                    extra: String::new(),
                                    size: open_lf.size,
                                },
                                false,
                                &err.to_string(),
                            );
                        }
                        return Err(err);
                    }
                    res.errors.push(format!("{path}: {err}"));
                    res.failures.push(file_failure_line(path));
                    self.note_transfer_finish(
                        &Op {
                            kind: OpKind::Upload,
                            path: path.clone(),
                            extra: String::new(),
                            size: lf.size,
                        },
                        false,
                        &err.to_string(),
                    );
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                }
            }
        }
        let _ = first_error;
        Ok(())
    }

    fn do_adopt(&mut self, p: &str, from: &str, res: &mut SyncResult) -> Result<(), SyncStoreError> {
        if self.local_file_for(p).is_none() && !from.is_empty() {
            let src = self.cfg.local_path.join(from.replace('/', std::path::MAIN_SEPARATOR_STR));
            let dst = self.cfg.local_path.join(p.replace('/', std::path::MAIN_SEPARATOR_STR));
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).map_err(|e| SyncStoreError::Message(e.to_string()))?;
            }
            fs::copy(&src, &dst).map_err(|e| SyncStoreError::Message(e.to_string()))?;
            if let Some(src_lf) = self.local.get(from).cloned() {
                self.local.insert(
                    p.to_string(),
                    LocalFile {
                        rel_path: p.to_string(),
                        abs_path: dst,
                        size: src_lf.size,
                        mtime: src_lf.mtime,
                        hash: src_lf.hash,
                    },
                );
            }
        }
        let lf = self
            .local_file_for(p)
            .cloned()
            .ok_or_else(|| SyncStoreError::Message("local file disappeared".into()))?;
        let re = self.state.remote.get(p).cloned();
        let remote_path = self.remote_path(p);
        let ent = self.state.entry(p);
        ent.base_sha256 = lf.hash;
        ent.size = lf.size;
        ent.mtime = Some(lf.mtime);
        if let Some(re) = re {
            ent.object_id = re.object_id;
        }
        ent.remote_path = remote_path;
        ent.deleted_local = false;
        ent.deleted_remote = false;
        res.adopted += 1;
        Ok(())
    }

    async fn do_download(&mut self, p: &str, res: &mut SyncResult) -> Result<(), SyncStoreError> {
        let re = self
            .state
            .remote
            .get(p)
            .cloned()
            .or_else(|| self.remote_for(p).cloned())
            .ok_or_else(|| SyncStoreError::Message(format!("no remote object for {p}")))?;
        if re.object_id.is_empty() {
            return Err(SyncStoreError::Message(format!("no remote object for {p}")));
        }
        let dest = self.cfg.local_path.join(p.replace('/', std::path::MAIN_SEPARATOR_STR));
        let tmp = dest.with_file_name(format!(
            ".tessera-download-{}-{}",
            std::process::id(),
            dest.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
        ));
        if let Some(parent) = tmp.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let info = PathInfo {
            object_id: re.object_id.clone(),
            path: self.remote_path(p),
            sha256: re.sha256.clone(),
            size: re.size,
            mtime: re.mtime,
            machine: re.machine.clone(),
            updated: re.updated,
        };
        let n = match self.store.download_cancellable(&info, &tmp, &self.cancel).await {
            Ok(n) => n,
            Err(err) => {
                let _ = fs::remove_file(&tmp);
                return Err(err);
            }
        };
        if self.cancelled() {
            let _ = fs::remove_file(&tmp);
            return Err(SyncStoreError::Message("cancelled".into()));
        }
        if dest.exists() {
            if let Some(lf) = self.local_file_for(p) {
                if !lf.hash.is_empty() && !re.sha256.is_empty() && lf.hash != re.sha256 {
                    if move_local_to_trash(&dest, &self.cfg.local_path).is_err() {
                        let copy = self.unique_conflict_path(p, &conflict_name(p, &self.machine, self.now));
                        let copy_abs = self
                            .cfg
                            .local_path
                            .join(copy.replace('/', std::path::MAIN_SEPARATOR_STR));
                        if let Some(parent) = copy_abs.parent() {
                            fs::create_dir_all(parent)
                                .map_err(|e| SyncStoreError::Message(e.to_string()))?;
                        }
                        fs::rename(&dest, &copy_abs)
                            .map_err(|e| SyncStoreError::Message(e.to_string()))?;
                        self.state.note_conflict(p, &copy);
                    }
                    if dest.exists() {
                        return Err(SyncStoreError::Message(
                            "could not keep the local copy before updating this file".into(),
                        ));
                    }
                }
            } else {
                // The scan skipped this file. Keep the local bytes beside the download.
                let copy = self.unique_conflict_path(p, &conflict_name(p, &self.machine, self.now));
                let copy_abs = self
                    .cfg
                    .local_path
                    .join(copy.replace('/', std::path::MAIN_SEPARATOR_STR));
                if let Some(parent) = copy_abs.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| SyncStoreError::Message(e.to_string()))?;
                }
                fs::rename(&dest, &copy_abs)
                    .map_err(|e| SyncStoreError::Message(e.to_string()))?;
                self.state.note_conflict(p, &copy);
            }
        }
        if let Err(e) = fs::rename(&tmp, &dest) {
            let _ = fs::remove_file(&tmp);
            return Err(SyncStoreError::Message(e.to_string()));
        }
        if let Some(mtime) = info.mtime {
            set_file_mtime(&dest, mtime);
        }
        let remote_path = self.remote_path(p);
        let ent = self.state.entry(p);
        ent.base_sha256 = info.sha256;
        ent.object_id = re.object_id;
        ent.remote_path = remote_path;
        ent.size = info.size;
        ent.mtime = info.mtime;
        ent.deleted_local = false;
        ent.deleted_remote = false;
        self.record_conflict_if_copy(p);
        res.downloaded += 1;
        let _ = n;
        Ok(())
    }

    fn do_delete_local(&mut self, p: &str, res: &mut SyncResult) -> Result<(), SyncStoreError> {
        self.state.resolve_conflict_copy(p);
        let abs = self.cfg.local_path.join(p.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(lf) = self.local_file_for(p).cloned() {
            if self.edited_since_sync(p, &lf) {
                let conflict = self.unique_conflict_path(p, &conflict_name(p, &self.machine, self.now));
                let dest = self
                    .cfg
                    .local_path
                    .join(conflict.replace('/', std::path::MAIN_SEPARATOR_STR));
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(|e| SyncStoreError::Message(e.to_string()))?;
                }
                fs::rename(&abs, &dest).map_err(|e| SyncStoreError::Message(e.to_string()))?;
            } else {
                move_local_to_trash(&abs, &self.cfg.local_path)
                    .map_err(|e| SyncStoreError::Message(e.to_string()))?;
            }
        } else if abs.exists() {
            move_local_to_trash(&abs, &self.cfg.local_path)
                .map_err(|e| SyncStoreError::Message(e.to_string()))?;
        }
        prune_empty_dirs(&self.cfg.local_path, abs.parent().unwrap_or(&self.cfg.local_path));
        let ent = self.state.entry(p);
        ent.base_sha256.clear();
        ent.object_id.clear();
        ent.remote_path.clear();
        ent.deleted_local = true;
        ent.deleted_remote = true;
        self.state.remote.insert(
            p.to_string(),
            RemoteEntry {
                deleted: true,
                updated: Some(self.now),
                ..RemoteEntry::default()
            },
        );
        res.deleted += 1;
        Ok(())
    }

    async fn do_delete_remote(&mut self, p: &str, res: &mut SyncResult) -> Result<(), SyncStoreError> {
        self.state.resolve_conflict_copy(p);
        self.trash_remote_object(p).await?;
        let ent = self.state.entry(p);
        ent.base_sha256.clear();
        ent.object_id.clear();
        ent.remote_path.clear();
        ent.deleted_local = true;
        ent.deleted_remote = true;
        ent.tombstoned_at = Some(self.now);
        self.state.remote.insert(
            p.to_string(),
            RemoteEntry {
                deleted: true,
                updated: Some(self.now),
                ..RemoteEntry::default()
            },
        );
        res.deleted += 1;
        Ok(())
    }

    async fn trash_remote_object(&mut self, rel: &str) -> Result<(), SyncStoreError> {
        let re = self.state.remote.get(rel).cloned();
        let st = self.state.entries.get(rel).cloned();
        let mut info = PathInfo {
            object_id: String::new(),
            path: self.remote_path(rel),
            sha256: String::new(),
            size: 0,
            mtime: None,
            machine: String::new(),
            updated: None,
        };
        if let Some(re) = re.as_ref().filter(|r| !r.object_id.is_empty()) {
            info.object_id = re.object_id.clone();
            info.sha256 = re.sha256.clone();
            info.size = re.size;
            info.mtime = re.mtime;
        } else if let Some(st) = st.as_ref().filter(|s| !s.object_id.is_empty()) {
            info.object_id = st.object_id.clone();
            info.sha256 = st.base_sha256.clone();
            info.size = st.size;
            info.mtime = st.mtime;
        } else {
            return Ok(());
        }
        if info.sha256.is_empty() {
            info.sha256 = "unknown".into();
        }
        let trash_path = format!(
            "{}/{}/{}",
            TRASH_PREFIX,
            short_hash(&info.sha256),
            info.path
        );
        self.store.reattach(&info, &trash_path).await?;
        Ok(())
    }

    async fn do_conflict_local(
        &mut self,
        p: &str,
        conflict_path: &str,
        res: &mut SyncResult,
    ) -> Result<(), SyncStoreError> {
        let re = self
            .state
            .remote
            .get(p)
            .cloned()
            .ok_or_else(|| SyncStoreError::Message(format!("no remote object for {p}")))?;
        let dest = self
            .cfg
            .local_path
            .join(conflict_path.replace('/', std::path::MAIN_SEPARATOR_STR));
        let info = PathInfo {
            object_id: re.object_id.clone(),
            path: self.remote_path(conflict_path),
            sha256: re.sha256.clone(),
            size: re.size,
            mtime: re.mtime,
            machine: re.machine.clone(),
            updated: re.updated,
        };
        self.store.download(&info, &dest).await?;
        let hashed = hash_for_upload(&dest).map_err(|e| SyncStoreError::Message(e.to_string()))?;
        let meta = fs::metadata(&dest).map_err(|e| SyncStoreError::Message(e.to_string()))?;
        let mtime = system_to_utc(meta.modified().unwrap_or(SystemTime::UNIX_EPOCH));
        let uploaded = self
            .store
            .upload(UploadRequest {
                local_path: dest,
                rel_path: self.remote_path(conflict_path),
                name: base_name(conflict_path).to_string(),
                hash: hashed.sha256.clone(),
                size: hashed.size,
                mtime: Some(mtime),
                root: self.cfg.id.clone(),
                job_id: super::sync_transfer_job_id(&self.cfg.id, conflict_path),
            })
            .await?;
        let ent = self.state.entry(conflict_path);
        ent.base_sha256 = hashed.sha256;
        ent.object_id = uploaded.object_id.clone();
        ent.size = hashed.size;
        ent.mtime = Some(mtime);
        self.state.apply_remote_event(conflict_path, &uploaded);
        self.state.note_conflict(p, conflict_path);
        res.conflicts += 1;
        res.downloaded += 1;
        Ok(())
    }

    async fn do_conflict_remote(
        &mut self,
        p: &str,
        conflict_path: &str,
        res: &mut SyncResult,
    ) -> Result<(), SyncStoreError> {
        let lf = self
            .local
            .get(p)
            .cloned()
            .ok_or_else(|| SyncStoreError::Message("local file disappeared".into()))?;
        let uploaded = self
            .store
            .upload(UploadRequest {
                local_path: lf.abs_path.clone(),
                rel_path: self.remote_path(conflict_path),
                name: base_name(conflict_path).to_string(),
                hash: lf.hash.clone(),
                size: lf.size,
                mtime: Some(lf.mtime),
                root: self.cfg.id.clone(),
                job_id: super::sync_transfer_job_id(&self.cfg.id, conflict_path),
            })
            .await?;
        let local_copy = self
            .cfg
            .local_path
            .join(conflict_path.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(parent) = local_copy.parent() {
            fs::create_dir_all(parent).ok();
        }
        fs::copy(&lf.abs_path, &local_copy).map_err(|e| SyncStoreError::Message(e.to_string()))?;
        let ent = self.state.entry(conflict_path);
        ent.base_sha256 = lf.hash;
        ent.object_id = uploaded.object_id.clone();
        ent.size = lf.size;
        ent.mtime = Some(lf.mtime);
        self.state.apply_remote_event(conflict_path, &uploaded);
        self.state.note_conflict(p, conflict_path);
        res.conflicts += 1;
        res.uploaded += 1;
        Ok(())
    }

    fn do_move(&mut self, src: &str, dst: &str, res: &mut SyncResult) -> Result<(), SyncStoreError> {
        if dst.is_empty() {
            return Err(SyncStoreError::Message(format!("move {src}: missing destination")));
        }
        let src_abs = self.cfg.local_path.join(src.replace('/', std::path::MAIN_SEPARATOR_STR));
        let dst_abs = self.cfg.local_path.join(dst.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(parent) = dst_abs.parent() {
            fs::create_dir_all(parent).map_err(|e| SyncStoreError::Message(e.to_string()))?;
        }
        fs::rename(&src_abs, &dst_abs).map_err(|e| SyncStoreError::Message(e.to_string()))?;
        prune_empty_dirs(&self.cfg.local_path, src_abs.parent().unwrap_or(&self.cfg.local_path));
        let lf = self.local.get(src).cloned().unwrap_or(LocalFile {
            rel_path: src.into(),
            abs_path: src_abs,
            size: 0,
            mtime: self.now,
            hash: String::new(),
        });
        let re = self.state.remote.get(dst).cloned();
        let edited = self.edited_since_sync(src, &lf);
        let src_state = self.state.entries.get(src).cloned();
        let remote_path = self.remote_path(dst);
        {
            let ent = self.state.entry(dst);
            ent.base_sha256 = if lf.hash.is_empty() {
                re.as_ref().map(|r| r.sha256.clone()).unwrap_or_default()
            } else {
                lf.hash.clone()
            };
            ent.size = lf.size;
            ent.mtime = Some(lf.mtime);
            if edited {
                if let Some(sst) = src_state.as_ref() {
                    ent.base_sha256 = sst.base_sha256.clone();
                    ent.size = sst.size;
                    ent.mtime = sst.mtime;
                }
                ent.object_id.clear();
                if let (Some(re), Some(sst)) = (re.as_ref(), src_state.as_ref()) {
                    if re.sha256 == sst.base_sha256 {
                        ent.object_id = re.object_id.clone();
                    }
                }
            } else if let Some(re) = re.as_ref() {
                ent.object_id = re.object_id.clone();
                if let Some(mtime) = re.mtime {
                    ent.mtime = Some(mtime);
                    set_file_mtime(&dst_abs, mtime);
                }
            }
            ent.remote_path = remote_path;
            ent.deleted_local = false;
            ent.deleted_remote = false;
        }
        self.state.resolve_conflict_copy(src);
        let hash = lf.hash.clone();
        let size = lf.size;
        {
            let st = self.state.entry(src);
            st.base_sha256.clear();
            st.object_id.clear();
            st.remote_path.clear();
            st.deleted_local = true;
            st.deleted_remote = true;
        }
        self.state.remote.insert(
            src.to_string(),
            RemoteEntry {
                deleted: true,
                updated: Some(self.now),
                sha256: hash.clone(),
                size,
                ..RemoteEntry::default()
            },
        );
        self.local.remove(src);
        self.local.insert(
            dst.to_string(),
            LocalFile {
                rel_path: dst.to_string(),
                abs_path: dst_abs,
                size: lf.size,
                mtime: lf.mtime,
                hash,
            },
        );
        self.local_by_key.remove(&path_key(src));
        self.local_by_key.insert(path_key(dst), dst.to_string());
        res.moved += 1;
        Ok(())
    }

    fn remote_path(&self, rel: &str) -> String {
        let prefix = self.cfg.remote_prefix.trim_matches('/');
        if prefix.is_empty() {
            rel.to_string()
        } else {
            format!("{prefix}/{rel}")
        }
    }

    pub fn local_path_for_remote(&self, remote: &str) -> (String, bool) {
        let prefix = remote_slash(self.cfg.remote_prefix.trim_matches('/'));
        let remote = remote_slash(remote.trim_matches('/'));
        if path_key(&remote) == path_key(&prefix) {
            return (String::new(), false);
        }
        let prefix_parts: Vec<&str> = prefix.split('/').filter(|part| !part.is_empty()).collect();
        let remote_parts: Vec<&str> = remote.split('/').filter(|part| !part.is_empty()).collect();
        if remote_parts.len() <= prefix_parts.len() {
            return (String::new(), false);
        }
        for (want, got) in prefix_parts.iter().zip(remote_parts.iter()) {
            if path_key(want) != path_key(got) {
                return (String::new(), false);
            }
        }
        let rel = remote_parts[prefix_parts.len()..].join("/");
        if rel.is_empty() || is_reserved_sync_path(&rel) {
            return (String::new(), false);
        }
        (nfc_path(&rel), true)
    }

    fn apply_live_snapshot(&mut self, live: &HashMap<String, PathInfo>) {
        for (path, info) in newest_live_paths(live.clone()) {
            let remote = remote_slash(&path);
            if let Some((rel, true)) =
                Some(self.local_path_for_remote(&remote)).filter(|(_, ours)| *ours)
            {
                let mut info = info.clone();
                info.path = rel.clone();
                self.state.apply_remote_event(&rel, &info);
            }
        }
    }

    fn set_cursor_from_token(&mut self, token: &str) {
        self.state.cursor.key = token.to_string();
        if let Some((stamp, _)) = token.split_once(' ') {
            self.state.cursor.after = DateTime::parse_from_rfc3339(stamp)
                .ok()
                .map(|t| t.with_timezone(&Utc));
        }
    }

    fn path_for_object_id(&self, id: &str) -> String {
        self.state
            .remote
            .iter()
            .find(|(_, re)| re.object_id == id)
            .map(|(p, _)| p.clone())
            .unwrap_or_default()
    }

    fn unique_conflict_path(&self, _original: &str, candidate: &str) -> String {
        let taken = |p: &str| {
            self.state.remote.contains_key(p)
                || self.local_file_for(p).is_some()
                || self
                    .cfg
                    .local_path
                    .join(p.replace('/', std::path::MAIN_SEPARATOR_STR))
                    .exists()
        };
        if !taken(candidate) {
            return candidate.to_string();
        }
        let (base, ext) = super::paths::split_ext(candidate);
        for n in 2..10_000 {
            let next = format!("{base} {n}{ext}");
            if !taken(&next) {
                return next;
            }
        }
        format!("{base} {}{ext}", self.now.timestamp())
    }

    fn record_conflict_if_copy(&mut self, p: &str) {
        if let Some(original) = is_conflict_copy(p) {
            if self.state.remote.contains_key(&original) {
                self.state.note_conflict(&original, p);
            }
        }
    }

    fn tombstone_remote_path(&mut self, p: &str, updated: Option<DateTime<Utc>>) {
        if p.is_empty() {
            return;
        }
        let old = self.state.remote.get(p).cloned();
        self.state.remote.insert(
            p.to_string(),
            RemoteEntry {
                deleted: true,
                updated,
                sha256: old.as_ref().map(|r| r.sha256.clone()).unwrap_or_default(),
                size: old.as_ref().map(|r| r.size).unwrap_or(0),
                ..RemoteEntry::default()
            },
        );
    }

    fn remote_dest_for_local(
        &self,
        p: &str,
        lf: &LocalFile,
        st: Option<&EntryState>,
    ) -> Option<String> {
        if let Some(dest) = self.moved_object_dest(p, st) {
            return Some(dest);
        }
        let hash = if !lf.hash.is_empty() {
            lf.hash.clone()
        } else {
            st.map(|s| s.base_sha256.clone()).unwrap_or_default()
        };
        if hash.is_empty() {
            return None;
        }
        let mut dests: Vec<String> = self
            .state
            .remote
            .iter()
            .filter(|(rp, re)| !re.deleted && re.sha256 == hash && rp.as_str() != p)
            .map(|(rp, _)| rp.clone())
            .collect();
        if dests.is_empty() {
            return None;
        }
        dests.sort();
        let base = base_name(p);
        dests
            .iter()
            .find(|d| base_name(d) == base)
            .cloned()
            .or_else(|| dests.first().cloned())
    }

    fn moved_object_dest(&self, p: &str, st: Option<&EntryState>) -> Option<String> {
        let st = st?;
        if st.object_id.is_empty() {
            return None;
        }
        let dest = self.path_for_object_id(&st.object_id);
        if dest.is_empty() || dest == p {
            return None;
        }
        if self
            .state
            .remote
            .get(&dest)
            .map(|re| !re.deleted)
            .unwrap_or(false)
        {
            Some(dest)
        } else {
            None
        }
    }

    fn edited_since_sync(&self, p: &str, lf: &LocalFile) -> bool {
        self.state
            .entries
            .get(p)
            .map(|st| !st.base_sha256.is_empty() && !lf.hash.is_empty() && lf.hash != st.base_sha256)
            .unwrap_or(false)
    }

    fn refine_move_ops(&self, ops: Vec<Op>) -> Vec<Op> {
        self.adopt_local_copies(self.coalesce_moves(ops))
    }

    fn coalesce_moves(&self, ops: Vec<Op>) -> Vec<Op> {
        let mut downloads: HashMap<String, usize> = HashMap::new();
        let mut hash_to_dest: HashMap<String, Vec<String>> = HashMap::new();
        for (i, op) in ops.iter().enumerate() {
            if op.kind != OpKind::Download {
                continue;
            }
            downloads.insert(op.path.clone(), i);
            if let Some(re) = self.state.remote.get(&op.path) {
                if !re.sha256.is_empty() {
                    hash_to_dest
                        .entry(re.sha256.clone())
                        .or_default()
                        .push(op.path.clone());
                }
            }
        }
        let mut used = HashSet::new();
        let mut moves = Vec::new();
        for (i, op) in ops.iter().enumerate() {
            if op.kind != OpKind::DeleteLocal {
                continue;
            }
            let Some(lf) = self.local.get(&op.path) else {
                continue;
            };
            let mut dest = op.extra.clone();
            if dest.is_empty() && !lf.hash.is_empty() {
                if let Some(cands) = hash_to_dest.get(&lf.hash) {
                    for d in cands {
                        if let Some(di) = downloads.get(d) {
                            if !used.contains(di) {
                                dest = d.clone();
                                break;
                            }
                        }
                    }
                }
            }
            if dest.is_empty() {
                continue;
            }
            let Some(&di) = downloads.get(&dest) else {
                continue;
            };
            if used.contains(&di) {
                continue;
            }
            used.insert(i);
            used.insert(di);
            moves.push(Op {
                kind: OpKind::Move,
                path: op.path.clone(),
                extra: dest.clone(),
                size: lf.size,
            });
            if self.edited_since_sync(&op.path, lf) {
                if let (Some(re), Some(st)) = (
                    self.state.remote.get(&dest),
                    self.state.entries.get(&op.path),
                ) {
                    if re.sha256 == st.base_sha256 {
                        moves.push(Op {
                            kind: OpKind::Upload,
                            path: dest,
                            extra: String::new(),
                            size: lf.size,
                        });
                    }
                }
            }
        }
        if moves.is_empty() {
            return ops;
        }
        let mut out: Vec<Op> = ops
            .into_iter()
            .enumerate()
            .filter(|(i, _)| !used.contains(i))
            .map(|(_, op)| op)
            .collect();
        out.extend(moves);
        out
    }

    fn adopt_local_copies(&self, mut ops: Vec<Op>) -> Vec<Op> {
        for op in &mut ops {
            if op.kind != OpKind::Download {
                continue;
            }
            let Some(re) = self.state.remote.get(&op.path) else {
                continue;
            };
            if re.sha256.is_empty() {
                continue;
            }
            let mut src = None;
            for (lp, lf) in &self.local {
                if lp == &op.path || lf.hash.is_empty() || lf.hash != re.sha256 {
                    continue;
                }
                src = Some(lp.clone());
                if self
                    .state
                    .remote
                    .get(lp)
                    .map(|sre| !sre.deleted)
                    .unwrap_or(false)
                {
                    break;
                }
            }
            if let Some(src) = src {
                op.kind = OpKind::Adopt;
                op.extra = src;
            }
        }
        ops
    }
}

fn scan_error(err: std::io::Error) -> SyncStoreError {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        SyncStoreError::Message("Tessera doesn't have permission to read this folder.".into())
    } else if err.kind() == std::io::ErrorKind::NotFound {
        SyncStoreError::Message("That folder is no longer on this computer.".into())
    } else {
        SyncStoreError::Message("Couldn't read this folder. Try again.".into())
    }
}

pub fn file_failure_line(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if name.is_empty() {
        "A file couldn't be synced".into()
    } else {
        format!("{name} couldn't be synced")
    }
}

fn is_upload_op(kind: OpKind) -> bool {
    matches!(
        kind,
        OpKind::Upload | OpKind::ConflictRemote | OpKind::ConflictLocal
    )
}

fn newest_live_paths(live: HashMap<String, PathInfo>) -> HashMap<String, PathInfo> {
    let mut out: HashMap<String, PathInfo> = HashMap::new();
    for (path, info) in live {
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

fn composite_cursor(updated: DateTime<Utc>, object_id: &str) -> String {
    if object_id.contains(' ') {
        return object_id.to_string();
    }
    format!(
        "{} {}",
        updated.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        object_id
    )
}

fn object_id_from_key(key: &str) -> &str {
    key.rsplit_once(' ')
        .map(|(_, id)| id)
        .unwrap_or(key)
}

fn set_file_mtime(path: &Path, mtime: DateTime<Utc>) {
    let sys = SystemTime::from(mtime);
    let _ = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(sys));
}

fn same_mtime(a: Option<DateTime<Utc>>, b: Option<DateTime<Utc>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.timestamp() == b.timestamp(),
        (None, None) => true,
        _ => false,
    }
}

fn system_to_utc(t: SystemTime) -> DateTime<Utc> {
    DateTime::<Utc>::from(t)
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn prune_empty_dirs(root: &Path, dir: &Path) {
    let mut dir = dir.to_path_buf();
    loop {
        if dir == root || !dir.starts_with(root) {
            return;
        }
        let empty = fs::read_dir(&dir)
            .map(|mut d| d.next().is_none())
            .unwrap_or(false);
        if !empty {
            return;
        }
        if fs::remove_dir(&dir).is_err() {
            return;
        }
        match dir.parent() {
            Some(parent) => dir = parent.to_path_buf(),
            None => return,
        }
    }
}

#[cfg(test)]
pub fn describe_ops(ops: &[Op]) -> String {
    if ops.is_empty() {
        return "(none)".into();
    }
    ops.iter()
        .map(|op| format!("{} {}", op.kind.as_str(), op.path))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod engine_tests {
    use super::*;
    use crate::sync::state::SyncState;
    use crate::sync::store::MemSyncStore;

    fn cfg_at(dir: &Path) -> SyncConfig {
        SyncConfig {
            id: "root".into(),
            local_path: dir.to_path_buf(),
            remote_prefix: "Docs".into(),
            conflict_policy: POLICY_KEEP_BOTH.into(),
            mode: MODE_TWO_WAY.into(),
            delete_remote: false,
        }
    }

    #[test]
    fn skipped_mid_write_is_not_marked_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, b"hello").unwrap();
        let store = MemSyncStore::new();
        let mut engine = SyncEngine::new(cfg_at(dir.path()), SyncState::new("root"), &store, "testhost".into());
        engine.state.entry("notes.txt").base_sha256 = "abc".into();
        engine.state.remote.insert(
            "notes.txt".into(),
            crate::sync::state::RemoteEntry {
                object_id: "1".into(),
                sha256: "abc".into(),
                size: 5,
                ..Default::default()
            },
        );
        engine.skipped_local.insert("notes.txt".into());
        assert_eq!(engine.mark_missing_local(), 0);
        assert!(!engine.state.entries.get("notes.txt").unwrap().deleted_local);
        std::fs::write(&file, b"hello-changed").unwrap();
        engine.local.clear();
        assert_eq!(engine.mark_missing_local(), 0);
    }

    #[test]
    fn composite_cursor_round_trip() {
        let stamp = Utc::now();
        let token = composite_cursor(stamp, "abcd");
        assert!(token.contains(' '));
        assert_eq!(object_id_from_key(&token), "abcd");
        let parsed = chrono::DateTime::parse_from_rfc3339(token.split(' ').next().unwrap());
        assert!(parsed.is_ok());
    }

    #[tokio::test]
    async fn remote_deletion_propagates_on_full_scan() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemSyncStore::new();
        let kept = store.put("Docs/keep.txt", "keep", "testhost", Utc::now());
        let mut engine = SyncEngine::new(cfg_at(dir.path()), SyncState::new("root"), &store, "testhost".into());
        engine.state.cursor.after = Some(Utc::now());
        engine.state.cursor.key = composite_cursor(Utc::now(), "cursor");
        engine.state.remote.insert(
            "gone.txt".into(),
            crate::sync::state::RemoteEntry {
                object_id: "gone".into(),
                sha256: "zz".into(),
                size: 1,
                ..Default::default()
            },
        );
        engine.state.remote.insert(
            "keep.txt".into(),
            crate::sync::state::RemoteEntry {
                object_id: kept.object_id.clone(),
                sha256: kept.sha256.clone(),
                size: kept.size,
                ..Default::default()
            },
        );
        store.push_replace(&[kept]);
        engine.refresh_remote().await.unwrap();
        assert!(engine.state.remote.get("gone.txt").map(|r| r.deleted).unwrap_or(false));
        assert!(!engine.state.remote.get("keep.txt").map(|r| r.deleted).unwrap_or(true));
    }

    #[tokio::test]
    async fn a_vanished_file_does_not_abort_the_rest_of_a_packed_batch() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keep.txt"), b"keep").unwrap();
        std::fs::write(dir.path().join("gone.txt"), b"gone").unwrap();
        let store = MemSyncStore::new();
        let mut engine = SyncEngine::new(cfg_at(dir.path()), SyncState::new("root"), &store, "testhost".into());
        engine.scan_local().unwrap();
        std::fs::remove_file(dir.path().join("gone.txt")).unwrap();
        let result = engine
            .apply(vec![
                Op {
                    kind: OpKind::Upload,
                    path: "keep.txt".into(),
                    extra: String::new(),
                    size: 4,
                },
                Op {
                    kind: OpKind::Upload,
                    path: "gone.txt".into(),
                    extra: String::new(),
                    size: 4,
                },
            ])
            .await
            .unwrap();
        assert_eq!(result.uploaded, 1);
        assert!(result.errors.iter().any(|err| err.contains("gone.txt")));
        assert!(store.live_paths().await.unwrap().contains_key("Docs/keep.txt"));
    }

    #[tokio::test]
    async fn payment_required_does_not_count_already_uploaded_files_as_skipped() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"aaaa").unwrap();
        std::fs::write(dir.path().join("b.txt"), b"bbbb").unwrap();
        let store = MemSyncStore::new();
        store.set_blocked(true);
        let mut engine = SyncEngine::new(cfg_at(dir.path()), SyncState::new("root"), &store, "testhost".into());
        engine.scan_local().unwrap();
        let result = engine
            .apply(vec![
                Op {
                    kind: OpKind::Upload,
                    path: "a.txt".into(),
                    extra: String::new(),
                    size: 4,
                },
                Op {
                    kind: OpKind::Upload,
                    path: "b.txt".into(),
                    extra: String::new(),
                    size: 4,
                },
            ])
            .await
            .unwrap();
        assert_eq!(result.uploaded, 0);
        assert_eq!(result.skipped, 2);
        assert!(result.uploads_paused);
    }

    #[tokio::test]
    async fn spaced_remote_folder_and_file_names_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("board notes.txt"), b"hello").unwrap();
        let store = MemSyncStore::new();
        store.put(
            "Incorporation Docs/board notes.txt",
            "hello",
            "testhost",
            Utc::now(),
        );
        let mut cfg = cfg_at(dir.path());
        cfg.remote_prefix = "Incorporation Docs".into();
        let mut engine = SyncEngine::new(cfg, SyncState::new("root"), &store, "testhost".into());
        engine.refresh_remote().await.unwrap();
        assert!(engine.state.remote.contains_key("board notes.txt"));
        let result = engine.sync_once().await.unwrap();
        assert!(result.errors.is_empty());
        assert!(engine.state.entries.contains_key("board notes.txt"));
    }

    #[test]
    fn unreadable_root_folder_returns_permission_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemSyncStore::new();
        let mut engine = SyncEngine::new(cfg_at(dir.path()), SyncState::new("root"), &store, "testhost".into());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o000)).unwrap();
            let err = engine.scan_local().unwrap_err();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn skipped_local_files_are_not_planned_as_downloads() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"local-edit").unwrap();
        let store = MemSyncStore::new();
        store.put("Docs/notes.txt", "remote", "testhost", Utc::now());
        let mut engine = SyncEngine::new(cfg_at(dir.path()), SyncState::new("root"), &store, "testhost".into());
        engine.state.remote.insert(
            "notes.txt".into(),
            crate::sync::state::RemoteEntry {
                object_id: "1".into(),
                sha256: "remote".into(),
                size: 6,
                ..Default::default()
            },
        );
        engine.skipped_local.insert("notes.txt".into());
        let ops = engine.plan();
        assert!(ops.iter().all(|op| op.path != "notes.txt"));
    }

    #[tokio::test]
    async fn download_does_not_delete_an_unscanned_local_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"keep-me").unwrap();
        let store = MemSyncStore::new();
        store.put("Docs/notes.txt", "remote-bytes", "testhost", Utc::now());
        let mut engine = SyncEngine::new(cfg_at(dir.path()), SyncState::new("root"), &store, "testhost".into());
        engine.refresh_remote().await.unwrap();
        engine.skipped_local.insert("notes.txt".into());
        engine
            .apply(vec![Op {
                kind: OpKind::Download,
                path: "notes.txt".into(),
                extra: String::new(),
                size: 12,
            }])
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("notes.txt")).unwrap(),
            "remote-bytes"
        );
        let copies: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.contains("conflict")
                    && std::fs::read_to_string(entry.path()).ok().as_deref() == Some("keep-me")
            })
            .collect();
        assert_eq!(copies.len(), 1, "local edits must stay beside the download");
        assert!(engine.state.conflicts.values().any(|copy| copy.contains("conflict")));
    }

    #[tokio::test]
    async fn zero_cursor_seeds_from_saved_catalog_without_full_list() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemSyncStore::new();
        store.put("Docs/keep.txt", "keep", "testhost", Utc::now());
        store.set_catalog_cursor(Some("2026-01-01T00:00:00.000000000Z abc".into()));
        let mut engine = SyncEngine::new(cfg_at(dir.path()), SyncState::new("root"), &store, "testhost".into());
        engine.refresh_remote().await.unwrap();
        assert_eq!(store.list_calls(), 0);
        assert!(engine.state.remote.contains_key("keep.txt"));
        assert!(!engine.state.cursor.is_zero());
    }

    #[test]
    fn folder_prefix_matches_without_changing_remote_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemSyncStore::new();
        let mut cfg = cfg_at(dir.path());
        cfg.remote_prefix = "Docs".into();
        let engine = SyncEngine::new(cfg, SyncState::new("root"), &store, "testhost".into());
        let (rel, ours) = engine.local_path_for_remote("docs/Notes.txt");
        if cfg!(windows) || cfg!(target_os = "macos") {
            assert!(ours);
            assert_eq!(rel, "Notes.txt");
        } else {
            assert!(!ours);
        }
    }

    #[tokio::test]
    async fn progress_callback_sees_each_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"aaaa").unwrap();
        std::fs::write(dir.path().join("b.txt"), b"bbbb").unwrap();
        let store = MemSyncStore::new();
        let ticks = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&ticks);
        let mut engine = SyncEngine::new(cfg_at(dir.path()), SyncState::new("root"), &store, "testhost".into());
        engine.progress = Some(std::sync::Arc::new(move |done, total| {
            seen.lock().unwrap().push((done, total));
        }));
        let result = engine.sync_once().await.unwrap();
        assert_eq!(result.uploaded, 2);
        let ticks = ticks.lock().unwrap().clone();
        assert!(ticks.iter().any(|(_, total)| *total >= 2));
        assert!(ticks.iter().any(|(done, total)| *done == *total && *total >= 2));
    }

    fn unfinished_transfer_paths(events: &[SyncTransfer]) -> Vec<String> {
        let mut started = std::collections::HashSet::new();
        let mut finished = std::collections::HashSet::new();
        for event in events {
            if event.done {
                finished.insert(event.path.clone());
            } else {
                started.insert(event.path.clone());
            }
        }
        started.difference(&finished).cloned().collect()
    }

    #[tokio::test]
    async fn packed_upload_failures_finalize_every_started_transfer() {
        async fn run_case(
            setup: impl FnOnce(&MemSyncStore, &std::path::Path),
        ) -> Vec<SyncTransfer> {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("a.txt"), b"aaaa").unwrap();
            std::fs::write(dir.path().join("b.txt"), b"bbbb").unwrap();
            let store = MemSyncStore::new();
            setup(&store, dir.path());
            let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen = std::sync::Arc::clone(&events);
            let mut engine =
                SyncEngine::new(cfg_at(dir.path()), SyncState::new("root"), &store, "testhost".into());
            engine.transfer = Some(std::sync::Arc::new(move |event| {
                seen.lock().unwrap().push(event);
            }));
            engine.scan_local().unwrap();
            let _ = engine
                .apply(vec![
                    Op {
                        kind: OpKind::Upload,
                        path: "a.txt".into(),
                        extra: String::new(),
                        size: 4,
                    },
                    Op {
                        kind: OpKind::Upload,
                        path: "b.txt".into(),
                        extra: String::new(),
                        size: 4,
                    },
                ])
                .await;
            let captured = events.lock().unwrap().clone();
            captured
        }

        let vanished = run_case(|_store, dir| {
            std::fs::remove_file(dir.join("b.txt")).unwrap();
        })
        .await;
        assert!(
            unfinished_transfer_paths(&vanished).is_empty(),
            "missing local file left transfers running: {vanished:?}"
        );

        let paused = run_case(|store, _dir| {
            store.set_blocked(true);
        })
        .await;
        assert!(
            unfinished_transfer_paths(&paused).is_empty(),
            "low-balance pause left transfers running: {paused:?}"
        );

        let short = run_case(|store, _dir| {
            store.set_short_batch(true);
        })
        .await;
        assert!(
            unfinished_transfer_paths(&short).is_empty(),
            "whole-batch error left transfers running: {short:?}"
        );
    }
}
