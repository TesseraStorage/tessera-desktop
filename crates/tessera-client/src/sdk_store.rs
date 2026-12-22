//! [`ObjectStore`] implemented with the Tessera Rust SDK.
//! Ranged reads use `DownloadOptions.offset` and `length`, which fetch only
//! the slabs that cover that byte range.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use tessera_model::catalog::{classify, ObjectKind, ObjectRecord};
use tessera_model::metadata::{self, FileMeta};
use tessera_model::range_math::{self, ByteRange};
use tessera_model::store::{
    CatalogPage, CatalogPageFn, ObjectLayout, PackedFile, SlabSlice, SyncBatch,
};
use tessera_model::{ObjectStore, PauseGate, RangeSource, StoreError};
use tessera_storage::{
    DownloadOptions, Object, ObjectsCursor, PackedUploadOptions, Sdk, UploadOptions, UploadPace,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use crate::identity::{connect_sdk, ClientError};
use crate::io::GatedReader;

pub struct SdkStore {
    sdk: Sdk,
    /// Identity used to open a fresh session for each upload. Each session
    /// has its own host list and its own record of which hosts have failed,
    /// so a later upload does not inherit a previous failure.
    upload_identity: Option<UploadIdentity>,
    /// Hosts that have accepted a piece, kept separately for each upload.
    /// Rounded so a busy region is one dot. Recording this does not wait on
    /// the network. A dismissed upload stops accepting new dots.
    places: Arc<Mutex<PlaceBook>>,
}

/// One place on the map, and how many pieces have landed there.
#[derive(Debug, Clone, PartialEq)]
pub struct HostPlace {
    pub latitude: f64,
    pub longitude: f64,
    pub pieces: u32,
}

/// Places for every upload still on the list, plus the attempt each one is on.
#[derive(Debug, Default)]
struct PlaceBook {
    by_job: HashMap<String, HashMap<(i32, i32), HostPlace>>,
    /// Bumped when an upload starts or its row is dismissed, so a late piece
    /// from the previous attempt is not drawn.
    generation: HashMap<String, u64>,
    dropped: HashSet<String>,
}

struct UploadIdentity {
    app_id: String,
    app_key: [u8; 32],
}

impl SdkStore {
    pub fn new(sdk: Sdk) -> Self {
        Self {
            sdk,
            upload_identity: None,
            places: Arc::new(Mutex::new(PlaceBook::default())),
        }
    }

    /// Each upload connects its own session so its host list cannot be
    /// replaced by another upload running at the same time.
    pub fn with_isolated_uploads(sdk: Sdk, app_id: impl Into<String>, app_key: [u8; 32]) -> Self {
        Self {
            sdk,
            upload_identity: Some(UploadIdentity {
                app_id: app_id.into(),
                app_key,
            }),
            places: Arc::new(Mutex::new(PlaceBook::default())),
        }
    }

    /// Where this upload's pieces have been stored. Empty after the row is dismissed.
    pub fn places_for(&self, job_id: &str) -> Vec<HostPlace> {
        let places = self.places.lock().unwrap_or_else(|err| err.into_inner());
        let Some(job) = places.by_job.get(job_id) else {
            return Vec::new();
        };
        let mut out: Vec<_> = job.values().cloned().collect();
        out.sort_by(|a, b| {
            a.latitude
                .partial_cmp(&b.latitude)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(
                    a.longitude
                        .partial_cmp(&b.longitude)
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
        });
        out
    }

    /// Drop this upload's dots. A piece that lands afterwards is ignored.
    pub fn forget_places(&self, job_id: &str) {
        let mut places = self.places.lock().unwrap_or_else(|err| err.into_inner());
        places.by_job.remove(job_id);
        places.dropped.insert(job_id.to_string());
        let generation = places.generation.entry(job_id.to_string()).or_insert(0);
        *generation = generation.saturating_add(1);
    }

    async fn upload_session(&self) -> Result<Sdk, StoreError> {
        let Some(identity) = &self.upload_identity else {
            return Ok(self.sdk.clone());
        };
        connect_sdk(&identity.app_id, &identity.app_key)
            .await
            .map_err(|err| StoreError::Message(err.to_string()))
    }

    pub fn sdk(&self) -> &Sdk {
        &self.sdk
    }

    async fn read_events(&self, start: Option<ObjectsCursor>) -> Result<EventPage, StoreError> {
        let mut live: HashMap<String, (ObjectRecord, DateTime<Utc>)> = HashMap::new();
        let mut deleted: HashMap<String, DateTime<Utc>> = HashMap::new();
        let mut mark = start
            .as_ref()
            .map(|cursor| cursor_token(cursor.after, &cursor.id));
        let last = for_each_listing_page(
            start,
            |cursor| {
                let sdk = self.sdk.clone();
                async move { sdk.object_events(cursor, Some(100)).await }
            },
            |_, events| {
                if let Some(event) = events.last() {
                    mark = Some(cursor_token(event.updated_at, &event.id));
                }
                fold_listing_events(events, &mut live, &mut deleted);
                Ok(())
            },
        )
        .await?;
        if last.is_some() {
            mark = last;
        }
        let settled = settle_listing(live, deleted);
        Ok(EventPage {
            live: settled.live,
            deleted: settled.deleted,
            cursor: mark,
        })
    }
}

#[async_trait]
impl ObjectStore for SdkStore {
    async fn upload(
        &self,
        job_id: &str,
        local: &Path,
        meta: &FileMeta,
        progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
        pause: Arc<PauseGate>,
        cancel: &CancellationToken,
    ) -> Result<ObjectRecord, StoreError> {
        let encoded =
            metadata::encode_metadata(meta).map_err(|err| StoreError::Message(err.to_string()))?;
        let file = tokio::fs::File::open(local)
            .await
            .map_err(|err| StoreError::Message(err.to_string()))?;
        let total = std::fs::metadata(local).map(|m| m.len()).unwrap_or(0);
        let reader = GatedReader::new(file, Arc::clone(&pause), cancel.clone(), total, progress);
        let session = self.upload_session().await?;
        let last_shard = Arc::new(AtomicU64::new(mono_ms()));
        let shard_clock = Arc::clone(&last_shard);
        let places = Arc::clone(&self.places);
        let generation = begin_places(&places, job_id);
        let job_id = job_id.to_string();
        let pace = Arc::new(UploadPace::new());
        let options = UploadOptions::default()
            .with_pace(Arc::clone(&pace))
            .on_shard_uploaded(move |progress| {
                shard_clock.store(mono_ms(), Ordering::Relaxed);
                note_place(
                    &places,
                    &job_id,
                    generation,
                    progress.latitude,
                    progress.longitude,
                );
            });
        let uploading = session.clone();
        let object = with_stall(None, Some(pace), &pause, cancel, &last_shard, async move {
            uploading
                .upload(Object::new(Some(encoded)), reader, options)
                .await
                .map_err(upload_err)
        })
        .await?;
        // Each save request can take up to two minutes, and a short outage is
        // retried for about three minutes. This bound covers both.
        match tokio::time::timeout(Duration::from_secs(360), session.pin_object(&object)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return Err(upload_err(err)),
            Err(_) => {
                return Err(StoreError::Message(
                    "The upload stalled before it could finish. Try again.".into(),
                ))
            }
        }
        Ok(record_from_object(&object, &meta.path, Utc::now()))
    }

    async fn download(
        &self,
        object: &ObjectRecord,
        dest: &Path,
        progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
        pause: Arc<PauseGate>,
        cancel: &CancellationToken,
    ) -> Result<(), StoreError> {
        let remote = self
            .sdk
            .object(&parse_id(&object.object_id)?)
            .await
            .map_err(store_err)?;
        let mut opts = DownloadOptions::default();
        opts.offset = 0;
        opts.length = None;
        let mut download = self.sdk.download(&remote, opts).await.map_err(store_err)?;
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent).await.ok();
        }
        let mut file = tokio::fs::File::create(dest)
            .await
            .map_err(|err| StoreError::Message(err.to_string()))?;
        let mut buf = vec![0u8; 64 * 1024];
        let total = remote.size().max(object.size.max(0) as u64);
        let mut done = 0u64;
        loop {
            pause.wait_if_paused(cancel).await;
            if cancel.is_cancelled() {
                return Err(StoreError::Cancelled);
            }
            let n = download.read(&mut buf).await.map_err(store_err)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])
                .await
                .map_err(|err| StoreError::Message(err.to_string()))?;
            done += n as u64;
            progress(done, total);
        }
        file.flush().await.ok();
        Ok(())
    }

    async fn list_objects(&self) -> Result<Vec<ObjectRecord>, StoreError> {
        Ok(self.read_events(None).await?.live)
    }

    async fn sync_catalog(&self, cursor: Option<String>) -> Result<SyncBatch, StoreError> {
        let start = match cursor.as_deref() {
            Some(token) => match parse_cursor(token) {
                Some(cursor) => Some(cursor),
                None => None,
            },
            None => None,
        };
        let full = cursor.is_none() || start.is_none() && cursor.is_some();
        let page = self.read_events(start).await?;
        if full {
            Ok(SyncBatch {
                replace: Some(page.live),
                upserts: Vec::new(),
                deleted: Vec::new(),
                cursor: page.cursor,
            })
        } else {
            Ok(SyncBatch {
                replace: None,
                upserts: page.live,
                deleted: page.deleted,
                cursor: page.cursor.or(cursor),
            })
        }
    }

    async fn stream_catalog(
        &self,
        cursor: Option<String>,
        on_page: CatalogPageFn,
    ) -> Result<Option<String>, StoreError> {
        let start = match cursor.as_deref() {
            Some(token) => parse_cursor(token),
            None => None,
        };
        let full = cursor.as_deref().map(str::trim).unwrap_or("").is_empty()
            || (cursor.is_some() && start.is_none());
        let mut mark = start
            .as_ref()
            .map(|cursor| cursor_token(cursor.after, &cursor.id))
            .or(cursor.clone());
        let mut loaded = 0usize;
        let mut live: HashMap<String, (ObjectRecord, DateTime<Utc>)> = HashMap::new();
        let mut deleted: HashMap<String, DateTime<Utc>> = HashMap::new();
        let finished = for_each_listing_page(
            start,
            |next| {
                let sdk = self.sdk.clone();
                async move { sdk.object_events(next, Some(100)).await }
            },
            |page, events| {
                fold_listing_events(events, &mut live, &mut deleted);
                let settled = settle_listing(live.clone(), deleted.clone());
                if let Some(last) = events.last() {
                    mark = Some(cursor_token(last.updated_at, &last.id));
                }
                loaded = settled.live.len();
                on_page(CatalogPage {
                    upserts: settled.live,
                    deleted: settled.deleted,
                    cursor: mark.clone(),
                    page,
                    loaded,
                    done: false,
                    full,
                })
            },
        )
        .await?;
        Ok(finished.or(mark).or(cursor))
    }

    async fn rewrite(
        &self,
        object: &ObjectRecord,
        new_remote_path: &str,
    ) -> Result<ObjectRecord, StoreError> {
        let mut remote = self
            .sdk
            .object(&parse_id(&object.object_id)?)
            .await
            .map_err(store_err)?;
        let meta = FileMeta {
            name: tessera_model::paths::base_name(new_remote_path).to_string(),
            path: new_remote_path.to_string(),
            sha256: object.sha256.clone(),
            size: object.size,
            mode: String::new(),
            mtime: Utc::now(),
            machine: String::new(),
            root: String::new(),
        };
        remote.metadata =
            metadata::encode_metadata(&meta).map_err(|err| StoreError::Message(err.to_string()))?;
        self.sdk
            .update_object_metadata(&remote)
            .await
            .map_err(store_err)?;
        Ok(record_from_object(&remote, new_remote_path, Utc::now()))
    }

    async fn delete(&self, object_id: &str) -> Result<(), StoreError> {
        // Keep the client text. The queue retries a short failure and checks
        // whether the file is already gone before it chooses a sentence.
        self.sdk
            .delete_object(&parse_id(object_id)?)
            .await
            .map_err(|err| StoreError::Message(err.to_string()))
    }

    async fn object_present(&self, object_id: &str) -> Result<bool, StoreError> {
        match self.sdk.object(&parse_id(object_id)?).await {
            Ok(_) => Ok(true),
            Err(err) if tessera_model::store::delete_already_gone(&err.to_string()) => Ok(false),
            Err(err) => Err(StoreError::Message(err.to_string())),
        }
    }

    async fn open_source(&self, object: &ObjectRecord) -> Result<Arc<dyn RangeSource>, StoreError> {
        let remote = self
            .sdk
            .object(&parse_id(&object.object_id)?)
            .await
            .map_err(store_err)?;
        Ok(Arc::new(SdkSource {
            sdk: self.sdk.clone(),
            object: remote,
        }))
    }

    async fn upload_packed(
        &self,
        files: &[PackedFile],
        progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
        pause: Arc<PauseGate>,
        cancel: &CancellationToken,
    ) -> Result<Vec<ObjectRecord>, StoreError> {
        if files.len() < 2 {
            let mut out = Vec::new();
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
            return Ok(out);
        }
        let session = self.upload_session().await?;
        let last_shard = Arc::new(AtomicU64::new(mono_ms()));
        let shard_clock = Arc::clone(&last_shard);
        let places = Arc::clone(&self.places);
        let generations: Vec<(String, u64)> = files
            .iter()
            .map(|file| (file.job_id.clone(), begin_places(&places, &file.job_id)))
            .collect();
        let options = PackedUploadOptions {
            shard_uploaded: Some(Arc::new(move |progress| {
                shard_clock.store(mono_ms(), Ordering::Relaxed);
                for (job_id, generation) in &generations {
                    note_place(
                        &places,
                        job_id,
                        *generation,
                        progress.latitude,
                        progress.longitude,
                    );
                }
            })),
            ..PackedUploadOptions::default()
        };
        let total: u64 = files
            .iter()
            .map(|file| std::fs::metadata(&file.local).map(|m| m.len()).unwrap_or(0))
            .sum();
        let packed_session = session.clone();
        let packed = with_stall(None, None, &pause, cancel, &last_shard, async move {
            packed_session
                .upload_packed(options)
                .await
                .map_err(upload_err)
        })
        .await?;
        let mut packed = packed;
        let mut done = 0u64;
        for file in files {
            pause.wait_if_paused(cancel).await;
            if cancel.is_cancelled() {
                return Err(StoreError::Cancelled);
            }
            let raw = tokio::fs::File::open(&file.local)
                .await
                .map_err(|err| StoreError::Message(err.to_string()))?;
            let size = std::fs::metadata(&file.local).map(|m| m.len()).unwrap_or(0);
            let reader = GatedReader::new(
                raw,
                Arc::clone(&pause),
                cancel.clone(),
                size,
                Arc::new({
                    let progress = Arc::clone(&progress);
                    move |part, _| progress(done + part, total)
                }),
            );
            packed.add(reader).await.map_err(upload_err)?;
            done = done.saturating_add(size);
            progress(done, total);
        }
        let objects = packed.finalize().await.map_err(upload_err)?;
        if objects.len() != files.len() {
            return Err(StoreError::Message(
                "The upload could not finish. Try again.".into(),
            ));
        }
        let mut records = Vec::with_capacity(files.len());
        for (mut object, file) in objects.into_iter().zip(files.iter()) {
            object.metadata = metadata::encode_metadata(&file.meta)
                .map_err(|err| StoreError::Message(err.to_string()))?;
            match tokio::time::timeout(Duration::from_secs(360), session.pin_object(&object)).await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => return Err(upload_err(err)),
                Err(_) => {
                    return Err(StoreError::Message(
                        "The upload stalled before it could finish. Try again.".into(),
                    ))
                }
            }
            records.push(record_from_object(&object, &file.meta.path, Utc::now()));
        }
        Ok(records)
    }

    async fn list_layouts(&self) -> Result<Vec<ObjectLayout>, StoreError> {
        let mut live: HashMap<String, (ObjectLayout, DateTime<Utc>)> = HashMap::new();
        let mut deleted: HashMap<String, DateTime<Utc>> = HashMap::new();
        let events = collect_listing_pages(None, |cursor| {
            let sdk = self.sdk.clone();
            async move { sdk.object_events(cursor, Some(100)).await }
        })
        .await?;
        for event in &events {
            let id = hash_hex(&event.id);
            if event.deleted || event.object.is_none() {
                deleted
                    .entry(id)
                    .and_modify(|t| {
                        if event.updated_at > *t {
                            *t = event.updated_at;
                        }
                    })
                    .or_insert(event.updated_at);
                continue;
            }
            let Some(object) = &event.object else {
                continue;
            };
            let path = match metadata::decode_metadata(&object.metadata) {
                Ok(meta) if !meta.path.is_empty() => meta.path.replace('\\', "/"),
                _ => continue,
            };
            let meta = metadata::decode_metadata(&object.metadata).ok();
            let layout = ObjectLayout {
                object_id: id.clone(),
                path,
                size: meta
                    .as_ref()
                    .map(|m| m.size)
                    .unwrap_or(object.size() as i64),
                sha256: meta.as_ref().map(|m| m.sha256.clone()).unwrap_or_default(),
                machine: meta.as_ref().map(|m| m.machine.clone()).unwrap_or_default(),
                root: meta.map(|m| m.root).unwrap_or_default(),
                slabs: object
                    .slabs()
                    .iter()
                    .map(|slab| SlabSlice {
                        id: hash_hex(&slab.digest()),
                        length: slab.length,
                    })
                    .collect(),
            };
            match live.get(&id) {
                Some((_, prev)) if *prev > event.updated_at => {}
                _ => {
                    live.insert(id, (layout, event.updated_at));
                }
            }
        }
        let live = live
            .into_iter()
            .filter(|(id, (_, updated))| deleted.get(id).map(|t| *t < *updated).unwrap_or(true))
            .map(|(_, row)| row)
            .collect();
        Ok(tessera_model::newest_layouts_by_path(live))
    }

    async fn object_ready(&self, object_id: &str, expected_size: u64) -> Result<bool, StoreError> {
        match self.sdk.object(&parse_id(object_id)?).await {
            Ok(object) => {
                let size = object.size();
                if expected_size == 0 {
                    Ok(size == 0 || size == 1)
                } else {
                    Ok(size == expected_size)
                }
            }
            Err(err) if tessera_model::store::delete_already_gone(&err.to_string()) => Ok(false),
            Err(err) => Err(StoreError::Message(err.to_string())),
        }
    }
}

