#[cfg(feature = "fs")]
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{DateTime, Utc};
use log::{debug, warn};
use reqwest::IntoUrl;
use sia_core::types::Hash256;
use thiserror::Error;
use tokio::io::AsyncRead;
use url::Url;

use crate::app_client::{self, SlabPinParams};
use crate::diagnostics;
use crate::hooks::{self, AgentHooks, UploadCompleteEvent, WriteFailedEvent, WriteFailureStage};
use crate::hosts::{HostRefill, Hosts};
use crate::rhp4::{Client, HostEndpoint};
use crate::upload::{PackedUpload, upload_object};
use crate::{
    Account, AppKey, BuilderError, Download, DownloadError, DownloadOptions, Host, HostQuery,
    Object, ObjectEvent, ObjectsCursor, PackedUploadOptions, PinnedSlab, SealedObjectError,
    UploadError, UploadOptions,
};

/// Errors that can occur when using the SDK.
#[derive(Error, Debug)]
pub enum Error {
    /// An error from the indexer API.
    #[error("app error: {0}")]
    App(String),

    /// An error during upload.
    #[error("upload error: {0}")]
    Upload(#[from] UploadError),

    /// An error during download.
    #[error("download error: {0}")]
    Download(#[from] DownloadError),

    /// A TLS connection error.
    #[error("TLS error: {0}")]
    Tls(String),

    /// An error opening or sealing an object.
    #[error("sealed object: {0}")]
    SealedObject(#[from] SealedObjectError),
}

/// The main interface with interacting with the Sia storage network. It provides methods for uploading and downloading objects, as well as managing hosts and account information.
#[derive(Clone)]
pub struct Sdk {
    app_key: Arc<AppKey>,
    api_client: app_client::Client,
    hosts: Hosts,
    // Copy of the most recent upload job's `GET /hosts` body, for callers
    // of `last_write_plate`. Not the directory shard placement reads.
    // Each upload builds a private directory so a later fetch cannot drop
    // hosts an in-flight upload is still using.
    last_write_plate: Arc<std::sync::RwLock<Vec<Host>>>,
    // Optional callbacks set by `with_agent_hooks`.
    hooks: AgentHooks,
}

/// Retries an indexer save for about three minutes. Payment and validation
/// errors return immediately. The pause starts at one second and doubles
/// up to 30 seconds.
macro_rules! retry_save {
    ($op:expr) => {{
        let started = crate::time::Instant::now();
        let window = crate::time::Duration::from_secs(180);
        let mut pause = crate::time::Duration::from_secs(1);
        loop {
            match $op.await {
                Ok(value) => break Ok(value),
                Err(err) if indexer_outage(&err) => {
                    if started.elapsed() + pause >= window {
                        break Err(err);
                    }
                    diagnostics::record_save_retry(outage_reason(&err));
                    crate::time::sleep(pause).await;
                    pause = (pause * 2).min(crate::time::Duration::from_secs(30));
                }
                Err(err) => break Err(err),
            }
        }
    }};
}

impl Sdk {
    /// Fetches the write-path host directory (paginated `GET /hosts`) into
    /// `hosts`.
    ///
    /// Callers pass a directory private to one upload. The indexer's host
    /// list is a fresh window on every fetch, and `Hosts::update(..., true)`
    /// drops keys that are absent from the new window. A shared directory
    /// would make `HostQueue::pick` skip every host the in-flight upload
    /// snapshotted, which is `queue error: no more hosts available` after
    /// the file has already been read.
    ///
    /// Called at the start of an upload, and again from a slab when fewer
    /// than 38 hosts are still usable. Connect, unlock, list, and account
    /// do not fetch it, and downloads use a per-object map instead.
    async fn refresh_hosts(
        app_key: &AppKey,
        api_client: &app_client::Client,
        hosts: &Hosts,
        upload_hosts: &Arc<std::sync::RwLock<Vec<Host>>>,
    ) -> Result<(), app_client::Error> {
        const PAGE_SIZE: usize = 100;
        let mut all_hosts = Vec::new();
        for i in (0..).step_by(PAGE_SIZE) {
            let page = api_client
                .hosts(
                    &app_key.0,
                    HostQuery {
                        offset: Some(i),
                        limit: Some(PAGE_SIZE as u64),
                        ..Default::default()
                    },
                )
                .await?;
            let done = page.len() < PAGE_SIZE;
            all_hosts.extend(page);
            if done {
                break;
            }
        }

        // Keep this response so callers can read it back without another
        // request. Replace the previous job's list.
        *upload_hosts.write().unwrap() = all_hosts.clone();

        let good_for_upload: Vec<_> = all_hosts
            .iter()
            .filter(|h| h.good_for_upload)
            .map(|h| HostEndpoint {
                public_key: h.public_key,
                addresses: h.addresses.clone(),
            })
            .collect();

        debug!(
            "Refreshed hosts: total {}, good for upload {}",
            all_hosts.len(),
            good_for_upload.len()
        );
        hosts.update(all_hosts, true);
        let hosts = hosts.clone();
        maybe_spawn!(async move {
            hosts.warm_connections(good_for_upload).await;
        });
        Ok(())
    }

    /// Creates a new SDK instance.
    pub(crate) async fn new(
        api_client: app_client::Client,
        app_key: Arc<AppKey>,
    ) -> Result<Self, BuilderError> {
        Self::with_backends(api_client, Client::new(), app_key).await
    }

    /// Creates a new SDK instance with the provided backends.
    ///
    /// Does not call `GET /hosts`. The host list stays empty until
    /// `upload` or `upload_packed` fetches it for that job.
    pub(crate) async fn with_backends(
        api_client: app_client::Client,
        transport: Client,
        app_key: Arc<AppKey>,
    ) -> Result<Self, BuilderError> {
        let hosts = Hosts::new(transport);
        Ok(Self {
            app_key,
            api_client,
            hosts,
            last_write_plate: Arc::new(std::sync::RwLock::new(Vec::new())),
            hooks: AgentHooks::default(),
        })
    }

    /// Returns the application key used by the SDK.
    ///
    /// This should be kept secret and secure. Applications
    /// should store it safely.
    pub fn app_key(&self) -> &AppKey {
        &self.app_key
    }

    /// Returns this `Sdk` with the given [AgentHooks] attached. The hooks
    /// report completed uploads and downloads and failed writes. They apply
    /// to this `Sdk` and to clones made from it afterwards, and replace any
    /// hooks attached before.
    ///
    /// ```ignore
    /// let sdk = sdk.with_agent_hooks(
    ///     AgentHooks::new().on_upload_complete(|ev| println!("stored {}", ev.object_id)),
    /// );
    /// ```
    pub fn with_agent_hooks(mut self, hooks: AgentHooks) -> Self {
        self.hooks = hooks;
        self
    }

    /// Returns the host list fetched at the start of the most recent upload job.
    ///
    /// The list is the body of that job's `GET /hosts` and is already in
    /// memory, so this does not send a request. Empty before any upload
    /// has started on this `Sdk`, or if that fetch did not complete.
    pub fn last_write_plate(&self) -> Vec<Host> {
        self.last_write_plate.read().unwrap().clone()
    }

    /// Returns the host list fetched at the start of the most recent upload job.
    ///
    /// Alias of [`Self::last_write_plate`].
    pub fn last_upload_hosts(&self) -> Vec<Host> {
        self.last_write_plate()
    }

    /// Reads until EOF and uploads all slabs. The data will be erasure coded,
    /// encrypted, and uploaded.
    ///
    /// Pass [Object::default] for new uploads. To resume a previous upload,
    /// pass the object returned from the earlier call. Appending data changes
    /// an object's ID. It must be re-pinned afterward and any references to
    /// the previous ID must be updated.
    ///
    /// # Arguments
    /// * `object` - The object to upload into. Use `Object::default()` for new uploads.
    /// * `r` - The reader to read the data from. It will be read until EOF.
    /// * `options` - The [UploadOptions] to use for the upload.
    ///
    /// # Returns
    /// The object containing the metadata needed to download. The caller must
    /// pin the object to the indexer after uploading.
    pub async fn upload<R: AsyncRead + Unpin + 'static>(
        &self,
        object: Object,
        reader: R,
        options: UploadOptions,
    ) -> Result<Object, UploadError> {
        if !self.hooks.observes_uploads() {
            return self.upload_inner(object, reader, options).await;
        }

        let start = crate::time::Instant::now();
        let attempts = Arc::new(AtomicUsize::new(0));
        let acks = Arc::new(AtomicUsize::new(0));
        let mut options = options;
        {
            let acks = acks.clone();
            let user = options.shard_uploaded.take();
            options.shard_uploaded = Some(Arc::new(move |progress| {
                acks.fetch_add(1, Ordering::Relaxed);
                if let Some(user) = &user {
                    user(progress);
                }
            }));
            let attempts = attempts.clone();
            let user = options.attempt_started.take();
            options.attempt_started = Some(Arc::new(move |attempt| {
                attempts.fetch_add(1, Ordering::Relaxed);
                if let Some(user) = &user {
                    user(attempt);
                }
            }));
        }

        let result = self.upload_inner(object, reader, options).await;
        let elapsed = start.elapsed();
        let attempts = attempts.load(Ordering::Relaxed);
        let acks = acks.load(Ordering::Relaxed);
        match &result {
            Ok(object) => {
                if let Some(hook) = &self.hooks.upload_complete {
                    hooks::fire(
                        "on_upload_complete",
                        hook,
                        UploadCompleteEvent {
                            object_id: object.id(),
                            size: object.size(),
                            slabs: object.slabs().len(),
                            shards_acknowledged: acks,
                            elapsed,
                        },
                    );
                }
            }
            Err(err) => {
                if let Some(hook) = &self.hooks.write_failed {
                    hooks::fire(
                        "on_write_failed",
                        hook,
                        WriteFailedEvent {
                            stage: if attempts > 0 {
                                WriteFailureStage::SentNotRegistered
                            } else {
                                WriteFailureStage::NotSent
                            },
                            error: err.to_string(),
                            object_id: None,
                            write_attempts_started: attempts,
                            shards_acknowledged: acks,
                            slabs_pinned: 0,
                            elapsed,
                        },
                    );
                }
            }
        }
        result
    }

    async fn upload_inner<R: AsyncRead + Unpin + 'static>(
        &self,
        object: Object,
        reader: R,
        options: UploadOptions,
    ) -> Result<Object, UploadError> {
        // Fetch the host directory for this upload job, into a directory
        // this job alone uses. A slab can fetch again when its pool runs low.
        let mut job_hosts = self.hosts.scoped(Vec::new());
        Self::refresh_hosts(
            &self.app_key,
            &self.api_client,
            &job_hosts,
            &self.last_write_plate,
        )
        .await?;
        job_hosts.set_refill(self.host_refill());
        upload_object(job_hosts, self.app_key.clone(), object, reader, options).await
    }

    /// Uploads the file at `path`. Behaves like [upload](Self::upload)
    /// otherwise.
    ///
    /// # Arguments
    /// * `object` - The object to upload into. Use `Object::default()` for new uploads.
    /// * `path` - The path of the file to upload. It will be read until EOF.
    /// * `options` - The [UploadOptions] to use for the upload.
    ///
    /// # Returns
    /// The object containing the metadata needed to download. The caller must
    /// pin the object to the indexer after uploading.
    #[cfg(feature = "fs")]
    pub async fn upload_path<P: AsRef<Path>>(
        &self,
        object: Object,
        path: P,
        options: UploadOptions,
    ) -> Result<Object, UploadError> {
        let file = tokio::fs::File::open(path).await?;
        self.upload(object, file, options).await
    }

    /// Creates a new packed upload. This allows multiple objects to be packed together
    /// for more efficient uploads. The returned `PackedUpload` can be used to add objects to the upload, and then finalized to get the resulting objects.
    ///
    /// # Arguments
    /// * `options` - The [PackedUploadOptions] to use for the upload.
    ///
    /// # Returns
    /// A [PackedUpload] that can be used to add objects and finalize the upload.
    pub async fn upload_packed(
        &self,
        options: PackedUploadOptions,
    ) -> Result<PackedUpload, UploadError> {
        // Same private host-directory fetch as `upload`.
        let mut job_hosts = self.hosts.scoped(Vec::new());
        Self::refresh_hosts(
            &self.app_key,
            &self.api_client,
            &job_hosts,
            &self.last_write_plate,
        )
        .await?;
        job_hosts.set_refill(self.host_refill());
        PackedUpload::new(job_hosts, self.app_key.clone(), options)
    }

    /// Returns a [Download] handle that streams the object's data. The handle
    /// implements [tokio::io::AsyncRead] — pipe it into any writer with
    /// [tokio::io::copy] or read chunks directly. In-flight chunk recovery is
    /// cancelled when the handle is dropped.
    pub async fn download(
        &self,
        object: &Object,
        options: DownloadOptions,
    ) -> Result<Download, DownloadError> {
        // Fetch this object's host map (`GET /objects/:key/hosts`) into a
        // directory used only by this download. Downloads do not use the
        // upload host list. The map is dropped with the returned `Download`.
        // The same short indexer restart that interrupts a save also
        // interrupts the host map for a download started moments later.
        let map_hosts = retry_save!(self.api_client.object_hosts(&self.app_key.0, &object.id()))
            .map_err(|e| DownloadError::Custom(format!("map fetch: {e}")))?;
        let scoped_hosts = self.hosts.scoped(map_hosts);
        let download = Download::new(object, scoped_hosts, self.app_key.clone(), options)?;
        Ok(match &self.hooks.download_complete {
            Some(hook) => download.notify_on_complete(object.id(), hook.clone()),
            None => download,
        })
    }

    /// Retrieves a list of hosts from the indexer matching the provided query
    /// that can be used for uploading and downloading data.
    ///
    /// # Arguments
    /// * `query` - Filtering criteria to select hosts.
    pub async fn hosts(&self, query: HostQuery) -> Result<Vec<Host>, Error> {
        self.api_client
            .hosts(&self.app_key.0, query)
            .await
            .map_err(|e| Error::App(format!("{e:?}")))
    }

    /// Retrieves account information from the indexer.
    pub async fn account(&self) -> Result<Account, Error> {
        self.api_client
            .account(&self.app_key.0)
            .await
            .map_err(|e| Error::App(format!("{e:?}")))
    }

    /// Retrieves an object from the indexer by its key.
    ///
    /// # Arguments
    /// * `key` - The key of the object to retrieve.
    pub async fn object(&self, key: &Hash256) -> Result<Object, Error> {
        let sealed = self
            .api_client
            .object(&self.app_key.0, key)
            .await
            .map_err(|e| Error::App(format!("{e:?}")))?;

        let obj = sealed.open(self.app_key.as_ref())?;
        Ok(obj)
    }

    /// Retrieves a list of object events from the indexer. This
    /// can be used to synchronize local state with the indexer.
    ///
    /// # Arguments
    /// * `cursor` - An optional cursor to continue from a previous call.
    /// * `limit` - An optional limit on the number of events to retrieve.
    pub async fn object_events(
        &self,
        cursor: Option<ObjectsCursor>,
        limit: Option<usize>,
    ) -> Result<Vec<ObjectEvent>, Error> {
        let events = self
            .api_client
            .objects(&self.app_key.0, cursor, limit)
            .await
            .map_err(|e| Error::App(format!("{e:?}")))?;

        let objs = events
            .into_iter()
            .map(|event| {
                let object = match event.object {
                    Some(sealed) => Some(sealed.open(self.app_key.as_ref())?),
                    None => None,
                };
                Ok(ObjectEvent {
                    id: event.id,
                    deleted: event.deleted,
                    updated_at: event.updated_at,
                    object,
                })
            })
            .collect::<Result<_, Error>>()?;

        Ok(objs)
    }

    /// Prunes unused slabs from the indexer. This helps to free up
    /// storage space by removing slabs that are no longer
    /// referenced by objects.
    pub async fn prune_slabs(&self) -> Result<(), Error> {
        self.api_client
            .prune_slabs(&self.app_key.0)
            .await
            .map_err(|e| Error::App(format!("{e:?}")))?;
        Ok(())
    }

    /// Updates the metadata of an object in the indexer. The object
    /// must already be pinned to the indexer.
    ///
    /// # Arguments
    /// * `object` - The object to update.
    pub async fn update_object_metadata(&self, object: &Object) -> Result<(), Error> {
        let sealed = object.seal(self.app_key.as_ref());
        self.api_client
            .pin_object(&self.app_key.0, &sealed)
            .await
            .map_err(|e| Error::App(format!("{e:?}")))?;
        Ok(())
    }

    /// Deletes the object with the given id.
    ///
    /// # Arguments
    /// * `id` - The id of the object to delete.
    pub async fn delete_object(&self, id: &Hash256) -> Result<(), Error> {
        self.api_client
            .delete_object(&self.app_key.0, id)
            .await
            .map_err(|e| Error::App(format_delete_error(&e)))
    }

    /// Generates a shared URL for the given object that is valid until the specified time.
    ///
    /// This object should be considered public even if the URL is kept secret,
    /// as anyone with the URL can access the object until the expiration time.
    ///
    /// # Arguments
    /// * `object` - The object to share.
    /// * `valid_until` - The time until which the shared URL is valid.
    pub fn share_object(&self, object: &Object, valid_until: DateTime<Utc>) -> Result<Url, Error> {
        self.api_client
            .shared_object_url(&self.app_key.0, object, valid_until)
            .map_err(|e| Error::App(format!("{e:?}")))
    }

    /// Retrieves a shared object from the given share URL.
    ///
    /// # Arguments
    /// * `share_url` - The URL of the shared object.
    pub async fn shared_object<U: IntoUrl>(&self, share_url: U) -> Result<Object, Error> {
        let share_url = share_url
            .into_url()
            .map_err(|e| Error::App(format!("{e:?}")))?;
        self.api_client
            .shared_object(share_url)
            .await
            .map_err(|e| Error::App(format!("{e:?}")))
    }

    /// Pins an object to the indexer
    pub async fn pin_object(&self, object: &Object) -> Result<(), Error> {
        let Some(hook) = &self.hooks.write_failed else {
            return self.pin_object_inner(object).await.map_err(|(_, e)| e);
        };

        let start = crate::time::Instant::now();
        self.pin_object_inner(object)
            .await
            .map_err(|(slabs_pinned, err)| {
                hooks::fire(
                    "on_write_failed",
                    hook,
                    WriteFailedEvent {
                        stage: WriteFailureStage::PinFailed,
                        error: err.to_string(),
                        object_id: Some(object.id()),
                        write_attempts_started: 0,
                        shards_acknowledged: 0,
                        slabs_pinned,
                        elapsed: start.elapsed(),
                    },
                );
                err
            })
    }

    /// Pins the object. On error, also returns how many slabs the indexer
    /// had confirmed as pinned.
    async fn pin_object_inner(&self, object: &Object) -> Result<(), (usize, Error)> {
        let slabs: Vec<SlabPinParams> = object
            .slabs()
            .iter()
            .map(|s| SlabPinParams {
                version: s.version,
                encryption_key: s.encryption_key.clone(),
                min_shards: s.min_shards,
                sectors: s.sectors.clone(),
            })
            .collect();

        const BATCH_SIZE: usize = 50;
        let mut pinned = 0;
        for batch in slabs.chunks(BATCH_SIZE) {
            self.pin_slabs_retry(batch)
                .await
                .map_err(|e| (pinned, safe_pin_error(e)))?;
            pinned += batch.len();
        }

        self.pin_object_retry(&object.seal(self.app_key.as_ref()))
            .await
            .map_err(|e| (pinned, safe_pin_error(e)))?;
        Ok(())
    }

    /// One indexer save, retried when the process is restarting. A short
    /// outage during an autodeploy would otherwise drop an upload whose
    /// sectors are already stored.
    async fn pin_slabs_retry(
        &self,
        batch: &[SlabPinParams],
    ) -> Result<Vec<Hash256>, app_client::Error> {
        retry_save!(self.api_client.pin_slabs(&self.app_key.0, batch))
    }

    async fn pin_object_retry(
        &self,
        sealed: &crate::SealedObject,
    ) -> Result<(), app_client::Error> {
        let saved = retry_save!(self.api_client.pin_object(&self.app_key.0, sealed));
        if let Err(err) = &saved {
            debug!(
                "saving the file record failed: {}",
                save_failure_detail(err)
            );
        }
        saved
    }

    fn host_refill(&self) -> HostRefill {
        let app_key = self.app_key.clone();
        let api = self.api_client.clone();
        let plate = self.last_write_plate.clone();
        std::sync::Arc::new(move || {
            let app_key = app_key.clone();
            let api = api.clone();
            let plate = plate.clone();
            Box::pin(async move {
                const PAGE_SIZE: usize = 100;
                let mut pause = crate::time::Duration::from_millis(250);
                let mut last;
                let mut attempt = 0u32;
                let mut signed_in_again = false;
                loop {
                    match fetch_host_pages(&api, &app_key, PAGE_SIZE).await {
                        Ok(all_hosts) => {
                            let mut known = plate.write().unwrap();
                            for host in &all_hosts {
                                if !known.iter().any(|have| have.public_key == host.public_key) {
                                    known.push(host.clone());
                                }
                            }
                            return Ok(all_hosts);
                        }
                        Err(err) => {
                            log_refill_failure(&err);
                            let code = refill_code(&err);
                            last = code.to_string();
                            if code == "fatal-funds" {
                                return Err(last);
                            }
                            // A real 401 or 403 is retried with backoff, then
                            // the saved key is checked once, before the upload
                            // asks the user to sign in again.
                            if code == "fatal-auth" && attempt >= 2 {
                                if signed_in_again {
                                    return Err(last);
                                }
                                signed_in_again = true;
                                match api.check_app_authenticated(&app_key.0).await {
                                    Ok(true) => {}
                                    Ok(false) => {
                                        warn!("host list refill failed: saved sign-in was rejected");
                                        return Err("fatal-auth".into());
                                    }
                                    Err(err) => log_refill_failure(&err),
                                }
                            } else if code != "fatal-auth" && attempt >= 2 {
                                return Err(last);
                            }
                            attempt += 1;
                            crate::time::sleep(pause).await;
                            pause = pause.saturating_mul(2);
                        }
                    }
                }
            })
        })
    }

    /// Retrieves a pinned slab from the indexer by its id.
    pub async fn slab(&self, id: &Hash256) -> Result<PinnedSlab, Error> {
        self.api_client
            .slab(&self.app_key.0, id)
            .await
            .map_err(|e| Error::App(format!("{e:?}")))
    }
}

fn refill_code(err: &app_client::Error) -> &'static str {
    let body = match err {
        app_client::Error::Status { body, .. } | app_client::Error::Api(body) => {
            body.to_ascii_lowercase()
        }
        _ => String::new(),
    };
    if err.http_status() == Some(402)
        || body.contains("not enough funds")
        || body.contains("payment_required")
    {
        return "fatal-funds";
    }
    // Only the response status. A signed URL can contain "401" inside a
    // timestamp and "forbidden" inside a signature.
    if matches!(err.http_status(), Some(401 | 403)) {
        return "fatal-auth";
    }
    if err.http_status() == Some(429) || body.contains("too many requests") {
        return "429";
    }
    "busy"
}

