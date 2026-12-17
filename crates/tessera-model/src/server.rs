//! Local streaming endpoint. Bound to 127.0.0.1 with a random token.
//! `<video>` sends HTTP Range requests. A short reply to an open-ended range
//! makes WebKit treat that reply as the whole file and jump to the end, so
//! an open range is streamed through to the end the client asked for.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use futures_util::stream::{self, StreamExt};
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
#[cfg(test)]
use tokio::process::Command;
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;

use crate::cache::SlabCache;
use crate::media::{self, MediaKind};
use crate::mp4::{self, FastStart};
use crate::prefetch::Prefetcher;
use crate::range_math::{self, ByteRange};
use crate::source::RangeSource;

struct Entry {
    source: Arc<dyn RangeSource>,
    kind: MediaKind,
    name: String,
    faststart: Option<Arc<FastStart>>,
}

impl Clone for Entry {
    fn clone(&self) -> Self {
        Self {
            source: Arc::clone(&self.source),
            kind: self.kind,
            name: self.name.clone(),
            faststart: self.faststart.clone(),
        }
    }
}

struct Inner {
    base: String,
    token: String,
    entries: Mutex<std::collections::HashMap<String, Entry>>,
    cache: Arc<SlabCache>,
    prefetch: Prefetcher,
    ffmpeg: Option<PathBuf>,
    /// Bytes handed to a player. This is not the storage download: a slab can
    /// be fetched once and then served again from the cache.
    served: AtomicU64,
}

pub struct StreamServer {
    pub base: String,
    token: String,
    inner: Arc<Inner>,
    shutdown: CancellationToken,
}

impl StreamServer {
    pub async fn start(cache: Arc<SlabCache>, ffmpeg: Option<PathBuf>) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let token = new_token();
        let shutdown = CancellationToken::new();
        let base = format!("http://127.0.0.1:{port}");
        let inner = Arc::new(Inner {
            base: base.clone(),
            token: token.clone(),
            entries: Mutex::new(std::collections::HashMap::new()),
            cache,
            prefetch: Prefetcher::new(1),
            ffmpeg,
            served: AtomicU64::new(0),
        });
        let app = Router::new()
            .route("/v1/:token/raw/:id", get(raw).head(raw))
            .route("/v1/:token/play/:id", get(play).head(play))
            .with_state(Arc::clone(&inner));
        let shut = shutdown.clone();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move { shut.cancelled().await })
                .await;
        });
        Ok(Self {
            base,
            token,
            inner,
            shutdown,
        })
    }

    pub fn raw_url(&self, id: &str) -> String {
        format!("{}/v1/{}/raw/{}", self.base, self.token, id)
    }

    pub fn play_url(&self, id: &str) -> String {
        format!("{}/v1/{}/play/{}", self.base, self.token, id)
    }

    pub fn register(
        &self,
        id: impl Into<String>,
        source: Arc<dyn RangeSource>,
        kind: MediaKind,
        name: impl Into<String>,
    ) {
        self.inner
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id.into(),
                Entry {
                    source,
                    kind,
                    name: name.into(),
                    faststart: None,
                },
            );
    }

    /// Load the header and, when `moov` is at the end, that atom.
    ///
    /// Returns whether the file can be handed to the player without remuxing.
    /// A trailing `moov` is relocated in the byte map ([`FastStart`]) so the
    /// first response contains it. Remux stays for containers that are not
    /// MP4, and for an MP4 whose `moov` could not be patched.
    pub async fn prepare(&self, id: &str) -> Result<bool, String> {
        let entry = self
            .inner
            .entry(id)
            .map_err(|code| format!("missing media ({code})"))?;
        if entry.kind.needs_ffmpeg() || !media::prefetch_tail(&entry.name) {
            return Ok(!entry.kind.needs_ffmpeg());
        }
        let len = entry.source.len();
        if len == 0 {
            return Ok(true);
        }
        let head_end = HEAD_WINDOW.min(len);
        let head = load_range(
            &self.inner,
            id,
            &entry,
            ByteRange {
                start: 0,
                end: head_end,
            },
        )
        .await?;
        if mp4::starts_fast(&head) {
            return Ok(true);
        }
        let mut window = PLAY_WINDOW.min(len).max(1);
        let mut layout = None;
        while layout.is_none() {
            let start = len.saturating_sub(window);
            let tail = load_range(
                &self.inner,
                id,
                &entry,
                ByteRange { start, end: len },
            )
            .await?;
            layout = mp4::faststart_from_tail(len, &head, start, &tail);
            if start == 0 || window >= TAIL_LIMIT.min(len) {
                break;
            }
            window = window.saturating_mul(4).min(TAIL_LIMIT).max(window + 1);
        }
        let native = layout.is_some();
        if let Some(slot) = self
            .inner
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(id)
        {
            if let Some(layout) = layout {
                slot.faststart = Some(Arc::new(layout));
            } else if !slot.kind.needs_ffmpeg() {
                slot.kind = MediaKind::VideoRemux;
            }
        }
        Ok(native)
    }

    pub fn stop(&self) {
        self.inner.prefetch.cancel_all();
        self.shutdown.cancel();
    }

    /// Movie length from the `mvhd` atom, when this file has one.
    pub async fn duration_seconds(&self, id: &str) -> Option<f64> {
        let entry = self.inner.entry(id).ok()?;
        let bounds = entry.source.bounds();
        if bounds.is_empty() {
            return None;
        }
        if let Some(layout) = &entry.faststart {
            return mp4::media_duration_seconds(layout.moov());
        }
        let last = bounds.len() - 1;
        let span = range_math::slab_span(&bounds, last)?;
        let start = span.end.saturating_sub(PLAY_WINDOW).max(span.start);
        let bytes = load_range(&self.inner, id, &entry, ByteRange { start, end: span.end })
            .await
            .ok()?;
        crate::mp4::media_duration_seconds(&bytes)
    }

    /// Bytes written to play responses since the server started.
    pub fn bytes_served(&self) -> u64 {
        self.inner.served.load(Ordering::Relaxed)
    }
}

