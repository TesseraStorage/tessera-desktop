//! The transfer engine talks to storage through this trait. The Rust SDK
//! implements it in `tessera-client`. A future sync loop calls the engine,
//! not the SDK, so the network code can change without a second upload path.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::catalog::ObjectRecord;
use crate::metadata::FileMeta;
use crate::pause::PauseGate;
use crate::source::RangeSource;

#[derive(Debug, Clone, thiserror::Error)]
pub enum StoreError {
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Message(String),
    /// Window text plus the original client failure. Display stays the
    /// plain sentence. Logs and sign-in checks use [`StoreError::raw`].
    #[error("{ui}")]
    Remote {
        ui: String,
        raw: String,
        status: Option<u16>,
    },
}

impl StoreError {
    pub fn remote(ui: impl Into<String>, raw: impl Into<String>) -> Self {
        let raw = raw.into();
        let status = http_status_from_text(&raw);
        Self::Remote {
            ui: ui.into(),
            raw,
            status,
        }
    }

    pub fn raw(&self) -> String {
        match self {
            Self::Cancelled => "cancelled".into(),
            Self::Message(text) => text.clone(),
            Self::Remote { raw, .. } => raw.clone(),
        }
    }

    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::Remote { status, raw, .. } => status.or_else(|| http_status_from_text(raw)),
            Self::Message(text) => http_status_from_text(text),
            Self::Cancelled => None,
        }
    }

    pub fn is_auth(&self) -> bool {
        if self.http_status() == Some(401) {
            return true;
        }
        let lower = self.raw().to_lowercase();
        lower.contains("unauthorized")
            || lower.contains("http 401")
            || lower.contains("status: 401")
            || lower.contains("status\":401")
            || lower.contains("not signed")
            || (lower.contains("401") && (lower.contains("sign") || lower.contains("auth")))
    }
}

pub fn http_status_from_text(text: &str) -> Option<u16> {
    let lower = text.to_lowercase();
    for needle in ["http ", "status: ", "status=", "status\":"] {
        if let Some(index) = lower.find(needle) {
            let after = lower[index + needle.len()..].trim_start();
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(code) = digits.parse::<u16>() {
                if (100..600).contains(&code) {
                    return Some(code);
                }
            }
        }
    }
    None
}

/// Turns a storage-client failure into a sentence the window can show.
///
/// The client reports host-queue and indexer failures with internal wording
/// and, for a refused pin, a JSON body. Those stay out of the window.
pub fn plain_upload_error(text: &str) -> String {
    let lower = text.to_lowercase();
    if lower.contains("os error 2")
        || lower.contains("no such file")
        || lower.contains("cannot find the file")
        || lower.contains("cannot find the path")
    {
        return "That file isn't on this computer anymore.".into();
    }
    if lower.contains("os error") || lower.contains("permission denied") {
        return "That file couldn't be saved on this computer. Check that you have space and permission, then try again.".into();
    }
    if lower.contains("not enough funds") || lower.contains("insufficient funds") {
        return "Your balance is too low. Top up to continue.".into();
    }
    if lower.contains("not ready for another upload") {
        return "Tessera isn't ready for another upload yet. Wait a minute and try again.".into();
    }
    if lower.contains("stalled before it could finish") {
        return "The upload stalled before it could finish. Try again.".into();
    }
    if lower.contains("no more hosts") {
        return "The upload stalled before it could finish. Try again.".into();
    }
    if lower.contains("payment_required")
        || lower.contains("storage_limit_exceeded")
        || lower.contains("insufficient balance")
    {
        return "Your balance is too low for this upload. Top up to continue.".into();
    }
    if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("storage server is busy")
        || lower.contains("storage server was busy")
    {
        return "Upload couldn't finish because the storage server is busy. Please try again."
            .into();
    }
    if text.contains('{')
        || lower.contains("queue error")
        || lower.contains("app error")
        || lower.contains("api(")
        || looks_technical(text)
    {
        return "The upload could not finish. Try again.".into();
    }
    text.to_string()
}

