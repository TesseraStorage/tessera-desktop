use std::collections::VecDeque;
use std::io;
#[cfg(feature = "fs")]
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::congestion::{InflightController, SamplePermit, UPLOAD_INFLIGHT_CAP};
use crate::diagnostics;
use crate::encryption::{EncryptionKey, encrypt_shard};
use crate::erasure_coding::{self, ErasureCoder, ReadSlab, SlabReader};
use crate::hosts::{HostQueue, InflightGuard, QueueError, RPCError};
use crate::shard_failure_kind::{ShardFailureKind, classify_rpc_error};
use crate::slabs::SlabVersion;
use crate::task::AbortOnDropHandle;
use crate::time::{Duration, Elapsed, Instant, sleep};
use crate::{
    AppKey, AttemptStartedCallback, Download, DownloadOptions, Hosts, Object, PackedUploadOptions,
    Sector, ShardProgress, ShardProgressCallback, Slab, UploadOptions,
};
use bytes::Bytes;
use log::debug;
use sia_core::rhp4::SECTOR_SIZE;
use sia_core::signing::PublicKey;
use std::pin::Pin;
use std::task::{Context, Poll};
use thiserror::Error;
use tokio::io::{AsyncRead, BufReader, ReadBuf};
use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;

/// RAII increment of the pipeline's waiting-shard count. Held while a
/// shard has no upload attempt in flight (encode, encrypt, or a permit
/// wait) and dropped once it does, so the racing gate stays balanced
/// even when tasks are cancelled mid-wait.
struct WaitingGuard(watch::Sender<usize>);

impl WaitingGuard {
    fn new(waiting: watch::Sender<usize>) -> Self {
        // Only notify on the 0 boundary to avoid spurious wakes
        waiting.send_if_modified(|w| {
            *w = w.saturating_add(1);
            *w == 1
        });
        Self(waiting)
    }
}

impl Drop for WaitingGuard {
    fn drop(&mut self) {
        self.0.send_if_modified(|w| {
            *w = w.saturating_sub(1);
            *w == 0
        });
    }
}

struct ShardUpload {
    limiter: Arc<UploadLimiter>,
    client: Hosts,
    hosts: Arc<Mutex<HostQueue>>,
    account_key: Arc<AppKey>,
    data: Bytes,
    slab_index: usize,
    shard_index: usize,
    waiting: watch::Sender<usize>,
    attempt_started: Option<AttemptStartedCallback>,
    /// One refill at a time for this slab, so the other shards wait for it
    /// instead of each asking the indexer.
    refill_lock: Arc<tokio::sync::Mutex<()>>,
    /// Shard count plus [`HOST_MARGIN`]. Below this, the slab asks for hosts.
    need: usize,
}

struct SectorUploadResult {
    sector: Sector,
    shard_index: usize,
    elapsed: Duration,
}

/// The last few shards of the upload get a second attempt on another host
/// without waiting out a full slow write.
const TAIL_HEDGE: Duration = Duration::from_secs(30);
/// Spare hosts kept above the shards in one slab. A 30-shard slab asks for
/// a new list once fewer than 35 hosts are usable. The request itself still
/// asks for the same list the indexer already returns.
const HOST_MARGIN: usize = 5;
/// Unused hosts ordinary copies leave alone. A last piece may use them.
const STRAGGLER_RESERVE: usize = 3;
/// Extra copies for the whole upload. Two sector writes is about a tenth of
/// a full 20 Mbps link; more than that crowds out the pieces already running.
const MAX_CONCURRENT_HEDGES: usize = 2;
/// Extra copies one piece may start because it is slow. A later copy is
/// only a replacement for one that failed.
const MAX_EXTRAS_PER_PIECE: usize = 2;

fn prices_expired_error(err: &RPCError) -> bool {
    err.to_string()
        .to_ascii_lowercase()
        .contains("prices expired")
}

fn dropout_reason(err: &RPCError) -> &'static str {
    if classify_rpc_error(err) == ShardFailureKind::OutOfFunds {
        return "not enough funds";
    }
    if matches!(err, RPCError::Elapsed(_)) {
        return "timed out";
    }
    let text = err.to_string().to_ascii_lowercase();
    if text.contains("peer closed") || text.contains("connection reset") {
        return "connection closed";
    }
    if text.contains("no endpoint") || text.contains("unknown host") || text.contains("dns") {
        return "could not connect";
    }
    if text.contains("timed out") || text.contains("timeout") {
        return "timed out";
    }
    "host error"
}

/// How long an attempt may sit with no bytes before it is a failure.
/// The 20 s floor covers the dial and the round trip. A short share must
/// not shrink that floor: that cut off connects on a 300 ms link. The
/// piece's share of the link is used when it is longer than the floor.
fn idle_after(share: Duration) -> Duration {
    share.saturating_mul(2).max(Duration::from_secs(20))
}

const INITIAL_INFLIGHT: usize = 16;
const MIN_INFLIGHT: usize = 2;

/// How many shard writes are running, and how long each one is allowed to take.
/// The app uses this so a slow upload that is still sending is not treated as stalled.
#[derive(Debug)]
pub struct UploadPace {
    active: std::sync::atomic::AtomicUsize,
    timeout_ms: std::sync::atomic::AtomicU64,
}

pub(crate) struct WriteActivity {
    pace: Arc<UploadPace>,
}