impl Inner {
    fn authorized(&self, token: &str) -> bool {
        token_eq(token, &self.token)
    }

    fn entry(&self, id: &str) -> Result<Entry, StatusCode> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
            .ok_or(StatusCode::NOT_FOUND)
    }
}

#[derive(Deserialize, Default)]
struct PlayQuery {
    ss: Option<f64>,
}

async fn raw(
    State(inner): State<Arc<Inner>>,
    Path((token, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !inner.authorized(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let entry = match inner.entry(&id) {
        Ok(entry) => entry,
        Err(code) => return code.into_response(),
    };
    match read_response(inner, &id, &entry, headers, false).await {
        Ok(response) => response,
        Err(err) => err,
    }
}

async fn play(
    State(inner): State<Arc<Inner>>,
    Path((token, id)): Path<(String, String)>,
    Query(query): Query<PlayQuery>,
    headers: HeaderMap,
) -> Response {
    if !inner.authorized(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let entry = match inner.entry(&id) {
        Ok(entry) => entry,
        Err(code) => return code.into_response(),
    };
    if entry.kind.needs_ffmpeg() {
        return remux_response(inner, &id, query.ss).await;
    }
    match read_response(inner, &id, &entry, headers, true).await {
        Ok(response) => response,
        Err(err) => err,
    }
}

async fn read_response(
    inner: Arc<Inner>,
    id: &str,
    entry: &Entry,
    headers: HeaderMap,
    count_served: bool,
) -> Result<Response, Response> {
    let total = entry.source.len();
    if total == 0 {
        return Ok(Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_LENGTH, "0")
            .header(header::ACCEPT_RANGES, "bytes")
            .body(Body::empty())
            .unwrap());
    }
    let requested = match headers.get(header::RANGE) {
        Some(value) => {
            let text = value
                .to_str()
                .map_err(|_| StatusCode::BAD_REQUEST.into_response())?;
            range_math::parse_range_header(text, total).map_err(|err| match err {
                range_math::RangeError::Unsatisfiable => (
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    format!("bytes */{total}"),
                )
                    .into_response(),
                range_math::RangeError::Malformed => StatusCode::BAD_REQUEST.into_response(),
            })?
        }
        None => ByteRange {
            start: 0,
            end: total,
        },
    };
    let window = ByteRange {
        start: requested.start.min(total),
        end: requested.end.min(total),
    };
    if window.is_empty() {
        return Err(StatusCode::RANGE_NOT_SATISFIABLE.into_response());
    }
    // WebKit (the Linux and macOS webview) reads an open `bytes=start-` until
    // the response ends, then treats that as the end of the movie. A capped
    // body therefore plays for a few seconds and jumps to the duration.
    // Closed ranges are answered exactly. Open ranges are streamed, in small
    // reads, through to the end the client asked for.
    if window.len() > SERVE_CAP {
        return Ok(streaming_response(
            inner,
            id.to_string(),
            entry.clone(),
            total,
            window,
            count_served,
        ));
    }
    let body = read_played(&inner, id, entry, window)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e).into_response())?;
    if count_served {
        inner
            .served
            .fetch_add(body.len() as u64, Ordering::Relaxed);
    }
    Ok(ranged_response(entry, total, window, body.to_vec()))
}

const PLAY_WINDOW: u64 = 1024 * 1024;
const HEAD_WINDOW: u64 = 3 * 1024 * 1024;
const TAIL_LIMIT: u64 = 32 * 1024 * 1024;
const SERVE_CAP: u64 = 2 * 1024 * 1024;

fn streaming_response(
    inner: Arc<Inner>,
    id: String,
    entry: Entry,
    total: u64,
    window: ByteRange,
    count_served: bool,
) -> Response {
    let end = window.end;
    let described = entry.clone();
    let stream = stream::unfold(window.start, move |at| {
        let inner = Arc::clone(&inner);
        let id = id.clone();
        let entry = entry.clone();
        async move {
            if at >= end {
                return None;
            }
            let chunk_end = (at + SERVE_CAP).min(end);
            let chunk = ByteRange {
                start: at,
                end: chunk_end,
            };
            match read_played(&inner, &id, &entry, chunk).await {
                Ok(bytes) => {
                    if count_served {
                        inner
                            .served
                            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    }
                    Some((Ok::<Bytes, std::io::Error>(bytes), chunk_end))
                }
                Err(err) => Some((
                    Err(std::io::Error::new(std::io::ErrorKind::Other, err)),
                    end,
                )),
            }
        }
    });
    header_response(&described, total, window, Body::from_stream(stream), window.len())
}

async fn read_played(
    inner: &Inner,
    id: &str,
    entry: &Entry,
    range: ByteRange,
) -> Result<Bytes, String> {
    let Some(layout) = &entry.faststart else {
        return load_range(inner, id, entry, range).await;
    };
    let mut out = Vec::with_capacity(range.len() as usize);
    for piece in layout.pieces(range.start, range.end) {
        match piece {
            mp4::FastPiece::Original { start, end } => {
                let bytes = load_range(inner, id, entry, ByteRange { start, end }).await?;
                out.extend_from_slice(&bytes);
            }
            mp4::FastPiece::Moov { offset, len } => {
                let moov = layout.moov();
                let end = offset.saturating_add(len).min(moov.len());
                out.extend_from_slice(&moov[offset.min(end)..end]);
            }
        }
    }
    if out.len() as u64 != range.len() {
        return Err(format!(
            "short media read {} of {}",
            out.len(),
            range.len()
        ));
    }
    Ok(Bytes::from(out))
}

fn ranged_response(entry: &Entry, total: u64, window: ByteRange, body: Vec<u8>) -> Response {
    header_response(entry, total, window, Body::from(body), window.len())
}

fn header_response(entry: &Entry, total: u64, window: ByteRange, body: Body, len: u64) -> Response {
    let status = if window.start == 0 && window.end == total {
        StatusCode::OK
    } else {
        StatusCode::PARTIAL_CONTENT
    };
    let mut builder = Response::builder()
        .status(status)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(
            header::CONTENT_TYPE,
            media::content_type(entry.kind, &entry.name),
        )
        .header(header::CONTENT_LENGTH, len);
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{}", window.start, window.end - 1, total),
        );
    }
    builder.body(body).unwrap()
}