fn looks_technical(text: &str) -> bool {
    let lower = text.to_lowercase();
    if lower.contains("database:")
        || lower.contains("io:")
        || lower.contains("os error")
        || lower.contains("errno")
        || lower.contains("sqlite")
        || lower.contains("reqwest")
        || lower.contains("serde")
        || lower.contains("fusermount")
        || lower.contains("cfapi")
        || lower.contains("hresult")
        || lower.contains("::")
        || text.contains('/')
        || text.contains('\\')
    {
        return true;
    }
    let snake = text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    if snake.clone().any(|part| part.contains('_') && part.chars().all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit())) {
        return true;
    }
    let trimmed = text.trim();
    !trimmed.is_empty()
        && trimmed.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && !trimmed.ends_with('.')
        && !trimmed.ends_with('!')
        && !trimmed.ends_with('?')
}

pub const DELETE_FAILED_MESSAGE: &str = "Couldn't delete this file. Try again.";
pub const LIST_FAILED_MESSAGE: &str = "Couldn't load your files. Try again.";

/// The sentence for a delete that still failed after a short retry.
/// The raw client text, including status codes, stays out of the window.
pub fn plain_delete_error(_text: &str) -> String {
    DELETE_FAILED_MESSAGE.into()
}

/// The sentence for a file list or refresh that did not finish.
pub fn plain_list_error(_text: &str) -> String {
    LIST_FAILED_MESSAGE.into()
}

/// The service says this object is not there. Deleting it counts as done.
pub fn delete_already_gone(text: &str) -> bool {
    let lower = text.to_lowercase();
    if lower.contains("not found") || lower.contains("no such") {
        return true;
    }
    if typed_status(&lower) == Some(404) || has_status(&lower, "404") {
        return true;
    }
    status_code_is(&lower, 404)
}

/// A timeout, a dropped connection, or a 5xx answer is worth another try.
/// A missing object is not: that delete already succeeded.
///
/// Client timeouts arrive as the kind `TimedOut`, not the words "timed out".
/// Connection failures arrive as `ConnectionReset` or "connection closed".
pub fn delete_should_retry(text: &str) -> bool {
    if delete_already_gone(text) {
        return false;
    }
    if is_delete_transport(text) {
        return true;
    }
    let lower = text.to_lowercase();
    if is_busy_failure(&lower) || is_local_network_failure(&lower) {
        return true;
    }
    if lower.contains("error sending request") || lower.contains("connection") {
        return true;
    }
    if typed_status(&lower).is_some_and(|code| (500..600).contains(&code)) {
        return true;
    }
    (500..600).any(|code| status_code_is(&lower, code))
}

/// Transport failures worth another delete. Kind names (`TimedOut`,
/// `ConnectionReset`) and the prose forms are the same failure.
fn is_delete_transport(text: &str) -> bool {
    let lower = text.to_lowercase();
    let flat: String = lower
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect();
    flat.contains("timedout")
        || lower.contains("timeout")
        || flat.contains("connectionreset")
        || lower.contains("reset by peer")
        || flat.contains("connectionclosed")
        || flat.contains("connectionaborted")
        || lower.contains("peer closed")
        || lower.contains("broken pipe")
}

/// `status: 503` from a debug-formatted client error. A longer number is not a status.
fn status_code_is(lower: &str, code: u16) -> bool {
    let needle = code.to_string();
    let mut rest = lower;
    while let Some(index) = rest.find("status") {
        let after = rest[index + "status".len()..]
            .trim_start_matches(|ch: char| ch == ':' || ch == '=' || ch == ' ' || ch == '"');
        if after.starts_with(&needle) {
            let boundary = after.as_bytes().get(needle.len());
            if boundary.is_none_or(|byte| !byte.is_ascii_digit()) {
                return true;
            }
        }
        rest = &rest[index + "status".len()..];
    }
    false
}

pub const BUSY_MESSAGE: &str = "Tessera is busy right now. Please try again in a minute.";
pub const UNREACHABLE_MESSAGE: &str =
    "Couldn't reach Tessera. Check your internet connection and try again.";