impl Drop for WriteActivity {
    fn drop(&mut self) {
        self.pace
            .active
            .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

impl UploadPace {
    pub fn new() -> Self {
        Self {
            active: std::sync::atomic::AtomicUsize::new(0),
            timeout_ms: std::sync::atomic::AtomicU64::new(90_000),
        }
    }

    pub fn writes_active(&self) -> bool {
        self.active.load(std::sync::atomic::Ordering::Relaxed) > 0
    }

    pub fn write_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(
            self.timeout_ms
                .load(std::sync::atomic::Ordering::Relaxed)
                .max(1),
        )
    }

    pub(crate) fn set_timeout(&self, timeout: Duration) {
        self.timeout_ms.store(
            timeout.as_millis() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    pub(crate) fn enter(self: &Arc<Self>) -> WriteActivity {
        self.active
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        WriteActivity {
            pace: Arc::clone(self),
        }
    }
}

impl Default for UploadPace {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn default_slabs_in_memory(slab_size: usize) -> usize {
    (crate::default_memory_budget() / slab_size as u64).max(1) as usize
}

#[cfg(target_arch = "wasm32")]
fn default_slabs_in_memory(_slab_size: usize) -> usize {
    2
}

/// Gates concurrent shard uploads at the [`InflightController`]'s current
/// limit. Replaces a fixed semaphore so the limit can adapt while uploads are
/// in flight.
struct UploadLimiter {
    inflight: Mutex<usize>,
    /// Extra copies running above the normal fan-out. Capped so they cannot
    /// take the link away from a large upload.
    hedges: Mutex<usize>,
    /// Shards whose memory is committed but whose upload hasn't finished yet.
    /// Limits slab encoding so it can't runaway with memory that will sit idle.
    committed: Mutex<usize>,
    notify: Notify,
    /// Wakes the slab gate ([`Self::reserve`]) when the backlog drops or the
    /// limit grows.
    capacity: Notify,
    controller: InflightController,
    pace: Option<Arc<UploadPace>>,
}

impl UploadLimiter {
    fn new(initial: usize, floor: usize, cap: usize) -> Self {
        Self {
            inflight: Mutex::new(0),
            hedges: Mutex::new(0),
            committed: Mutex::new(0),
            notify: Notify::new(),
            capacity: Notify::new(),
            controller: InflightController::for_upload(initial, floor, cap),
            pace: None,
        }
    }

    /// Waits until the committed backlog leaves room for another slab, then
    /// commits `shards` and returns one [`ShardPermit`] per shard. The backlog
    /// is allowed to reach `limit + shards`. Enough to keep `limit` shards in
    /// flight plus one slab of lookahead, so slabs interleave within the memory
    /// budge.
    async fn reserve(self: &Arc<Self>, shards: usize) -> Vec<ShardPermit> {
        let notified = self.capacity.notified();
        tokio::pin!(notified);
        loop {
            // Register before checking so a wake between the check and the
            // await isn't lost.
            notified.as_mut().enable();
            {
                let mut committed = self.committed.lock().unwrap();
                // `limit + shards`: the in-flight target plus a slab of
                // lookahead. `+ shards <= cap`: the new slab must still fit the
                // memory budget. The first slab always fits since `shards <=
                // cap`, so a slab larger than the limit never deadlocks.
                if *committed < self.controller.limit() + shards
                    && *committed + shards <= self.controller.cap()
                {
                    *committed += shards;
                    return (0..shards)
                        .map(|_| ShardPermit {
                            limiter: self.clone(),
                        })
                        .collect();
                }
            }
            notified.as_mut().await;
            notified.set(self.capacity.notified());
        }
    }

    async fn acquire(self: &Arc<Self>) -> UploadPermit {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        loop {
            // Register before checking so a wake between the check and the
            // await isn't lost.
            notified.as_mut().enable();
            if let Some(permit) = self.try_acquire() {
                return permit;
            }
            notified.as_mut().await;
            notified.set(self.notify.notified());
        }
    }

    fn try_acquire(self: &Arc<Self>) -> Option<UploadPermit> {
        let limit = self.controller.limit();
        let hedges = *self.hedges.lock().unwrap();
        let mut inflight = self.inflight.lock().unwrap();
        // Extra copies sit in `inflight` too, but they must not use up the
        // slots the pieces themselves are waiting for.
        if inflight.saturating_sub(hedges) < limit {
            *inflight += 1;
            Some(UploadPermit {
                limiter: self.clone(),
                hedge: false,
            })
        } else {
            None
        }
    }

    /// An extra copy. It does not consume a piece's slot. At most
    /// [`MAX_CONCURRENT_HEDGES`] run at once.
    fn try_acquire_hedge(self: &Arc<Self>) -> Option<UploadPermit> {
        let mut hedges = self.hedges.lock().unwrap();
        if *hedges >= MAX_CONCURRENT_HEDGES {
            return None;
        }
        *hedges += 1;
        *self.inflight.lock().unwrap() += 1;
        Some(UploadPermit {
            limiter: self.clone(),
            hedge: true,
        })
    }

    /// Issues a sampling token; capture it at dispatch and hand it back to
    /// [`Self::record`] on completion.
    fn sample(&self) -> SamplePermit {
        self.controller.sample()
    }

    /// Feeds a completion to the controller and wakes parked acquirers for any
    /// newly opened slots.
    fn record(&self, permit: SamplePermit, elapsed: Duration, ok: bool, peers: usize) {
        self.controller.note_share(elapsed, ok, peers.max(1));
        let delta = self.controller.record(permit, elapsed, ok);
        if let Some(pace) = &self.pace {
            pace.set_timeout(self.controller.write_timeout());
        }
        for _ in 0..delta.max(0) {
            self.notify.notify_one();
        }
        if delta > 0 {
            // the limit grew recheck the slab gate
            self.capacity.notify_one();
        }
    }
}

/// Permit for one shard-upload attempt. On drop — including task cancellation —
/// it releases the slot and wakes a waiter.
struct UploadPermit {
    limiter: Arc<UploadLimiter>,
    hedge: bool,
}

impl Drop for UploadPermit {
    fn drop(&mut self) {
        *self.limiter.inflight.lock().unwrap() -= 1;
        if self.hedge {
            let mut hedges = self.limiter.hedges.lock().unwrap();
            *hedges = hedges.saturating_sub(1);
        }
        self.limiter.notify.notify_one();
    }
}

/// Holds a host that was taken out of the slab pool for one attempt.
/// If the attempt is cancelled because another copy finished first, the
/// host goes back to the unused pool. A finished attempt settles the host
/// itself (kept, retried, or parked) and sets `settled`.
struct HostClaim {
    hosts: Arc<Mutex<HostQueue>>,
    host: PublicKey,
    settled: bool,
}

impl Drop for HostClaim {
    fn drop(&mut self) {
        if !self.settled {
            self.hosts.lock().unwrap().release(self.host);
        }
    }
}

/// Reservation for one buffered shard's memory, issued by
/// [`UploadLimiter::reserve`]. Held from encode until the shard's upload
/// finishes; on drop — including a failed or cancelled shard — it frees the
/// slot in the backlog and wakes the slab gate.
struct ShardPermit {
    limiter: Arc<UploadLimiter>,
}

impl Drop for ShardPermit {
    fn drop(&mut self) {
        *self.limiter.committed.lock().unwrap() -= 1;
        self.limiter.capacity.notify_one();
    }
}

impl ShardUpload {
    fn spawn_write(
        &self,
        tasks: &mut JoinSet<Result<SectorUploadResult, (PublicKey, UploadError)>>,
        host_key: PublicKey,
        inflight: InflightGuard,
        write_timeout: Duration,
        permit: UploadPermit,
    ) -> tokio::task::AbortHandle {
        let client = self.client.clone();
        let hosts = self.hosts.clone();
        let limiter = self.limiter.clone();
        let account_key = self.account_key.clone();
        let data = self.data.clone();
        let slab_index = self.slab_index;
        let shard_index = self.shard_index;
        let attempt_started = self.attempt_started.clone();
        let pace = self.limiter.pace.clone();
        let fut = async move {
            let failed_host = host_key;
            let outcome: Result<SectorUploadResult, UploadError> = async move {
            let _writing = pace.as_ref().map(|pace| pace.enter());
            let _permit = permit;
            // Hold the inflight guard for the duration of the RPC so the
            // host's load is visible to concurrent pickers; dropped here
            // either after success or failure.
            let _inflight = inflight;
            let mut claim = HostClaim {
                hosts: hosts.clone(),
                host: host_key,
                settled: false,
            };
            let sample = limiter.sample();
            // The concurrency this write actually shares the link with.
            // Reading it again at completion under-counts and makes a later
            // hedge wait as if the piece were much larger than its share.
            let peers = (*limiter.inflight.lock().unwrap()).max(1);
            let nbytes = data.len() as u64;
            let share = limiter
                .controller
                .expected_write(peers)
                .unwrap_or_else(|| client.write_estimate(nbytes as u32));
            let idle = idle_after(share);
            // The attempt callback runs inside `Hosts::write_sector`,
            // after price negotiation and before the WriteSector RPC.
            let start = Instant::now();
            let result = client
                .write_sector(
                    host_key,
                    &account_key.0,
                    data,
                    write_timeout.max(idle),
                    idle,
                    attempt_started.as_ref(),
                )
                .await;
            let elapsed = start.elapsed();
            client.note_pace(host_key, nbytes, elapsed, peers as u32, result.is_ok());
            limiter.record(sample, elapsed, result.is_ok(), peers);
            let unfunded = result.as_ref().err().is_some_and(|err| {
                classify_rpc_error(err) == ShardFailureKind::OutOfFunds
            });
            let refused = result.as_ref().err().is_some_and(|err| {
                !prices_expired_error(err)
                    && classify_rpc_error(err) == ShardFailureKind::HostRefusedOther
            });
            if result.is_ok() {
                client.note_write_success();
            }
            if result.is_ok() {
                claim.settled = true;
            }
            let root = result
                .inspect_err(|e| {
                    claim.settled = true;
                    debug!(
                        "slab {slab_index} shard {shard_index} upload to host {host_key} failed after {elapsed:?} {e}",
                    );
                    let reason = if unfunded {
                        "not enough funds"
                    } else {
                        dropout_reason(e)
                    };
                    let mut queue = hosts.lock().unwrap();
                    let dropped = if unfunded {
                        client.mark_failed(host_key);
                        client.mark_unpaid(host_key);
                        queue.retire(host_key);
                        true
                    } else if prices_expired_error(e) {
                        client.forget_prices();
                        queue.release(host_key);
                        false
                    } else if refused {
                        client.mark_failed(host_key);
                        queue.exclude(host_key);
                        client.add_failure(host_key);
                        true
                    } else {
                        // Only a write that actually waited counts as the link
                        // being down. An immediate close is one bad host, and
                        // the upload should try the next one.
                        let waited = elapsed >= Duration::from_secs(20)
                            || matches!(e, RPCError::Elapsed(_));
                        if waited {
                            client.note_transport_failure();
                        }
                        if client.in_outage() {
                            // The link is down. Put the host back and do not
                            // spend the slab's retries on it. This host did
                            // not fail on its own.
                            queue.release(host_key);
                            client.end_probe();
                            false
                        } else {
                            client.mark_failed(host_key);
                            if queue.retry(host_key) {
                                true
                            } else {
                                let delay = client.cool_host(host_key);
                                queue.park(host_key, delay);
                                client.add_failure(host_key);
                                true
                            }
                        }
                    };
                    let usable = queue.usable();
                    drop(queue);
                    if dropped {
                        diagnostics::record_dropout(
                            slab_index, shard_index, reason, elapsed, usable,
                        );
                    }
                })?;
            debug!(
                "slab {slab_index} shard {shard_index} uploaded to {host_key} in {:?}",
                elapsed
            );
            Ok(SectorUploadResult {
                sector: Sector { root, host_key },
                shard_index,
                elapsed,
            })
            }
            .await;
            outcome.map_err(|err| (failed_host, err))
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            tasks.spawn(fut)
        }
        #[cfg(target_arch = "wasm32")]
        {
            tasks.spawn_local(fut)
        }
    }

    /// Atomically pick the next-best host for this shard from the slab's
    /// pool and reserve an inflight slot on it. The returned guard must
    /// travel with the spawned write task so the reservation lives until
    /// the RPC finishes.
    fn pick_next_host(&self, skip: &[PublicKey]) -> Option<(PublicKey, InflightGuard)> {
        let peers = (*self.limiter.inflight.lock().unwrap()).max(1) as u32;
        let mut queue = self.hosts.lock().unwrap();
        if skip.is_empty() {
            queue.pick_at(peers)
        } else {
            queue.pick_except_at(skip, peers)
        }
    }

    fn in_tail(&self) -> bool {
        let waiting = *self.waiting.borrow();
        let inflight = *self.limiter.inflight.lock().unwrap();
        let limit = self.limiter.controller.limit().max(1);
        let slab = self.need.saturating_sub(HOST_MARGIN).max(1);
        let last_fraction = waiting.saturating_mul(20) <= slab;
        last_fraction || (waiting == 0 && inflight < limit)
    }

    fn write_timeout(&self) -> Duration {
        let queued = (*self.limiter.inflight.lock().unwrap()).max(1);
        let timeout = self
            .limiter
            .controller
            .write_timeout_in_tail(queued, self.in_tail());
        if let Some(pace) = &self.limiter.pace {
            pace.set_timeout(timeout);
        }
        timeout
    }

    /// How long one piece should run before another copy starts.
    ///
    /// The clock is the piece's own start, whether or not the slab is in its
    /// tail. The wait is the piece's share of the link (a finished piece
    /// already includes the round trip) and at least 30 seconds. A sub-second
    /// estimate is a fast link or a test, where the floor would outlast the write.
    fn hedge_after(&self) -> Duration {
        let inflight = (*self.limiter.inflight.lock().unwrap()).max(1);
        let share = self
            .limiter
            .controller
            .expected_write(inflight)
            .unwrap_or_else(|| self.client.write_estimate(self.data.len() as u32));
        if share < Duration::from_secs(1) {
            return share.saturating_mul(2).max(Duration::from_millis(20));
        }
        share.max(TAIL_HEDGE)
    }

    /// Asks for a new host list when this slab is running out of spares, and
    /// merges any hosts the slab has not already claimed.
    async fn maybe_refill(&self) -> Result<(), UploadError> {
        {
            let mut queue = self.hosts.lock().unwrap();
            let reclaimed = self.client.reclaim();
            queue.extend(reclaimed);
            if queue.healthy_free() >= self.need {
                return Ok(());
            }
        }
        let Some(refill) = self.client.refill() else {
            return Ok(());
        };
        let _guard = self.refill_lock.lock().await;
        {
            let mut queue = self.hosts.lock().unwrap();
            let reclaimed = self.client.reclaim();
            queue.extend(reclaimed);
            if queue.healthy_free() >= self.need {
                return Ok(());
            }
        }
        if !self.client.try_begin_fetch() {
            return Ok(());
        }
        let fetched = match refill().await {
            Ok(hosts) => hosts,
            Err(err) if err == "fatal-funds" => {
                return Err(UploadError::HostAccountsUnfunded);
            }
            Err(err) if err == "fatal-auth" => {
                return Err(UploadError::ApiError(crate::app_client::Error::Custom(
                    "Sign in again to continue this upload.".into(),
                )));
            }
            Err(err) => {
                if err.contains("429") {
                    self.client.note_rate_limit();
                } else {
                    self.client.pause_refill();
                }
                debug!(
                    "slab {} shard {} host list refill did not finish ({err}); keeping current hosts",
                    self.slab_index, self.shard_index
                );
                diagnostics::record_busy();
                return Ok(());
            }
        };
        let received = fetched.len();
        self.client.update(fetched.clone(), false);
        let keys: Vec<PublicKey> = fetched
            .into_iter()
            .filter(|host| host.good_for_upload && !self.client.is_blocked(&host.public_key))
            .map(|host| host.public_key)
            .collect();
        let added = self.hosts.lock().unwrap().extend(keys);
        debug!(
            "slab {} shard {} refilled hosts: received {received}, added {added}, usable {}",
            self.slab_index,
            self.shard_index,
            self.hosts.lock().unwrap().usable()
        );
        diagnostics::record_refill(received);
        Ok(())
    }

    /// Picks a host. An empty pool waits for a cooled host, a fresh list, or
    /// the link to come back. It does not fail the upload.
    async fn acquire_host(
        &self,
        skip: &[PublicKey],
    ) -> Result<(PublicKey, InflightGuard), UploadError> {
        let mut pause = Duration::from_secs(2);
        loop {
            if self.client.in_outage() {
                if self.client.try_begin_probe() {
                    self.maybe_refill().await?;
                    if let Some(picked) = self.pick_next_host(skip) {
                        return Ok(picked);
                    }
                    self.client.end_probe();
                }
                let wait = self
                    .hosts
                    .lock()
                    .unwrap()
                    .next_wake()
                    .unwrap_or(Duration::from_secs(1))
                    .clamp(Duration::from_millis(200), Duration::from_secs(5));
                self.client.wait_for_link(wait).await;
                continue;
            }
            self.maybe_refill().await?;
            if let Some(picked) = self.pick_next_host(skip) {
                if self.hosts.lock().unwrap().usable() < self.need {
                    self.maybe_refill().await?;
                }
                return Ok(picked);
            }
            self.client.forget_prices();
            self.maybe_refill().await?;
            if let Some(picked) = self.pick_next_host(skip) {
                return Ok(picked);
            }
            let (funds, cooling, wait) = {
                let queue = self.hosts.lock().unwrap();
                (
                    queue.blocked_on_funds(),
                    queue.cooling(),
                    queue.next_wake().unwrap_or(pause),
                )
            };
            if funds && !cooling {
                return Err(UploadError::HostAccountsUnfunded);
            }
            let wait = wait.clamp(Duration::from_millis(200), Duration::from_secs(30));
            debug!(
                "slab {} shard {} waiting {wait:?} for a host to rejoin",
                self.slab_index, self.shard_index
            );
            sleep(wait).await;
            pause = (pause * 2).min(Duration::from_secs(30));
        }
    }

    async fn upload_shard(
        self,
        waiting_guard: WaitingGuard,
    ) -> Result<SectorUploadResult, UploadError> {
        let permit = self.limiter.acquire().await;
        // This shard is about to have an attempt in flight; it no longer
        // blocks racing.
        drop(waiting_guard);
        let mut failed: Vec<PublicKey> = Vec::new();
        let (initial, initial_guard) = self.acquire_host(&failed).await?;
        let started = Instant::now();
        let mut tasks = JoinSet::new();
        let _primary = self.spawn_write(
            &mut tasks,
            initial,
            initial_guard,
            self.write_timeout(),
            permit,
        );
        let mut current = initial;
        let mut copies: Vec<LiveCopy> = Vec::new();
        let mut extras_started = 0usize;
        loop {
            let delay = self.hedge_after();
            // Remember that a long-running host is slow, but do not abort the
            // copy to start another. Aborting every cycle piled up backups
            // that never finished, including hosts that had already failed.
            let peers_now = (*self.limiter.inflight.lock().unwrap()).max(1) as u32;
            if started.elapsed() >= delay {
                self.client.mark_slow_observed(
                    initial,
                    SECTOR_SIZE as u64,
                    started.elapsed(),
                    peers_now,
                );
            }
            for copy in &copies {
                if copy.started.elapsed() >= delay {
                    self.client.mark_slow_observed(
                        copy.host,
                        SECTOR_SIZE as u64,
                        copy.started.elapsed(),
                        copy.peers,
                    );
                }
            }
            if started.elapsed() >= delay
                && extras_started < MAX_EXTRAS_PER_PIECE
                && copies.len() < MAX_EXTRAS_PER_PIECE
                && self.try_start_copy(&mut tasks, &mut copies, &failed, current, started.elapsed())
            {
                extras_started += 1;
            }
            let step = if started.elapsed() < delay {
                delay.saturating_sub(started.elapsed())
            } else if extras_started < MAX_EXTRAS_PER_PIECE && copies.len() < MAX_EXTRAS_PER_PIECE {
                Duration::from_millis(20)
            } else {
                Duration::from_secs(5)
            }
            .max(Duration::from_millis(20));
            tokio::select! {
                biased;
                Some(res) = tasks.join_next() => {
                    match res {
                        Err(err) if err.is_cancelled() => continue,
                        Err(err) => return Err(err.into()),
                        Ok(Ok(result)) => {
                            let winner = result.sector.host_key;
                            if current != winner {
                                debug!(
                                    "slab {} shard {} penalizing original host {}",
                                    self.slab_index, self.shard_index, current
                                );
                                self.client.add_failure(current);
                                let peers =
                                    (*self.limiter.inflight.lock().unwrap()).max(1) as u32;
                                self.client.mark_slow_observed(
                                    current,
                                    SECTOR_SIZE as u64,
                                    started.elapsed(),
                                    peers,
                                );
                            }
                            for copy in &copies {
                                if copy.host != winner {
                                    self.client.mark_slow_observed(
                                        copy.host,
                                        SECTOR_SIZE as u64,
                                        copy.started.elapsed(),
                                        copy.peers,
                                    );
                                }
                            }
                            // Give back only a copy that was still running when
                            // its sibling won. A host that already failed, or
                            // one this upload already found slow, stays out.
                            let mut give_back = Vec::new();
                            // A slow host goes back in the pool. Pickers skip
                            // it while a faster one is free, and use it when
                            // the pool would otherwise be empty.
                            if initial != winner && !failed.contains(&initial) {
                                give_back.push(initial);
                            }
                            for copy in &copies {
                                if copy.host != winner
                                    && !failed.contains(&copy.host)
                                    && !give_back.contains(&copy.host)
                                {
                                    give_back.push(copy.host);
                                }
                            }
                            if !give_back.is_empty() {
                                let mut queue = self.hosts.lock().unwrap();
                                for host in give_back {
                                    queue.release(host);
                                }
                            }
                            return Ok(result);
                        }
                        Ok(Err((host, _err))) => {
                            if !failed.contains(&host) {
                                failed.push(host);
                            }
                            copies.retain(|copy| copy.host != host);
                            if tasks.is_empty() {
                                let (next, guard) = self.acquire_host(&failed).await?;
                                current = next;
                                let permit = self.limiter.acquire().await;
                                let _again = self.spawn_write(
                                    &mut tasks,
                                    next,
                                    guard,
                                    self.write_timeout(),
                                    permit,
                                );
                            } else if copies.len() < MAX_EXTRAS_PER_PIECE {
                                // The extra copy failed. Replace it, even
                                // after the two slow-start copies, but only
                                // on a host that can finish before the original
                                // and has not already failed.
                                self.try_start_copy(
                                    &mut tasks,
                                    &mut copies,
                                    &failed,
                                    current,
                                    started.elapsed(),
                                );
                            }
                        }
                    }
                },
                _ = sleep(step) => {}
            }
        }
    }

    /// Start one extra copy. It is never a host that failed in this upload,
    /// and it is not started when that host cannot finish before the original.
    /// Ordinary pieces leave a few hosts for the last ones.
    fn try_start_copy(
        &self,
        tasks: &mut JoinSet<Result<SectorUploadResult, (PublicKey, UploadError)>>,
        copies: &mut Vec<LiveCopy>,
        failed: &[PublicKey],
        initial: PublicKey,
        age: Duration,
    ) -> bool {
        if copies.len() >= MAX_EXTRAS_PER_PIECE {
            return false;
        }
        let usable = self.hosts.lock().unwrap().healthy_free();
        if !self.in_tail() && usable <= STRAGGLER_RESERVE {
            return false;
        }
        if self.client.in_outage() {
            return false;
        }
        let peers = (*self.limiter.inflight.lock().unwrap()).max(1) as u32;
        // The host we are copying is slow for every other piece, starting
        // now, not when this copy eventually wins. The time it has already
        // run is the pace the next choice ranks.
        self.client
            .mark_slow_observed(initial, SECTOR_SIZE as u64, age, peers);
        let Some(permit) = self.limiter.try_acquire_hedge() else {
            return false;
        };
        let mut skip = failed.to_vec();
        if !skip.contains(&initial) {
            skip.push(initial);
        }
        for copy in copies.iter() {
            if !skip.contains(&copy.host) {
                skip.push(copy.host);
            }
        }
        // A backup has to finish before the original. Inside the share, that
        // is the time the original still has. Once the original is already
        // late, its rate is worse than a fair piece, so a backup only has to
        // beat that fair piece. A slower host cannot win.
        let share = self
            .limiter
            .controller
            .expected_write(peers as usize)
            .unwrap_or_else(|| self.client.write_estimate(self.data.len() as u32));
        let budget = if age < share {
            share.saturating_sub(age).max(Duration::from_millis(1))
        } else {
            share.max(Duration::from_millis(1))
        };
        let Some((next, guard)) = self.hosts.lock().unwrap().pick_other(&skip, budget, peers)
        else {
            drop(permit);
            return false;
        };
        debug!(
            "slab {} shard {} racing slow host with {next} after {:?}",
            self.slab_index,
            self.shard_index,
            self.hedge_after()
        );
        let _abort = self.spawn_write(tasks, next, guard, self.write_timeout(), permit);
        let copy_peers = (*self.limiter.inflight.lock().unwrap()).max(1) as u32;
        copies.push(LiveCopy {
            host: next,
            started: Instant::now(),
            peers: copy_peers,
        });
        true
    }
}

struct LiveCopy {
    host: PublicKey,
    started: Instant,
    peers: u32,
}

/// Errors that can occur during an upload.
#[derive(Debug, Error)]
pub enum UploadError {
    /// The upload options are invalid.
    #[error("invalid options {0}")]
    InvalidOptions(String),

    /// An I/O error occurred while reading the data to upload.
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),

    /// A host RPC error occurred during the upload.
    #[error("rhp4 error: {0}")]
    RPC(#[from] RPCError),

    /// The erasure encoder encountered an error.
    #[error("encoder error: {0}")]
    Encoder(#[from] erasure_coding::Error),

    /// Not enough shards were successfully uploaded.
    #[error("not enough shards: {0}/{1}")]
    NotEnoughShards(u8, u8),

    /// The requested range is out of bounds.
    #[error("invalid range: {0}-{1}")]
    OutOfRange(usize, usize),

    /// A host RPC timed out.
    #[error("timeout error: {0}")]
    Timeout(#[from] Elapsed),

    /// An error from the host queue.
    #[error("queue error: {0}")]
    QueueError(#[from] QueueError),

    /// The account on the hosts could not pay for the sector writes.
    /// Cooling those hosts and trying them again does not pay for the sector.
    #[error("not enough funds")]
    HostAccountsUnfunded,

    /// An internal task join error.
    #[error("join error: {0}")]
    JoinError(#[from] tokio::task::JoinError),

    /// An error from the indexer API.
    #[error("api error: {0}")]
    ApiError(#[from] crate::app_client::Error),

    /// An error downloading existing data while merging an overwrite.
    #[error("download error: {0}")]
    Download(#[from] crate::DownloadError),

    /// The slab ID returned by the indexer does not match the expected value.
    #[error("slab id mismatch")]
    InvalidSlabId,

    /// The upload was cancelled.
    #[error("upload cancelled")]
    Cancelled,
}

struct UploadedSlab {
    encryption_key: EncryptionKey,
    length: u32,
    shards: Vec<Option<Sector>>,
}

/// A single-use streaming upload pipeline. Feed data into it by calling
/// [read](Upload::read) repeatedly, then complete the upload with
/// [finish](Upload::finish) to recover the uploaded slabs.
pub(crate) struct Upload {
    client: Hosts,
    app_key: Arc<AppKey>,
    erasure_coder: Arc<ErasureCoder>,
    slab_buffer: Option<SlabReader>,
    /// Adaptive limit on shards in flight and buffered slabs
    limiter: Arc<UploadLimiter>,
    /// Number of shards that do not yet have an upload attempt in flight.
    /// Shard tasks only race slow hosts while this is zero, so racers never
    /// take permits that a primary shard is waiting for.
    waiting: watch::Sender<usize>,
    slab_tasks: VecDeque<AbortOnDropHandle<Result<UploadedSlab, UploadError>>>,
    shard_uploaded: Option<ShardProgressCallback>,
    attempt_started: Option<AttemptStartedCallback>,
}

impl Upload {
    pub(crate) fn new(
        client: Hosts,
        app_key: Arc<AppKey>,
        options: UploadOptions,
    ) -> Result<Self, UploadError> {
        options.validate()?;
        let total_shards = options.data_shards as usize + options.parity_shards as usize;
        if client.available_for_upload() < total_shards {
            return Err(QueueError::InsufficientHosts.into());
        }
        let erasure_coder =
            ErasureCoder::new(options.data_shards as usize, options.parity_shards as usize)
                .map_err(|e| {
                    UploadError::InvalidOptions(format!("failed to create erasure coder: {e}"))
                })?;

        // Two slabs at a time. Each needs 30 distinct hosts out of about 40,
        // and a wider fan-out is what left a slab with no host still eligible.
        let max_buffered_slabs = options
            .max_buffered_slabs
            .unwrap_or_else(|| default_slabs_in_memory(options.slab_size()))
            .clamp(1, 2);
        let mut limiter = UploadLimiter::new(
            INITIAL_INFLIGHT,
            MIN_INFLIGHT,
            max_buffered_slabs
                .saturating_mul(total_shards)
                .min(UPLOAD_INFLIGHT_CAP),
        );
        limiter.pace = options.pace.clone();
        Ok(Self {
            client,
            app_key,
            slab_buffer: Some(SlabReader::new(
                options.data_shards as usize,
                options.parity_shards as usize,
            )),
            erasure_coder: Arc::new(erasure_coder),
            limiter: Arc::new(limiter),
            waiting: watch::channel(0).0,
            slab_tasks: VecDeque::new(),
            shard_uploaded: options.shard_uploaded,
            attempt_started: options.attempt_started,
        })
    }

    async fn spawn_slab(&mut self, slab: ReadSlab) -> Result<(), UploadError> {
        let client = self.client.clone();
        let rs = self.erasure_coder.clone();
        let limiter = self.limiter.clone();
        let app_key = self.app_key.clone();
        let progress_callback = self.shard_uploaded.clone();
        let attempt_started = self.attempt_started.clone();
        let slab_index = self.slab_tasks.len();
        let shard_permits = limiter.reserve(slab.shards.len()).await;
        // Count this slab's shards as waiting before the task spawns so the
        // racing gate can't open between buffering and encode.
        let waiting = self.waiting.clone();
        let waiting_guards: Vec<WaitingGuard> = slab
            .shards
            .iter()
            .map(|_| WaitingGuard::new(waiting.clone()))
            .collect();
        let handle = AbortOnDropHandle::new(maybe_spawn!(async move {
            let total_shards = slab.shards.len();

            // Encode parity shards on a blocking thread; encryption runs
            // per-shard below so it parallelizes across the blocking pool.
            let mut shards = slab.shards;
            let shards = maybe_spawn_blocking!({
                let start = Instant::now();
                rs.encode_shards(&mut shards)?;
                debug!("slab {} encoded in {:?}", slab_index, start.elapsed());
                Ok::<_, UploadError>(shards)
            })?;

            // No pre-assignment of hosts: each shard picks its host
            // just-in-time via the slab's `HostQueue`, which scores by
            // `throughput / (inflight + 1)`. This disperses load across
            // hosts naturally — multiple slabs running in parallel won't
            // all pile onto the same top-N hosts, because by the time
            // slab N+1's shards pick, slab N's chosen hosts have higher
            // inflight and lower score.
            //
            // `HostQueue` also enforces slab uniqueness — every shard
            // within this slab must land on a distinct host (the indexer
            // rejects duplicate sectors because they break redundancy) —
            // while allowing failed hosts to be re-picked up to the slab's
            // retry cap.
            let hosts: Arc<Mutex<HostQueue>> = Arc::new(Mutex::new(client.upload_queue()));
            let refill_lock = Arc::new(tokio::sync::Mutex::new(()));
            let owned_slab_key = Arc::new(slab.encryption_key.clone());
            let mut shard_tasks: JoinSet<Result<SectorUploadResult, UploadError>> = JoinSet::new();
            for (((shard_index, mut shard), waiting_guard), shard_permit) in shards
                .into_iter()
                .enumerate()
                .zip(waiting_guards)
                .zip(shard_permits)
            {
                let owned_slab_key = owned_slab_key.clone();
                let shard_client = client.clone();
                let shard_account_key = app_key.clone();
                let limiter = limiter.clone();
                let hosts = hosts.clone();
                let waiting = waiting.clone();
                let attempt_started = attempt_started.clone();
                let refill_lock = refill_lock.clone();
                join_set_spawn!(shard_tasks, async move {
                    // Hold the memory reservation until the upload finishes (or
                    // this task is dropped), then release it on drop.
                    let _shard_permit = shard_permit;
                    let shard = maybe_spawn_blocking!({
                        encrypt_shard(&owned_slab_key, shard_index as u8, 0, &mut shard);
                        shard
                    });
                    let shard_upload = ShardUpload {
                        limiter,
                        client: shard_client,
                        account_key: shard_account_key,
                        data: Bytes::from(shard),
                        slab_index,
                        shard_index,
                        hosts,
                        waiting,
                        attempt_started,
                        refill_lock,
                        need: total_shards + HOST_MARGIN,
                    };
                    shard_upload.upload_shard(waiting_guard).await
                });
            }

            let mut slab_out = UploadedSlab {
                encryption_key: slab.encryption_key,
                length: slab.length as u32,
                shards: vec![None; total_shards],
            };
            while let Some(res) = shard_tasks.join_next().await {
                let result: SectorUploadResult = res??;
                if let Some(callback) = &progress_callback {
                    let (latitude, longitude) =
                        client.place(&result.sector.host_key).unwrap_or((0.0, 0.0));
                    callback(ShardProgress {
                        host_key: result.sector.host_key,
                        shard_index: result.shard_index,
                        slab_index,
                        shard_size: SECTOR_SIZE,
                        elapsed: result.elapsed,
                        latitude,
                        longitude,
                    });
                }
                slab_out.shards[result.shard_index] = Some(result.sector);
            }
            Ok(slab_out)
        }));
        self.slab_tasks.push_back(handle);
        Ok(())
    }

    /// Returns the cumulative number of bytes that have landed in the pipeline
    /// across all [read](Self::read) calls, including bytes from reads that
    /// errored part-way. Callers can diff this across a call to recover a
    /// partial count on error and treat the bytes as dead padding.
    pub(crate) fn length(&self) -> u64 {
        self.slab_buffer
            .as_ref()
            .map(|b| b.total_length())
            .unwrap_or(0)
    }

    /// Reads from the provided reader, buffering data into slabs and spawning
    /// slab-upload tasks as they fill. Returns the number of bytes read.
    pub(crate) async fn read<R: AsyncRead + Unpin>(
        &mut self,
        data_key: EncryptionKey,
        mut reader: R,
    ) -> Result<u64, UploadError> {
        let mut total_length: u64 = 0;
        loop {
            let (n, slab) = self
                .slab_buffer
                .as_mut()
                .unwrap()
                .read_slab(data_key.clone(), &mut reader)
                .await?;
            if n == 0 {
                return Ok(total_length);
            }
            total_length += n as u64;

            if let Some(slab) = slab {
                self.spawn_slab(slab).await?;
            }
        }
    }

    /// Finalizes the pipeline, flushing any trailing partial slab and awaiting
    /// all in-flight uploads. Returns the uploaded slabs in order.
    pub(crate) async fn finish(mut self) -> Result<Vec<Slab>, UploadError> {
        let last_slab = self.slab_buffer.take().unwrap().finish();
        if let Some(slab) = last_slab {
            self.spawn_slab(slab).await?;
        }
        let min_shards = self.erasure_coder.data_shards() as u8;
        let mut slabs = Vec::with_capacity(self.slab_tasks.len());
        while let Some(handle) = self.slab_tasks.pop_front() {
            let slab = handle.await??;
            slabs.push(Slab {
                version: SlabVersion::V1,
                encryption_key: slab.encryption_key,
                offset: 0,
                min_shards,
                length: slab.length,
                sectors: slab.shards.into_iter().map(|s| s.unwrap()).collect(),
            });
        }
        Ok(slabs)
    }

    /// Downloads `[offset, offset + len)` of `object` and feeds it into the
    /// pipeline. A no-op when `len` is 0.
    async fn feed_range(
        &mut self,
        object: &Object,
        data_key: &EncryptionKey,
        offset: u64,
        len: u64,
    ) -> Result<(), UploadError> {
        if len == 0 {
            return Ok(());
        }
        let download = Download::new(
            object,
            self.client.clone(),
            self.app_key.clone(),
            DownloadOptions {
                offset,
                length: Some(len),
                ..Default::default()
            },
        )?;
        self.read(data_key.clone(), download).await?;
        Ok(())
    }

    /// Returns the number of bytes remaining until reaching the optimal
    /// packed size. Adding objects larger than this will start a new slab.
    pub(crate) fn remaining(&self) -> usize {
        let slab_buffer = self.slab_buffer.as_ref().unwrap();
        slab_buffer
            .optimal_data_size()
            .saturating_sub(slab_buffer.length())
    }

    /// Returns the optimal size of each slab.
    pub(crate) fn optimal_data_size(&self) -> usize {
        self.slab_buffer.as_ref().unwrap().optimal_data_size()
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        self.slab_buffer.take();
        self.slab_tasks.clear();
    }
}

struct ObjectUpload {
    start: u64,
    end: u64,
    object: Object,
}

/// A packed upload allows multiple objects to be uploaded together in a single upload. This can be more
/// efficient than uploading each object separately if the size of the object is less than the minimum
/// slab size.
///
/// The caller must call [finalize](Self::finalize) to complete the upload.
pub struct PackedUpload {
    upload: Upload,
    objects: Vec<ObjectUpload>,
}

impl PackedUpload {
    pub(crate) fn new(
        client: Hosts,
        app_key: Arc<AppKey>,
        options: PackedUploadOptions,
    ) -> Result<Self, UploadError> {
        Ok(Self {
            upload: Upload::new(client, app_key, options.into())?,
            objects: Vec::new(),
        })
    }

    /// Returns the number of bytes remaining until reaching the optimal
    /// packed size. Adding objects larger than this will start a new slab.
    /// To minimize padding, prioritize objects that fit within the
    /// remaining size.
    pub fn remaining(&self) -> u64 {
        self.upload.remaining() as u64
    }

    /// Returns the cumulative length of all objects currently in the upload.
    pub fn length(&self) -> u64 {
        self.upload.length()
    }

    /// Returns the optimal size of each slab.
    pub fn optimal_data_size(&self) -> usize {
        self.upload.optimal_data_size()
    }

    /// Returns the number of slabs after the upload is finalized.
    pub fn slabs(&self) -> usize {
        self.length().div_ceil(self.optimal_data_size() as u64) as usize
    }

    /// Adds a new object to the upload. The data is read until EOF and packed into
    /// the current slab. Returns the number of bytes consumed; call
    /// [finalize](Self::finalize) once all objects have been added to get the
    /// resulting objects.
    ///
    /// If the reader errors part-way, it's safe to continue calling
    /// [add](Self::add); no object is registered for the failed call. Or call
    /// [finalize](Self::finalize) to collect the objects added so far. Bytes
    /// read before the error remain in the current slab as padding and stay
    /// counted in [length](Self::length) and [remaining](Self::remaining).
    pub async fn add<R: AsyncRead + Unpin>(&mut self, r: R) -> Result<u64, UploadError> {
        let object = Object::default();
        // buffer the reader since SlabReader reads 64 bytes at a time
        let r = BufReader::new(r);
        // Empty-file client sentinel (2026-11-17): an empty entry inside a
        // pack is the same shape of problem as a zero-byte single-object
        // upload. Substitute the one-byte "0" so the sub-object is never
        // a genuine zero-slab object (indexd rejects those).
        let r = EmptyFileSentinelReader::new(r);
        let start = self.upload.length();
        let n = self.upload.read(object.data_key.clone(), r).await?;
        let end = self.upload.length();
        self.objects.push(ObjectUpload { start, end, object });
        Ok(n)
    }

    /// Adds a new object to the upload by opening the file at `path` and
    /// reading it to EOF. Behaves like [add](Self::add) otherwise.
    #[cfg(feature = "fs")]
    pub async fn add_path<P: AsRef<Path>>(&mut self, path: P) -> Result<u64, UploadError> {
        self.add(tokio::fs::File::open(path).await?).await
    }

    /// Finalizes the upload and returns the resulting objects. This will wait for all readers
    /// to finish and all slabs to be uploaded before returning. The resulting objects will contain the metadata needed to download the objects.
    ///
    /// The caller must pin the resulting objects to the indexer when ready.
    pub async fn finalize(self) -> Result<Vec<Object>, UploadError> {
        let optimal_data_size = self.optimal_data_size() as u64;
        let uploaded_slabs = self.upload.finish().await?;
        self.objects
            .into_iter()
            .map(|upload| {
                let mut object = upload.object;
                if upload.start == upload.end {
                    // empty object: nothing to splice in, leave it with zero slabs
                    return Ok(object);
                }
                let slabs_start = (upload.start / optimal_data_size) as usize;
                let slabs_end = upload.end.div_ceil(optimal_data_size) as usize;
                let n = slabs_end - slabs_start;
                object
                    .slabs
                    .extend_from_slice(&uploaded_slabs[slabs_start..slabs_end]);

                object.slabs[0].offset = (upload.start % optimal_data_size) as u32;
                if object.slabs.len() > 1 {
                    // if spanning multiple slabs, adjust first slab's length
                    object.slabs[0].length =
                        (optimal_data_size - object.slabs[0].offset as u64) as u32;
                }
                let last_slab_index = n - 1;
                let last_slab_offset = object.slabs[last_slab_index].offset as u64;
                object.slabs[last_slab_index].length =
                    (upload.end - ((slabs_end as u64 - 1) * optimal_data_size) - last_slab_offset)
                        as u32;

                Ok(object)
            })
            .collect()
    }
}

/// Reads until EOF and uploads all slabs. The data will be erasure coded,
/// encrypted, and uploaded.
///
/// Pass [`Object::default()`] for new uploads. To resume a previous upload,
/// pass the object returned from the earlier call. Appending data changes
/// an object's ID. It must be re-pinned afterward and any references to
/// the previous ID must be updated.
/// The exact one-byte substitution for a zero-length upload: the ASCII
/// character "0" (0x30). Fixed, not configurable and not unique per file --
/// see sonnet-packet-empty-file-client-sentinel (2026-11-17). Indexd
/// rejects any object with zero slabs and that stays a server rule by
/// product decision, so a genuinely empty upload is never sent to the wire
/// empty.
const EMPTY_FILE_SENTINEL: u8 = b'0';

/// Wraps a reader so that a genuinely empty input (immediate EOF on the
/// very first read) is replaced with the single byte [`EMPTY_FILE_SENTINEL`].
/// Any reader that yields at least one byte is passed straight through,
/// byte for byte, with no copying beyond the first read. This is the one
/// substitution point shared by every [`SDK::upload`](crate::SDK::upload)
/// caller -- CLI-style file uploads, and in-memory/stream uploads from the
/// NAPI and WASM bindings alike -- so no caller has to know up front
/// whether its input is empty.
struct EmptyFileSentinelReader<R> {
    inner: R,
    state: SentinelState,
}

enum SentinelState {
    /// Nothing read yet; the substitution decision hasn't been made.
    Undecided,
    /// The inner reader was non-empty; pass every further read straight through.
    PassThrough,
    /// The inner reader was empty; the sentinel byte still needs to be emitted.
    PendingSentinel,
    /// The sentinel byte has been emitted; behave as EOF from here on.
    Done,
}

impl<R> EmptyFileSentinelReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            state: SentinelState::Undecided,
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for EmptyFileSentinelReader<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            match this.state {
                SentinelState::PassThrough => {
                    return Pin::new(&mut this.inner).poll_read(cx, buf);
                }
                SentinelState::Done => return Poll::Ready(Ok(())),
                SentinelState::PendingSentinel => {
                    buf.put_slice(&[EMPTY_FILE_SENTINEL]);
                    this.state = SentinelState::Done;
                    return Poll::Ready(Ok(()));
                }
                SentinelState::Undecided => {
                    let before = buf.filled().len();
                    match Pin::new(&mut this.inner).poll_read(cx, buf) {
                        Poll::Ready(Ok(())) => {
                            if buf.filled().len() > before {
                                this.state = SentinelState::PassThrough;
                                return Poll::Ready(Ok(()));
                            }
                            // Immediate EOF with zero bytes: genuinely empty input.
                            this.state = SentinelState::PendingSentinel;
                            continue;
                        }
                        other => return other,
                    }
                }
            }
        }
    }
}

pub(crate) async fn upload_object<R: AsyncRead + Unpin>(
    hosts: Hosts,
    app_key: Arc<AppKey>,
    mut object: Object,
    reader: R,
    options: UploadOptions,
) -> Result<Object, UploadError> {
    // buffer the reader since SlabReader reads 64 bytes at a time
    let reader = BufReader::new(reader);
    let Some(start_offset) = options.start_offset else {
        // Empty-file client sentinel (2026-11-17): only a brand-new upload
        // (no start_offset) can turn into a genuinely empty object -- an
        // append/overwrite with zero new bytes is a legitimate no-op
        // (handled below, unaffected) rather than "the file is empty".
        let reader = EmptyFileSentinelReader::new(reader);
        let mut upload = Upload::new(hosts, app_key, options)?;
        upload.read(object.data_key.clone(), reader).await?;
        object.slabs.extend(upload.finish().await?);
        return Ok(object);
    };

    let object_size = object.size();
    if start_offset > object_size {
        return Err(UploadError::OutOfRange(
            start_offset as usize,
            object_size as usize,
        ));
    }

    // Feed the existing head bytes, then the new data, then the existing tail
    // bytes into the pipeline; it re-chunks the whole stream into fresh slabs.
    let data_key = object.data_key.clone();
    let (head_index, head_start) = slab_at_offset(&object.slabs, start_offset);
    let mut upload = Upload::new(hosts, app_key, options)?;
    upload
        .feed_range(&object, &data_key, head_start, start_offset - head_start)
        .await?;
    let n = upload.read(data_key.clone(), reader).await?;
    if n == 0 {
        return Ok(object);
    }
    let end = start_offset + n;
    let (tail_index, tail_start) = slab_at_offset(&object.slabs, end);
    let mut replace_end = tail_index;
    if end < object_size && end > tail_start {
        let tail_end = tail_start + object.slabs[tail_index].length as u64;
        upload
            .feed_range(&object, &data_key, end, tail_end - end)
            .await?;
        replace_end += 1;
    }

    object
        .slabs
        .splice(head_index..replace_end, upload.finish().await?);
    Ok(object)
}

/// Returns the index of the slab containing `offset` and the object byte offset
/// at which that slab begins. If `offset` is at or past the end, returns
/// `(slabs.len(), object_size)`.
fn slab_at_offset(slabs: &[Slab], offset: u64) -> (usize, u64) {
    let mut start = 0u64;
    for (i, slab) in slabs.iter().enumerate() {
        let next = start + slab.length as u64;
        if offset < next {
            return (i, start);
        }
        start = next;
    }
    (slabs.len(), start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Host;
    use crate::rhp4::{Client, mock};
    use bytes::BytesMut;
    use rand::Rng;
    use sia_core::signing::PrivateKey;
    use sia_core::types::v2::{NetAddress, Protocol};
    use std::io::Cursor;

    fn opts(data: u8, parity: u8) -> UploadOptions {
        UploadOptions {
            data_shards: data,
            parity_shards: parity,
            ..Default::default()
        }
    }

    fn test_host(public_key: PublicKey) -> Host {
        Host {
            public_key,
            addresses: vec![NetAddress {
                protocol: Protocol::QUIC,
                address: "localhost:1234".to_string(),
            }],
            country_code: "US".to_string(),
            latitude: 0.0,
            longitude: 0.0,
            good_for_upload: true,
            rank: None,
        }
    }

    /// Sets up five fast hosts with seeded write metrics plus one unsampled
    /// slow host. The discovery preference guarantees the slow host wins the
    /// initial pick, and the seeded p95 keeps the race timer near its 50ms
    /// floor so a racer (when allowed) beats the slow host comfortably.
    fn racing_setup(slow_delay: Duration) -> (Hosts, Arc<AppKey>, PublicKey) {
        racing_setup_fast(7, slow_delay)
    }

    fn racing_setup_fast(
        fast_count: usize,
        slow_delay: Duration,
    ) -> (Hosts, Arc<AppKey>, PublicKey) {
        let transport = mock::Client::new();
        let hosts_manager = Hosts::new(Client::Mock(transport.clone()));
        let app_key = Arc::new(AppKey::import(rand::random()));
        let fast: Vec<PublicKey> = (0..fast_count)
            .map(|_| PrivateKey::from_seed(&rand::random()).public_key())
            .collect();
        let slow = PrivateKey::from_seed(&rand::random()).public_key();
        hosts_manager.update(
            fast.iter()
                .chain(std::iter::once(&slow))
                .map(|pk| test_host(*pk))
                .collect(),
            true,
        );
        for pk in &fast {
            hosts_manager.record_write_sample(*pk, SECTOR_SIZE as u32, Duration::from_millis(10));
        }
        transport.set_slow_hosts([slow], slow_delay);
        (hosts_manager, app_key, slow)
    }

    fn shard_upload(
        hosts_manager: &Hosts,
        app_key: &Arc<AppKey>,
        waiting: &watch::Sender<usize>,
    ) -> ShardUpload {
        ShardUpload {
            limiter: Arc::new(UploadLimiter::new(4, 2, 4)),
            client: hosts_manager.clone(),
            hosts: Arc::new(Mutex::new(hosts_manager.upload_queue())),
            account_key: app_key.clone(),
            data: Bytes::from(vec![0u8; SECTOR_SIZE]),
            slab_index: 0,
            shard_index: 0,
            waiting: waiting.clone(),
            attempt_started: None,
            refill_lock: Arc::new(tokio::sync::Mutex::new(())),
            need: 30 + HOST_MARGIN,
        }
    }

    #[sia_core_derive::cross_target_test]
    async fn test_reserve_interleaves_a_lookahead_slab() {
        use std::sync::atomic::{AtomicBool, Ordering};

        // The limit stays at 2 (no completions). The gate admits `limit +
        // shards` of backlog — the in-flight target plus a slab of lookahead —
        // so two 4-shard slabs fit before it parks, giving the slow pipe one
        // slab to interleave rather than stalling at a single slab.
        let limiter = Arc::new(UploadLimiter::new(2, 2, 100));
        let mut permits = limiter.reserve(4).await; // 0 -> 4
        permits.extend(limiter.reserve(4).await); // 4 -> 8: the lookahead slab still fits

        // A third reservation parks: committed 8 >= limit 2 + shards 4.
        let done = Arc::new(AtomicBool::new(false));
        let gate = limiter.clone();
        let flag = done.clone();
        maybe_spawn!(async move {
            let _permits = gate.reserve(4).await;
            flag.store(true, Ordering::SeqCst);
        });
        sleep(Duration::from_millis(50)).await;
        assert!(
            !done.load(Ordering::SeqCst),
            "reserve must park once the lookahead slab is buffered"
        );

        // Drop permits to drain below limit + shards (6); the parked
        // reservation resumes.
        for _ in 0..3 {
            permits.pop(); // 8 -> 5
        }
        sleep(Duration::from_millis(50)).await;
        assert!(
            done.load(Ordering::SeqCst),
            "reserve must resume once the backlog clears"
        );
    }

    #[sia_core_derive::cross_target_test]
    async fn test_reserve_caps_at_memory_budget() {
        use std::sync::atomic::{AtomicBool, Ordering};

        // A tiny budget (cap = 2 shards) bounds the backlog even though the
        // limit's lookahead would otherwise admit more: only one 2-shard slab
        // fits at a time.
        let limiter = Arc::new(UploadLimiter::new(2, 2, 2));
        let permits = limiter.reserve(2).await; // 0 -> 2 (0 + 2 <= cap 2)

        // A second slab would exceed the budget (2 + 2 > 2), so it parks even
        // though committed (2) is still under limit + shards (4).
        let done = Arc::new(AtomicBool::new(false));
        let gate = limiter.clone();
        let flag = done.clone();
        maybe_spawn!(async move {
            let _permits = gate.reserve(2).await;
            flag.store(true, Ordering::SeqCst);
        });
        sleep(Duration::from_millis(50)).await;
        assert!(
            !done.load(Ordering::SeqCst),
            "reserve must park at the memory budget"
        );

        // Drop the permits; the budget now has room and the reservation resumes.
        drop(permits); // 2 -> 0
        sleep(Duration::from_millis(50)).await;
        assert!(
            done.load(Ordering::SeqCst),
            "reserve must resume once the budget frees"
        );
    }

    #[sia_core_derive::cross_target_test]
    async fn test_upload_race_gated_while_shards_waiting() {
        let (hosts_manager, app_key, slow) = racing_setup(Duration::from_millis(600));
        // Another piece is still waiting. This piece is judged on its own
        // clock, so the slow host still gets a copy.
        let (waiting, _) = watch::channel(1usize);
        let upload = shard_upload(&hosts_manager, &app_key, &waiting);
        let start = Instant::now();
        let result = upload
            .upload_shard(WaitingGuard::new(waiting.clone()))
            .await
            .unwrap();
        assert_ne!(
            result.sector.host_key, slow,
            "a slow piece must be copied even while others are waiting"
        );
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "the copy must not wait for the slab to finish: {:?}",
            start.elapsed()
        );
    }

    #[sia_core_derive::cross_target_test]
    async fn test_upload_race_when_idle() {
        let (hosts_manager, app_key, slow) = racing_setup(Duration::from_millis(600));
        let (waiting, _) = watch::channel(0usize);
        let upload = shard_upload(&hosts_manager, &app_key, &waiting);
        let start = Instant::now();
        let result = upload
            .upload_shard(WaitingGuard::new(waiting.clone()))
            .await
            .unwrap();
        assert_ne!(
            result.sector.host_key, slow,
            "idle pipeline should race the slow host"
        );
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "racer should win quickly: {:?}",
            start.elapsed()
        );
    }

    #[sia_core_derive::cross_target_test]
    async fn a_losing_copy_returns_its_host() {
        let (hosts_manager, app_key, slow) = racing_setup(Duration::from_millis(600));
        let (waiting, _) = watch::channel(0usize);
        let upload = shard_upload(&hosts_manager, &app_key, &waiting);
        let queue = upload.hosts.clone();
        let before = queue.lock().unwrap().usable();
        let result = upload
            .upload_shard(WaitingGuard::new(waiting.clone()))
            .await
            .unwrap();
        assert_ne!(result.sector.host_key, slow);
        let after = queue.lock().unwrap().usable();
        assert_eq!(
            after,
            before - 1,
            "the copy that lost must rejoin the unused hosts (before {before}, after {after})"
        );
    }

    #[sia_core_derive::cross_target_test]
    async fn a_failed_host_keeps_its_cooldown_when_a_sibling_wins() {
        let transport = mock::Client::new();
        let hosts_manager = Hosts::new(Client::Mock(transport.clone()));
        let app_key = Arc::new(AppKey::import(rand::random()));
        let fast: Vec<PublicKey> = (0..6)
            .map(|_| PrivateKey::from_seed(&rand::random()).public_key())
            .collect();
        let refused = PrivateKey::from_seed(&rand::random()).public_key();
        hosts_manager.update(
            fast.iter()
                .chain(std::iter::once(&refused))
                .map(|pk| test_host(*pk))
                .collect(),
            true,
        );
        for pk in &fast {
            hosts_manager.record_write_sample(*pk, SECTOR_SIZE as u32, Duration::from_millis(10));
        }
        transport.set_error_write_hosts([refused]);
        // Another piece is still waiting, so this piece is not copied.
        let (waiting, _) = watch::channel(1usize);
        let upload = shard_upload(&hosts_manager, &app_key, &waiting);
        let queue = upload.hosts.clone();
        {
            // Two earlier failures. The next one is the third, which cools
            // the host down. A later success must not clear that wait.
            let mut hosts = queue.lock().unwrap();
            for _ in 0..2 {
                let (host, guard) = hosts.pick().expect("refusing host");
                assert_eq!(host, refused);
                drop(guard);
                assert!(hosts.retry(refused));
            }
        }
        let result = upload
            .upload_shard(WaitingGuard::new(waiting.clone()))
            .await
            .unwrap();
        assert_ne!(result.sector.host_key, refused);
        assert!(
            queue.lock().unwrap().cooling(),
            "a host that refused the connection must stay cooled down"
        );
    }

    #[sia_core_derive::cross_target_test]
    async fn a_hedge_does_not_pick_a_host_that_already_failed() {
        let transport = mock::Client::new();
        let hosts_manager = Hosts::new(Client::Mock(transport.clone()));
        let app_key = Arc::new(AppKey::import(rand::random()));
        let fast: Vec<PublicKey> = (0..8)
            .map(|_| PrivateKey::from_seed(&rand::random()).public_key())
            .collect();
        let refused = PrivateKey::from_seed(&rand::random()).public_key();
        let timeout_a = PrivateKey::from_seed(&rand::random()).public_key();
        let timeout_b = PrivateKey::from_seed(&rand::random()).public_key();
        hosts_manager.update(
            fast.iter()
                .chain([&refused, &timeout_a, &timeout_b])
                .map(|pk| test_host(*pk))
                .collect(),
            true,
        );
        for pk in &fast {
            hosts_manager.record_write_sample(*pk, SECTOR_SIZE as u32, Duration::from_millis(10));
        }
        transport.set_error_write_hosts([refused]);
        transport.set_timeout_hosts([timeout_a, timeout_b], Duration::from_millis(40));
        let queue = Arc::new(Mutex::new(hosts_manager.upload_queue()));
        // The first piece meets the refusing host. The second piece's extra
        // copy is what used to pick that host again.
        let (waiting_busy, _) = watch::channel(1usize);
        let mut first = shard_upload(&hosts_manager, &app_key, &waiting_busy);
        first.hosts = queue.clone();
        first.shard_index = 0;
        let first_host = first
            .upload_shard(WaitingGuard::new(waiting_busy))
            .await
            .unwrap()
            .sector
            .host_key;
        assert!(fast.contains(&first_host));
        let (waiting_tail, _) = watch::channel(0usize);
        let mut second = shard_upload(&hosts_manager, &app_key, &waiting_tail);
        second.hosts = queue;
        second.shard_index = 1;
        second.limiter = Arc::new(UploadLimiter::new(16, 2, 16));
        let second_host = second
            .upload_shard(WaitingGuard::new(waiting_tail))
            .await
            .unwrap()
            .sector
            .host_key;
        assert!(fast.contains(&second_host));
        assert_eq!(
            transport.writes_for(&refused),
            1,
            "a host that refused is offered to the extra copy again"
        );
        assert!(
            transport.writes_for(&timeout_a) <= 1,
            "a timed-out host was picked {} times",
            transport.writes_for(&timeout_a)
        );
        assert!(
            transport.writes_for(&timeout_b) <= 1,
            "a timed-out host was picked {} times",
            transport.writes_for(&timeout_b)
        );
    }

    #[sia_core_derive::cross_target_test]
    async fn a_tail_straggler_copies_without_a_spare_margin() {
        let (hosts_manager, app_key, slow) = racing_setup_fast(3, Duration::from_millis(800));
        let (waiting, _) = watch::channel(0usize);
        let upload = shard_upload(&hosts_manager, &app_key, &waiting);
        let start = Instant::now();
        let result = upload
            .upload_shard(WaitingGuard::new(waiting.clone()))
            .await
            .unwrap();
        assert_ne!(result.sector.host_key, slow);
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "a last piece must copy onto another host without waiting out the slow one: {:?}",
            start.elapsed()
        );
    }

    #[sia_core_derive::cross_target_test]
    async fn a_second_copy_runs_when_the_first_copy_is_also_slow() {
        let transport = mock::Client::new();
        let hosts_manager = Hosts::new(Client::Mock(transport.clone()));
        let app_key = Arc::new(AppKey::import(rand::random()));
        let fast: Vec<PublicKey> = (0..5)
            .map(|_| PrivateKey::from_seed(&rand::random()).public_key())
            .collect();
        let slow_a = PrivateKey::from_seed(&rand::random()).public_key();
        let slow_b = PrivateKey::from_seed(&rand::random()).public_key();
        hosts_manager.update(
            fast.iter()
                .chain([&slow_a, &slow_b])
                .map(|pk| test_host(*pk))
                .collect(),
            true,
        );
        for pk in &fast {
            hosts_manager.record_write_sample(*pk, SECTOR_SIZE as u32, Duration::from_millis(10));
        }
        transport.set_slow_hosts([slow_a, slow_b], Duration::from_millis(800));
        let (waiting, _) = watch::channel(0usize);
        let upload = shard_upload(&hosts_manager, &app_key, &waiting);
        let start = Instant::now();
        let result = upload
            .upload_shard(WaitingGuard::new(waiting.clone()))
            .await
            .unwrap();
        assert_ne!(result.sector.host_key, slow_a);
        assert_ne!(result.sector.host_key, slow_b);
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "a stalled second copy must itself be copied: {:?}",
            start.elapsed()
        );
    }

    #[sia_core_derive::cross_target_test]
    async fn test_upload_race_triggered_by_idle_transition() {
        let (hosts_manager, app_key, slow) = racing_setup(Duration::from_millis(1500));
        let (waiting, _) = watch::channel(1usize);
        // the "other" waiting shard starts its attempt 150ms in; the gate
        // opening should start racing immediately rather than waiting
        // another race-timeout interval
        let flip = waiting.clone();
        maybe_spawn!(async move {
            sleep(Duration::from_millis(150)).await;
            flip.send_modify(|w| *w -= 1);
        });
        let upload = shard_upload(&hosts_manager, &app_key, &waiting);
        let start = Instant::now();
        let result = upload
            .upload_shard(WaitingGuard::new(waiting.clone()))
            .await
            .unwrap();
        let elapsed = start.elapsed();
        assert_ne!(
            result.sector.host_key, slow,
            "the piece is copied from its own start, not when the queue goes idle"
        );
        assert!(
            elapsed < Duration::from_millis(140),
            "the copy must not wait for the queue to go idle: {elapsed:?}"
        );
    }

    #[test]
    fn test_validate_ec_params() {
        let cases: &[(u8, u8, bool)] = &[
            (0, 6, false),   // zero data shards
            (6, 0, false),   // zero parity shards (total < data)
            (1, 2, false),   // 1-of-3: insufficient recovery probability
            (2, 4, false),   // 2-of-6: insufficient recovery probability
            (4, 4, false),   // 4-of-8: insufficient recovery probability
            (1, 9, false),   // 1-of-10: 10x redundancy is too high
            (60, 15, false), // 60-of-75: 1.25x redundancy is too low
            (10, 20, true),  // 10-of-30
            (40, 40, true),  // 40-of-80
            (30, 30, true),  // 30-of-60
        ];

        for &(data, parity, ok) in cases {
            let total = data as u16 + parity as u16;
            let result = opts(data, parity).validate();
            assert_eq!(
                result.is_ok(),
                ok,
                "{data}-of-{total}: expected ok={ok}, got {:?}",
                result.err()
            );
        }
    }

    /// Uploads `data`, overwrites `patch_len` bytes of value `patch_byte` at
    /// `offset`, then verifies the result downloads back to the expected bytes.
    /// Returns the (original, overwritten) objects for key assertions. Uses a
    /// fresh transport per call so each case's sectors are freed afterward.
    async fn overwrite_case(
        data: Bytes,
        offset: usize,
        patch_byte: u8,
        patch_len: usize,
    ) -> (Object, Object) {
        let options = UploadOptions::default();
        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        hosts.update(
            (0..60)
                .map(|_| Host {
                    public_key: PrivateKey::from_seed(&rand::random()).public_key(),
                    addresses: vec![NetAddress {
                        protocol: Protocol::QUIC,
                        address: "localhost:1234".to_string(),
                    }],
                    country_code: "US".to_string(),
                    latitude: 0.0,
                    longitude: 0.0,
                    good_for_upload: true,
                    rank: None,
                })
                .collect(),
            true,
        );
        let app_key = Arc::new(AppKey::import(rand::random()));

        let base = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data.clone()),
            options.clone(),
        )
        .await
        .unwrap();

        let new = upload_object(
            hosts.clone(),
            app_key.clone(),
            base.clone(),
            Cursor::new(vec![patch_byte; patch_len]),
            UploadOptions {
                start_offset: Some(offset as u64),
                ..options
            },
        )
        .await
        .unwrap();

        let end = offset + patch_len;
        let mut expected = data.to_vec();
        if end > expected.len() {
            expected.resize(end, 0);
        }
        expected[offset..end]
            .iter_mut()
            .for_each(|b| *b = patch_byte);
        assert_eq!(new.size(), expected.len() as u64, "size");

        let mut recovered = Vec::with_capacity(expected.len());
        let mut download = Download::new(&new, hosts, app_key, DownloadOptions::default()).unwrap();
        tokio::io::copy(&mut download, &mut recovered)
            .await
            .unwrap();
        assert_eq!(expected, recovered, "content");
        (base, new)
    }

    /// Overwriting a byte range rewrites only the slabs it covers — merging the
    /// partial head and tail with existing data and re-keying them — across
    /// one-, two-, and three-slab spans, an aligned head, and an extension past
    /// the end, leaving untouched slabs (and their keys) intact.
    #[sia_core_derive::cross_target_test]
    async fn test_overwrite_object() {
        let optimal = UploadOptions::default().optimal_data_size();
        fn rand_bytes(n: usize) -> Bytes {
            let mut d = BytesMut::zeroed(n);
            rand::rng().fill_bytes(&mut d);
            d.freeze()
        }

        // one-slab span: overwrite inside the second slab; the first is kept.
        let (base, new) =
            overwrite_case(rand_bytes(optimal + 4096), optimal + 1000, 0xA1, 1000).await;
        assert_eq!(new.slabs().len(), 2);
        assert_eq!(
            new.slabs()[0].encryption_key,
            base.slabs()[0].encryption_key
        );
        assert_ne!(
            new.slabs()[1].encryption_key,
            base.slabs()[1].encryption_key
        );

        // two-slab span with an aligned head (no head download): start on slab
        // 1's boundary and run through it into slab 2; slab 0 is kept.
        let (base, new) =
            overwrite_case(rand_bytes(optimal * 2 + 4096), optimal, 0xB2, optimal + 100).await;
        assert_eq!(new.slabs().len(), 3);
        assert_eq!(
            new.slabs()[0].encryption_key,
            base.slabs()[0].encryption_key
        );
        assert_ne!(
            new.slabs()[1].encryption_key,
            base.slabs()[1].encryption_key
        );

        // three-slab span: head in slab 0, slab 1 fully overwritten (no
        // download), tail in slab 2.
        let (base, new) =
            overwrite_case(rand_bytes(optimal * 2 + 4096), 100, 0xC3, optimal * 2).await;
        assert_eq!(new.slabs().len(), 3);
        assert_ne!(
            new.slabs()[0].encryption_key,
            base.slabs()[0].encryption_key
        );

        // extend past the end: overwrite from inside the last slab beyond EOF.
        let (base, new) =
            overwrite_case(rand_bytes(optimal + 4096), optimal + 1000, 0xD4, 8192).await;
        assert_eq!(new.size(), (optimal + 1000 + 8192) as u64);
        assert_eq!(
            new.slabs()[0].encryption_key,
            base.slabs()[0].encryption_key
        );

        // end on a slab boundary: head in slab 1, overwrite ending exactly at the
        // start of slab 2, which must be left untouched (not re-keyed).
        let (base, new) = overwrite_case(
            rand_bytes(optimal * 2 + 4096),
            optimal + 1000,
            0xE5,
            optimal - 1000,
        )
        .await;
        assert_eq!(new.slabs().len(), 3);
        assert_eq!(
            new.slabs()[0].encryption_key,
            base.slabs()[0].encryption_key
        );
        assert_ne!(
            new.slabs()[1].encryption_key,
            base.slabs()[1].encryption_key
        );
        assert_eq!(
            new.slabs()[2].encryption_key,
            base.slabs()[2].encryption_key
        );

        // empty overwrite: a 0-byte patch is a no-op that leaves every slab
        // (and its key) untouched.
        let (base, new) = overwrite_case(rand_bytes(optimal + 4096), 1000, 0x00, 0).await;
        assert_eq!(new.slabs().len(), base.slabs().len());
        for (new_slab, base_slab) in new.slabs().iter().zip(base.slabs()) {
            assert_eq!(new_slab.encryption_key, base_slab.encryption_key);
        }
    }

    fn test_hosts() -> Hosts {
        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport));
        hosts.update(
            (0..60)
                .map(|_| test_host(PrivateKey::from_seed(&rand::random()).public_key()))
                .collect(),
            true,
        );
        hosts
    }

