//! Plan and apply a storage rewrite that packs under-filled files together.
//!
//! The planner matches the command-line tool: objects that sit in a block
//! that is not full are candidates, including any file that shares that block.
//! Old copies stay until the packed replacements are uploaded and readable.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::catalog::ObjectRecord;
use crate::metadata::FileMeta;
use crate::pack::plan_upload_batches;
use crate::paths::{self, SLAB_BYTES};
use crate::pause::PauseGate;
use crate::store::{ObjectLayout, ObjectStore, PackedFile, StoreError};

/// Listed card used when a live rate document is not available.
/// Storage $2.50 per TB-month, uploads $1 per TB, downloads $10 per TB.
/// One TB is 10^12 bytes, matching the command-line tool.
pub const LISTED_STORAGE_USD_PER_TB_MONTH: f64 = 2.50;
pub const LISTED_UPLOAD_USD_PER_TB: f64 = 1.0;
pub const LISTED_DOWNLOAD_USD_PER_TB: f64 = 10.0;
const BYTES_PER_TB: f64 = 1e12;

#[derive(Debug, Clone, Copy)]
pub struct OptimizeRates {
    pub storage_per_tb_month: f64,
    pub upload_per_tb: f64,
    pub download_per_tb: f64,
}

impl Default for OptimizeRates {
    fn default() -> Self {
        Self {
            storage_per_tb_month: LISTED_STORAGE_USD_PER_TB_MONTH,
            upload_per_tb: LISTED_UPLOAD_USD_PER_TB,
            download_per_tb: LISTED_DOWNLOAD_USD_PER_TB,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OptimizeFile {
    pub object_id: String,
    pub path: String,
    pub size: i64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OptimizePlan {
    pub files: Vec<OptimizeFile>,
    pub stored_bytes_now: u64,
    pub stored_bytes_after: u64,
    pub saved_bytes: u64,
    pub logical_bytes: u64,
    pub cost_one_off_usd: f64,
    pub savings_per_month_usd: f64,
    pub payback_months: f64,
    pub nothing_to_do: bool,
    pub reason: String,
}

impl OptimizePlan {
    pub fn already_optimized() -> Self {
        Self {
            files: Vec::new(),
            stored_bytes_now: 0,
            stored_bytes_after: 0,
            saved_bytes: 0,
            logical_bytes: 0,
            cost_one_off_usd: 0.0,
            savings_per_month_usd: 0.0,
            payback_months: 0.0,
            nothing_to_do: true,
            reason: "Your storage is already optimized.".into(),
        }
    }
}

/// Build a packing plan from object layouts. Reserved trash and earlier-copy
/// paths are left alone.
pub fn build_optimize_plan(objects: &[ObjectLayout], rates: OptimizeRates) -> OptimizePlan {
    let mut by_id: HashMap<String, &ObjectLayout> = HashMap::new();
    let mut slab_used: HashMap<String, u64> = HashMap::new();
    let mut slab_objects: HashMap<String, Vec<String>> = HashMap::new();

    for object in objects {
        if object.object_id.is_empty() || reserved_optimize_path(&object.path) {
            continue;
        }
        by_id.insert(object.object_id.clone(), object);
        let mut seen = HashSet::new();
        for slab in &object.slabs {
            if slab.id.is_empty() {
                continue;
            }
            *slab_used.entry(slab.id.clone()).or_insert(0) += u64::from(slab.length);
            if seen.insert(slab.id.clone()) {
                slab_objects
                    .entry(slab.id.clone())
                    .or_default()
                    .push(object.object_id.clone());
            }
        }
    }

    let underfilled: HashSet<String> = slab_used
        .iter()
        .filter(|(_, used)| **used < SLAB_BYTES)
        .map(|(id, _)| id.clone())
        .collect();

    let mut selected: HashSet<String> = HashSet::new();
    for object in by_id.values() {
        if object.slabs.iter().any(|slab| underfilled.contains(&slab.id)) {
            selected.insert(object.object_id.clone());
        }
    }

    let mut changed = true;
    while changed {
        changed = false;
        for ids in slab_objects.values() {
            if !ids.iter().any(|id| selected.contains(id)) {
                continue;
            }
            for id in ids {
                if selected.insert(id.clone()) {
                    changed = true;
                }
            }
        }
    }

    let mut now_slabs: HashSet<String> = HashSet::new();
    let mut files = Vec::new();
    let mut logical = 0u64;
    for id in &selected {
        let Some(object) = by_id.get(id) else {
            continue;
        };
        let size = object.size.max(0) as u64;
        logical = logical.saturating_add(size);
        files.push(OptimizeFile {
            object_id: object.object_id.clone(),
            path: object.path.clone(),
            size: object.size,
            sha256: object.sha256.clone(),
        });
        for slab in &object.slabs {
            if !slab.id.is_empty() {
                now_slabs.insert(slab.id.clone());
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));

    let now = now_slabs.len() as u64;
    let after = if logical == 0 {
        0
    } else {
        logical.div_ceil(SLAB_BYTES)
    };
    let stored_now = now.saturating_mul(SLAB_BYTES);
    let stored_after = after.saturating_mul(SLAB_BYTES);
    let saved = stored_now.saturating_sub(stored_after);

    if now == 0 || after >= now {
        let mut plan = OptimizePlan::already_optimized();
        plan.stored_bytes_now = stored_now;
        plan.stored_bytes_after = stored_after;
        plan.logical_bytes = logical;
        plan.files = files;
        return plan;
    }

    let download_cost = usd_for_bytes(logical, rates.download_per_tb);
    let upload_cost = usd_for_bytes(stored_after, rates.upload_per_tb);
    let one_off = download_cost + upload_cost;
    let monthly = usd_for_bytes(saved, rates.storage_per_tb_month);
    let payback = if monthly > 0.0 { one_off / monthly } else { 0.0 };

    OptimizePlan {
        files,
        stored_bytes_now: stored_now,
        stored_bytes_after: stored_after,
        saved_bytes: saved,
        logical_bytes: logical,
        cost_one_off_usd: one_off,
        savings_per_month_usd: monthly,
        payback_months: payback,
        nothing_to_do: false,
        reason: String::new(),
    }
}

pub fn usd_for_bytes(bytes: u64, usd_per_tb: f64) -> f64 {
    (bytes as f64) / BYTES_PER_TB * usd_per_tb
}

pub fn payback_phrase(months: f64) -> String {
    if !months.is_finite() || months <= 0.0 {
        return "Pays for itself right away.".into();
    }
    if months < 1.0 / 30.0 {
        return "Pays for itself in less than a day.".into();
    }
    if months < 1.0 {
        let days = (months * 30.0).round().max(1.0) as i64;
        return if days == 1 {
            "Pays for itself in about 1 day.".into()
        } else {
            format!("Pays for itself in about {days} days.")
        };
    }
    if months < 18.0 {
        let whole = months.round().max(1.0) as i64;
        return if whole == 1 {
            "Pays for itself in about 1 month.".into()
        } else {
            format!("Pays for itself in about {whole} months.")
        };
    }
    let years = (months / 12.0 * 10.0).round() / 10.0;
    format!("Pays for itself in about {years} years.")
}

pub fn balance_covers(balance_usd: f64, cost_usd: f64) -> bool {
    balance_usd.is_finite() && cost_usd.is_finite() && balance_usd + 1e-12 >= cost_usd
}

pub fn reserved_optimize_path(path: &str) -> bool {
    paths::is_namespace(path, paths::TRASH_PREFIX) || paths::is_namespace(path, paths::VERSIONS_PREFIX)
}

/// Rewrite planned files. Old objects are deleted only after every replacement
/// in that batch is uploaded, pinned, and readable.
pub async fn apply_optimize_plan(
    store: &dyn ObjectStore,
    catalog: &[ObjectRecord],
    plan: &OptimizePlan,
    progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
    cancel: &CancellationToken,
) -> Result<Vec<(ObjectRecord, ObjectRecord)>, StoreError> {
    if plan.nothing_to_do {
        return Ok(Vec::new());
    }
    let tmp = tempfile_dir()?;
    let result = apply_optimize_plan_in(store, catalog, plan, &tmp, progress, cancel).await;
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

async fn apply_optimize_plan_in(
    store: &dyn ObjectStore,
    catalog: &[ObjectRecord],
    plan: &OptimizePlan,
    tmp: &Path,
    progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
    cancel: &CancellationToken,
) -> Result<Vec<(ObjectRecord, ObjectRecord)>, StoreError> {
    let by_id: HashMap<&str, &ObjectRecord> = catalog
        .iter()
        .map(|row| (row.object_id.as_str(), row))
        .collect();
    let sizes: Vec<u64> = plan
        .files
        .iter()
        .map(|file| file.size.max(0) as u64)
        .collect();
    let batches = plan_upload_batches(&sizes);
    let total = plan.logical_bytes.max(1);
    let mut done = 0u64;
    let mut replaced = Vec::new();
    let pause = Arc::new(PauseGate::new());

    for batch in batches {
        if cancel.is_cancelled() {
            return Err(StoreError::Cancelled);
        }
        let indexes = match batch {
            crate::pack::UploadBatch::Single(index) => vec![index],
            crate::pack::UploadBatch::Packed(indexes) => indexes,
        };
        let mut downloaded: Vec<(OptimizeFile, ObjectRecord, PathBuf)> = Vec::new();
        for index in &indexes {
            let file = plan.files[*index].clone();
            let record = by_id
                .get(file.object_id.as_str())
                .copied()
                .cloned()
                .ok_or_else(|| StoreError::Message("Couldn't read a stored file. Try again.".into()))?;
            let dest = tmp.join(format!("{}-{}", downloaded.len(), sanitize(&file.object_id)));
            store
                .download(
                    &record,
                    &dest,
                    Arc::clone(&progress),
                    Arc::clone(&pause),
                    cancel,
                )
                .await?;
            downloaded.push((file, record, dest));
        }

        let packed_files: Vec<PackedFile> = downloaded
            .iter()
            .map(|(file, record, dest)| PackedFile {
                job_id: format!("optimize-{}", file.object_id),
                local: dest.clone(),
                meta: meta_from_record(record),
            })
            .collect();

        let uploaded = if packed_files.len() == 1 {
            vec![store
                .upload(
                    &packed_files[0].job_id,
                    &packed_files[0].local,
                    &packed_files[0].meta,
                    Arc::clone(&progress),
                    Arc::clone(&pause),
                    cancel,
                )
                .await?]
        } else {
            store
                .upload_packed(
                    &packed_files,
                    Arc::clone(&progress),
                    Arc::clone(&pause),
                    cancel,
                )
                .await?
        };

        if uploaded.len() != downloaded.len() {
            return Err(StoreError::Message(
                "Storage could not be optimized. Your files were left as they are.".into(),
            ));
        }

        for ((file, old, _), new) in downloaded.iter().zip(uploaded.iter()) {
            if !store.object_ready(&new.object_id, file.size.max(0) as u64).await? {
                return Err(StoreError::Message(
                    "Storage could not be optimized. Your files were left as they are.".into(),
                ));
            }
            if new.size != 0 && file.size != 0 && new.size != file.size {
                return Err(StoreError::Message(
                    "Storage could not be optimized. Your files were left as they are.".into(),
                ));
            }
            let _ = old;
        }

        // Every replacement in this batch is readable. Only now remove the old copies.
        for ((_, old, _), new) in downloaded.iter().zip(uploaded.into_iter()) {
            if old.object_id != new.object_id {
                store.delete(&old.object_id).await?;
            }
            done = done.saturating_add(old.size.max(0) as u64);
            progress(done.min(total), total);
            replaced.push((old.clone(), new));
        }
    }
    Ok(replaced)
}

fn meta_from_record(record: &ObjectRecord) -> FileMeta {
    FileMeta {
        name: paths::base_name(&record.remote_path).to_string(),
        path: record.remote_path.clone(),
        sha256: record.sha256.clone(),
        size: record.size,
        mode: "0644".into(),
        mtime: record
            .mtime
            .as_deref()
            .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
            .map(|stamp| stamp.with_timezone(&chrono::Utc))
            .unwrap_or_else(chrono::Utc::now),
        machine: String::new(),
        root: String::new(),
    }
}

fn sanitize(id: &str) -> String {
    id.chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect()
}

fn tempfile_dir() -> Result<PathBuf, StoreError> {
    let dir = std::env::temp_dir().join(format!(
        "tessera-optimize-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).map_err(|err| StoreError::Message(err.to_string()))?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::SlabSlice;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    const MB: i64 = 1024 * 1024;

    fn layout(path: &str, size: i64, id: &str, slabs: &[(&str, u32)]) -> ObjectLayout {
        ObjectLayout {
            object_id: id.into(),
            path: path.into(),
            size,
            sha256: format!("h-{id}"),
            slabs: slabs
                .iter()
                .map(|(slab, length)| SlabSlice {
                    id: (*slab).into(),
                    length: *length,
                })
                .collect(),
        }
    }

    #[test]
    fn separate_small_uploads_can_reclaim_whole_blocks() {
        let objects: Vec<_> = (1..=5)
            .map(|i| {
                layout(
                    &format!("folder-{i}/file.txt"),
                    MB,
                    &format!("obj{i}"),
                    &[(&format!("slab{i}"), MB as u32)],
                )
            })
            .collect();
        let plan = build_optimize_plan(&objects, OptimizeRates::default());
        assert!(!plan.nothing_to_do);
        assert_eq!(plan.files.len(), 5);
        assert_eq!(plan.stored_bytes_now, 5 * SLAB_BYTES);
        assert_eq!(plan.stored_bytes_after, SLAB_BYTES);
        assert_eq!(plan.saved_bytes, 4 * SLAB_BYTES);
        assert_eq!(plan.logical_bytes, 5 * MB as u64);
        let download = usd_for_bytes(plan.logical_bytes, LISTED_DOWNLOAD_USD_PER_TB);
        let upload = usd_for_bytes(SLAB_BYTES, LISTED_UPLOAD_USD_PER_TB);
        assert!((plan.cost_one_off_usd - (download + upload)).abs() < 1e-18);
        let monthly = usd_for_bytes(plan.saved_bytes, LISTED_STORAGE_USD_PER_TB_MONTH);
        assert!((plan.savings_per_month_usd - monthly).abs() < 1e-18);
        assert!(plan.payback_months > 0.0);
        assert!(payback_phrase(plan.payback_months).starts_with("Pays for itself"));
    }

    #[test]
    fn already_packed_files_need_no_rewrite() {
        let objects = vec![
            layout("a.txt", MB, "oa", &[("shared", MB as u32)]),
            layout("b.txt", MB, "ob", &[("shared", MB as u32)]),
            layout("c.txt", MB, "oc", &[("shared", MB as u32)]),
        ];
        let plan = build_optimize_plan(&objects, OptimizeRates::default());
        assert!(plan.nothing_to_do);
        assert_eq!(plan.reason, "Your storage is already optimized.");
    }

    #[test]
    fn a_tail_block_plus_a_small_file_can_pack() {
        let objects = vec![
            layout(
                "big.bin",
                50 * MB,
                "big",
                &[("full", SLAB_BYTES as u32), ("tail", (10 * MB) as u32)],
            ),
            layout("small.txt", MB, "small", &[("tiny", MB as u32)]),
        ];
        let plan = build_optimize_plan(&objects, OptimizeRates::default());
        assert!(!plan.nothing_to_do);
        assert_eq!(plan.stored_bytes_now, 3 * SLAB_BYTES);
        assert_eq!(plan.stored_bytes_after, 2 * SLAB_BYTES);
    }

    #[test]
    fn trash_and_earlier_copies_are_left_alone() {
        let objects = vec![
            layout(".tessera-trash/old.txt", MB, "ot", &[("st", MB as u32)]),
            layout(".tessera-versions/old.txt/1", MB, "ov", &[("sv", MB as u32)]),
            layout("live.txt", MB, "ol", &[("sl", MB as u32)]),
        ];
        let plan = build_optimize_plan(&objects, OptimizeRates::default());
        assert!(plan.nothing_to_do);
        assert_eq!(plan.files.len(), 1);
        assert_eq!(plan.files[0].path, "live.txt");
    }

    #[test]
    fn a_low_balance_cannot_cover_the_one_off_cost() {
        assert!(balance_covers(1.0, 0.0001));
        assert!(!balance_covers(0.000001, 0.01));
        assert!(!balance_covers(0.0, 0.01));
    }

    #[test]
    fn payback_wording_stays_plain() {
        assert_eq!(payback_phrase(2.0), "Pays for itself in about 2 months.");
        assert_eq!(payback_phrase(0.5), "Pays for itself in about 15 days.");
    }

    struct TrackStore {
        files: Mutex<HashMap<String, (ObjectRecord, Vec<u8>)>>,
        deletes: AtomicUsize,
        fail_upload: bool,
        uploaded: Mutex<Vec<String>>,
    }

    impl TrackStore {
        fn with_files(rows: Vec<(ObjectRecord, Vec<u8>)>) -> Self {
            Self {
                files: Mutex::new(rows.into_iter().map(|row| (row.0.object_id.clone(), row)).collect()),
                deletes: AtomicUsize::new(0),
                fail_upload: false,
                uploaded: Mutex::new(Vec::new()),
            }
        }
    }

    fn record(id: &str, path: &str, size: i64) -> ObjectRecord {
        ObjectRecord {
            object_id: id.into(),
            remote_path: path.into(),
            logical_path: path.into(),
            sha256: format!("h-{id}"),
            size,
            mtime: Some("2026-12-01T00:00:00Z".into()),
            remote_updated: "2026-12-01T00:00:00Z".into(),
            kind: crate::catalog::ObjectKind::File,
            version: 1,
            local_path: None,
            local_sha256: None,
            local_size: None,
            local_mtime: None,
        }
    }

    #[async_trait]
    impl ObjectStore for TrackStore {
        async fn upload(
            &self,
            _job_id: &str,
            local: &Path,
            meta: &FileMeta,
            progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
            _pause: Arc<PauseGate>,
            _cancel: &CancellationToken,
        ) -> Result<ObjectRecord, StoreError> {
            if self.fail_upload {
                return Err(StoreError::Message("upload failed".into()));
            }
            let bytes = std::fs::read(local).unwrap();
            progress(bytes.len() as u64, bytes.len() as u64);
            let mut next = record(&format!("new-{}", meta.path), &meta.path, meta.size);
            next.sha256 = meta.sha256.clone();
            self.uploaded.lock().unwrap().push(next.object_id.clone());
            self.files
                .lock()
                .unwrap()
                .insert(next.object_id.clone(), (next.clone(), bytes));
            Ok(next)
        }

        async fn download(
            &self,
            object: &ObjectRecord,
            dest: &Path,
            _progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
            _pause: Arc<PauseGate>,
            _cancel: &CancellationToken,
        ) -> Result<(), StoreError> {
            let bytes = self
                .files
                .lock()
                .unwrap()
                .get(&object.object_id)
                .map(|(_, bytes)| bytes.clone())
                .ok_or_else(|| StoreError::Message("missing".into()))?;
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).ok();
            }
            std::fs::write(dest, bytes).unwrap();
            Ok(())
        }

        async fn list_objects(&self) -> Result<Vec<ObjectRecord>, StoreError> {
            Ok(self
                .files
                .lock()
                .unwrap()
                .values()
                .map(|(row, _)| row.clone())
                .collect())
        }

        async fn object_present(&self, object_id: &str) -> Result<bool, StoreError> {
            Ok(self.files.lock().unwrap().contains_key(object_id))
        }

        async fn rewrite(
            &self,
            object: &ObjectRecord,
            _new_remote_path: &str,
        ) -> Result<ObjectRecord, StoreError> {
            Ok(object.clone())
        }

        async fn delete(&self, object_id: &str) -> Result<(), StoreError> {
            self.deletes.fetch_add(1, Ordering::SeqCst);
            self.files.lock().unwrap().remove(object_id);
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
    async fn old_objects_stay_when_the_packed_upload_fails() {
        let a = record("old-a", "a.txt", 4);
        let b = record("old-b", "b.txt", 4);
        let store = TrackStore {
            fail_upload: true,
            ..TrackStore::with_files(vec![
                (a.clone(), b"aaaa".to_vec()),
                (b.clone(), b"bbbb".to_vec()),
            ])
        };
        let plan = OptimizePlan {
            files: vec![
                OptimizeFile {
                    object_id: a.object_id.clone(),
                    path: a.remote_path.clone(),
                    size: a.size,
                    sha256: a.sha256.clone(),
                },
                OptimizeFile {
                    object_id: b.object_id.clone(),
                    path: b.remote_path.clone(),
                    size: b.size,
                    sha256: b.sha256.clone(),
                },
            ],
            stored_bytes_now: 2 * SLAB_BYTES,
            stored_bytes_after: SLAB_BYTES,
            saved_bytes: SLAB_BYTES,
            logical_bytes: 8,
            cost_one_off_usd: 0.01,
            savings_per_month_usd: 0.001,
            payback_months: 10.0,
            nothing_to_do: false,
            reason: String::new(),
        };
        let err = apply_optimize_plan(
            &store,
            &[a.clone(), b.clone()],
            &plan,
            Arc::new(|_, _| {}),
            &CancellationToken::new(),
        )
        .await
        .expect_err("upload should fail");
        assert!(err.to_string().contains("upload failed") || err.to_string().contains("left as they are"));
        assert_eq!(store.deletes.load(Ordering::SeqCst), 0);
        assert!(store.object_present("old-a").await.unwrap());
        assert!(store.object_present("old-b").await.unwrap());
    }

    #[tokio::test]
    async fn old_objects_are_removed_only_after_replacements_are_ready() {
        let a = record("old-a", "a.txt", 4);
        let b = record("old-b", "b.txt", 4);
        let store = TrackStore::with_files(vec![
            (a.clone(), b"aaaa".to_vec()),
            (b.clone(), b"bbbb".to_vec()),
        ]);
        let plan = OptimizePlan {
            files: vec![
                OptimizeFile {
                    object_id: a.object_id.clone(),
                    path: a.remote_path.clone(),
                    size: a.size,
                    sha256: a.sha256.clone(),
                },
                OptimizeFile {
                    object_id: b.object_id.clone(),
                    path: b.remote_path.clone(),
                    size: b.size,
                    sha256: b.sha256.clone(),
                },
            ],
            stored_bytes_now: 2 * SLAB_BYTES,
            stored_bytes_after: SLAB_BYTES,
            saved_bytes: SLAB_BYTES,
            logical_bytes: 8,
            cost_one_off_usd: 0.01,
            savings_per_month_usd: 0.001,
            payback_months: 10.0,
            nothing_to_do: false,
            reason: String::new(),
        };
        let replaced = apply_optimize_plan(
            &store,
            &[a.clone(), b.clone()],
            &plan,
            Arc::new(|_, _| {}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(replaced.len(), 2);
        assert_eq!(store.deletes.load(Ordering::SeqCst), 2);
        assert!(!store.object_present("old-a").await.unwrap());
        assert!(!store.object_present("old-b").await.unwrap());
        assert_eq!(store.uploaded.lock().unwrap().len(), 2);
    }
}