pub const REJECTED_MESSAGE: &str = "That recovery phrase doesn't match an account.";

/// Turns a sign-in or transfer failure into a sentence the window can show.
///
/// Upload wording stays with [`plain_upload_error`]. A raw client or HTTP
/// failure, including the signed request URL, does not.
pub fn plain_window_error(text: &str) -> String {
    let stripped = strip_urls(text);
    let lower = stripped.to_lowercase();
    if lower.contains("does not match this account") {
        return REJECTED_MESSAGE.into();
    }
    if lower.contains("mnemonic") || (lower.contains("checksum") && lower.contains("phrase")) {
        return "The recovery phrase isn't valid.".into();
    }
    if is_window_transport(&lower) {
        return auth_sentence(&lower);
    }
    let uploaded = plain_upload_error(text);
    let uploaded_lower = uploaded.to_lowercase();
    if uploaded_lower.contains("https://")
        || uploaded_lower.contains("http://")
        || uploaded_lower.contains("client error")
        || uploaded_lower.contains("http error")
        || looks_technical(&uploaded)
    {
        return auth_sentence(&strip_urls(&uploaded).to_lowercase());
    }
    uploaded
}

pub fn auth_failure_is_transient(text: &str) -> bool {
    let lower = strip_urls(text).to_lowercase();
    if is_clear_rejection(&lower) {
        return false;
    }
    is_temporary_failure(&lower)
}

pub fn failure_label(raw: &str) -> &'static str {
    let plain = plain_window_error(raw);
    if plain == BUSY_MESSAGE {
        "timed out or got a temporary error"
    } else if plain == UNREACHABLE_MESSAGE {
        "could not connect"
    } else if plain == REJECTED_MESSAGE {
        "sign-in was rejected"
    } else {
        "request failed"
    }
}

fn auth_sentence(lower: &str) -> String {
    if is_clear_rejection(lower) {
        return REJECTED_MESSAGE.into();
    }
    if is_busy_failure(lower) {
        return BUSY_MESSAGE.into();
    }
    if is_local_network_failure(lower) {
        return UNREACHABLE_MESSAGE.into();
    }
    if lower.contains("error sending request")
        || lower.contains("http error")
        || lower.contains("client error")
        || lower.contains("indexd")
        || lower.contains("billing api")
    {
        return BUSY_MESSAGE.into();
    }
    UNREACHABLE_MESSAGE.into()
}

/// Status from a typed HTTP error we formatted as `(HTTP 401)`. A bare 401
/// inside a timestamp, or the word "forbidden" inside a signed URL, is not one.
fn typed_status(lower: &str) -> Option<u16> {
    let marker = "(http ";
    let mut rest = lower;
    while let Some(index) = rest.find(marker) {
        let after = &rest[index + marker.len()..];
        let digits: String = after.chars().take_while(|ch| ch.is_ascii_digit()).collect();
        if digits.len() == 3 && after[digits.len()..].starts_with(')') {
            if let Ok(code) = digits.parse() {
                return Some(code);
            }
        }
        rest = &rest[index + marker.len()..];
    }
    None
}

fn is_window_transport(lower: &str) -> bool {
    lower.contains("client error")
        || lower.contains("http error")
        || lower.contains("error sending request")
        || lower.contains("billing api")
        || lower.contains("indexd")
        || lower.contains("(http")
        || lower.contains("operation timed out")
        || matches!(typed_status(lower), Some(401 | 403 | 502 | 503 | 504))
        || has_status(lower, "502")
        || has_status(lower, "503")
        || has_status(lower, "504")
}

fn is_clear_rejection(lower: &str) -> bool {
    if is_busy_failure(lower) {
        return false;
    }
    lower.contains("does not match this account") || matches!(typed_status(lower), Some(401 | 403))
}

fn is_busy_failure(lower: &str) -> bool {
    lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("bad gateway")
        || lower.contains("gateway timeout")
        || lower.contains("service unavailable")
        || lower.contains("connection reset")
        || lower.contains("reset by peer")
        || lower.contains("broken pipe")
        || has_status(lower, "502")
        || has_status(lower, "503")
        || has_status(lower, "504")
        || has_status(lower, "429")
}

