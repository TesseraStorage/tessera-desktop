//! Drive store backed by `library.db` and the desktop object store.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tessera_model::catalog::ObjectKind;
use tessera_model::metadata::FileMeta;
use tessera_model::range_math::ByteRange;
use tessera_model::{Database, ObjectStore, PauseGate};
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

use crate::error::{Result, VfsError};
use crate::path::trash_path;
use crate::store::{hash_bytes, VfsObject, VfsStore};

pub struct CatalogStore {
    db: Arc<Database>,
    store: Arc<dyn ObjectStore>,
    runtime: Handle,
}

impl CatalogStore {
    pub fn new(db: Arc<Database>, store: Arc<dyn ObjectStore>, runtime: Handle) -> Self {
        Self {
            db,
            store,
            runtime,
        }
    }

    fn block_on<T>(&self, fut: impl std::future::Future<Output = T>) -> T {
        tokio::task::block_in_place(|| self.runtime.block_on(fut))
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
        let tmp = std::env::temp_dir().join(format!(
            "tessera-drive-up-{}-{}",
            std::process::id(),
            hash_bytes(path.as_bytes())
        ));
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