struct SdkSource {
    sdk: Sdk,
    object: Object,
}

#[async_trait]
impl RangeSource for SdkSource {
    fn len(&self) -> u64 {
        self.object.size()
    }

    fn bounds(&self) -> Vec<u64> {
        let lengths: Vec<u64> = self
            .object
            .slabs()
            .iter()
            .map(|slab| slab.length as u64)
            .collect();
        if lengths.is_empty() {
            range_math::bounds_for_len(self.len(), tessera_model::paths::SLAB_BYTES)
        } else {
            range_math::bounds_from_lengths(&lengths)
        }
    }

    async fn read_slab(
        &self,
        index: usize,
        cancel: &CancellationToken,
    ) -> Result<Bytes, tessera_model::source::SourceError> {
        let bounds = self.bounds();
        let span = range_math::slab_span(&bounds, index)
            .ok_or(tessera_model::source::SourceError::MissingSlab(index))?;
        let sdk = self.sdk.clone();
        let object = self.object.clone();
        let cancel = cancel.clone();
        let read = async move { read_span(&sdk, &object, span).await };
        tokio::select! {
            _ = cancel.cancelled() => Err(tessera_model::source::SourceError::Cancelled),
            result = read => result,
        }
    }

    async fn read_range(
        &self,
        range: tessera_model::range_math::ByteRange,
        cancel: &CancellationToken,
    ) -> Result<Bytes, tessera_model::source::SourceError> {
        if range.is_empty() {
            return Ok(Bytes::new());
        }
        let sdk = self.sdk.clone();
        let object = self.object.clone();
        let cancel = cancel.clone();
        let read = async move { read_span(&sdk, &object, range).await };
        tokio::select! {
            _ = cancel.cancelled() => Err(tessera_model::source::SourceError::Cancelled),
            result = read => result,
        }
    }
}