fn is_temporary_failure(lower: &str) -> bool {
    is_busy_failure(lower)
        || is_local_network_failure(lower)
        || lower.contains("error sending request")
        || lower.contains("http error")
        || lower.contains("client error")
        || lower.contains("indexd responded")
        || lower.contains("billing api request failed")
        || lower.contains("bad gateway")
}

fn is_local_network_failure(lower: &str) -> bool {
    lower.contains("connection refused")
        || lower.contains("dns")
        || lower.contains("lookup")
        || lower.contains("network is unreachable")
        || lower.contains("no route to host")
        || lower.contains("failed to connect")
        || lower.contains("error trying to connect")
        || lower.contains("certificate")
        || lower.contains("tls handshake")
}

fn has_status(text: &str, code: &str) -> bool {
    text.match_indices(code).any(|(index, _)| {
        let before_ok = text[..index]
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_ascii_digit());
        let after_ok = text[index + code.len()..]
            .chars()
            .next()
            .is_none_or(|ch| !ch.is_ascii_digit());
        before_ok && after_ok
    })
}

/// A blocked transfer keeps its explanation and drops any web address.
pub fn plain_blocked(message: &str) -> String {
    let stripped = strip_urls(message)
        .replace(" at [redacted]", "")
        .replace("[redacted]", "");
    let cleaned = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = cleaned.trim().trim_end_matches('.');
    if cleaned.is_empty() {
        "Top up to continue.".into()
    } else {
        format!("{cleaned}.")
    }
}

pub fn strip_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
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
    out
}

impl StoreError {
    pub fn is_payment_required(&self) -> bool {
        let text = format!("{} {}", self, self.raw()).to_lowercase();
        text.contains("402")
            || text.contains("insufficient balance")
            || text.contains("payment required")
    }
}

/// One file in a packed upload.
#[derive(Debug, Clone)]
pub struct PackedFile {
    pub job_id: String,
    pub local: std::path::PathBuf,
    pub meta: FileMeta,
}

/// Bytes this object occupies inside one stored block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlabSlice {
    pub id: String,
    pub length: u32,
}

/// How a stored object sits in blocks. Used to see which files can share space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectLayout {
    pub object_id: String,
    pub path: String,
    pub size: i64,
    pub sha256: String,
    pub machine: String,
    pub root: String,
    pub slabs: Vec<SlabSlice>,
}

/// One catch-up of the file list.
#[derive(Debug, Clone)]
pub struct SyncBatch {
    /// The whole catalog, when there is no saved cursor.
    pub replace: Option<Vec<ObjectRecord>>,
    /// Objects added or changed since the cursor.
    pub upserts: Vec<ObjectRecord>,
    /// Object ids removed since the cursor.
    pub deleted: Vec<String>,
    /// Where the next catch-up should start. Empty when the service has no mark yet.
    pub cursor: Option<String>,
}

/// One listing page, already folded into live rows and deletions.
#[derive(Debug, Clone)]
pub struct CatalogPage {
    pub upserts: Vec<ObjectRecord>,
    pub deleted: Vec<String>,
    /// Cursor after this page. The engine saves it only after the listing finishes.
    pub cursor: Option<String>,
    pub page: usize,
    pub loaded: usize,
    pub done: bool,
    /// True when this listing started without a saved cursor.
    pub full: bool,
}

/// Progress after a listing page is saved locally.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CatalogProgress {
    pub loaded: usize,
    pub page: usize,
    pub done: bool,
}

pub type CatalogPageFn = Arc<dyn Fn(CatalogPage) -> Result<(), StoreError> + Send + Sync>;
pub type CatalogProgressFn = Arc<dyn Fn(CatalogProgress) + Send + Sync>;

#[async_trait]
pub trait ObjectStore: Send + Sync {
    async fn upload(
        &self,
        job_id: &str,
        local: &Path,
        meta: &FileMeta,
        progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
        pause: Arc<PauseGate>,
        cancel: &CancellationToken,
    ) -> Result<ObjectRecord, StoreError>;

