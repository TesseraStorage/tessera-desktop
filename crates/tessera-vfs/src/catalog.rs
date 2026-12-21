//! Drive store backed by `library.db` and the desktop object store.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tessera_model::catalog::ObjectKind;
use tessera_model::metadata::FileMeta;
use tessera_model::range_math::ByteRange;
use tessera_model::{Database, ObjectStore, PauseGate};
use tokio::runtime::{Handle, RuntimeFlavor};
use tokio_util::sync::CancellationToken;

use crate::error::{Result, VfsError};
use crate::path::trash_path;
use crate::store::{hash_bytes, VfsObject, VfsStore};

pub struct CatalogStore {
    db: Arc<Database>,
    store: Arc<dyn ObjectStore>,
    runtime: Handle,
    staging_dir: PathBuf,
}

impl CatalogStore {
    pub fn new(
        db: Arc<Database>,
        store: Arc<dyn ObjectStore>,
        runtime: Handle,
        staging_dir: PathBuf,
    ) -> Self {
        Self {
            db,
            store,
            runtime,
            staging_dir,
        }
    }

    fn block_on<T>(&self, fut: impl std::future::Future<Output = T>) -> T {
        block_on_handle(&self.runtime, fut)
    }
}

/// Run `fut` on `runtime`. `block_in_place` is only valid on a multi-thread
/// Tokio worker; FUSE, Cloud Filter, and File Provider threads are plain OS
/// threads and must call `Handle::block_on` directly.
pub(crate) fn block_on_handle<T>(
    runtime: &Handle,
    fut: impl std::future::Future<Output = T>,
) -> T {
    let in_multi = Handle::try_current()
        .ok()
        .map(|h| h.runtime_flavor() == RuntimeFlavor::MultiThread)
        .unwrap_or(false);
    if in_multi {
        tokio::task::block_in_place(|| runtime.block_on(fut))
    } else {
        runtime.block_on(fut)
    }
}

fn parse_mtime(stamp: &Option<String>) -> SystemTime {
    let Some(stamp) = stamp else {
        return SystemTime::now();
    };
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(stamp) {
        return UNIX_EPOCH + std::time::Duration::from_secs(dt.timestamp().max(0) as u64);
    }
    SystemTime::now()
}

fn to_vfs(row: &tessera_model::ObjectRecord) -> VfsObject {
    VfsObject {
        id: row.object_id.clone(),
        path: row.remote_path.clone(),
        sha256: row.sha256.clone(),
        size: row.size,
        mtime: parse_mtime(&row.mtime),
    }
}

fn unique_temp(dir: &Path, path: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    dir.join(format!(
        "up-{}-{}-{}",
        std::process::id(),
        nanos,
        &hash_bytes(path.as_bytes())[..12]
    ))
}

impl VfsStore for CatalogStore {
    fn list(&self) -> Result<Vec<VfsObject>> {
        let rows = self
            .db
            .objects()
            .map_err(|e| VfsError::Message(e.to_string()))?;
        Ok(rows
            .into_iter()
            .filter(|row| {
                matches!(
                    row.kind,
                    ObjectKind::File | ObjectKind::Folder | ObjectKind::Thumb | ObjectKind::Trash | ObjectKind::Version
                )
            })
            .map(|row| {
                let mut obj = to_vfs(&row);
                // Folder placeholders keep their remote path so the tree can
                // turn `.tessera-folders/v1/<dir>` into an empty folder.
                if row.kind == ObjectKind::Folder {
                    obj.path = row.remote_path.clone();
                }
                obj
            })
            .collect())
    }

    fn read_range(&self, obj: &VfsObject, offset: u64, length: u64) -> Result<Vec<u8>> {
        let record = self
            .db
            .objects()
            .map_err(|e| VfsError::Message(e.to_string()))?
            .into_iter()
            .find(|row| row.object_id == obj.id)
            .ok_or(VfsError::NotFound)?;
        let store = Arc::clone(&self.store);
        self.block_on(async move {
            let source = store
                .open_source(&record)
                .await
                .map_err(|e| VfsError::Message(e.to_string()))?;
            let end = offset.saturating_add(length);
            let bytes = source
                .read_range(
                    ByteRange {
                        start: offset,
                        end,
                    },
                    &CancellationToken::new(),
                )
                .await
                .map_err(|e| VfsError::Message(e.to_string()))?;
            Ok(bytes.to_vec())
        })
    }

    fn upload(&self, path: &str, data: &[u8], mtime: SystemTime) -> Result<VfsObject> {
        std::fs::create_dir_all(&self.staging_dir).map_err(|e| VfsError::Message(e.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.staging_dir, std::fs::Permissions::from_mode(0o700));
        }
        let tmp = unique_temp(&self.staging_dir, path);
        std::fs::write(&tmp, data).map_err(|e| VfsError::Message(e.to_string()))?;
        let sha = hash_bytes(data);
        let meta = FileMeta {
            name: tessera_model::paths::base_name(path).to_string(),
            path: path.to_string(),
            sha256: sha,
            size: data.len() as i64,
            mode: "0644".into(),
            mtime: chrono::DateTime::<chrono::Utc>::from(mtime),
            machine: hostname_fallback(),
            root: String::new(),
        };
        let store = Arc::clone(&self.store);
        let db = Arc::clone(&self.db);
        let tmp_clone = tmp.clone();
        let result = self.block_on(async move {
            let record = store
                .upload(
                    "drive",
                    &tmp_clone,
                    &meta,
                    Arc::new(|_, _| {}),
                    Arc::new(PauseGate::new()),
                    &CancellationToken::new(),
                )
                .await
                .map_err(|e| VfsError::Message(e.to_string()))?;
            db.upsert_object(record.clone())
                .map_err(|e| VfsError::Message(e.to_string()))?;
            Ok::<_, VfsError>(record)
        });
        let _ = std::fs::remove_file(&tmp);
        result.map(|row| to_vfs(&row))
    }

    fn reattach(&self, obj: &VfsObject, new_path: &str) -> Result<VfsObject> {
        let record = self
            .db
            .objects()
            .map_err(|e| VfsError::Message(e.to_string()))?
            .into_iter()
            .find(|row| row.object_id == obj.id)
            .ok_or(VfsError::NotFound)?;
        let store = Arc::clone(&self.store);
        let db = Arc::clone(&self.db);
        let new_path = new_path.to_string();
        self.block_on(async move {
            let updated = store
                .rewrite(&record, &new_path)
                .await
                .map_err(|e| VfsError::Message(e.to_string()))?;
            db.upsert_object(updated.clone())
                .map_err(|e| VfsError::Message(e.to_string()))?;
            Ok(to_vfs(&updated))
        })
    }

    fn trash(&self, obj: &VfsObject) -> Result<()> {
        let dest = trash_path(&obj.sha256, &obj.path);
        self.reattach(obj, &dest)?;
        Ok(())
    }
}

fn hostname_fallback() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "device".into())
}

#[cfg(test)]
mod tests {
    use super::block_on_handle;
    use tokio::runtime::Runtime;

    #[test]
    fn block_on_from_plain_thread() {
        let rt = Runtime::new().unwrap();
        let handle = rt.handle().clone();
        let join = std::thread::spawn(move || {
            block_on_handle(&handle, async { 7u32 })
        });
        assert_eq!(join.join().unwrap(), 7);
    }

    #[test]
    fn block_on_inside_multi_thread_runtime() {
        let rt = Runtime::new().unwrap();
        let handle = rt.handle().clone();
        let value = rt.block_on(async move { block_on_handle(&handle, async { 11u32 }) });
        assert_eq!(value, 11);
    }
}