async fn read_span(
    sdk: &Sdk,
    object: &Object,
    span: ByteRange,
) -> Result<Bytes, tessera_model::source::SourceError> {
    let mut opts = DownloadOptions::default();
    opts.offset = span.start;
    opts.length = Some(span.len());
    let mut download = sdk
        .download(object, opts)
        .await
        .map_err(|err| tessera_model::source::SourceError::Other(err.to_string()))?;
    let mut buf = Vec::new();
    download
        .read_to_end(&mut buf)
        .await
        .map_err(|err| tessera_model::source::SourceError::Other(err.to_string()))?;
    Ok(Bytes::from(buf))
}

fn record_from_object(object: &Object, path: &str, updated: DateTime<Utc>) -> ObjectRecord {
    record_from_parts(hash_hex(&object.id()), path, object, updated)
}

fn record_from_parts(
    id: String,
    path: &str,
    object: &Object,
    updated: DateTime<Utc>,
) -> ObjectRecord {
    let meta = metadata::decode_metadata(&object.metadata).ok();
    let (kind, logical) = classify(path);
    ObjectRecord {
        object_id: id,
        remote_path: path.to_string(),
        logical_path: logical,
        sha256: meta.as_ref().map(|m| m.sha256.clone()).unwrap_or_default(),
        size: meta
            .as_ref()
            .map(|m| m.size)
            .unwrap_or(object.size() as i64),
        mtime: meta.as_ref().map(|m| metadata::format_mtime(m.mtime)),
        remote_updated: updated.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        kind: if meta.is_some() {
            kind
        } else {
            ObjectKind::File
        },
        version: 1,
        local_path: None,
        local_sha256: None,
        local_size: None,
        local_mtime: None,
    }
}

