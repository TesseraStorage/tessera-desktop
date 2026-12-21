//! Per-root sync ledger. Production persists this in `library.db`.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EntryState {
    pub base_sha256: String,
    pub object_id: String,
    pub remote_path: String,
    pub size: i64,
    pub mtime: Option<DateTime<Utc>>,
    pub deleted_local: bool,
    pub deleted_remote: bool,
    pub untracked: bool,
    pub tombstoned_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RemoteEntry {
    pub object_id: String,
    pub sha256: String,
    pub size: i64,
    pub mtime: Option<DateTime<Utc>>,
    pub machine: String,
    pub updated: Option<DateTime<Utc>>,
    pub deleted: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Cursor {
    pub after: Option<DateTime<Utc>>,
    pub key: String,
}

impl Cursor {
    pub fn is_zero(&self) -> bool {
        self.after.is_none() && self.key.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct SyncState {
    pub root_id: String,
    pub cursor: Cursor,
    pub entries: HashMap<String, EntryState>,
    pub remote: HashMap<String, RemoteEntry>,
    pub adopt: String,
    pub conflicts: HashMap<String, String>,
}

impl SyncState {
    pub fn new(root_id: impl Into<String>) -> Self {
        Self {
            root_id: root_id.into(),
            cursor: Cursor::default(),
            entries: HashMap::new(),
            remote: HashMap::new(),
            adopt: String::new(),
            conflicts: HashMap::new(),
        }
    }

    pub fn entry(&mut self, path: &str) -> &mut EntryState {
        self.entries.entry(path.to_string()).or_default()
    }

    pub fn remove_entry(&mut self, path: &str) {
        self.entries.remove(path);
    }

    pub fn apply_remote_event(&mut self, path: &str, info: &super::store::PathInfo) {
        self.remote.insert(
            path.to_string(),
            RemoteEntry {
                object_id: info.object_id.clone(),
                sha256: info.sha256.clone(),
                size: info.size,
                mtime: info.mtime,
                machine: info.machine.clone(),
                updated: info.updated,
                deleted: false,
            },
        );
    }

    pub fn note_conflict(&mut self, original: &str, copy: &str) {
        if original.is_empty() || copy.is_empty() {
            return;
        }
        self.conflicts.insert(original.to_string(), copy.to_string());
    }

    pub fn resolve_conflict_copy(&mut self, copy: &str) {
        self.conflicts.retain(|_, v| v != copy);
    }

    pub fn prune_tombstones(&mut self, now: DateTime<Utc>) -> usize {
        let cutoff = now - chrono::Duration::days(30);
        let before = self.entries.len();
        self.entries.retain(|_, e| {
            !(e.deleted_local
                && e.deleted_remote
                && e.tombstoned_at.map(|t| t < cutoff).unwrap_or(false))
        });
        before - self.entries.len()
    }
}
