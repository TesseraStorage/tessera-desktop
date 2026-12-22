//! One local database for the account's files and transfer jobs.
//!
//! `objects` is the catalog a future sync loop will read: remote path, sha,
//! version, and the local path of those bytes when this machine has them.
//! `sync_roots` stores the folders this computer keeps in sync.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use rusqlite::{params, Connection};
use tokio::sync::Notify;

use crate::catalog::{assign_versions, ObjectKind, ObjectRecord};

/// Tracks whether a catalog listing is writing pages right now.
#[derive(Default)]
pub struct CatalogGate {
    active: AtomicUsize,
    generation: AtomicU64,
    notify: Notify,
}

impl CatalogGate {
    pub fn begin(&self) -> u64 {
        self.active.fetch_add(1, Ordering::SeqCst);
        self.generation.load(Ordering::SeqCst)
    }

    pub fn end(&self, generation: u64) {
        if self.generation.load(Ordering::SeqCst) != generation {
            return;
        }
        loop {
            if self.generation.load(Ordering::SeqCst) != generation {
                return;
            }
            let current = self.active.load(Ordering::SeqCst);
            if current == 0 {
                self.notify.notify_waiters();
                return;
            }
            if self
                .active
                .compare_exchange(current, current - 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                if current == 1 {
                    self.notify.notify_waiters();
                }
                return;
            }
        }
    }

    pub fn reset(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.active.store(0, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst) > 0
    }

    pub async fn wait_until_idle(&self) {
        loop {
            let notified = self.notify.notified();
            if !self.is_active() {
                return;
            }
            notified.await;
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("Tessera couldn't read its saved file list. Try again.")]
    Sqlite(#[from] rusqlite::Error),
    #[error("Tessera couldn't read its saved file list. Try again.")]
    Io(#[from] std::io::Error),
}

pub struct Database {
    conn: Mutex<Connection>,
    path: PathBuf,
    catalog_gate: CatalogGate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Upload,
    Download,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Download => "download",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "upload" => Some(Self::Upload),
            "download" => Some(Self::Download),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Queued,
    Running,
    Paused,
    Failed,
    Done,
    Cancelled,
    /// The bytes have been read. The file is still being saved on the network.
    Finishing,
}

impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Failed => "failed",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
            Self::Finishing => "finishing",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "paused" => Self::Paused,
            "failed" => Self::Failed,
            "done" => Self::Done,
            "cancelled" => Self::Cancelled,
            "finishing" => Self::Finishing,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: String,
    pub direction: Direction,
    pub remote_path: String,
    pub local_path: String,
    pub object_id: Option<String>,
    pub sha256: Option<String>,
    pub bytes_done: i64,
    pub bytes_total: i64,
    pub status: JobStatus,
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self, DbError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(SCHEMA)?;
        migrate_sync_schema(&conn)?;
        let db = Self {
            conn: Mutex::new(conn),
            path: path.to_path_buf(),
            catalog_gate: CatalogGate::default(),
        };
        db.recover_interrupted_jobs()?;
        Ok(db)
    }

    /// After a quit or crash, nothing should stay marked running.
    pub fn recover_interrupted_jobs(&self) -> Result<(), DbError> {
        let now = now_stamp();
        let conn = self.lock();
        conn.execute(
            "UPDATE transfer_jobs SET status = 'queued', error = NULL, updated_at = ?1
             WHERE status IN ('running', 'finishing') AND id NOT LIKE 'sync-%'",
            params![now],
        )?;
        conn.execute(
            "UPDATE transfer_jobs SET status = 'cancelled', error = NULL, updated_at = ?1
             WHERE status IN ('running', 'finishing', 'queued', 'paused') AND id LIKE 'sync-%'",
            params![now],
        )?;
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn objects(&self) -> Result<Vec<ObjectRecord>, DbError> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT object_id, remote_path, logical_path, sha256, size, mtime, remote_updated,
                    kind, version, local_path, local_sha256, local_size, local_mtime
             FROM objects",
        )?;
        let rows = stmt.query_map([], row_object)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(DbError::from)
    }

