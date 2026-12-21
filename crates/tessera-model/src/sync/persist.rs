//! Load and save sync roots and per-file state in `library.db`.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use rusqlite::params;

use super::engine::SyncConfig;
use super::state::{Cursor, EntryState, RemoteEntry, SyncState};
use crate::db::{Database, DbError};

#[derive(Debug, Clone)]
pub struct StoredRoot {
    pub id: String,
    pub local_path: String,
    pub remote_prefix: String,
    pub enabled: bool,
    pub paused: bool,
    pub mode: String,
    pub conflict_policy: String,
    pub delete_remote: bool,
    pub created_at: String,
    pub last_sync: Option<String>,
    pub adopt: String,
}

impl StoredRoot {
    pub fn config(&self) -> SyncConfig {
        SyncConfig {
            id: self.id.clone(),
            local_path: PathBuf::from(&self.local_path),
            remote_prefix: self.remote_prefix.clone(),
            conflict_policy: if self.conflict_policy.is_empty() {
                "keep-both".into()
            } else {
                self.conflict_policy.clone()
            },
            mode: if self.mode.is_empty() {
                "two-way".into()
            } else {
                self.mode.clone()
            },
            delete_remote: self.delete_remote,
        }
    }
}

impl Database {
    pub fn list_sync_roots(&self) -> Result<Vec<StoredRoot>, DbError> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT id, local_path, remote_prefix, enabled, created_at,
                    COALESCE(mode, 'two-way'), COALESCE(paused, 0),
                    COALESCE(conflict_policy, 'keep-both'), COALESCE(delete_remote, 0),
                    last_sync, COALESCE(adopt, '')
             FROM sync_roots ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(StoredRoot {
                id: row.get(0)?,
                local_path: row.get(1)?,
                remote_prefix: row.get(2)?,
                enabled: row.get::<_, i64>(3)? != 0,
                created_at: row.get(4)?,
                mode: row.get(5)?,
                paused: row.get::<_, i64>(6)? != 0,
                conflict_policy: row.get(7)?,
                delete_remote: row.get::<_, i64>(8)? != 0,
                last_sync: row.get(9)?,
                adopt: row.get(10)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(DbError::from)
    }

    pub fn insert_sync_root(&self, root: &StoredRoot) -> Result<(), DbError> {
        self.lock_conn().execute(
            "INSERT INTO sync_roots
                (id, local_path, remote_prefix, enabled, created_at, mode, paused,
                 conflict_policy, delete_remote, last_sync, adopt)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                root.id,
                root.local_path,
                root.remote_prefix,
                root.enabled as i64,
                root.created_at,
                root.mode,
                root.paused as i64,
                root.conflict_policy,
                root.delete_remote as i64,
                root.last_sync,
                root.adopt,
            ],
        )?;
        Ok(())
    }

    pub fn update_sync_root_flags(
        &self,
        id: &str,
        enabled: Option<bool>,
        paused: Option<bool>,
        last_sync: Option<&str>,
    ) -> Result<(), DbError> {
        let conn = self.lock_conn();
        if let Some(enabled) = enabled {
            conn.execute(
                "UPDATE sync_roots SET enabled = ?1 WHERE id = ?2",
                params![enabled as i64, id],
            )?;
        }
        if let Some(paused) = paused {
            conn.execute(
                "UPDATE sync_roots SET paused = ?1 WHERE id = ?2",
                params![paused as i64, id],
            )?;
        }
        if let Some(last_sync) = last_sync {
            conn.execute(
                "UPDATE sync_roots SET last_sync = ?1 WHERE id = ?2",
                params![last_sync, id],
            )?;
        }
        Ok(())
    }