fn parse_id(hex_str: &str) -> Result<tessera_storage::Hash256, StoreError> {
    let bytes = hex::decode(hex_str.trim()).map_err(|err| StoreError::Message(err.to_string()))?;
    if bytes.len() != 32 {
        return Err(StoreError::Message("invalid object id".into()));
    }
    let mut array = [0u8; 32];
    array.copy_from_slice(&bytes);
    Ok(tessera_storage::Hash256::new(array))
}

fn hash_hex(hash: &tessera_storage::Hash256) -> String {
    hex::encode(AsRef::<[u8]>::as_ref(hash))
}

struct EventPage {
    live: Vec<ObjectRecord>,
    deleted: Vec<String>,
    cursor: Option<String>,
}

fn cursor_token(updated_at: DateTime<Utc>, id: &tessera_storage::Hash256) -> String {
    format!(
        "{} {}",
        updated_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        hash_hex(id)
    )
}

fn parse_cursor(token: &str) -> Option<ObjectsCursor> {
    let (stamp, id) = token.rsplit_once(' ')?;
    let after = DateTime::parse_from_rfc3339(stamp)
        .ok()?
        .with_timezone(&Utc);
    let id = parse_id(id).ok()?;
    Some(ObjectsCursor { after, id })
}

fn begin_places(places: &Mutex<PlaceBook>, job_id: &str) -> u64 {
    let mut places = places.lock().unwrap_or_else(|err| err.into_inner());
    places.dropped.remove(job_id);
    places.by_job.insert(job_id.to_string(), HashMap::new());
    let generation = places.generation.entry(job_id.to_string()).or_insert(0);
    *generation = generation.saturating_add(1);
    *generation
}