/// The failure as it can be logged. Drops signed URLs and query credentials.
fn log_refill_failure(err: &app_client::Error) {
    let safe = redact_failure(err);
    warn!("host list refill failed: {safe}");
    diagnostics::record_refill_failure(&safe);
}

/// Kind from the client error when it has one, plus the redacted text.
/// A timeout's debug form is `TimedOut`, which is not the words "timed out".
fn format_delete_error(err: &app_client::Error) -> String {
    let kind = match err {
        app_client::Error::Reqwest(inner) if inner.is_timeout() => "TimedOut",
        app_client::Error::Reqwest(inner) if reqwest_reset(inner) => "connection reset",
        app_client::Error::Reqwest(inner) if inner.is_connect() || reqwest_closed(inner) => {
            "connection closed"
        }
        app_client::Error::Status { status: 404, .. } => "not found",
        app_client::Error::Status { status, .. } if (500..600).contains(status) => "server error",
        app_client::Error::Api(body) if body.to_ascii_lowercase().contains("not found") => {
            "not found"
        }
        _ => "request failed",
    };
    let detail = match err {
        app_client::Error::Status { status, body } => {
            format!("status: {status} {}", redact_text(body))
        }
        other => redact_failure(other),
    };
    format!("{kind}: {detail}")
}