async fn load_range(
    inner: &Inner,
    id: &str,
    entry: &Entry,
    range: ByteRange,
) -> Result<Bytes, String> {
    if range.is_empty() {
        return Ok(Bytes::new());
    }
    if let Some(hit) = inner.cache.range_get(id, range.start, range.end) {
        if hit.len() as u64 == range.len() {
            return Ok(hit);
        }
    }
    let bytes = entry
        .source
        .read_range(range, &CancellationToken::new())
        .await
        .map_err(|err| err.to_string())?;
    inner
        .cache
        .range_put(id, range.start, range.end, bytes.clone());
    Ok(bytes)
}

async fn remux_response(inner: Arc<Inner>, id: &str, ss: Option<f64>) -> Response {
    let Some(ffmpeg) = inner.ffmpeg.clone() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "ffmpeg is not available").into_response();
    };
    let input = format!("{}/v1/{}/raw/{}", inner.base, inner.token, id);
    let mut command = crate::process::tokio_command(&ffmpeg);
    command.arg("-hide_banner").arg("-loglevel").arg("error");
    if let Some(ss) = ss.filter(|n| *n > 0.0) {
        command.arg("-ss").arg(format!("{ss:.3}"));
    }
    command
        .arg("-i")
        .arg(&input)
        .args([
            "-c",
            "copy",
            "-f",
            "mp4",
            "-movflags",
            "frag_keyframe+empty_moov+default_base_moof",
            "pipe:1",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => return (StatusCode::SERVICE_UNAVAILABLE, err.to_string()).into_response(),
    };
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "ffmpeg produced no output",
            )
                .into_response()
        }
    };
    tokio::spawn(async move {
        let mut err = Vec::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_end(&mut err).await;
        }
        let _ = child.wait().await;
    });
    let served = Arc::clone(&inner);
    let stream = ReaderStream::new(stdout).map(move |item| {
        if let Ok(bytes) = &item {
            served.served.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        }
        item
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(Body::from_stream(stream))
        .unwrap()
}

fn new_token() -> String {
    let mut bytes = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    hex::encode(bytes)
}

fn token_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Used by tests that want to know the tail was fetched.
pub fn tail_has_moov(bytes: &[u8]) -> bool {
    mp4::contains_box(bytes, b"moov")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::SourceError;
    use async_trait::async_trait;
    use std::sync::Mutex as StdMutex;

    struct OrderSource {
        inner: crate::source::MemorySource,
        order: Arc<StdMutex<Vec<usize>>>,
    }

    #[async_trait]
    impl RangeSource for OrderSource {
        fn len(&self) -> u64 {
            self.inner.len()
        }
        fn bounds(&self) -> Vec<u64> {
            self.inner.bounds()
        }
        async fn read_slab(
            &self,
            index: usize,
            cancel: &CancellationToken,
        ) -> Result<Bytes, SourceError> {
            self.order.lock().unwrap().push(index);
            self.inner.read_slab(index, cancel).await
        }
    }

    fn box4(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let size = (8 + payload.len()) as u32;
        let mut out = size.to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    #[tokio::test]
    async fn range_requests_and_moov_tail_and_mkv_remux() {
        let ffmpeg = PathBuf::from("ffmpeg");
        assert!(
            Command::new(&ffmpeg)
                .arg("-version")
                .output()
                .await
                .unwrap()
                .status
                .success(),
            "ffmpeg is required for the streaming integration test"
        );

        let dir = tempfile::tempdir().unwrap();
        let mp4 = dir.path().join("clip.mp4");
        let mkv = dir.path().join("clip.mkv");
        let status = Command::new(&ffmpeg)
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x120:rate=8:duration=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&mp4)
            .output()
            .await
            .unwrap();
        assert!(
            status.status.success(),
            "{}",
            String::from_utf8_lossy(&status.stderr)
        );
        let status = Command::new(&ffmpeg)
            .args(["-y", "-i"])
            .arg(&mp4)
            .args(["-c", "copy"])
            .arg(&mkv)
            .output()
            .await
            .unwrap();
        assert!(
            status.status.success(),
            "{}",
            String::from_utf8_lossy(&status.stderr)
        );

        let mp4_bytes = std::fs::read(&mp4).unwrap();
        let mkv_bytes = std::fs::read(&mkv).unwrap();
        let cache = Arc::new(
            SlabCache::new(dir.path().join("cache"), 8 * 1024 * 1024, 32 * 1024 * 1024).unwrap(),
        );
        let server = StreamServer::start(cache, Some(ffmpeg)).await.unwrap();
        server.register(
            "mp4",
            Arc::new(crate::source::MemorySource::new(mp4_bytes.clone(), 4096)),
            MediaKind::VideoNative,
            "clip.mp4",
        );
        server.register(
            "mkv",
            Arc::new(crate::source::MemorySource::new(mkv_bytes, 4096)),
            MediaKind::VideoRemux,
            "clip.mkv",
        );

        let client = reqwest::Client::new();
        let response = client
            .get(server.raw_url("mp4"))
            .header("Range", "bytes=0-15")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 206);
        assert!(response.headers().get("content-range").is_some());
        let got = response.bytes().await.unwrap();
        assert_eq!(&got[..], &mp4_bytes[..16]);

        let denied = client
            .get(format!("{}/v1/nope/raw/mp4", server.base))
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), 403);

        let mut slow = box4(b"ftyp", b"isom");
        let payload_at = (slow.len() + 8) as u32;
        slow.extend(box4(b"mdat", &[7u8; 80]));
        let mut stco = vec![0u8; 8];
        stco[4..8].copy_from_slice(&1u32.to_be_bytes());
        stco.extend_from_slice(&payload_at.to_be_bytes());
        slow.extend(box4(b"moov", &box4(b"stbl", &box4(b"stco", &stco))));
        let order = Arc::new(StdMutex::new(Vec::new()));
        server.register(
            "slow",
            Arc::new(OrderSource {
                inner: crate::source::MemorySource::new(slow.clone(), 32),
                order: Arc::clone(&order),
            }),
            MediaKind::VideoNative,
            "movie.mp4",
        );
        assert!(
            server.prepare("slow").await.unwrap(),
            "a trailing moov should be relocated instead of remuxing the file"
        );
        let relocated = client
            .get(server.play_url("slow"))
            .header("Range", "bytes=0-31")
            .send()
            .await
            .unwrap();
        assert_eq!(relocated.status(), 206);
        let relocated = relocated.bytes().await.unwrap();
        assert_eq!(&relocated[4..8], b"ftyp");
        assert!(
            relocated.windows(4).any(|window| window == b"moov"),
            "the first response should include moov, got {relocated:?}"
        );
        let seen = order.lock().unwrap().clone();
        assert!(
            seen.iter().any(|index| *index > 0) && seen.contains(&0),
            "prepare should fetch the tail slab and the head, got {seen:?}"
        );

        let open = client.get(server.play_url("slow")).send().await.unwrap();
        assert!(open.status() == 200 || open.status() == 206);
        let open_body = open.bytes().await.unwrap();
        assert!(
            open_body.windows(4).any(|window| window == b"moov"),
            "an open GET has to include the whole moov"
        );

        let remuxed = client.get(server.play_url("mkv")).send().await.unwrap();
        assert_eq!(remuxed.status(), 200);
        let body = remuxed.bytes().await.unwrap();
        assert!(body.len() > 8, "remux produced {} bytes", body.len());
        assert_eq!(&body[4..8], b"ftyp");
        server.stop();
    }

    #[tokio::test]
    async fn open_get_includes_a_moov_larger_than_the_two_mebibyte_cap() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(
            SlabCache::new(dir.path().join("cache"), 8 * 1024 * 1024, 32 * 1024 * 1024).unwrap(),
        );
        let server = StreamServer::start(cache, None).await.unwrap();
        let mut file = box4(b"ftyp", b"isom");
        let free = box4(b"free", &vec![0u8; 2 * 1024 * 1024 + 4096]);
        file.extend(box4(b"moov", &free));
        let moov_end = file.len();
        file.extend(box4(b"mdat", &[9u8; 64]));
        server.register(
            "wide",
            Arc::new(crate::source::MemorySource::new(file, 1024 * 1024)),
            MediaKind::VideoNative,
            "wide.mp4",
        );
        let client = reqwest::Client::new();
        let response = client.get(server.play_url("wide")).send().await.unwrap();
        assert!(response.status() == 200 || response.status() == 206);
        let body = response.bytes().await.unwrap();
        assert!(body.len() > 2 * 1024 * 1024, "body stayed inside the 2 MiB cap");
        assert!(
            body.len() >= moov_end,
            "body {} did not cover moov end {moov_end}",
            body.len()
        );
        assert!(crate::mp4::truncated_moov_end(&body).is_none());
        server.stop();
    }

    #[tokio::test]
    async fn open_range_reaches_media_two_minutes_in_and_a_seek_matches() {
        let marker_at = 5_000_000usize;
        let marker = b"AT120SECONDS";
        let total = 8_000_000usize;
        let mut file = box4(b"ftyp", b"isom");
        file.extend(box4(b"moov", b"head"));
        let payload_len = total - file.len() - 8;
        let mut payload = vec![0u8; payload_len];
        let local = marker_at - file.len() - 8;
        payload[local..local + marker.len()].copy_from_slice(marker);
        file.extend(box4(b"mdat", &payload));
        assert_eq!(file.len(), total);
        assert_eq!(&file[marker_at..marker_at + marker.len()], marker);

        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(
            SlabCache::new(dir.path().join("cache"), 16 * 1024 * 1024, 32 * 1024 * 1024).unwrap(),
        );
        let server = StreamServer::start(cache, None).await.unwrap();
        server.register(
            "long",
            Arc::new(crate::source::MemorySource::new(file.clone(), 4 * 1024 * 1024)),
            MediaKind::VideoNative,
            "long.mp4",
        );
        let client = reqwest::Client::new();
        let response = client
            .get(server.play_url("long"))
            .header("Range", "bytes=0-")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers().get("content-length").unwrap().to_str().unwrap(),
            file.len().to_string()
        );
        let body = response.bytes().await.unwrap();
        assert_eq!(body.len(), file.len(), "an open range must not end early");
        assert_eq!(&body[marker_at..marker_at + marker.len()], marker);

        let end = marker_at + marker.len() - 1;
        let seek = client
            .get(server.play_url("long"))
            .header("Range", format!("bytes={marker_at}-{end}"))
            .send()
            .await
            .unwrap();
        assert_eq!(seek.status(), 206);
        assert_eq!(
            seek.headers().get("content-range").unwrap().to_str().unwrap(),
            format!("bytes {marker_at}-{end}/{total}")
        );
        assert_eq!(seek.bytes().await.unwrap().as_ref(), marker);
        server.stop();
    }
}