fn note_place(
    places: &Mutex<PlaceBook>,
    job_id: &str,
    generation: u64,
    latitude: f64,
    longitude: f64,
) {
    if !latitude.is_finite() || !longitude.is_finite() || (latitude == 0.0 && longitude == 0.0) {
        return;
    }
    let key = (
        (latitude * 10.0).round() as i32,
        (longitude * 10.0).round() as i32,
    );
    let mut places = places.lock().unwrap_or_else(|err| err.into_inner());
    if places.dropped.contains(job_id) || places.generation.get(job_id) != Some(&generation) {
        return;
    }
    let job = places.by_job.entry(job_id.to_string()).or_default();
    let entry = job.entry(key).or_insert(HostPlace {
        latitude,
        longitude,
        pieces: 0,
    });
    entry.pieces = entry.pieces.saturating_add(1);
}

/// How long a write may run before the transfer treats silence as a stall.
/// A slow link is allowed about twice the current write deadline, plus a
/// short margin. Writes that are still running do not count as silence.
const STALL_MARGIN: Duration = Duration::from_secs(30);

fn stall_budget(write_timeout: Duration) -> Duration {
    write_timeout.saturating_mul(2) + STALL_MARGIN
}

/// True when nothing has finished and no write has been running for longer
/// than the current write is allowed to take.
fn upload_has_stalled(
    shard_quiet: Duration,
    write_quiet: Duration,
    writes_active: bool,
    write_timeout: Duration,
) -> bool {
    if writes_active {
        return false;
    }
    let budget = stall_budget(write_timeout);
    shard_quiet > budget && write_quiet > budget
}

fn mono_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