    /// Packet: sonnet-packet-empty-file-client-sentinel (2026-11-17). A
    /// zero-byte input produces an object with exactly one slab whose
    /// content, once downloaded, is exactly the one byte "0" (0x30) -- and
    /// indexd's real ErrObjectMinimumSlabs rule (zero slabs) can never
    /// fire, since upload_object never hands it a zero-slab object.
    #[sia_core_derive::cross_target_test]
    async fn test_empty_input_becomes_one_byte_sentinel_object() {
        let hosts = test_hosts();
        let app_key = Arc::new(AppKey::import(rand::random()));

        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(Vec::<u8>::new()),
            UploadOptions::default(),
        )
        .await
        .unwrap();

        assert_eq!(
            obj.size(),
            1,
            "a zero-byte input must become a 1-byte object"
        );
        assert_eq!(
            obj.slabs().len(),
            1,
            "indexd rejects zero slabs; there must be exactly one"
        );

        let mut recovered = Vec::new();
        let mut download = Download::new(&obj, hosts, app_key, DownloadOptions::default()).unwrap();
        tokio::io::copy(&mut download, &mut recovered)
            .await
            .unwrap();
        assert_eq!(
            recovered,
            vec![b'0'],
            "stored content must be exactly the ASCII \"0\" sentinel"
        );
    }

    /// Non-empty input is never touched by the sentinel substitution, byte
    /// for byte, including an input that happens to start with the
    /// sentinel byte itself.
    #[sia_core_derive::cross_target_test]
    async fn test_non_empty_input_is_unchanged() {
        let hosts = test_hosts();
        let app_key = Arc::new(AppKey::import(rand::random()));
        let data = Bytes::from_static(b"0 is not special when the file really has content");

        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data.clone()),
            UploadOptions::default(),
        )
        .await
        .unwrap();

        assert_eq!(obj.size(), data.len() as u64);

        let mut recovered = Vec::new();
        let mut download = Download::new(&obj, hosts, app_key, DownloadOptions::default()).unwrap();
        tokio::io::copy(&mut download, &mut recovered)
            .await
            .unwrap();
        assert_eq!(recovered, data.to_vec());
    }

    /// EmptyFileSentinelReader unit-level: exercises the reader adapter in
    /// isolation, independent of the upload pipeline, for both branches.
    #[sia_core_derive::cross_target_test]
    async fn test_empty_file_sentinel_reader() {
        use tokio::io::AsyncReadExt;

        let mut empty = EmptyFileSentinelReader::new(Cursor::new(Vec::<u8>::new()));
        let mut got = Vec::new();
        empty.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, vec![b'0']);

        let mut nonempty = EmptyFileSentinelReader::new(Cursor::new(b"hello".to_vec()));
        let mut got = Vec::new();
        nonempty.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"hello".to_vec());
    }
}