    async fn download(
        &self,
        object: &ObjectRecord,
        dest: &Path,
        progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
        pause: Arc<PauseGate>,
        cancel: &CancellationToken,
    ) -> Result<(), StoreError>;

    async fn list_objects(&self) -> Result<Vec<ObjectRecord>, StoreError>;

    /// Catch the local catalog up.
    ///
    /// Without a cursor this is the whole list (`replace`). With the cursor
    /// from the previous catch-up, only the changes since then are returned,
    /// so a large account does not download its history again.
    async fn sync_catalog(&self, cursor: Option<String>) -> Result<SyncBatch, StoreError> {
        let _ = cursor;
        Ok(SyncBatch {
            replace: Some(self.list_objects().await?),
            upserts: Vec::new(),
            deleted: Vec::new(),
            cursor: None,
        })
    }

    /// Hand each listing page to `on_page` as soon as it arrives.
    ///
    /// The default path asks [`sync_catalog`] once, so stores that already
    /// return a finished batch keep working. A store that can page should
    /// override this and leave the saved cursor untouched until the last page.
    async fn stream_catalog(
        &self,
        cursor: Option<String>,
        on_page: CatalogPageFn,
    ) -> Result<Option<String>, StoreError> {
        let batch = self.sync_catalog(cursor.clone()).await?;
        let full = batch.replace.is_some();
        let (upserts, deleted) = match batch.replace {
            Some(rows) => (rows, Vec::new()),
            None => (batch.upserts, batch.deleted),
        };
        let loaded = upserts.len();
        let next = batch.cursor.clone().or(cursor);
        on_page(CatalogPage {
            upserts,
            deleted,
            cursor: next.clone(),
            page: 1,
            loaded,
            done: true,
            full,
        })?;
        Ok(next)
    }

    /// Whether the service still has this object. `Ok(false)` means it is gone.
    async fn object_present(&self, object_id: &str) -> Result<bool, StoreError>;

    async fn rewrite(
        &self,
        object: &ObjectRecord,
        new_remote_path: &str,
    ) -> Result<ObjectRecord, StoreError>;

    async fn delete(&self, object_id: &str) -> Result<(), StoreError>;

    async fn open_source(&self, object: &ObjectRecord) -> Result<Arc<dyn RangeSource>, StoreError>;

    /// Upload several small files together so they share storage blocks.
    /// The default path uploads each file on its own.
    async fn upload_packed(
        &self,
        files: &[PackedFile],
        progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
        pause: Arc<PauseGate>,
        cancel: &CancellationToken,
    ) -> Result<Vec<ObjectRecord>, StoreError> {
        let mut out = Vec::with_capacity(files.len());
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
        Ok(out)
    }

    /// Layout of live objects. The default treats each object as its own block.
    async fn list_layouts(&self) -> Result<Vec<ObjectLayout>, StoreError> {
        let objects = self.list_objects().await?;
        Ok(objects
            .into_iter()
            .map(|object| {
                let length = object.size.max(0) as u32;
                ObjectLayout {
                    object_id: object.object_id.clone(),
                    path: object.remote_path.clone(),
                    size: object.size,
                    sha256: object.sha256,
                    machine: String::new(),
                    root: String::new(),
                    slabs: vec![SlabSlice {
                        id: object.object_id,
                        length,
                    }],
                }
            })
            .collect())
    }