    pub fn delete_sync_root(&self, id: &str) -> Result<(), DbError> {
        let conn = self.lock_conn();
        conn.execute("DELETE FROM sync_conflicts WHERE root_id = ?1", params![id])?;
        conn.execute("DELETE FROM sync_remote WHERE root_id = ?1", params![id])?;
        conn.execute("DELETE FROM sync_entries WHERE root_id = ?1", params![id])?;
        conn.execute("DELETE FROM sync_cursors WHERE root_id = ?1", params![id])?;
        conn.execute("DELETE FROM sync_roots WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn load_sync_state(&self, root_id: &str) -> Result<SyncState, DbError> {
        let mut state = SyncState::new(root_id);
        let conn = self.lock_conn();
        if let Ok((after, key)) = conn.query_row(
            "SELECT after, key FROM sync_cursors WHERE root_id = ?1",
            params![root_id],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?)),
        ) {
            state.cursor = Cursor {
                after: after.as_deref().and_then(parse_time),
                key: key.unwrap_or_default(),
            };
        }
        {
            let mut stmt = conn.prepare(
                "SELECT path, base_sha256, object_id, remote_path, size, mtime,
                        deleted_local, deleted_remote, untracked, tombstoned_at
                 FROM sync_entries WHERE root_id = ?1",
            )?;
            let rows = stmt.query_map(params![root_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    EntryState {
                        base_sha256: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        object_id: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        remote_path: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                        size: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                        mtime: row.get::<_, Option<String>>(5)?.as_deref().and_then(parse_time),
                        deleted_local: row.get::<_, i64>(6)? != 0,
                        deleted_remote: row.get::<_, i64>(7)? != 0,
                        untracked: row.get::<_, i64>(8)? != 0,
                        tombstoned_at: row
                            .get::<_, Option<String>>(9)?
                            .as_deref()
                            .and_then(parse_time),
                    },
                ))
            })?;
            for row in rows {
                let (path, entry) = row?;
                state.entries.insert(path, entry);
            }
        }
        {
            let mut stmt = conn.prepare(
                "SELECT path, object_id, sha256, size, mtime, machine, updated, deleted
                 FROM sync_remote WHERE root_id = ?1",
            )?;
            let rows = stmt.query_map(params![root_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    RemoteEntry {
                        object_id: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        sha256: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        size: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                        mtime: row.get::<_, Option<String>>(4)?.as_deref().and_then(parse_time),
                        machine: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
                        updated: row.get::<_, Option<String>>(6)?.as_deref().and_then(parse_time),
                        deleted: row.get::<_, i64>(7)? != 0,
                    },
                ))
            })?;
            for row in rows {
                let (path, remote) = row?;
                state.remote.insert(path, remote);
            }
        }
        {
            let mut stmt = conn.prepare(
                "SELECT original_path, copy_path FROM sync_conflicts
                 WHERE root_id = ?1 AND dismissed = 0",
            )?;
            let rows = stmt.query_map(params![root_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (original, copy) = row?;
                state.conflicts.insert(original, copy);
            }
        }
        if let Ok(adopt) = conn.query_row(
            "SELECT COALESCE(adopt, '') FROM sync_roots WHERE id = ?1",
            params![root_id],
            |row| row.get::<_, String>(0),
        ) {
            state.adopt = adopt;
        }
        Ok(state)
    }

    pub fn save_sync_state(&self, state: &SyncState) -> Result<(), DbError> {
        let conn = self.lock_conn();
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM sync_entries WHERE root_id = ?1",
            params![state.root_id],
        )?;
        tx.execute(
            "DELETE FROM sync_remote WHERE root_id = ?1",
            params![state.root_id],
        )?;
        for (path, entry) in &state.entries {
            tx.execute(
                "INSERT INTO sync_entries
                    (root_id, path, base_sha256, object_id, remote_path, size, mtime,
                     deleted_local, deleted_remote, untracked, tombstoned_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    state.root_id,
                    path,
                    entry.base_sha256,
                    entry.object_id,
                    entry.remote_path,
                    entry.size,
                    entry.mtime.map(fmt_time),
                    entry.deleted_local as i64,
                    entry.deleted_remote as i64,
                    entry.untracked as i64,
                    entry.tombstoned_at.map(fmt_time),
                ],
            )?;
        }
        for (path, remote) in &state.remote {
            tx.execute(
                "INSERT INTO sync_remote
                    (root_id, path, object_id, sha256, size, mtime, machine, updated, deleted)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    state.root_id,
                    path,
                    remote.object_id,
                    remote.sha256,
                    remote.size,
                    remote.mtime.map(fmt_time),
                    remote.machine,
                    remote.updated.map(fmt_time),
                    remote.deleted as i64,
                ],
            )?;
        }
        tx.execute(
            "INSERT INTO sync_cursors (root_id, after, key) VALUES (?1, ?2, ?3)
             ON CONFLICT(root_id) DO UPDATE SET after = excluded.after, key = excluded.key",
            params![
                state.root_id,
                state.cursor.after.map(fmt_time),
                state.cursor.key,
            ],
        )?;
        tx.execute(
            "DELETE FROM sync_conflicts WHERE root_id = ?1 AND dismissed = 0",
            params![state.root_id],
        )?;
        for (original, copy) in &state.conflicts {
            tx.execute(
                "INSERT INTO sync_conflicts (root_id, original_path, copy_path, dismissed)
                 VALUES (?1, ?2, ?3, 0)
                 ON CONFLICT(root_id, original_path) DO UPDATE SET copy_path = excluded.copy_path",
                params![state.root_id, original, copy],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_sync_conflicts(&self) -> Result<Vec<(String, String, String)>, DbError> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT root_id, original_path, copy_path FROM sync_conflicts WHERE dismissed = 0",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(DbError::from)
    }

    pub fn dismiss_sync_conflict(&self, root_id: &str, original: &str) -> Result<(), DbError> {
        self.lock_conn().execute(
            "UPDATE sync_conflicts SET dismissed = 1 WHERE root_id = ?1 AND original_path = ?2",
            params![root_id, original],
        )?;
        Ok(())
    }

    fn lock_conn(&self) -> std::sync::MutexGuard<'_, rusqlite::Connection> {
        self.lock()
    }
}

fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn fmt_time(t: DateTime<Utc>) -> String {
    t.to_rfc3339()
}