fn reqwest_reset(err: &reqwest::Error) -> bool {
    let flat: String = err
        .to_string()
        .to_lowercase()
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect();
    flat.contains("connectionreset") || err.to_string().to_lowercase().contains("reset by peer")
}

fn reqwest_closed(err: &reqwest::Error) -> bool {
    let lower = err.to_string().to_lowercase();
    lower.contains("connection closed")
        || lower.contains("peer closed")
        || lower.contains("broken pipe")
        || lower.contains("connection aborted")
}

fn save_failure_detail(err: &app_client::Error) -> String {
    match err {
        app_client::Error::Reqwest(inner) if inner.is_timeout() => {
            format!("TimedOut: {}", redact_text(&inner.to_string()))
        }
        app_client::Error::Reqwest(inner) if reqwest_reset(inner) => {
            format!("connection reset: {}", redact_text(&inner.to_string()))
        }
        app_client::Error::Reqwest(inner) if inner.is_connect() || reqwest_closed(inner) => {
            format!("connection closed: {}", redact_text(&inner.to_string()))
        }
        _ => redact_failure(err),
    }
}

fn redact_failure(err: &app_client::Error) -> String {
    match err {
        app_client::Error::Status { status, body } => {
            format!("HTTP {status} {}", redact_text(body))
        }
        app_client::Error::Reqwest(inner) if inner.is_timeout() => "timed out".into(),
        app_client::Error::Reqwest(inner) if inner.is_connect() => "could not connect".into(),
        app_client::Error::Reqwest(_) => "request failed".into(),
        app_client::Error::Api(body) => redact_text(body),
        _ => "request failed".into(),
    }
}