    /// True when the replacement is stored and the recorded size matches.
    async fn object_ready(&self, object_id: &str, expected_size: u64) -> Result<bool, StoreError> {
        let _ = expected_size;
        self.object_present(object_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::{plain_blocked, plain_upload_error, plain_window_error, StoreError, LIST_FAILED_MESSAGE};

    #[test]
    fn a_blocked_transfer_keeps_the_reason_and_drops_the_address() {
        let upload = plain_blocked(
            "Technical validation allows one upload of up to 40 MiB. Top up at https://tessera.storage/topup to upload larger files.",
        );
        assert!(upload.contains("40 MB") || upload.to_lowercase().contains("top up"));
        assert!(upload.to_lowercase().contains("top up"));
        assert!(!upload.contains("http"));
        let download = plain_blocked(
            "Downloads are blocked until you top up. Add funds at https://tessera.storage/topup.",
        );
        assert!(download.to_lowercase().contains("top up"));
        assert!(!download.contains("http"));
        assert!(!download.to_lowercase().contains("internet"));
    }

    #[test]
    fn a_missing_local_file_does_not_show_the_system_error() {
        let plain = plain_upload_error("No such file or directory (os error 2)");
        assert_eq!(plain, "That file isn't on this computer anymore.");
        assert!(!plain.contains("os error"));
        assert!(!plain.contains("No such file"));
    }

    #[test]
    fn upload_errors_are_plain_sentences() {
        assert_eq!(
            plain_upload_error("queue error: no more hosts available"),
            "The upload stalled before it could finish. Try again."
        );
        assert_eq!(
            plain_upload_error("not enough funds (5)"),
            "Your balance is too low. Top up to continue."
        );
        assert_eq!(
            plain_upload_error(
                "Tessera isn't ready for another upload yet. Wait a minute and try again."
            ),
            "Tessera isn't ready for another upload yet. Wait a minute and try again."
        );
        assert_eq!(
            plain_upload_error("The upload stalled before it could finish. Try again."),
            "The upload stalled before it could finish. Try again."
        );
        assert_eq!(
            plain_upload_error(
                "app error: Api({\"error\":\"payment_required\",\"reason\":\"storage_limit_exceeded\"})"
            ),
            "Your balance is too low for this upload. Top up to continue."
        );
        assert_eq!(
            plain_upload_error("api error: custom error: timed out"),
            "Upload couldn't finish because the storage server is busy. Please try again."
        );
        assert_eq!(
            plain_upload_error("During technical validation, one upload can be up to 40 MB."),
            "During technical validation, one upload can be up to 40 MB."
        );
    }

    #[test]
    fn sign_in_errors_are_plain_sentences() {
        let reported = "client error: http error: error sending request for url (https://index.tessera.storage/auth/check?sv=1&sc=secret&ss=sig)";
        assert_eq!(plain_window_error(reported), super::BUSY_MESSAGE);
        assert!(!plain_window_error(reported).contains("https://"));
        assert!(!plain_window_error(reported).contains("client error"));
        assert!(!plain_window_error(reported).contains("http error"));
        assert!(!plain_window_error(reported).contains("sc="));
        assert_eq!(
            plain_window_error(&format!("{reported}: operation timed out")),
            super::BUSY_MESSAGE
        );
        assert_eq!(
            plain_window_error(
                "client error: indexd responded with an error: HTTP 502 bad gateway"
            ),
            super::BUSY_MESSAGE
        );
        assert_eq!(
            plain_window_error("unavailable (HTTP 503)"),
            super::BUSY_MESSAGE
        );
        assert_eq!(
            plain_window_error("gateway timeout (HTTP 504)"),
            super::BUSY_MESSAGE
        );
        assert_eq!(
            plain_window_error(
                "client error: http error: error sending request for url (https://index.tessera.storage/auth/check): error trying to connect: connection refused"
            ),
            super::UNREACHABLE_MESSAGE
        );
        assert_eq!(
            plain_window_error("invalid_signature (HTTP 401)"),
            super::REJECTED_MESSAGE
        );
        assert_eq!(
            plain_window_error("forbidden (HTTP 403)"),
            super::REJECTED_MESSAGE
        );
        assert_eq!(
            plain_window_error("the recovery phrase does not match this account"),
            super::REJECTED_MESSAGE
        );
        assert_eq!(
            plain_window_error("A recovery phrase has 12 words. Check how many you typed."),
            "A recovery phrase has 12 words. Check how many you typed."
        );
        assert_eq!(
            plain_window_error("queue error: no more hosts available"),
            "The upload stalled before it could finish. Try again."
        );
        assert!(super::auth_failure_is_transient(reported));
        assert!(super::auth_failure_is_transient(
            "client error: indexd responded with an error: HTTP 502"
        ));
        assert!(!super::auth_failure_is_transient(
            "invalid_signature (HTTP 401)"
        ));
        assert!(!super::auth_failure_is_transient(
            "the recovery phrase does not match this account"
        ));
        let signed = "http error: error sending request for url (https://index.example/hosts?ts=1765401234&ss=abcforbiddenxyz)";
        assert_ne!(plain_window_error(signed), super::REJECTED_MESSAGE);
        assert!(super::auth_failure_is_transient(signed));
    }

    #[test]
    fn delete_already_gone_counts_as_success() {
        assert!(super::delete_already_gone(
            "app error: Api(\"object abc not found\")"
        ));
        assert!(super::delete_already_gone(
            "indexd responded with an error: HTTP 404 missing"
        ));
        assert!(super::delete_already_gone(
            "app error: Status { status: 404, body: \"missing\" }"
        ));
        assert!(!super::delete_already_gone(
            "app error: Status { status: 500, body: \"later\" }"
        ));
        assert!(!super::delete_already_gone(
            "app error: Status { status: 4040, body: \"not a status\" }"
        ));
    }

    #[test]
    fn delete_retries_a_transient_server_error_only() {
        assert!(super::delete_should_retry("operation timed out"));
        assert!(super::delete_should_retry(
            "app error: Status { status: 503, body: \"unavailable\" }"
        ));
        assert!(super::delete_should_retry(
            "error trying to connect: connection refused"
        ));
        assert!(!super::delete_should_retry("object abc not found"));
        assert!(!super::delete_should_retry(
            "app error: Status { status: 400, body: \"bad\" }"
        ));
    }

    #[test]
    fn delete_retries_a_client_timeout_kind() {
        assert!(super::delete_should_retry("TimedOut"));
        assert!(super::delete_should_retry("timedout"));
        assert!(super::delete_should_retry(
            "app error: Reqwest(reqwest::Error { kind: Request, source: TimedOut })"
        ));
        assert!(super::delete_should_retry("operation timed out"));
        assert!(super::delete_should_retry("request timeout"));
    }

    #[test]
    fn delete_retries_a_reset_connection() {
        assert!(super::delete_should_retry("connection reset by peer"));
        assert!(super::delete_should_retry("ConnectionReset"));
        assert!(super::delete_should_retry(
            "app error: Os { code: 104, kind: ConnectionReset, message: \"Connection reset by peer\" }"
        ));
    }

    #[test]
    fn delete_retries_a_closed_connection() {
        assert!(super::delete_should_retry("connection closed"));
        assert!(super::delete_should_retry("ConnectionClosed"));
        assert!(super::delete_should_retry(
            "peer closed underlying connection"
        ));
        assert!(super::delete_should_retry("broken pipe"));
    }

    #[test]
    fn delete_and_list_do_not_use_the_upload_sentence() {
        let raw = "app error: Api(\"rejected\")";
        assert_eq!(
            plain_window_error(raw),
            "The upload could not finish. Try again."
        );
        let deleted = super::plain_delete_error(raw);
        let listed = super::plain_list_error(raw);
        assert_eq!(deleted, super::DELETE_FAILED_MESSAGE);
        assert_eq!(listed, super::LIST_FAILED_MESSAGE);
        assert!(!deleted.contains("404"));
        assert!(!deleted.to_lowercase().contains("http"));
        assert!(!deleted.to_lowercase().contains("api"));
        assert!(!listed.contains("404"));
        assert!(!listed.to_lowercase().contains("http"));
        assert!(!listed.to_lowercase().contains("api"));
    }

    #[test]
    fn remote_errors_keep_status_for_sign_in_checks() {
        let err = StoreError::remote(
            LIST_FAILED_MESSAGE,
            "app error: indexd responded with an error: HTTP 401 expired",
        );
        assert_eq!(err.to_string(), LIST_FAILED_MESSAGE);
        assert!(err.is_auth());
        assert_eq!(err.http_status(), Some(401));
        assert!(err.raw().contains("HTTP 401"));
    }
}