async fn with_stall<T, F>(
    fixed: Option<Duration>,
    pace: Option<Arc<UploadPace>>,
    pause: &PauseGate,
    cancel: &CancellationToken,
    last_progress: &AtomicU64,
    work: F,
) -> Result<T, StoreError>
where
    F: Future<Output = Result<T, StoreError>>,
{
    let tick_every = match fixed {
        Some(limit) if limit <= Duration::from_secs(5) => {
            (limit / 4).max(Duration::from_millis(20))
        }
        _ => Duration::from_secs(1),
    };
    let mut tick = tokio::time::interval(tick_every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    let last_write = AtomicU64::new(mono_ms());
    tokio::pin!(work);
    loop {
        tokio::select! {
            biased;
            result = &mut work => return result,
            _ = cancel.cancelled() => return Err(StoreError::Cancelled),
            _ = tick.tick() => {
                let now = mono_ms();
                if pause.is_paused() {
                    last_progress.store(now, Ordering::Relaxed);
                    last_write.store(now, Ordering::Relaxed);
                    continue;
                }
                if let Some(pace) = &pace {
                    let active = pace.writes_active();
                    if active {
                        last_write.store(now, Ordering::Relaxed);
                    }
                    let shard_quiet = Duration::from_millis(
                        now.saturating_sub(last_progress.load(Ordering::Relaxed)),
                    );
                    let write_quiet = Duration::from_millis(
                        now.saturating_sub(last_write.load(Ordering::Relaxed)),
                    );
                    if upload_has_stalled(shard_quiet, write_quiet, active, pace.write_timeout()) {
                        return Err(StoreError::Message(
                            "The upload stalled before it could finish. Try again.".into(),
                        ));
                    }
                } else if let Some(limit) = fixed {
                    let quiet = now.saturating_sub(last_progress.load(Ordering::Relaxed));
                    if quiet > limit.as_millis() as u64 {
                        return Err(StoreError::Message(
                            "The upload stalled before it could finish. Try again.".into(),
                        ));
                    }
                }
            }
        }
    }
}

fn upload_err(err: impl ToString) -> StoreError {
    let text = err.to_string();
    if text.to_lowercase().contains("cancel") {
        StoreError::Cancelled
    } else {
        StoreError::remote(tessera_model::store::plain_upload_error(&text), text)
    }
}

fn list_err(err: impl ToString) -> StoreError {
    let text = err.to_string();
    StoreError::remote(tessera_model::store::plain_list_error(&text), text)
}

/// Collect listing pages. A failure on any page is an error, never a partial list.
async fn collect_listing_pages<E, Fetch, Fut>(
    start: Option<ObjectsCursor>,
    fetch: Fetch,
) -> Result<Vec<tessera_storage::ObjectEvent>, StoreError>
where
    E: ToString,
    Fetch: FnMut(Option<ObjectsCursor>) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<tessera_storage::ObjectEvent>, E>>,
{
    let mut all = Vec::new();
    for_each_listing_page(start, fetch, |_, events| {
        all.extend(events.iter().cloned());
        Ok(())
    })
    .await?;
    Ok(all)
}

/// Hand each listing page over as soon as it arrives. The saved cursor is
/// the caller's job, and only after this returns on the final empty page.
async fn for_each_listing_page<E, Fetch, Fut, OnPage>(
    start: Option<ObjectsCursor>,
    mut fetch: Fetch,
    mut on_page: OnPage,
) -> Result<Option<String>, StoreError>
where
    E: ToString,
    Fetch: FnMut(Option<ObjectsCursor>) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<tessera_storage::ObjectEvent>, E>>,
    OnPage: FnMut(usize, &[tessera_storage::ObjectEvent]) -> Result<(), StoreError>,
{
    let mut cursor_after = start.as_ref().map(|cursor| cursor.after);
    let mut cursor_id = start.as_ref().map(|cursor| cursor.id);
    let mut mark = start
        .as_ref()
        .map(|cursor| cursor_token(cursor.after, &cursor.id));
    let mut page = 0usize;
    loop {
        let cursor = match (cursor_after, cursor_id) {
            (Some(after), Some(id)) => Some(ObjectsCursor { after, id }),
            _ => None,
        };
        let events = fetch(cursor).await.map_err(list_err)?;
        if events.is_empty() {
            break;
        }
        let last = events.last().unwrap();
        if cursor_after == Some(last.updated_at) && cursor_id == Some(last.id) {
            break;
        }
        cursor_after = Some(last.updated_at);
        cursor_id = Some(last.id);
        mark = Some(cursor_token(last.updated_at, &last.id));
        page += 1;
        on_page(page, &events)?;
    }
    Ok(mark)
}

fn fold_listing_events(
    events: &[tessera_storage::ObjectEvent],
    live: &mut HashMap<String, (ObjectRecord, DateTime<Utc>)>,
    deleted: &mut HashMap<String, DateTime<Utc>>,
) {
    for event in events {
        let id = hash_hex(&event.id);
        if event.deleted || event.object.is_none() {
            deleted
                .entry(id)
                .and_modify(|t| {
                    if event.updated_at > *t {
                        *t = event.updated_at;
                    }
                })
                .or_insert(event.updated_at);
            continue;
        }
        let Some(object) = &event.object else {
            continue;
        };
        let path = match metadata::decode_metadata(&object.metadata) {
            Ok(meta) if !meta.path.is_empty() => meta.path.replace('\\', "/"),
            _ => continue,
        };
        let record = record_from_parts(id.clone(), &path, object, event.updated_at);
        match live.get(&id) {
            Some((_, prev)) if *prev > event.updated_at => {}
            _ => {
                live.insert(id, (record, event.updated_at));
            }
        }
    }
}

fn settle_listing(
    live: HashMap<String, (ObjectRecord, DateTime<Utc>)>,
    deleted: HashMap<String, DateTime<Utc>>,
) -> EventPage {
    let deleted_ids: Vec<String> = deleted
        .iter()
        .filter(|(id, at)| {
            live.get(*id)
                .map(|(_, updated)| *at >= updated)
                .unwrap_or(true)
        })
        .map(|(id, _)| id.clone())
        .collect();
    let live = live
        .into_iter()
        .filter(|(id, (_, updated))| deleted.get(id).map(|t| *t < *updated).unwrap_or(true))
        .map(|(_, (record, _))| record)
        .collect();
    EventPage {
        live,
        deleted: deleted_ids,
        cursor: None,
    }
}

fn store_err(err: impl ToString) -> StoreError {
    let text = err.to_string();
    if text.to_lowercase().contains("cancel") {
        StoreError::Cancelled
    } else {
        StoreError::remote(tessera_model::plain_window_error(&text), text)
    }
}

impl From<ClientError> for StoreError {
    fn from(err: ClientError) -> Self {
        let text = err.to_string();
        StoreError::remote(tessera_model::plain_window_error(&text), text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_quiet_upload_stops_instead_of_hanging() {
        let pause = PauseGate::new();
        let cancel = CancellationToken::new();
        let last = AtomicU64::new(mono_ms());
        let err = with_stall(
            Some(Duration::from_millis(80)),
            None,
            &pause,
            &cancel,
            &last,
            async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(())
            },
        )
        .await
        .expect_err("stall");
        assert_eq!(
            err.to_string(),
            "The upload stalled before it could finish. Try again."
        );
    }

    #[tokio::test]
    async fn pause_does_not_count_as_a_stall() {
        let pause = PauseGate::new();
        pause.pause();
        let cancel = CancellationToken::new();
        let last = AtomicU64::new(mono_ms().saturating_sub(10_000));
        let result = tokio::time::timeout(
            Duration::from_millis(200),
            with_stall(
                Some(Duration::from_millis(50)),
                None,
                &pause,
                &cancel,
                &last,
                async {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    Ok::<_, StoreError>(())
                },
            ),
        )
        .await;
        assert!(result.is_err(), "a paused upload should keep waiting");
    }

    #[test]
    fn a_slow_write_that_is_still_running_is_not_a_stall() {
        let timeout = Duration::from_secs(90);
        assert!(!upload_has_stalled(
            Duration::from_secs(600),
            Duration::from_secs(600),
            true,
            timeout,
        ));
        assert!(!upload_has_stalled(
            Duration::from_secs(200),
            Duration::from_secs(200),
            false,
            timeout,
        ));
        assert!(upload_has_stalled(
            Duration::from_secs(211),
            Duration::from_secs(211),
            false,
            timeout,
        ));
        // A write that is allowed several minutes must not trip the old
        // three-minute silence rule while it is still within its budget.
        assert!(!upload_has_stalled(
            Duration::from_secs(400),
            Duration::from_secs(400),
            false,
            Duration::from_secs(450),
        ));
        assert!(upload_has_stalled(
            Duration::from_secs(1_000),
            Duration::from_secs(1_000),
            false,
            Duration::from_secs(450),
        ));
        assert!(!upload_has_stalled(
            Duration::from_secs(1_000),
            Duration::from_secs(1),
            false,
            timeout,
        ));
    }

    #[test]
    fn places_stay_with_the_upload_that_stored_them() {
        let book = Mutex::new(PlaceBook::default());
        let first = begin_places(&book, "job-a");
        let second = begin_places(&book, "job-b");
        note_place(&book, "job-a", first, 40.71, -74.01);
        note_place(&book, "job-a", first, 40.74, -74.0);
        note_place(&book, "job-b", second, 35.68, 139.69);
        note_place(&book, "job-a", first, 0.0, 0.0);

        let store_a = {
            let places = book.lock().unwrap();
            let mut out: Vec<_> = places
                .by_job
                .get("job-a")
                .unwrap()
                .values()
                .cloned()
                .collect();
            out.sort_by_key(|place| place.pieces);
            out
        };
        assert_eq!(store_a.len(), 1);
        assert_eq!(store_a[0].pieces, 2);
        assert_eq!(book.lock().unwrap().by_job.get("job-b").unwrap().len(), 1);

        let stale = first;
        let again = begin_places(&book, "job-a");
        note_place(&book, "job-a", stale, 48.8, 2.3);
        note_place(&book, "job-a", again, 51.5, -0.1);
        assert_eq!(book.lock().unwrap().by_job.get("job-a").unwrap().len(), 1);

        let mut places = book.lock().unwrap();
        places.by_job.remove("job-a");
        places.dropped.insert("job-a".into());
        let generation = places.generation.entry("job-a".into()).or_insert(0);
        *generation = generation.saturating_add(1);
        drop(places);
        note_place(&book, "job-a", again, 41.9, 12.5);
        assert!(book.lock().unwrap().by_job.get("job-a").is_none());
    }

    #[test]
    fn listing_errors_keep_the_raw_status() {
        let err = list_err("app error: indexd responded with an error: HTTP 401 expired");
        assert_eq!(err.to_string(), tessera_model::store::LIST_FAILED_MESSAGE);
        assert!(err.is_auth());
        assert!(err.raw().contains("HTTP 401"));
    }

    fn fake_event(n: u8) -> tessera_storage::ObjectEvent {
        let mut id = [0u8; 32];
        id[31] = n;
        tessera_storage::ObjectEvent {
            id: tessera_storage::Hash256::new(id),
            deleted: true,
            updated_at: Utc::now(),
            object: None,
        }
    }

    #[tokio::test]
    async fn a_failed_later_page_is_not_returned_as_a_partial_list() {
        let mut calls = 0u8;
        let err = collect_listing_pages(None, |_| {
            calls += 1;
            let page = calls;
            async move {
                if page == 1 {
                    Ok(vec![fake_event(1)])
                } else {
                    Err("timed out")
                }
            }
        })
        .await
        .expect_err("a later page failure must not look like a finished list");
        assert_eq!(err.to_string(), tessera_model::store::LIST_FAILED_MESSAGE);
        assert!(err.raw().contains("timed out"));
    }

    fn settle_stream_pages(
        pages: Vec<Vec<tessera_storage::ObjectEvent>>,
    ) -> (Vec<String>, Vec<String>) {
        let mut live: HashMap<String, (ObjectRecord, DateTime<Utc>)> = HashMap::new();
        let mut deleted: HashMap<String, DateTime<Utc>> = HashMap::new();
        let mut last = EventPage {
            live: Vec::new(),
            deleted: Vec::new(),
            cursor: None,
        };
        for page in pages {
            fold_listing_events(&page, &mut live, &mut deleted);
            last = settle_listing(live.clone(), deleted.clone());
        }
        let mut live_ids: Vec<String> = last.live.into_iter().map(|row| row.object_id).collect();
        live_ids.sort();
        let mut deleted_ids = last.deleted;
        deleted_ids.sort();
        (live_ids, deleted_ids)
    }

    fn fold_across_pages(
        pages: Vec<Vec<tessera_storage::ObjectEvent>>,
    ) -> (Vec<String>, Vec<String>) {
        let mut live: HashMap<String, (ObjectRecord, DateTime<Utc>)> = HashMap::new();
        let mut deleted: HashMap<String, DateTime<Utc>> = HashMap::new();
        for page in pages {
            fold_listing_events(&page, &mut live, &mut deleted);
        }
        let settled = settle_listing(live, deleted);
        let mut live_ids: Vec<String> = settled.live.into_iter().map(|row| row.object_id).collect();
        live_ids.sort();
        let mut deleted_ids = settled.deleted;
        deleted_ids.sort();
        (live_ids, deleted_ids)
    }

    #[test]
    fn later_page_delete_removes_an_earlier_object() {
        let mut created = fake_event(1);
        created.deleted = false;
        created.updated_at = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut gone = fake_event(1);
        gone.deleted = true;
        gone.updated_at = DateTime::parse_from_rfc3339("2026-01-02T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let (live, deleted) = fold_across_pages(vec![vec![created], vec![gone]]);
        assert!(live.is_empty());
        assert_eq!(deleted.len(), 1);
    }

    fn live_event(n: u8, path: &str, stamp: &str) -> tessera_storage::ObjectEvent {
        let meta = metadata::encode_metadata(&FileMeta {
            name: path.into(),
            path: path.into(),
            sha256: "ab".repeat(32),
            size: 4,
            mode: "0644".into(),
            mtime: Utc::now(),
            machine: "test".into(),
            root: String::new(),
        })
        .unwrap();
        let mut event = fake_event(n);
        event.deleted = false;
        event.object = Some(tessera_storage::Object::new(Some(meta)));
        event.updated_at = DateTime::parse_from_rfc3339(stamp)
            .unwrap()
            .with_timezone(&Utc);
        event
    }

    #[test]
    fn same_timestamp_delete_then_live_on_the_next_page_stays_deleted() {
        let stamp = "2026-01-02T00:00:00Z";
        let mut gone = fake_event(3);
        gone.deleted = true;
        gone.updated_at = DateTime::parse_from_rfc3339(stamp)
            .unwrap()
            .with_timezone(&Utc);
        let created = live_event(3, "notes.txt", stamp);
        let (live, deleted) = fold_across_pages(vec![vec![gone.clone()], vec![created.clone()]]);
        assert!(live.is_empty());
        assert_eq!(deleted.len(), 1);
        let (stream_live, stream_deleted) = settle_stream_pages(vec![vec![gone], vec![created]]);
        assert!(stream_live.is_empty());
        assert_eq!(stream_deleted.len(), 1);
    }

    #[test]
    fn later_page_recreate_restores_a_deleted_object() {
        let mut gone = fake_event(2);
        gone.deleted = true;
        gone.updated_at = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let created = live_event(2, "notes.txt", "2026-01-02T00:00:00Z");
        let (live, deleted) = fold_across_pages(vec![vec![gone], vec![created]]);
        assert_eq!(live.len(), 1);
        assert!(deleted.is_empty());
    }

    #[tokio::test]
    async fn listing_pages_are_handed_over_before_the_last_page() {
        let mut seen = Vec::new();
        let mut calls = 0u8;
        for_each_listing_page(None, |_| {
            calls += 1;
            let page = calls;
            async move {
                if page == 1 {
                    Ok::<_, &str>(vec![fake_event(1)])
                } else if page == 2 {
                    Ok(vec![fake_event(2)])
                } else {
                    Ok(Vec::new())
                }
            }
        }, |page, events| {
            seen.push((page, events.len()));
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(seen, vec![(1, 1), (2, 1)]);
    }

    #[tokio::test]
    async fn a_failed_later_page_keeps_the_earlier_page_callback() {
        let mut seen = 0usize;
        let err = for_each_listing_page(None, |_| {
            seen += 1;
            let page = seen;
            async move {
                if page == 1 {
                    Ok(vec![fake_event(1)])
                } else {
                    Err("timed out")
                }
            }
        }, |_, _| Ok(()))
        .await
        .expect_err("a later page failure must still surface");
        assert_eq!(err.to_string(), tessera_model::store::LIST_FAILED_MESSAGE);
        assert!(seen >= 2);
    }

    #[tokio::test]
    async fn incremental_listing_401_is_propagated_as_auth() {
        let start = ObjectsCursor {
            after: Utc::now(),
            id: tessera_storage::Hash256::new([7u8; 32]),
        };
        let err = collect_listing_pages(Some(start), |_| async {
            Err("app error: indexd responded with an error: HTTP 401 expired")
        })
        .await
        .expect_err("an incremental 401 must not look like no changes");
        assert!(err.is_auth());
        assert!(err.raw().contains("HTTP 401"));
    }
}