fn redact_text(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        let https = rest.find("https://");
        let http = rest.find("http://");
        let start = match (https, http) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let Some(start) = start else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let scheme = if after.starts_with("https://") { 8 } else { 7 };
        let mut end = after.len();
        for (index, byte) in after.as_bytes().iter().enumerate().skip(scheme) {
            if byte.is_ascii_whitespace() || *byte == b')' {
                end = index;
                break;
            }
        }
        out.push_str("[redacted]");
        rest = &after[end..];
    }
    let trimmed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut short: String = trimmed.chars().take(180).collect();
    if short.is_empty() {
        short = "empty response".into();
    }
    short
}

async fn fetch_host_pages(
    api: &app_client::Client,
    app_key: &crate::AppKey,
    page_size: usize,
) -> Result<Vec<crate::Host>, app_client::Error> {
    let mut all_hosts = Vec::new();
    for offset in (0..).step_by(page_size) {
        let page = api
            .hosts_patient(
                &app_key.0,
                HostQuery {
                    offset: Some(offset),
                    limit: Some(page_size as u64),
                    ..Default::default()
                },
            )
            .await?;
        let done = page.len() < page_size;
        all_hosts.extend(page);
        if done {
            break;
        }
    }
    Ok(all_hosts)
}

fn indexer_outage(err: &app_client::Error) -> bool {
    match err {
        app_client::Error::Reqwest(err) => err.is_timeout() || err.is_connect(),
        app_client::Error::Status { status, .. } => matches!(*status, 429 | 502 | 503 | 504),
        app_client::Error::Api(body) => {
            let body = body.to_ascii_lowercase();
            [
                "bad gateway",
                "unavailable",
                "gateway timeout",
                "502",
                "503",
                "504",
                "429",
                "too many requests",
            ]
            .iter()
            .any(|needle| body.contains(needle))
        }
        _ => false,
    }
}