    pub fn object_by_path(&self, logical_path: &str) -> Result<Option<ObjectRecord>, DbError> {
        let all = self.objects()?;
        Ok(crate::catalog::current_files(&all)
            .into_iter()
            .find(|o| o.logical_path == logical_path))
    }

    pub fn object_by_id(&self, object_id: &str) -> Result<Option<ObjectRecord>, DbError> {
        Ok(self
            .objects()?
            .into_iter()
            .find(|o| o.object_id == object_id))
    }

    /// Replace the remote catalog. Local paths stay attached to the same object id.
    pub fn reconcile(&self, mut incoming: Vec<ObjectRecord>) -> Result<(), DbError> {
        let existing = self.objects()?;
        for row in &mut incoming {
            if let Some(prev) = existing.iter().find(|e| e.object_id == row.object_id) {
                row.local_path = prev.local_path.clone();
                row.local_sha256 = prev.local_sha256.clone();
                row.local_size = prev.local_size;
                row.local_mtime = prev.local_mtime.clone();
            }
        }
        assign_versions(&mut incoming);
        let conn = self.lock();
        let tx = conn.unchecked_transaction()?;
        tx.execute("DELETE FROM objects", [])?;
        for row in &incoming {
            insert_object(&tx, row)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_object(&self, row: ObjectRecord) -> Result<(), DbError> {
        {
            let conn = self.lock();
            insert_object(&conn, &row)?;
        }
        let mut all = self.objects()?;
        assign_versions(&mut all);
        let conn = self.lock();
        for row in &all {
            conn.execute(
                "UPDATE objects SET version = ?1 WHERE object_id = ?2",
                params![row.version, row.object_id],
            )?;
        }
        Ok(())
    }

    pub fn set_local(
        &self,
        object_id: &str,
        local_path: &Path,
        sha256: &str,
        size: i64,
        mtime: &str,
    ) -> Result<(), DbError> {
        let local = local_path.to_string_lossy().to_string();
        let conn = self.lock();
        conn.execute(
            "UPDATE objects SET local_path = NULL, local_sha256 = NULL, local_size = NULL, local_mtime = NULL
             WHERE local_path = ?1 AND object_id != ?2",
            params![local, object_id],
        )?;
        conn.execute(
            "UPDATE objects SET local_path = ?1, local_sha256 = ?2, local_size = ?3, local_mtime = ?4
             WHERE object_id = ?5",
            params![local, sha256, size, mtime, object_id],
        )?;
        Ok(())
    }

    /// Apply a catch-up without replacing the whole catalog.
    ///
    /// A local row is left alone when it is newer than the incoming copy, so a
    /// rename or upload that finished while the listing was in flight is not
    /// overwritten by a stale snapshot.
    pub fn apply_remote_changes(
        &self,
        upserts: Vec<ObjectRecord>,
        deleted: &[String],
    ) -> Result<(), DbError> {
        if upserts.is_empty() && deleted.is_empty() {
            return Ok(());
        }
        let existing = self.objects()?;
        {
            let conn = self.lock();
            let tx = conn.unchecked_transaction()?;
            for id in deleted {
                tx.execute("DELETE FROM objects WHERE object_id = ?1", params![id])?;
            }
            for mut row in upserts {
                if let Some(prev) = existing.iter().find(|e| e.object_id == row.object_id) {
                    if prev.remote_updated > row.remote_updated {
                        continue;
                    }
                    row.local_path = prev.local_path.clone();
                    row.local_sha256 = prev.local_sha256.clone();
                    row.local_size = prev.local_size;
                    row.local_mtime = prev.local_mtime.clone();
                }
                insert_object(&tx, &row)?;
            }
            tx.commit()?;
        }
        self.reassign_versions()
    }

    fn reassign_versions(&self) -> Result<(), DbError> {
        let mut all = self.objects()?;
        assign_versions(&mut all);
        let conn = self.lock();
        let tx = conn.unchecked_transaction()?;
        for row in &all {
            tx.execute(
                "UPDATE objects SET version = ?1 WHERE object_id = ?2",
                params![row.version, row.object_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn catalog_gate(&self) -> &CatalogGate {
        &self.catalog_gate
    }

    pub fn catalog_stamp(&self) -> Result<String, DbError> {
        let conn = self.lock();
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM objects", [], |row| row.get(0))?;
        let newest: Option<String> =
            conn.query_row("SELECT MAX(remote_updated) FROM objects", [], |row| {
                row.get(0)
            })?;
        Ok(format!("{count}:{}", newest.unwrap_or_default()))
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>, DbError> {
        let conn = self.lock();
        match conn.query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![key],
            |row| row.get(0),
        ) {
            Ok(value) => Ok(Some(value)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(other) => Err(other.into()),
        }
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<(), DbError> {
        self.lock().execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Change status only when it is still `from`, so a pause is not overwritten.
    pub fn set_status_if(&self, id: &str, from: JobStatus, to: JobStatus) -> Result<bool, DbError> {
        let n = self.lock().execute(
            "UPDATE transfer_jobs SET status = ?1, updated_at = ?2 WHERE id = ?3 AND status = ?4",
            params![to.as_str(), now_stamp(), id, from.as_str()],
        )?;
        Ok(n > 0)
    }

    pub fn delete_object_row(&self, object_id: &str) -> Result<(), DbError> {
        self.lock().execute(
            "DELETE FROM objects WHERE object_id = ?1",
            params![object_id],
        )?;
        Ok(())
    }

    pub fn insert_job(&self, job: &Job) -> Result<(), DbError> {
        self.lock().execute(
            "INSERT INTO transfer_jobs
                (id, direction, remote_path, local_path, object_id, sha256, bytes_done, bytes_total, status, error, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                job.id,
                job.direction.as_str(),
                job.remote_path,
                job.local_path,
                job.object_id,
                job.sha256,
                job.bytes_done,
                job.bytes_total,
                job.status.as_str(),
                job.error,
                job.created_at,
                job.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn jobs(&self) -> Result<Vec<Job>, DbError> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, direction, remote_path, local_path, object_id, sha256, bytes_done, bytes_total,
                    status, error, created_at, updated_at
             FROM transfer_jobs ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], row_job)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(DbError::from)
    }

    pub fn job(&self, id: &str) -> Result<Option<Job>, DbError> {
        Ok(self.jobs()?.into_iter().find(|j| j.id == id))
    }

    pub fn next_queued(&self) -> Result<Option<Job>, DbError> {
        Ok(self
            .jobs()?
            .into_iter()
            .find(|j| j.status == JobStatus::Queued))
    }

    pub fn delete_job(&self, id: &str) -> Result<(), DbError> {
        self.lock()
            .execute("DELETE FROM transfer_jobs WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn delete_finished_jobs(&self) -> Result<usize, DbError> {
        let n = self.lock().execute(
            "DELETE FROM transfer_jobs WHERE status IN ('done', 'cancelled', 'failed')",
            [],
        )?;
        Ok(n)
    }

    pub fn set_job_status(
        &self,
        id: &str,
        status: JobStatus,
        error: Option<&str>,
    ) -> Result<(), DbError> {
        let now = now_stamp();
        self.lock().execute(
            "UPDATE transfer_jobs SET status = ?1, error = ?2, updated_at = ?3 WHERE id = ?4",
            params![status.as_str(), error, now, id],
        )?;
        Ok(())
    }

    pub fn set_progress(&self, id: &str, done: i64, total: i64) -> Result<(), DbError> {
        self.lock().execute(
            "UPDATE transfer_jobs SET bytes_done = ?1, bytes_total = ?2, updated_at = ?3 WHERE id = ?4",
            params![done, total, now_stamp(), id],
        )?;
        Ok(())
    }

    pub fn sync_root_count(&self) -> Result<i64, DbError> {
        let n: i64 = self
            .lock()
            .query_row("SELECT COUNT(*) FROM sync_roots", [], |r| r.get(0))?;
        Ok(n)
    }

    pub fn clear_user_data(&self) -> Result<(), DbError> {
        let conn = self.lock();
        conn.execute_batch(
            "DELETE FROM objects;
             DELETE FROM transfer_jobs;
             DELETE FROM sync_conflicts;
             DELETE FROM sync_remote;
             DELETE FROM sync_entries;
             DELETE FROM sync_cursors;
             DELETE FROM sync_roots;
             DELETE FROM meta WHERE key != 'schema_version';",
        )?;
        Ok(())
    }
}

fn insert_object(conn: &Connection, row: &ObjectRecord) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO objects
            (object_id, remote_path, logical_path, sha256, size, mtime, remote_updated, kind, version,
             local_path, local_sha256, local_size, local_mtime)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(object_id) DO UPDATE SET
            remote_path = excluded.remote_path,
            logical_path = excluded.logical_path,
            sha256 = excluded.sha256,
            size = excluded.size,
            mtime = excluded.mtime,
            remote_updated = excluded.remote_updated,
            kind = excluded.kind,
            version = excluded.version,
            local_path = excluded.local_path,
            local_sha256 = excluded.local_sha256,
            local_size = excluded.local_size,
            local_mtime = excluded.local_mtime",
        params![
            row.object_id,
            row.remote_path,
            row.logical_path,
            row.sha256,
            row.size,
            row.mtime,
            row.remote_updated,
            row.kind.as_str(),
            row.version,
            row.local_path,
            row.local_sha256,
            row.local_size,
            row.local_mtime,
        ],
    )?;
    Ok(())
}

fn row_object(row: &rusqlite::Row<'_>) -> rusqlite::Result<ObjectRecord> {
    let kind: String = row.get(7)?;
    Ok(ObjectRecord {
        object_id: row.get(0)?,
        remote_path: row.get(1)?,
        logical_path: row.get(2)?,
        sha256: row.get(3)?,
        size: row.get(4)?,
        mtime: row.get(5)?,
        remote_updated: row.get(6)?,
        kind: ObjectKind::parse(&kind).unwrap_or(ObjectKind::File),
        version: row.get(8)?,
        local_path: row.get(9)?,
        local_sha256: row.get(10)?,
        local_size: row.get(11)?,
        local_mtime: row.get(12)?,
    })
}

fn row_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<Job> {
    let direction: String = row.get(1)?;
    let status: String = row.get(8)?;
    Ok(Job {
        id: row.get(0)?,
        direction: Direction::parse(&direction).unwrap_or(Direction::Upload),
        remote_path: row.get(2)?,
        local_path: row.get(3)?,
        object_id: row.get(4)?,
        sha256: row.get(5)?,
        bytes_done: row.get(6)?,
        bytes_total: row.get(7)?,
        status: JobStatus::parse(&status).unwrap_or(JobStatus::Failed),
        error: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

pub fn now_stamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn migrate_sync_schema(conn: &Connection) -> Result<(), rusqlite::Error> {
    let mut cols = Vec::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(sync_roots)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        for row in rows {
            cols.push(row?);
        }
    }
    let add = |name: &str, decl: &str| -> Result<(), rusqlite::Error> {
        if !cols.iter().any(|c| c == name) {
            conn.execute(&format!("ALTER TABLE sync_roots ADD COLUMN {decl}"), [])?;
        }
        Ok(())
    };
    add("mode", "mode TEXT NOT NULL DEFAULT 'two-way'")?;
    add("paused", "paused INTEGER NOT NULL DEFAULT 0")?;
    add(
        "conflict_policy",
        "conflict_policy TEXT NOT NULL DEFAULT 'keep-both'",
    )?;
    add("delete_remote", "delete_remote INTEGER NOT NULL DEFAULT 0")?;
    add("last_sync", "last_sync TEXT")?;
    add("adopt", "adopt TEXT")?;
    conn.execute(
        "UPDATE meta SET value = '2' WHERE key = 'schema_version'",
        [],
    )?;
    Ok(())
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
INSERT OR IGNORE INTO meta (key, value) VALUES ('schema_version', '1');

CREATE TABLE IF NOT EXISTS objects (
    object_id TEXT PRIMARY KEY,
    remote_path TEXT NOT NULL,
    logical_path TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    size INTEGER NOT NULL,
    mtime TEXT,
    remote_updated TEXT NOT NULL,
    kind TEXT NOT NULL,
    version INTEGER NOT NULL,
    local_path TEXT,
    local_sha256 TEXT,
    local_size INTEGER,
    local_mtime TEXT
);
CREATE INDEX IF NOT EXISTS objects_logical ON objects(logical_path, kind);

CREATE TABLE IF NOT EXISTS sync_roots (
    id TEXT PRIMARY KEY,
    local_path TEXT NOT NULL UNIQUE,
    remote_prefix TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    mode TEXT NOT NULL DEFAULT 'two-way',
    paused INTEGER NOT NULL DEFAULT 0,
    conflict_policy TEXT NOT NULL DEFAULT 'keep-both',
    delete_remote INTEGER NOT NULL DEFAULT 0,
    last_sync TEXT,
    adopt TEXT
);

CREATE TABLE IF NOT EXISTS sync_entries (
    root_id TEXT NOT NULL,
    path TEXT NOT NULL,
    base_sha256 TEXT,
    object_id TEXT,
    remote_path TEXT,
    size INTEGER,
    mtime TEXT,
    deleted_local INTEGER NOT NULL DEFAULT 0,
    deleted_remote INTEGER NOT NULL DEFAULT 0,
    untracked INTEGER NOT NULL DEFAULT 0,
    tombstoned_at TEXT,
    PRIMARY KEY (root_id, path)
);

CREATE TABLE IF NOT EXISTS sync_remote (
    root_id TEXT NOT NULL,
    path TEXT NOT NULL,
    object_id TEXT,
    sha256 TEXT,
    size INTEGER,
    mtime TEXT,
    machine TEXT,
    updated TEXT,
    deleted INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (root_id, path)
);

CREATE TABLE IF NOT EXISTS sync_cursors (
    root_id TEXT PRIMARY KEY,
    after TEXT,
    key TEXT
);

CREATE TABLE IF NOT EXISTS sync_conflicts (
    root_id TEXT NOT NULL,
    original_path TEXT NOT NULL,
    copy_path TEXT NOT NULL,
    dismissed INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (root_id, original_path)
);

CREATE TABLE IF NOT EXISTS transfer_jobs (
    id TEXT PRIMARY KEY,
    direction TEXT NOT NULL,
    remote_path TEXT NOT NULL,
    local_path TEXT NOT NULL,
    object_id TEXT,
    sha256 TEXT,
    bytes_done INTEGER NOT NULL DEFAULT 0,
    bytes_total INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL,
    error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::classify;

    fn sample(id: &str, path: &str) -> ObjectRecord {
        let (kind, logical) = classify(path);
        ObjectRecord {
            object_id: id.into(),
            remote_path: path.into(),
            logical_path: logical,
            sha256: "abc".into(),
            size: 4,
            mtime: None,
            remote_updated: "2026-01-01T00:00:00Z".into(),
            kind,
            version: 1,
            local_path: Some("/keep/me".into()),
            local_sha256: Some("abc".into()),
            local_size: Some(4),
            local_mtime: None,
        }
    }

    #[test]
    fn reconcile_keeps_local_path_and_sync_roots_stay_empty() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("library.db")).unwrap();
        assert_eq!(db.sync_root_count().unwrap(), 0);
        db.reconcile(vec![sample("1", "a.txt")]).unwrap();
        let again = sample("1", "a.txt");
        let mut moved = again.clone();
        moved.local_path = None;
        moved.local_sha256 = None;
        db.reconcile(vec![moved]).unwrap();
        let stored = db.object_by_id("1").unwrap().unwrap();
        assert_eq!(stored.local_path.as_deref(), Some("/keep/me"));
        db.set_local(
            "1",
            Path::new("/other/a.txt"),
            "abc",
            4,
            "2026-01-02T00:00:00Z",
        )
        .unwrap();
        db.set_local(
            "1",
            Path::new("/other/a.txt"),
            "def",
            4,
            "2026-01-03T00:00:00Z",
        )
        .unwrap();
        assert_eq!(db.sync_root_count().unwrap(), 0);
        db.clear_user_data().unwrap();
        assert!(db.objects().unwrap().is_empty());
        assert_eq!(db.sync_root_count().unwrap(), 0);
    }

    #[test]
    fn catalog_and_cursor_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        {
            let db = Database::open(&path).unwrap();
            db.upsert_object(crate::catalog::ObjectRecord {
                object_id: "keep".into(),
                remote_path: "keep.txt".into(),
                logical_path: "keep.txt".into(),
                sha256: "ab".repeat(32),
                size: 4,
                mtime: None,
                remote_updated: "2026-01-01T00:00:00Z".into(),
                kind: crate::catalog::ObjectKind::File,
                version: 1,
                local_path: None,
                local_sha256: None,
                local_size: None,
                local_mtime: None,
            })
            .unwrap();
            db.set_meta("objects_cursor", "saved-cursor").unwrap();
            db.set_meta("account_id", "acct-a").unwrap();
        }
        let db = Database::open(&path).unwrap();
        assert_eq!(db.objects().unwrap().len(), 1);
        assert_eq!(
            db.meta("objects_cursor").unwrap().as_deref(),
            Some("saved-cursor")
        );
        assert_eq!(db.meta("account_id").unwrap().as_deref(), Some("acct-a"));
    }

    #[test]
    fn catalog_gate_ignores_end_from_an_older_generation() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("library.db")).unwrap();
        let old = db.catalog_gate().begin();
        db.catalog_gate().reset();
        let current = db.catalog_gate().begin();
        db.catalog_gate().end(old);
        assert!(db.catalog_gate().is_active());
        db.catalog_gate().end(current);
        assert!(!db.catalog_gate().is_active());
    }

    #[test]
    fn leftover_running_jobs_are_reset_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        {
            let db = Database::open(&path).unwrap();
            db.insert_job(&Job {
                id: "job-1".into(),
                direction: Direction::Download,
                remote_path: "a.txt".into(),
                local_path: "/tmp/a.txt".into(),
                object_id: None,
                sha256: None,
                bytes_done: 1,
                bytes_total: 2,
                status: JobStatus::Running,
                error: None,
                created_at: now_stamp(),
                updated_at: now_stamp(),
            })
            .unwrap();
            db.insert_job(&Job {
                id: "sync-root-abcd".into(),
                direction: Direction::Upload,
                remote_path: "Docs/a.txt".into(),
                local_path: "/tmp/a.txt".into(),
                object_id: None,
                sha256: None,
                bytes_done: 0,
                bytes_total: 2,
                status: JobStatus::Finishing,
                error: None,
                created_at: now_stamp(),
                updated_at: now_stamp(),
            })
            .unwrap();
        }
        let db = Database::open(&path).unwrap();
        let jobs = db.jobs().unwrap();
        assert_eq!(
            jobs.iter().find(|j| j.id == "job-1").unwrap().status,
            JobStatus::Queued
        );
        assert_eq!(
            jobs.iter().find(|j| j.id == "sync-root-abcd").unwrap().status,
            JobStatus::Cancelled
        );
    }
}