fn outage_reason(err: &app_client::Error) -> &'static str {
    match err {
        app_client::Error::Reqwest(err) if err.is_timeout() => "timed out",
        app_client::Error::Status { body, .. } | app_client::Error::Api(body)
            if body.to_ascii_lowercase().contains("timeout") =>
        {
            "timed out"
        }
        _ => "could not connect",
    }
}

/// A transport failure must not carry the signed request URL into a log or a
/// dialog. The query on that URL is a credential. The indexer's own message
/// is kept, because that is what the caller matches on.
fn safe_pin_error(err: app_client::Error) -> Error {
    match &err {
        app_client::Error::Reqwest(inner) if inner.is_timeout() => {
            Error::App("saving the upload timed out".into())
        }
        app_client::Error::Reqwest(_) => Error::App("saving the upload could not connect".into()),
        _ => Error::App(redact_failure(&err)),
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
mod test {
    use super::*;

    fn random_seed() -> [u8; 32] {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).unwrap();
        seed
    }

    #[test]
    fn a_signed_url_is_not_a_sign_in_failure() {
        let quoted = app_client::Error::Api(
            "error sending request for url (https://index.example/hosts?ts=1765401234&ss=abcforbiddenxyz)"
                .into(),
        );
        assert_ne!(refill_code(&quoted), "fatal-auth");
        assert!(redact_failure(&quoted).contains("[redacted]"));
        assert!(!redact_failure(&quoted).contains("forbidden"));
        assert!(!redact_failure(&quoted).contains("ts="));

        let rejected = app_client::status_error(401, "unauthorized".into());
        assert_eq!(rejected.http_status(), Some(401));
        assert_eq!(refill_code(&rejected), "fatal-auth");
        let forbidden = app_client::status_error(403, "forbidden".into());
        assert_eq!(refill_code(&forbidden), "fatal-auth");
    }

    #[tokio::test]
    async fn test_mock_network_object_roundtrip() {
        use std::io::Cursor;
        use tokio::io::AsyncReadExt;

        use crate::mock::MockNetwork;

        let network = MockNetwork::new();
        network.add_hosts(40);

        let sdk = network
            .sdk(AppKey::import(random_seed()))
            .await
            .expect("sdk creation failed");

        let data: Vec<u8> = (0..(1 << 20)).map(|i| i as u8).collect();
        let object = sdk
            .upload(
                Object::new(Some(b"metadata".to_vec())),
                Cursor::new(data.clone()),
                UploadOptions::default(),
            )
            .await
            .expect("upload failed");
        assert!(!object.slabs().is_empty());

        sdk.pin_object(&object).await.expect("pin failed");
        assert_eq!(network.pinned_slabs(), object.slabs().len());

        // the indexer stores the sealed object, so this round-trips through
        // seal/open rather than handing back what was pinned
        let fetched = sdk.object(&object.id()).await.expect("object fetch failed");
        assert_eq!(fetched.slabs(), object.slabs());
        assert_eq!(fetched.metadata, b"metadata".to_vec());

        let mut reader = sdk
            .download(&fetched, DownloadOptions::default())
            .await
            .expect("download failed");
        let mut downloaded = Vec::new();
        reader
            .read_to_end(&mut downloaded)
            .await
            .expect("read failed");
        assert_eq!(downloaded, data);

        sdk.delete_object(&object.id())
            .await
            .expect("delete failed");
        assert!(sdk.object(&object.id()).await.is_err());

        sdk.prune_slabs().await.expect("prune failed");
        assert_eq!(network.pinned_slabs(), 0);
    }

    #[tokio::test]
    async fn test_no_periodic_host_refresh() {
        // Connect must not call `GET /hosts`, and nothing refreshes the
        // directory in the background. Uploads fetch it themselves.
        use std::sync::atomic::{AtomicUsize, Ordering};

        use httptest::http::{Response, StatusCode};
        use httptest::matchers::*;
        use httptest::{Expectation, Server};

        use crate::{AppKey, Host};

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let server = Server::run();
        server.expect(
            Expectation::matching(request::method_path("GET", "/hosts"))
                .times(..)
                .respond_with(move || {
                    hits_clone.fetch_add(1, Ordering::SeqCst);
                    Response::builder()
                        .status(StatusCode::OK)
                        .body(serde_json::to_string(&Vec::<Host>::new()).unwrap())
                        .unwrap()
                }),
        );

        let app_key = Arc::new(AppKey::import(random_seed()));
        let client = crate::app_client::Client::new(server.url("/").to_string()).unwrap();

        let sdk = Sdk::with_backends(client, crate::rhp4::Client::mock(), app_key)
            .await
            .expect("sdk creation failed");

        // `connected()`/`with_backends` must not have touched /hosts.
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "connect must not GET /hosts"
        );

        // No background task exists to fire later, either.
        tokio::time::sleep(crate::time::Duration::from_millis(300)).await;
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "no periodic refresh must fire"
        );

        // sanity: the Sdk still exists and its (empty) host list reflects
        // that nothing was ever populated outside of an explicit job.
        drop(sdk);
    }

    /// A second upload fetches a different host window while the first is
    /// still placing shards. The first upload has to keep the window it
    /// fetched. Replacing that window is what surfaces as
    /// `queue error: no more hosts available` after the file has been read.
    #[tokio::test]
    async fn second_upload_does_not_drop_the_first_uploads_hosts() {
        use std::io::Cursor;

        use crate::mock::MockNetwork;
        use crate::time::Duration;

        let network = MockNetwork::new();
        let windows = network.script_host_windows(&[40, 40]);
        network.set_slow_hosts(windows[0].clone(), Duration::from_millis(200));
        let sdk = network
            .sdk(AppKey::import(random_seed()))
            .await
            .expect("sdk");
        let first_sdk = sdk.clone();
        let first = tokio::spawn(async move {
            first_sdk
                .upload(
                    Object::new(Some(b"first".to_vec())),
                    Cursor::new(vec![7u8; 64]),
                    UploadOptions::default(),
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if network.write_starts() > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("first upload should start a shard write");

        sdk.upload(
            Object::new(Some(b"second".to_vec())),
            Cursor::new(vec![8u8; 32]),
            UploadOptions::default(),
        )
        .await
        .expect("second upload");

        let object = first.await.expect("join").expect("first upload");
        assert!(!object.slabs().is_empty());
        assert!(
            network.host_fetches() >= 2,
            "each upload fetches its own host window"
        );
    }

    /// The first host list errors on every write. The upload asks for another
    /// list and finishes on those hosts instead of stopping once the spares
    /// are gone.
    #[tokio::test]
    async fn a_failed_host_list_is_replaced_before_the_upload_stops() {
        use std::io::Cursor;

        use crate::diagnostics::{self, transfer_notes};
        use crate::mock::MockNetwork;
        use crate::time::Instant;

        let _notes = diagnostics::lock_notes();
        let network = MockNetwork::new();
        let windows = network.script_host_windows(&[40, 40]);
        network.set_error_writes(windows[0].clone());
        let sdk = network
            .sdk(AppKey::import(random_seed()))
            .await
            .expect("sdk");
        diagnostics::clear_notes();
        let started = Instant::now();
        let object = sdk
            .upload(
                Object::new(Some(b"refill".to_vec())),
                Cursor::new(vec![1u8; 64]),
                UploadOptions::default(),
            )
            .await
            .expect("upload uses the second host list");
        assert!(!object.slabs().is_empty());
        assert!(
            network.host_fetches() >= 2,
            "the upload must fetch hosts again, got {}",
            network.host_fetches()
        );
        assert!(
            started.elapsed() < crate::time::Duration::from_secs(15),
            "refill took {:?}",
            started.elapsed()
        );
        let notes = transfer_notes();
        assert!(notes.contains("connection closed") || notes.contains("host error"));
        assert!(notes.contains("Asked for storage hosts again"));
        assert!(!notes.contains("ed25519"));
    }

    /// Twelve hosts each fail their first three writes. That is more than the
    /// ten spares in a 40-host, 30-shard slab. The slab still finishes, and
    /// the host list is fetched again.
    #[tokio::test]
    async fn upload_recovers_after_more_than_ten_dropouts() {
        use std::io::Cursor;

        use crate::diagnostics::{self, transfer_notes};
        use crate::mock::MockNetwork;

        let _notes = diagnostics::lock_notes();
        let network = MockNetwork::new();
        let hosts = network.add_hosts(42);
        network.fail_first_writes(hosts.into_iter().take(12), 3);
        let sdk = network
            .sdk(AppKey::import(random_seed()))
            .await
            .expect("sdk");
        diagnostics::clear_notes();
        let object = sdk
            .upload(
                Object::new(Some(b"ten-dropouts".to_vec())),
                Cursor::new(vec![7u8; 4096]),
                UploadOptions::default(),
            )
            .await
            .expect("upload recovers past ten dropouts");
        assert_eq!(object.slabs().len(), 1);
        assert_eq!(object.slabs()[0].sectors.len(), 30);
        assert!(
            network.host_fetches() >= 2,
            "fetches = {}",
            network.host_fetches()
        );
        let notes = transfer_notes();
        assert!(
            notes.contains("timed out") || notes.contains("host error"),
            "{notes}"
        );
        assert!(!notes.contains("ed25519"));
    }

    /// The indexer is slow to list hosts again after the upload has started.
    /// That request can time out. The upload keeps the hosts it already has.
    #[tokio::test]
    async fn a_slow_host_list_does_not_abort_an_upload() {
        use std::io::Cursor;

        use crate::diagnostics::{self, transfer_notes};
        use crate::mock::MockNetwork;

        let _notes = diagnostics::lock_notes();
        let network = MockNetwork::new();
        let hosts = network.add_hosts(42);
        network.fail_first_writes(hosts.into_iter().take(12), 3);
        network.timeout_host_lists_after(1);
        let sdk = network
            .sdk(AppKey::import(random_seed()))
            .await
            .expect("sdk");
        diagnostics::clear_notes();
        let object = sdk
            .upload(
                Object::new(Some(b"busy-hosts".to_vec())),
                Cursor::new(vec![3u8; 4096]),
                UploadOptions::default(),
            )
            .await
            .expect("a timed out host list must not abort the upload");
        assert!(!object.slabs().is_empty());
        assert!(
            network.host_fetches() > 1,
            "the upload should have asked for hosts again, fetches={}",
            network.host_fetches()
        );
        let notes = transfer_notes();
        assert!(notes.contains("storage server was busy"), "{notes}");
        assert!(!notes.contains("api error"));
    }

    /// A funds rejection is not cooled back into the pool. The upload stops
    /// with the plain funds sentence.
    #[tokio::test]
    async fn funds_rejection_is_fatal() {
        use std::io::Cursor;

        use crate::mock::MockNetwork;
        use crate::time::Instant;
        use crate::UploadError;

        let network = MockNetwork::new();
        let hosts = network.add_hosts(40);
        network.set_unfunded_writes(hosts);
        let sdk = network
            .sdk(AppKey::import(random_seed()))
            .await
            .expect("sdk");
        let started = Instant::now();
        let err = sdk
            .upload(
                Object::new(Some(b"funds".to_vec())),
                Cursor::new(vec![1u8; 64]),
                UploadOptions::default(),
            )
            .await
            .expect_err("unpaid hosts cannot store the slab");
        assert!(
            matches!(err, UploadError::HostAccountsUnfunded),
            "{err}"
        );
        assert_eq!(err.to_string(), "not enough funds");
        assert!(
            started.elapsed() < crate::time::Duration::from_secs(10),
            "funds failure waited {:?}",
            started.elapsed()
        );
    }

    /// A short indexer outage during the final save is retried. The sectors
    /// are already stored, so the save should not be abandoned on the first
    /// timeout.
    #[tokio::test]
    async fn saving_the_upload_retries_a_short_index_outage() {
        use std::io::Cursor;

        use crate::mock::MockNetwork;

        let network = MockNetwork::new();
        network.add_hosts(40);
        network.fail_next_pin_slabs(2);
        let sdk = network
            .sdk(AppKey::import(random_seed()))
            .await
            .expect("sdk");
        let object = sdk
            .upload(
                Object::new(Some(b"pin-retry".to_vec())),
                Cursor::new(vec![2u8; 64]),
                UploadOptions::default(),
            )
            .await
            .expect("upload");
        sdk.pin_object(&object).await.expect("pin retries the outage");
        assert!(network.pinned_slabs() > 0);
    }
}
