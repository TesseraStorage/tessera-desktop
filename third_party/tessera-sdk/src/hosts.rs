use std::collections::{HashMap, HashSet};
use std::fmt::Debug;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use chrono::Utc;
use log::debug;
use serde::{Deserialize, Serialize};
use sia_core::rhp4::{HostPrices, SECTOR_SIZE};
use sia_core::signing::{PrivateKey, PublicKey};
use sia_core::types::Hash256;
use sia_core::types::v2::NetAddress;
use thiserror::Error;
use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinSet;

use crate::hosts::metrics::{HostMetric, HostScore, RPCAverage, Transfer, UploadScore};
use crate::rhp4::{Client, HostEndpoint};
use crate::time::{Duration, Elapsed, Instant, timeout};
use crate::{AttemptStartedCallback, WriteAttempt};

mod metrics;

/// Represents a host in the Sia network. The
/// addresses can be used to connect to the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// A storage host on the Sia network.
pub struct Host {
    /// The host's public key.
    pub public_key: PublicKey,
    /// The host's network addresses.
    pub addresses: Vec<NetAddress>,
    /// The host's ISO 3166-1 alpha-2 country code.
    pub country_code: String,
    /// The host's latitude coordinate.
    pub latitude: f64,
    /// The host's longitude coordinate.
    pub longitude: f64,
    /// Whether the host is currently suitable for uploading data.
    pub good_for_upload: bool,
    /// An opaque ranking for ordering candidate hosts at download time
    /// (1 is preferred, equal ranks are ties). Computed server-side -- this
    /// SDK only sorts by it and never derives it. Sourced from indexd's
    /// optional `r1` field. The earlier `rank` spelling is still accepted.
    /// `egressRank` is a different field and is left unread: the object
    /// host list sends it next to `r1`, and treating it as the same field
    /// makes the response fail to decode. `None` means the host has no
    /// rank yet and sorts after every ranked host.
    #[serde(default, rename = "r1", alias = "rank")]
    pub rank: Option<u32>,
}

#[derive(Debug)]
struct HostInfo {
    addresses: Vec<NetAddress>,
    good_for_upload: bool,
    rank: Option<u32>,
    latitude: f64,
    longitude: f64,
    /// Number of upload RPCs currently in flight to this host. The guard
    /// is created by [`HostQueue::pick`] (incrementing this counter as
    /// part of the selection path) and dropped when the spawned upload
    /// task exits. Read by the scorer inside [`HostQueue::pick`].
    inflight_uploads: Arc<AtomicUsize>,
    /// Number of download RPCs currently in flight to this host. Updated
    /// by an [`InflightGuard`] in `Hosts::read_sector`; read by
    /// `prioritize` so concurrent slab downloads disperse across hosts
    /// instead of all piling onto the same top-N.
    inflight_downloads: Arc<AtomicUsize>,
}

#[derive(Debug)]
struct HostList {
    hosts: RwLock<HashMap<PublicKey, HostInfo>>,
    metrics: RwLock<HashMap<PublicKey, HostMetric>>,
}

impl HostList {
    fn new() -> Self {
        Self {
            metrics: RwLock::new(HashMap::new()),
            hosts: RwLock::new(HashMap::new()),
        }
    }

    fn addresses(&self, host_key: &PublicKey) -> Option<Vec<NetAddress>> {
        let hosts = self.hosts.read().unwrap();
        hosts.get(host_key).map(|h| h.addresses.clone())
    }

    /// Sorts a list of items by their host's download score (descending).
    /// Score is `failure_rate` first (lower wins), then egress `rank`
    /// ascending among equal failure rates (cheaper wins) -- no tiers,
    /// no throughput term. Hosts with no `rank` data sort last among
    /// otherwise-equal hosts. A too-slow cheap host is handled by the
    /// download path's own race/hedge timeout, not by this static sort.
    ///
    /// Hosts this SDK has no address for are dropped rather than sorted to
    /// the back. Reading from one could only ever fail with
    /// [`RPCError::UnknownHost`], so leaving it in hides a shortage that is
    /// already certain behind a run of doomed attempts.
    fn prioritize<H, F>(&self, items: &mut Vec<H>, f: F)
    where
        F: Fn(&H) -> &PublicKey,
    {
        let metrics = self.metrics.read().unwrap();
        let host_info = self.hosts.read().unwrap();
        items.retain(|item| host_info.contains_key(f(item)));
        let score_for = |k: &PublicKey| -> Option<HostScore> {
            let metric = metrics.get(k)?;
            let rank = host_info.get(k).and_then(|h| h.rank);
            Some(HostScore::new(metric, rank))
        };
        // Use `sort_by_cached_key` so each item's score is computed exactly
        // once; ties are broken by insertion order, which is fine since
        // nothing here is time-varying the way the old inflight counter was.
        items.sort_by_cached_key(|b| std::cmp::Reverse(score_for(f(b))));
    }

    /// Adds new hosts to the list if they don't already exist.
    ///
    /// If `clear` is true, existing hosts not in the new list are removed, but
    /// their metrics and inflight counters are retained in case they reappear later.
    fn update(&self, new_hosts: Vec<Host>, clear: bool) {
        let mut hosts = self.hosts.write().unwrap();
        // Preserve inflight counters across `clear=true` updates so guards
        // currently outstanding still decrement the right counter.
        let old = if clear {
            std::mem::take(&mut *hosts)
        } else {
            HashMap::new()
        };
        let mut metrics = self.metrics.write().unwrap();
        for host in new_hosts {
            let existing = hosts
                .get(&host.public_key)
                .or_else(|| old.get(&host.public_key));
            let inflight_uploads = existing
                .map(|h| h.inflight_uploads.clone())
                .unwrap_or_else(|| Arc::new(AtomicUsize::new(0)));
            let inflight_downloads = existing
                .map(|h| h.inflight_downloads.clone())
                .unwrap_or_else(|| Arc::new(AtomicUsize::new(0)));
            hosts.insert(
                host.public_key,
                HostInfo {
                    addresses: host.addresses,
                    good_for_upload: host.good_for_upload,
                    rank: host.rank,
                    latitude: host.latitude,
                    longitude: host.longitude,
                    inflight_uploads,
                    inflight_downloads,
                },
            );
            metrics.entry(host.public_key).or_default();
        }
    }

    /// Returns the number of known hosts that are good for upload.
    fn available_for_upload(&self) -> usize {
        self.hosts
            .read()
            .unwrap()
            .iter()
            .filter(|(_, h)| h.good_for_upload)
            .count()
    }

    /// Snapshots the currently upload-eligible host keys. Used by
    /// [`HostQueue::new`] to seed the per-slab pool.
    fn upload_eligible_hosts(&self) -> Vec<PublicKey> {
        self.hosts
            .read()
            .unwrap()
            .iter()
            .filter_map(|(k, info)| info.good_for_upload.then_some(*k))
            .collect()
    }

    /// Begins tracking an in-flight download from the host. Returns a guard
    /// that increments the host's `inflight_downloads` counter immediately
    /// and decrements it on drop. Returns `None` if the host is unknown.
    fn track_inflight_download(&self, host_key: &PublicKey) -> Option<InflightGuard> {
        let counter = self
            .hosts
            .read()
            .unwrap()
            .get(host_key)?
            .inflight_downloads
            .clone();
        Some(InflightGuard::new(counter))
    }

    /// Mutates the per-host metric in place. Used by the sample/failure
    /// recording helpers below.
    fn with_metric<F>(&self, host_key: &PublicKey, f: F)
    where
        F: FnOnce(&mut HostMetric),
    {
        if let Some(metric) = self.metrics.write().unwrap().get_mut(host_key) {
            f(metric);
        }
    }

    /// Adds a failure for the given host, updating its metrics.
    fn add_failure(&self, host_key: PublicKey) {
        self.with_metric(&host_key, |m| m.add_failure());
    }

    /// Adds a read sample for the given host, updating its metrics.
    fn add_read_sample(&self, host_key: PublicKey, transfer: Transfer) {
        self.with_metric(&host_key, |m| m.add_read_sample(transfer));
    }

    /// Adds a write sample for the given host, updating its metrics.
    fn add_write_sample(&self, host_key: PublicKey, transfer: Transfer) {
        self.with_metric(&host_key, |m| m.add_write_sample(transfer));
    }
}

/// RAII guard that increments an `AtomicUsize` on construction and
/// decrements it on drop. Used to track per-host inflight uploads so the
/// host scorer reflects current load and is balanced even on early returns
/// or async cancellations.
pub(crate) struct InflightGuard(Arc<AtomicUsize>);

impl InflightGuard {
    /// Increments `counter` and returns a guard that decrements it on
    /// drop. The increment is part of the selection path so concurrent
    /// pickers see the load on their next scan rather than only after
    /// the RPC starts.
    fn new(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Debug)]
struct HostCache<T> {
    items: RwLock<HashMap<PublicKey, T>>,
}

impl<T> HostCache<T> {
    fn new() -> Self {
        Self {
            items: RwLock::new(HashMap::new()),
        }
    }

    fn get(&self, host_key: &PublicKey) -> Option<T>
    where
        T: Clone,
    {
        let cache = self.items.read().unwrap();
        cache.get(host_key).cloned()
    }

    fn set(&self, host_key: PublicKey, item: T) {
        let mut cache = self.items.write().unwrap();
        cache.insert(host_key, item);
    }

    fn forget(&self, host_key: &PublicKey) {
        let mut cache = self.items.write().unwrap();
        cache.remove(host_key);
    }

    fn clear(&self) {
        let mut cache = self.items.write().unwrap();
        cache.clear();
    }
}

/// Errors that can occur during host RPCs.
#[derive(Debug, Error)]
pub enum RPCError {
    /// The host is not known to the SDK.
    #[error("unknown host: {0}")]
    UnknownHost(PublicKey),

    /// An error in the RHP4 protocol.
    #[error("RHP error: {0}")]
    Rhp(#[from] crate::rhp4::Error),

    /// The RPC timed out.
    #[error("RPC time out after {0:?}")]
    Elapsed(#[from] Elapsed),
}

pub(crate) fn attempt_timed_out(err: &RPCError) -> bool {
    if matches!(err, RPCError::Elapsed(_)) {
        return true;
    }
    let text = err.to_string().to_lowercase();
    text.contains("timed out") || text.contains("no bytes") || text.contains("deadline")
}

fn connection_is_dead(err: &RPCError) -> bool {
    matches!(
        err,
        RPCError::Elapsed(_)
            | RPCError::Rhp(
                crate::rhp4::Error::Io(_)
                    | crate::rhp4::Error::Transport(_)
                    | crate::rhp4::Error::Timeout(_)
            )
    )
}

/// Fetches a fresh host list. The upload merges the result into the slab
/// pool; it does not replace hosts an in-flight shard is already using.
pub(crate) type HostRefill =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<Vec<Host>, String>> + Send>> + Send + Sync>;

/// Manages a list of known hosts and their performance metrics.
///
/// It allows updating the list of hosts, recording performance samples,
/// and prioritizing hosts based on their metrics.
///
/// It can be safely shared across threads and cloned.
///
/// This is public for criterion benchmarks, but not intended for general use
#[derive(Clone)]
pub(crate) struct Hosts {
    transport: Client,
    price_cache: Arc<HostCache<HostPrices>>,
    hosts: Arc<HostList>,

    global_write_avg: Arc<RwLock<RPCAverage>>,
    global_read_avg: Arc<RwLock<RPCAverage>>,
    /// Set for an upload job so a slab can ask for more hosts when its pool
    /// runs low. Absent in tests that build a [`Hosts`] directly.
    refill: Option<HostRefill>,
    /// Cooldowns and unpaid hosts for this upload. Shared by every slab.
    roster: Arc<Mutex<Roster>>,
    /// Wakes shard tasks that are waiting out a total outage.
    outage_notify: Arc<Notify>,
    /// Hosts that refused, timed out, or errored during this upload.
    /// Every slab's picker shares it. A host stays out while any other
    /// host is still usable.
    failed: Arc<Mutex<HashSet<PublicKey>>>,
    /// When each failed host was first set aside. The oldest failure is
    /// the least-bad one to try again.
    failed_at: Arc<Mutex<HashMap<PublicKey, Instant>>>,
    /// Hosts that were too slow for a piece in this upload, with the pace
    /// measured on their attempts. Pickers skip them while a faster host is
    /// free, and rank them when one has to be used.
    slow: Arc<Mutex<HashMap<PublicKey, Pace>>>,
    /// How long a finished piece took while many writes shared the link.
    /// That is the fair share a slow sample is compared with.
    fair_saturated: Arc<Mutex<Vec<f64>>>,
}

/// One attempt's pace in this upload.
#[derive(Clone, Copy)]
pub(crate) struct Pace {
    bytes: u64,
    elapsed: Duration,
    /// Pieces in flight when this attempt was measured.
    peers: u32,
    at: Instant,
    /// The attempt finished. An unfinished one only proves an upper bound.
    finished: bool,
}

impl Pace {
    /// Seconds a new piece would take at `peers_now`. A measurement taken
    /// while many pieces shared the link is scaled to that share. Time beyond
    /// what a fair piece needed does not scale away: that part is the host.
    pub(crate) fn predicted_secs(&self, peers_now: u32, typical_saturated: Option<f64>) -> f64 {
        let elapsed = self.elapsed.as_secs_f64().max(0.05);
        let peers_then = self.peers.max(1) as f64;
        let now = peers_now.max(1) as f64;
        let raw = elapsed * (SECTOR_SIZE as f64 / self.bytes.max(1) as f64);
        if self.peers >= SATURATED_PEERS {
            let scaled = elapsed * now / peers_then;
            // Time beyond a fair busy piece is the host. The fair part is
            // its share of the link and shrinks when fewer pieces are in flight.
            if let Some(typical) = typical_saturated.filter(|t| *t > 0.0 && elapsed > *t * 1.25) {
                let excess = elapsed - typical;
                return typical * now / peers_then + excess;
            }
            return scaled.min(raw);
        }
        raw
    }
}

/// Many pieces were sharing the link. Below this, a long attempt is the host.
const SATURATED_PEERS: u32 = 8;

/// Hosts set aside for this upload. A transient failure comes back after an
/// exponential backoff. A funds failure does not.
struct Roster {
    cooled: HashMap<PublicKey, Instant>,
    /// How many times the host has been cooled. The first cooldown is 2s.
    cools: HashMap<PublicKey, u32>,
    fatal: HashSet<PublicKey>,
    /// Earliest time another `GET /hosts` is allowed. `None` means now.
    next_fetch: Option<Instant>,
    /// Transport failures since the last successful write.
    transport_streak: u32,
    /// Every recent write failed to connect. New writes stay paused.
    outage: bool,
    /// One probe write is already in flight during an outage.
    probe_out: bool,
}

impl Roster {
    fn new() -> Self {
        Self {
            cooled: HashMap::new(),
            cools: HashMap::new(),
            fatal: HashSet::new(),
            next_fetch: None,
            transport_streak: 0,
            outage: false,
            probe_out: false,
        }
    }
}

/// Consecutive connect failures with no success between them. That is a
/// dead link, not forty bad hosts.
const OUTAGE_STREAK: u32 = 8;

/// First cooldown after a host uses up its immediate attempts. Later
/// cooldowns double until two minutes.
const BACKOFF_BASE: Duration = Duration::from_secs(2);
const BACKOFF_CAP: Duration = Duration::from_secs(120);
const REFILL_GAP: Duration = Duration::from_secs(10);
const RATE_LIMIT_WAIT: Duration = Duration::from_secs(30);

fn backoff_delay(strikes: u32) -> Duration {
    let mut delay = BACKOFF_BASE;
    for _ in 1..strikes.max(1) {
        if delay >= BACKOFF_CAP / 2 {
            return BACKOFF_CAP;
        }
        delay = delay.saturating_mul(2);
    }
    delay.min(BACKOFF_CAP)
}

impl Hosts {
    pub fn new(transport: Client) -> Self {
        Self {
            transport,
            hosts: Arc::new(HostList::new()),
            price_cache: Arc::new(HostCache::new()),

            global_write_avg: Arc::new(RwLock::new(RPCAverage::default())),
            global_read_avg: Arc::new(RwLock::new(RPCAverage::default())),
            refill: None,
            roster: Arc::new(Mutex::new(Roster::new())),
            outage_notify: Arc::new(Notify::new()),
            failed: Arc::new(Mutex::new(HashSet::new())),
            failed_at: Arc::new(Mutex::new(HashMap::new())),
            slow: Arc::new(Mutex::new(HashMap::new())),
            fair_saturated: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Remember a host that refused, timed out, or returned an error.
    /// The first failure keeps its time, so a later miss does not make
    /// this host look newer than one that failed earlier.
    pub(crate) fn mark_failed(&self, host: PublicKey) {
        self.failed.lock().unwrap().insert(host);
        self.failed_at
            .lock()
            .unwrap()
            .entry(host)
            .or_insert_with(Instant::now);
    }

    /// Remember a host that was slow for a piece in this upload.
    /// Without a measurement it sorts last and is not used as a backup copy.
    #[cfg(test)]
    pub(crate) fn mark_slow(&self, host: PublicKey) {
        self.slow.lock().unwrap().entry(host).or_insert(Pace {
            bytes: SECTOR_SIZE as u64,
            elapsed: Duration::from_secs(3600),
            peers: 1,
            at: Instant::now(),
            finished: false,
        });
    }

    /// Mark a host slow and record what this attempt actually did.
    /// A longer unfinished attempt replaces a shorter one, so a host that
    /// keeps not finishing falls down the ranking. A finished sample is a
    /// real rate and is not replaced by an unfinished upper bound.
    pub(crate) fn mark_slow_observed(
        &self,
        host: PublicKey,
        bytes: u64,
        elapsed: Duration,
        peers: u32,
    ) {
        let sample = Pace {
            bytes: bytes.max(1),
            elapsed,
            peers: peers.max(1),
            at: Instant::now(),
            finished: false,
        };
        let mut slow = self.slow.lock().unwrap();
        let keep = slow
            .get(&host)
            .is_some_and(|old| old.finished || (!sample.finished && sample.elapsed <= old.elapsed));
        if !keep {
            slow.insert(host, sample);
        }
    }

    /// A finished attempt. Successful pieces taken while the link was busy
    /// become the fair share that a slow sample is judged against.
    pub(crate) fn note_pace(
        &self,
        host: PublicKey,
        bytes: u64,
        elapsed: Duration,
        peers: u32,
        success: bool,
    ) {
        let peers = peers.max(1);
        if success && peers >= SATURATED_PEERS {
            let mut fair = self.fair_saturated.lock().unwrap();
            fair.push(elapsed.as_secs_f64());
            if fair.len() > 32 {
                fair.remove(0);
            }
        }
        let mut slow = self.slow.lock().unwrap();
        if let Some(pace) = slow.get_mut(&host) {
            *pace = Pace {
                bytes: bytes.max(1),
                elapsed,
                peers,
                at: Instant::now(),
                finished: true,
            };
        }
    }

    /// A timeout, closed connection, or connect failure. Enough of these in
    /// a row, with nothing finishing, means the link is down.
    pub(crate) fn note_transport_failure(&self) {
        let mut roster = self.roster.lock().unwrap();
        roster.transport_streak = roster.transport_streak.saturating_add(1);
        if roster.transport_streak >= OUTAGE_STREAK {
            roster.outage = true;
        }
    }

    /// A finished write. The link is up, so paused shards can continue.
    pub(crate) fn note_write_success(&self) {
        let mut roster = self.roster.lock().unwrap();
        let resume = roster.outage;
        roster.transport_streak = 0;
        roster.outage = false;
        roster.probe_out = false;
        drop(roster);
        if resume {
            self.outage_notify.notify_waiters();
        }
    }

    pub(crate) fn in_outage(&self) -> bool {
        self.roster.lock().unwrap().outage
    }

    /// One write at a time while the link is down, so a cut cannot walk
    /// the host list.
    pub(crate) fn try_begin_probe(&self) -> bool {
        let mut roster = self.roster.lock().unwrap();
        if !roster.outage || roster.probe_out {
            return false;
        }
        roster.probe_out = true;
        true
    }

    pub(crate) fn end_probe(&self) {
        self.roster.lock().unwrap().probe_out = false;
        self.outage_notify.notify_one();
    }

    pub(crate) async fn wait_for_link(&self, max: Duration) {
        let _ = timeout(max, self.outage_notify.notified()).await;
    }

    /// Drops cached prices so the next write asks the host again.
    pub(crate) fn forget_prices(&self) {
        self.price_cache.clear();
    }

    /// Cools a host that used up its immediate attempts. It can be picked
    /// again after the returned delay. The delay starts at 2s and doubles
    /// up to 2 minutes.
    pub(crate) fn cool_host(&self, host: PublicKey) -> Duration {
        let mut roster = self.roster.lock().unwrap();
        let strikes = roster.cools.entry(host).or_default();
        *strikes = strikes.saturating_add(1);
        let delay = backoff_delay(*strikes);
        roster.cooled.insert(host, Instant::now() + delay);
        delay
    }

    /// A funds rejection stays out for the rest of the upload.
    pub(crate) fn mark_unpaid(&self, host: PublicKey) {
        let mut roster = self.roster.lock().unwrap();
        roster.fatal.insert(host);
        roster.cooled.remove(&host);
    }

    pub(crate) fn is_blocked(&self, host: &PublicKey) -> bool {
        let mut roster = self.roster.lock().unwrap();
        if roster.fatal.contains(host) {
            return true;
        }
        if let Some(until) = roster.cooled.get(host).copied() {
            if Instant::now() < until {
                return true;
            }
            roster.cooled.remove(host);
        }
        false
    }

    /// Hosts whose cooldown has elapsed.
    pub(crate) fn reclaim(&self) -> Vec<PublicKey> {
        let mut roster = self.roster.lock().unwrap();
        let now = Instant::now();
        let ready: Vec<PublicKey> = roster
            .cooled
            .iter()
            .filter(|(host, until)| now >= **until && !roster.fatal.contains(*host))
            .map(|(host, _)| *host)
            .collect();
        for host in &ready {
            roster.cooled.remove(host);
        }
        ready
    }

    /// Allows one host-list fetch, then holds the next one for 10 seconds.
    pub(crate) fn try_begin_fetch(&self) -> bool {
        let mut roster = self.roster.lock().unwrap();
        if roster.next_fetch.is_some_and(|at| Instant::now() < at) {
            return false;
        }
        roster.next_fetch = Some(Instant::now() + REFILL_GAP);
        true
    }

    /// A 429 pushes the next host-list fetch out by 30 seconds.
    pub(crate) fn note_rate_limit(&self) {
        self.postpone_fetch(RATE_LIMIT_WAIT);
    }

    /// A failed refill that is not funds or auth. The upload keeps the hosts
    /// it has and waits before asking again.
    pub(crate) fn pause_refill(&self) {
        self.postpone_fetch(REFILL_GAP);
    }

    fn postpone_fetch(&self, delay: Duration) {
        let mut roster = self.roster.lock().unwrap();
        roster.next_fetch = Some(Instant::now() + delay);
    }

    pub(crate) fn set_refill(&mut self, refill: HostRefill) {
        self.refill = Some(refill);
    }

    pub(crate) fn refill(&self) -> Option<HostRefill> {
        self.refill.clone()
    }

    fn host_endpoint(&self, host_key: PublicKey) -> Result<HostEndpoint, RPCError> {
        let addresses = self.hosts.addresses(&host_key);
        match addresses {
            Some(addresses) => Ok(HostEndpoint {
                public_key: host_key,
                addresses,
            }),
            None => Err(RPCError::UnknownHost(host_key)),
        }
    }

    /// Sorts a list of hosts according to their priority in the client's
    /// preferred hosts queue. The function `f` is used to extract the
    /// public key from each item.
    pub fn prioritize<H, F>(&self, hosts: &mut Vec<H>, f: F)
    where
        F: Fn(&H) -> &PublicKey,
    {
        self.hosts.prioritize(hosts, f)
    }

    /// Adds new hosts to the list if they don't already exist
    ///
    /// If `clear` is true, existing hosts not in the new list are removed, but their metrics are retained.
    pub fn update(&self, new_hosts: Vec<Host>, clear: bool) {
        self.hosts.update(new_hosts, clear);
    }

    /// Builds a job-scoped host directory seeded from an explicit list,
    /// backed by a brand-new [`HostList`] that shares nothing with `self`'s
    /// list.
    ///
    /// [`crate::Sdk::download`] uses this for one object's
    /// `GET /objects/:key/hosts` map. The scoped instance does not read or
    /// write the shared upload host list, and it is dropped when the
    /// download ends.
    pub fn scoped(&self, hosts: Vec<Host>) -> Self {
        let scoped = Self::new(self.transport.clone());
        scoped.update(hosts, true);
        scoped
    }

    /// Returns the number of known hosts that are good for upload.
    pub fn available_for_upload(&self) -> usize {
        self.hosts.available_for_upload()
    }

    /// Where this host sits, when the directory included a real location.
    /// `(0, 0)` is treated as unknown.
    pub fn place(&self, key: &PublicKey) -> Option<(f64, f64)> {
        let hosts = self.hosts.hosts.read().unwrap();
        let host = hosts.get(key)?;
        if !host.latitude.is_finite() || !host.longitude.is_finite() {
            return None;
        }
        if host.latitude == 0.0 && host.longitude == 0.0 {
            return None;
        }
        Some((host.latitude, host.longitude))
    }

    /// Creates a per-slab [`HostQueue`] seeded with the currently
    /// upload-eligible hosts. The queue enforces slab uniqueness. A host
    /// that times out or fails is left out of this slab. Each upload slab
    /// should construct its own.
    pub fn upload_queue(&self) -> HostQueue {
        let keys = self
            .hosts
            .upload_eligible_hosts()
            .into_iter()
            .filter(|key| !self.is_blocked(key))
            .collect();
        HostQueue::new(
            self.hosts.clone(),
            keys,
            self.failed.clone(),
            self.failed_at.clone(),
            self.slow.clone(),
            self.fair_saturated.clone(),
        )
    }

    /// Reserves an inflight slot for a download from the given host. The
    /// returned guard increments `inflight_downloads` immediately so
    /// concurrent `prioritize` calls see the load, and decrements on drop.
    /// Callers should create the guard before spawning the download task
    /// and hold it for the duration of the RPC.
    pub fn reserve_inflight_download(&self, host_key: &PublicKey) -> Option<InflightGuard> {
        self.hosts.track_inflight_download(host_key)
    }

    /// Adds a failure for the given host, updating its metrics and priority.
    pub fn add_failure(&self, host_key: PublicKey) {
        self.hosts.add_failure(host_key);
    }

    /// Records a successful write for the host's metrics and the global
    /// write throughput EMA. Zero-size or zero-duration transfers are
    /// skipped rather than recorded as infinite throughput.
    pub fn record_write_sample(&self, host_key: PublicKey, size: u32, elapsed: Duration) {
        let Some(transfer) = Transfer::try_new(size, elapsed) else {
            return;
        };
        self.hosts.add_write_sample(host_key, transfer);
        self.global_write_avg
            .write()
            .unwrap()
            .add_sample(transfer.rate());
    }

    /// Read equivalent of [`Self::record_write_sample`].
    pub fn record_read_sample(&self, host_key: PublicKey, size: u32, elapsed: Duration) {
        let Some(transfer) = Transfer::try_new(size, elapsed) else {
            return;
        };
        self.hosts.add_read_sample(host_key, transfer);
        self.global_read_avg
            .write()
            .unwrap()
            .add_sample(transfer.rate());
    }

    /// Expected duration of a `bytes`-sized write on a typical host.
    /// Falls back to a static until the first write is sampled.
    pub fn write_estimate(&self, bytes: u32) -> Duration {
        const DEFAULT: Transfer = Transfer::new(SECTOR_SIZE as u32, Duration::from_secs(5));
        self.global_write_avg
            .read()
            .unwrap()
            .avg()
            .map(|rate| Duration::from_secs_f64(bytes as f64 / *rate))
            .unwrap_or_else(|| DEFAULT.estimate_duration(bytes))
    }

    /// Expected duration of a `bytes`-sized read on a typical host.
    /// Falls back to a static until the first read is sampled.
    pub fn read_estimate(&self, bytes: u32) -> Duration {
        const DEFAULT: Transfer = Transfer::new(1 << 20, Duration::from_secs(1));
        self.global_read_avg
            .read()
            .unwrap()
            .avg()
            .map(|rate| Duration::from_secs_f64(bytes as f64 / *rate))
            .unwrap_or_else(|| DEFAULT.estimate_duration(bytes))
    }

    /// Warms connections to the given hosts by prefetching their prices. This can help seed
    /// the RPC performance metrics for new hosts before they're used for actual uploads
    /// or downloads.
    pub async fn warm_connections(&self, hosts: Vec<HostEndpoint>) {
        let hosts_len = hosts.len();
        let mut warmed_conns: usize = 0;
        let mut inflight_scans = JoinSet::new();
        let sema = Arc::new(Semaphore::new(15));
        for host in hosts {
            let transport = self.transport.clone();
            let price_cache = self.price_cache.clone();
            let hosts = self.hosts.clone();

            let sema = sema.clone();
            join_set_spawn!(inflight_scans, async move {
                let _permit = sema.acquire().await.unwrap();
                let start = Instant::now();

                match Self::fetch_prices(
                    transport,
                    &price_cache,
                    &hosts,
                    &host,
                    Duration::from_secs(1),
                    Duration::from_secs(1),
                    false,
                )
                .await
                {
                    Ok((_, pulled)) if pulled => {
                        debug!(
                            "warmed connection to host {} in {:?}",
                            host.public_key,
                            start.elapsed()
                        );
                        true
                    }
                    _ => false,
                }
            });
        }

        while let Some(res) = inflight_scans.join_next().await {
            if let Ok(warmed) = res
                && warmed
            {
                warmed_conns += 1;
            }
        }
        debug!("warmed {warmed_conns}/{hosts_len} connections");
    }

    async fn fetch_prices(
        transport: Client,
        cache: &HostCache<HostPrices>,
        hosts: &HostList,
        host_endpoint: &HostEndpoint,
        fetch_timeout: Duration,
        idle: Duration,
        refresh: bool,
    ) -> Result<(HostPrices, bool), RPCError> {
        if !refresh
            && let Some(prices) = cache.get(&host_endpoint.public_key)
            && prices.valid_until > Utc::now()
        {
            Ok((prices, false))
        } else {
            let (prices, _) = timeout(fetch_timeout, transport.prices_guarded(host_endpoint, idle))
                .await
                .inspect_err(|_| hosts.add_failure(host_endpoint.public_key))?
                .inspect_err(|_| hosts.add_failure(host_endpoint.public_key))?;
            cache.set(host_endpoint.public_key, prices.clone());
            Ok((prices, true))
        }
    }

    /// Performs an upload RPC to the given host. The caller is responsible
    /// for holding the [`InflightGuard`] returned by [`HostQueue::pick`]
    /// for the duration of this call so the host scorer reflects the load.
    ///
    /// `attempt_started`, when set, runs inside this call, after price
    /// negotiation and immediately before the WriteSector RPC. It does not
    /// run at host selection time. A quote the host says has expired is
    /// fetched again and the write is tried once more.
    pub async fn write_sector(
        &self,
        host_key: PublicKey,
        account_key: &PrivateKey,
        sector: bytes::Bytes,
        write_timeout: Duration,
        idle: Duration,
        attempt_started: Option<&AttemptStartedCallback>,
    ) -> Result<Hash256, RPCError> {
        let host = self.host_endpoint(host_key)?;
        let result = timeout(write_timeout, async {
            let mut refresh = false;
            for attempt in 0..2 {
                let (prices, _) = Self::fetch_prices(
                    self.transport.clone(),
                    &self.price_cache,
                    &self.hosts,
                    &host,
                    write_timeout,
                    idle,
                    refresh,
                )
                .await?;
                if let Some(cb) = attempt_started {
                    cb(WriteAttempt { host_key });
                }
                let bytes = sector.len() as u32;
                match self
                    .transport
                    .write_guarded(&host, prices, account_key, sector.clone(), idle)
                    .await
                {
                    Ok((root, elapsed)) => {
                        self.record_write_sample(host_key, bytes, elapsed);
                        return Ok(root);
                    }
                    Err(err) if attempt == 0 && prices_expired(&err) => {
                        self.price_cache.forget(&host_key);
                        refresh = true;
                    }
                    Err(err) => {
                        self.hosts.add_failure(host_key);
                        return Err(RPCError::Rhp(err));
                    }
                }
            }
            self.hosts.add_failure(host_key);
            Err(RPCError::Rhp(crate::rhp4::Error::Transport(
                "prices expired".into(),
            )))
        })
        .await
        .map_err(RPCError::from)
        .and_then(|inner| inner);
        self.drop_connection_if_dead(host_key, &result);
        if result.as_ref().is_err_and(attempt_timed_out) {
            self.mark_failed(host_key);
        }
        result
    }

    /// Performs a download RPC from the given host. The caller is
    /// responsible for holding the [`InflightGuard`] returned by
    /// [`Self::reserve_inflight_download`] for the duration of this call so
    /// the host scorer reflects the load.
    #[allow(clippy::too_many_arguments)]
    pub async fn read_sector(
        &self,
        host_key: PublicKey,
        account_key: &PrivateKey,
        root: Hash256,
        offset: usize,
        length: usize,
        read_timeout: Duration,
        idle: Duration,
    ) -> Result<bytes::Bytes, RPCError> {
        let host = self.host_endpoint(host_key)?;
        let bytes = length as u32;
        let result = timeout(read_timeout, async {
            let (prices, _) = Self::fetch_prices(
                self.transport.clone(),
                &self.price_cache,
                &self.hosts,
                &host,
                read_timeout,
                idle,
                false,
            )
            .await?;
            let (data, elapsed) = self
                .transport
                .read_guarded(&host, prices, account_key, root, offset, length, idle)
                .await
                .inspect_err(|_| self.hosts.add_failure(host_key))
                .map_err(RPCError::Rhp)?;
            self.record_read_sample(host_key, bytes, elapsed);
            Ok(data)
        })
        .await
        .map_err(RPCError::from)
        .and_then(|inner| inner);
        self.drop_connection_if_dead(host_key, &result);
        if result.as_ref().is_err_and(attempt_timed_out) {
            self.mark_failed(host_key);
        }
        result
    }

    fn drop_connection_if_dead<T>(&self, host_key: PublicKey, result: &Result<T, RPCError>) {
        let dead = match result {
            Err(err) => connection_is_dead(err),
            Ok(_) => false,
        };
        if dead {
            self.transport.evict(&host_key);
        }
    }
}

/// Errors from the host selection queue.
#[derive(Debug, Error)]
pub enum QueueError {
    /// All available hosts have been tried and failed.
    #[error("no more hosts available")]
    NoMoreHosts,
    /// Not enough hosts are available to meet the required shard count.
    #[error("not enough initial hosts")]
    InsufficientHosts,
    /// The host queue has been closed.
    #[error("client closed")]
    Closed,
    /// An internal mutex was poisoned.
    #[error("internal mutex error")]
    MutexError,
    /// The host has been retried too many times.
    #[error("host retry limit exceeded")]
    MaxRetriesExceeded,
}

/// Maximum number of attempts per host within a single slab — initial
/// pick plus retries. A host with a transient failure should get a few
/// more chances within the slab rather than being permanently sidelined
/// on the first error.
const MAX_RETRIES: usize = 3;

/// Per-slab pool of upload hosts. Snapshots upload-eligible hosts at
/// construction and hands them out one at a time. Failed hosts can be
/// returned via [`HostQueue::retry`] for re-pick, capped at
/// [`MAX_RETRIES`] attempts per host across the slab.
///
/// `available` is a snapshot, not a live view of [`HostList`]: hosts
/// removed via [`Hosts::update`] after construction stay in the pool but
/// are filtered at pick time when they no longer exist in `HostList`.
/// Slabs live for seconds, so snapshot staleness doesn't materially
/// affect placement.
pub(crate) struct HostQueue {
    hosts: Arc<HostList>,
    available: Vec<PublicKey>,
    attempts: HashMap<PublicKey, usize>,
    /// Hosts that already hold a shard in this slab, or are waiting out a
    /// backoff. A later host list must not assign them a second shard.
    claimed: HashSet<PublicKey>,
    /// Failed hosts waiting to rejoin `available`.
    cooldown: Vec<(PublicKey, Instant)>,
    /// Hosts that refused a write because the account on them could not pay.
    unfunded: usize,
    /// Upload-wide failures. Shared with every other slab in this upload.
    failed: Arc<Mutex<HashSet<PublicKey>>>,
    failed_at: Arc<Mutex<HashMap<PublicKey, Instant>>>,
    /// Upload-wide slow hosts, with the pace measured on their attempts.
    slow: Arc<Mutex<HashMap<PublicKey, Pace>>>,
    /// Finished piece times while the link was busy. The median is the fair share.
    fair_saturated: Arc<Mutex<Vec<f64>>>,
}

/// Why a host is being chosen. Every assignment goes through [`HostQueue::choose`].
#[derive(Clone, Copy)]
pub(crate) enum ChooseRole {
    /// The first try, a retry, or a new try after every copy has failed.
    /// May use a host in `skip` only when nothing else is left. `peers` is
    /// how many pieces are sharing the link, so a busy measurement is judged
    /// at that load.
    Primary { peers: u32 },
    /// An extra copy. It never uses a host already on this piece, and it
    /// does not use a slow host that cannot finish inside `budget`.
    Racer { budget: Duration, peers: u32 },
}

impl HostQueue {
    fn new(
        hosts: Arc<HostList>,
        available: Vec<PublicKey>,
        failed: Arc<Mutex<HashSet<PublicKey>>>,
        failed_at: Arc<Mutex<HashMap<PublicKey, Instant>>>,
        slow: Arc<Mutex<HashMap<PublicKey, Pace>>>,
        fair_saturated: Arc<Mutex<Vec<f64>>>,
    ) -> Self {
        Self {
            hosts,
            available,
            attempts: HashMap::new(),
            claimed: HashSet::new(),
            cooldown: Vec::new(),
            unfunded: 0,
            failed,
            failed_at,
            slow,
            fair_saturated,
        }
    }

    fn set_aside(&self) -> HashSet<PublicKey> {
        let mut aside = self.failed.lock().unwrap().clone();
        aside.extend(self.slow.lock().unwrap().keys().copied());
        aside
    }

    fn fair_typical(&self) -> Option<f64> {
        let mut samples = self.fair_saturated.lock().unwrap().clone();
        if samples.is_empty() {
            return None;
        }
        samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
        Some(samples[samples.len() / 2])
    }

    pub(crate) fn usable(&self) -> usize {
        self.available.len()
    }

    /// How many free hosts are neither slow nor failed.
    pub(crate) fn healthy_free(&self) -> usize {
        let aside = self.set_aside();
        self.available
            .iter()
            .filter(|key| !aside.contains(key))
            .count()
    }

    /// Adds hosts from a freshly fetched list. A host that is claimed,
    /// cooling, slow, or failed stays out. A refresh must not put it back.
    pub(crate) fn extend(&mut self, keys: impl IntoIterator<Item = PublicKey>) -> usize {
        let aside = self.set_aside();
        let mut added = 0;
        for key in keys {
            if aside.contains(&key) {
                continue;
            }
            if self.claimed.contains(&key) || self.available.contains(&key) {
                continue;
            }
            if self.cooldown.iter().any(|(cooled, _)| *cooled == key) {
                continue;
            }
            self.available.push(key);
            added += 1;
        }
        added
    }

    /// Drops a host for this slab without a cooldown. Used when the account
    /// on that host cannot pay.
    pub(crate) fn retire(&mut self, host: PublicKey) {
        self.available.retain(|key| *key != host);
        self.cooldown.retain(|(key, _)| *key != host);
        self.claimed.insert(host);
        self.unfunded = self.unfunded.saturating_add(1);
    }

    /// Sets a host aside. [`HostQueue::pick`] returns it after `delay`.
    pub(crate) fn park(&mut self, host: PublicKey, delay: Duration) {
        self.available.retain(|key| *key != host);
        self.claimed.insert(host);
        self.cooldown.retain(|(key, _)| *key != host);
        self.cooldown.push((host, Instant::now() + delay));
    }

    fn wake(&mut self) {
        let now = Instant::now();
        let mut later = Vec::new();
        for (host, at) in self.cooldown.drain(..) {
            if at <= now {
                self.claimed.remove(&host);
                self.attempts.remove(&host);
                if !self.available.contains(&host) {
                    self.available.push(host);
                }
            } else {
                later.push((host, at));
            }
        }
        self.cooldown = later;
    }

    pub(crate) fn cooling(&self) -> bool {
        !self.cooldown.is_empty()
    }

    /// How long until the next parked host can be tried again.
    pub(crate) fn next_wake(&self) -> Option<Duration> {
        let now = Instant::now();
        self.cooldown
            .iter()
            .map(|(_, at)| at.saturating_duration_since(now))
            .min()
    }

    /// Picks the best host from the pool and atomically reserves an
    /// inflight slot. Scoring matches [`UploadScore`]: lower `failure_rate`
    /// wins, then unsampled hosts outrank sampled (discovery), then
    /// `throughput / (inflight + 1)` among sampled. Unchanged by the
    /// download-side price-ranking rework -- see [`UploadScore`]'s doc
    /// comment for why it's a separate type from [`HostScore`]. The winner
    /// is removed from `available`; the returned [`InflightGuard`] must be
    /// held for the duration of the upload RPC so concurrent pickers see
    /// the load.
    #[cfg(test)]
    pub(crate) fn pick(&mut self) -> Option<(PublicKey, InflightGuard)> {
        self.pick_at(1)
    }

    /// [`Self::pick`] with the number of pieces currently sharing the link,
    /// so a slow host measured while the link was busy is ranked at that load.
    pub(crate) fn pick_at(&mut self, peers: u32) -> Option<(PublicKey, InflightGuard)> {
        self.choose(&[], ChooseRole::Primary { peers })
    }

    /// Picks a host that has not already failed this piece. If every eligible
    /// host is in `skip`, falls back to the best of those so a piece is not
    /// stuck with nowhere to go.
    #[cfg(test)]
    pub(crate) fn pick_except(&mut self, skip: &[PublicKey]) -> Option<(PublicKey, InflightGuard)> {
        self.pick_except_at(skip, 1)
    }

    pub(crate) fn pick_except_at(
        &mut self,
        skip: &[PublicKey],
        peers: u32,
    ) -> Option<(PublicKey, InflightGuard)> {
        self.choose(skip, ChooseRole::Primary { peers })
    }

    /// A second copy has to use some other host. Returns nothing when the
    /// only eligible hosts already failed this piece or are busy with it.
    pub(crate) fn pick_other(
        &mut self,
        skip: &[PublicKey],
        budget: Duration,
        peers: u32,
    ) -> Option<(PublicKey, InflightGuard)> {
        self.choose(skip, ChooseRole::Racer { budget, peers })
    }

    /// The only place a host is chosen. Healthy hosts first, then the slow
    /// host with the best measured pace, then the oldest failure. A racer
    /// does not fall back onto `skip`, and it does not take a slow host that
    /// cannot finish inside its budget. A primary does fall back onto `skip`,
    /// and only when every other host is gone.
    pub(crate) fn choose(
        &mut self,
        skip: &[PublicKey],
        role: ChooseRole,
    ) -> Option<(PublicKey, InflightGuard)> {
        self.wake();
        if let Some(picked) = self.select(|key| !skip.contains(key), role) {
            return Some(picked);
        }
        if matches!(role, ChooseRole::Primary { .. }) && !skip.is_empty() {
            return self.select(|_| true, role);
        }
        None
    }

    fn select(
        &mut self,
        allow: impl Fn(&PublicKey) -> bool,
        role: ChooseRole,
    ) -> Option<(PublicKey, InflightGuard)> {
        let aside = self.set_aside();
        if let Some(picked) = self.pick_scored(|host| allow(host) && !aside.contains(host)) {
            return Some(picked);
        }
        // Healthy hosts are gone. Rank the slow ones by what they delivered
        // in this upload. A backup that cannot beat the original is not started.
        if let Some(picked) = self.best_slow(&allow, role) {
            return Some(picked);
        }
        if matches!(role, ChooseRole::Primary { .. }) {
            let failed = self.failed.lock().unwrap().clone();
            return self.take_oldest_failure(&allow, &failed);
        }
        None
    }

    /// Slowest predicted time first. Equal rates prefer the older measurement,
    /// so a host marked a moment ago does not jump a host we already timed.
    fn best_slow(
        &mut self,
        allow: &impl Fn(&PublicKey) -> bool,
        role: ChooseRole,
    ) -> Option<(PublicKey, InflightGuard)> {
        let (peers_now, budget) = match role {
            ChooseRole::Primary { peers } => (peers.max(1), None),
            ChooseRole::Racer { budget, peers } => (peers.max(1), Some(budget.as_secs_f64())),
        };
        let typical = self.fair_typical();
        let slow = self.slow.lock().unwrap().clone();
        let failed = self.failed.lock().unwrap().clone();
        let host_info = self.hosts.hosts.read().unwrap();
        let mut best: Option<(usize, f64, Instant, PublicKey)> = None;
        for (i, host) in self.available.iter().enumerate() {
            if !allow(host) || failed.contains(host) {
                continue;
            }
            let Some(pace) = slow.get(host) else {
                continue;
            };
            if host_info.get(host).is_none() {
                continue;
            }
            let predicted = pace.predicted_secs(peers_now, typical);
            // Worse than the time the original has left. Equal is not worse:
            // a host as fast as a fair piece can still beat one that is late.
            if budget.is_some_and(|limit| predicted > limit + 1e-3) {
                continue;
            }
            let take = match &best {
                None => true,
                Some((_, best_secs, best_at, best_key)) => {
                    if predicted + 1e-3 < *best_secs {
                        true
                    } else if *best_secs + 1e-3 < predicted {
                        false
                    } else {
                        // Same pace. A measurement from a few seconds ago
                        // beats one taken in the same moment. Marks that land
                        // together stay in key order, so the choice does not
                        // depend on the clock ticking mid-loop.
                        let close = pace.at.saturating_duration_since(*best_at).as_millis() < 50
                            && best_at.saturating_duration_since(pace.at).as_millis() < 50;
                        if !close {
                            pace.at < *best_at
                        } else {
                            host.as_ref() < best_key.as_ref()
                        }
                    }
                }
            };
            if take {
                best = Some((i, predicted, pace.at, *host));
            }
        }
        let (index, _, _, _) = best?;
        let counter = host_info
            .get(&self.available[index])?
            .inflight_uploads
            .clone();
        drop(host_info);
        let host = self.available.swap_remove(index);
        self.claimed.insert(host);
        Some((host, InflightGuard::new(counter)))
    }

    fn take_oldest_failure(
        &mut self,
        allow: &impl Fn(&PublicKey) -> bool,
        failed: &HashSet<PublicKey>,
    ) -> Option<(PublicKey, InflightGuard)> {
        let order = self.failed_at.lock().unwrap().clone();
        let host_info = self.hosts.hosts.read().unwrap();
        let mut best: Option<(usize, Instant)> = None;
        for (i, host) in self.available.iter().enumerate() {
            if !allow(host) || !failed.contains(host) {
                continue;
            }
            if host_info.get(host).is_none() {
                continue;
            }
            let at = order.get(host).copied().unwrap_or_else(Instant::now);
            if best.is_none_or(|(_, older)| at < older) {
                best = Some((i, at));
            }
        }
        let (i, _) = best?;
        drop(host_info);
        let host = self.available.swap_remove(i);
        self.claimed.insert(host);
        let counter = self
            .hosts
            .hosts
            .read()
            .unwrap()
            .get(&host)
            .map(|info| info.inflight_uploads.clone())
            .unwrap_or_else(|| Arc::new(AtomicUsize::new(0)));
        Some((host, InflightGuard::new(counter)))
    }

    fn pick_scored(
        &mut self,
        allow: impl Fn(&PublicKey) -> bool,
    ) -> Option<(PublicKey, InflightGuard)> {
        let host_info = self.hosts.hosts.read().unwrap();
        let metrics = self.hosts.metrics.read().unwrap();
        let mut best: Option<(usize, UploadScore, Arc<AtomicUsize>)> = None;
        for (i, hk) in self.available.iter().enumerate() {
            if !allow(hk) {
                continue;
            }
            let Some(info) = host_info.get(hk) else {
                continue;
            };
            let Some(metric) = metrics.get(hk) else {
                continue;
            };
            let inflight = info.inflight_uploads.load(Ordering::Relaxed);
            let score = UploadScore::new(metric, inflight);
            match &best {
                None => best = Some((i, score, info.inflight_uploads.clone())),
                Some((_, current, _)) if score > *current => {
                    best = Some((i, score, info.inflight_uploads.clone()))
                }
                _ => {}
            }
        }
        let (i, _, counter) = best?;
        drop(host_info);
        drop(metrics);
        let host = self.available.swap_remove(i);
        self.claimed.insert(host);
        Some((host, InflightGuard::new(counter)))
    }

    /// True when at least one host in this slab refused the write because
    /// the renter account on it had no balance.
    pub(crate) fn blocked_on_funds(&self) -> bool {
        self.unfunded > 0
    }

    /// A host that refused the write stays out of this slab. Timeouts and
    /// dropped connections use [`Self::retry`] and then [`Self::park`].
    pub(crate) fn exclude(&mut self, host: PublicKey) {
        self.available.retain(|key| *key != host);
        self.cooldown.retain(|(key, _)| *key != host);
        self.claimed.insert(host);
    }

    /// Puts a host back after a timeout or a dropped connection.
    ///
    /// Returns `true` when it can be picked again immediately. Returns
    /// `false` when this slab has already tried it [`MAX_RETRIES`] times;
    /// the caller then parks it.
    pub(crate) fn retry(&mut self, host: PublicKey) -> bool {
        let attempts = self.attempts.entry(host).or_default();
        *attempts += 1;
        if *attempts >= MAX_RETRIES {
            return false;
        }
        self.claimed.remove(&host);
        if !self.available.contains(&host) {
            self.available.push(host);
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn sort_available_by(&mut self, order: &[PublicKey]) {
        self.available.sort_by_key(|key| {
            order
                .iter()
                .position(|item| item == key)
                .unwrap_or(usize::MAX)
        });
    }

    /// Puts a host back without counting an attempt. Used when the link is
    /// down, so a cut does not spend the slab's retries.
    pub(crate) fn release(&mut self, host: PublicKey) {
        self.claimed.remove(&host);
        self.cooldown.retain(|(key, _)| *key != host);
        if !self.available.contains(&host) {
            self.available.push(host);
        }
    }

    /// 8123612's fallback: any slow host, with no pace and no budget.
    /// The tail-rank comparison uses this as the before column.
    #[cfg(test)]
    pub(crate) fn choose_binary_slow(
        &mut self,
        skip: &[PublicKey],
    ) -> Option<(PublicKey, InflightGuard)> {
        self.wake();
        let aside = self.set_aside();
        if let Some(picked) = self.pick_scored(|host| !skip.contains(host) && !aside.contains(host))
        {
            return Some(picked);
        }
        let slow_keys: HashSet<PublicKey> = self.slow.lock().unwrap().keys().copied().collect();
        let failed = self.failed.lock().unwrap().clone();
        let host_info = self.hosts.hosts.read().unwrap();
        if let Some(index) = self.available.iter().position(|host| {
            !skip.contains(host)
                && slow_keys.contains(host)
                && !failed.contains(host)
                && host_info.get(host).is_some()
        }) {
            let counter = host_info
                .get(&self.available[index])?
                .inflight_uploads
                .clone();
            drop(host_info);
            let host = self.available.swap_remove(index);
            self.claimed.insert(host);
            return Some((host, InflightGuard::new(counter)));
        }
        drop(host_info);
        self.take_oldest_failure(&|host| !skip.contains(host), &failed)
    }
}

fn prices_expired(err: &impl std::fmt::Display) -> bool {
    err.to_string()
        .to_ascii_lowercase()
        .contains("prices expired")
}

#[cfg(test)]
mod test {
    use crate::rhp4::Client;
    use sia_core::signing::PrivateKey;

    use super::*;

    fn random_pubkey() -> sia_core::signing::PublicKey {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).unwrap();
        PrivateKey::from_seed(&seed).public_key()
    }

    #[sia_core_derive::cross_target_test]
    fn test_host_queue_pick() {
        let hosts_manager = Hosts::new(Client::mock());
        let hk1 = random_pubkey();
        let hk2 = random_pubkey();
        let hk3 = random_pubkey();
        hosts_manager.update(
            vec![
                Host {
                    public_key: hk1,
                    addresses: vec![],
                    country_code: String::new(),
                    latitude: 0.0,
                    longitude: 0.0,
                    good_for_upload: true,
                    rank: None,
                },
                Host {
                    public_key: hk2,
                    addresses: vec![],
                    country_code: String::new(),
                    latitude: 0.0,
                    longitude: 0.0,
                    good_for_upload: false, // not upload-eligible
                    rank: None,
                },
                Host {
                    public_key: hk3,
                    addresses: vec![],
                    country_code: String::new(),
                    latitude: 0.0,
                    longitude: 0.0,
                    good_for_upload: true,
                    rank: None,
                },
            ],
            true,
        );

        // With no samples and no inflight, both hk1 and hk3 are eligible
        // and have equal score; result is deterministic-enough — we just
        // assert it returns one of them, and that hk2 (not good_for_upload)
        // is never in the pool.
        let mut queue = hosts_manager.upload_queue();
        let (first, first_guard) = queue.pick().unwrap();
        assert!(first == hk1 || first == hk3);
        assert_ne!(first, hk2);

        // Second pick consumes the other eligible host.
        let (second, second_guard) = queue.pick().unwrap();
        assert!(second == hk1 || second == hk3);
        assert_ne!(second, first);
        assert_ne!(second, hk2);

        // Pool empty — no more picks available.
        assert!(queue.pick().is_none());

        // Drop the guards explicitly so the counters balance.
        drop(first_guard);
        drop(second_guard);
    }

    #[sia_core_derive::cross_target_test]
    fn test_a_failed_host_is_not_reused_for_the_slab() {
        let hosts_manager = Hosts::new(Client::mock());
        let slow = random_pubkey();
        let fast = random_pubkey();
        hosts_manager.update(
            vec![
                Host {
                    public_key: slow,
                    addresses: vec![],
                    country_code: String::new(),
                    latitude: 0.0,
                    longitude: 0.0,
                    good_for_upload: true,
                    rank: None,
                },
                Host {
                    public_key: fast,
                    addresses: vec![],
                    country_code: String::new(),
                    latitude: 0.0,
                    longitude: 0.0,
                    good_for_upload: true,
                    rank: None,
                },
            ],
            true,
        );
        let mut queue = hosts_manager.upload_queue();
        let (first, guard) = queue.pick().unwrap();
        drop(guard);
        queue.exclude(first);
        let (second, guard) = queue.pick().unwrap();
        drop(guard);
        assert_ne!(second, first, "a failed host must not take the retry");
        queue.exclude(second);
        assert!(queue.pick().is_none());
    }

    #[sia_core_derive::cross_target_test]
    fn a_failed_host_is_skipped_by_the_primary_and_the_extra_copy() {
        let hosts_manager = Hosts::new(Client::mock());
        let bad = random_pubkey();
        let good_a = random_pubkey();
        let good_b = random_pubkey();
        let host = |public_key| Host {
            public_key,
            addresses: vec![],
            country_code: String::new(),
            latitude: 0.0,
            longitude: 0.0,
            good_for_upload: true,
            rank: None,
        };
        hosts_manager.update(vec![host(bad), host(good_a), host(good_b)], true);
        // Sampled hosts lose to an unsampled one. The failure set has to
        // win anyway, or the extra copy takes the host that already failed.
        hosts_manager.record_write_sample(good_a, 4 * 1024 * 1024, Duration::from_millis(10));
        hosts_manager.record_write_sample(good_b, 4 * 1024 * 1024, Duration::from_millis(10));
        hosts_manager.mark_failed(bad);
        let mut queue = hosts_manager.upload_queue();
        let (primary, primary_guard) = queue.pick().expect("healthy host");
        assert_ne!(primary, bad);
        let (extra, extra_guard) = queue
            .pick_other(&[primary], Duration::from_secs(30), 1)
            .expect("second healthy host");
        assert_ne!(extra, bad);
        assert_ne!(extra, primary);
        drop(primary_guard);
        drop(extra_guard);
    }

    #[sia_core_derive::cross_target_test]
    fn a_slow_host_is_skipped_while_a_faster_one_is_free() {
        let hosts_manager = Hosts::new(Client::mock());
        let slow = random_pubkey();
        let fast = random_pubkey();
        let host = |public_key| Host {
            public_key,
            addresses: vec![],
            country_code: String::new(),
            latitude: 0.0,
            longitude: 0.0,
            good_for_upload: true,
            rank: None,
        };
        hosts_manager.update(vec![host(slow), host(fast)], true);
        hosts_manager.record_write_sample(fast, 4 * 1024 * 1024, Duration::from_millis(10));
        hosts_manager.mark_slow(slow);
        let mut queue = hosts_manager.upload_queue();
        let (picked, guard) = queue.pick().expect("faster host");
        assert_eq!(picked, fast);
        drop(guard);
        // With the faster host taken, the slow one is the last resort.
        let (fallback, fallback_guard) = queue.pick().expect("last resort");
        assert_eq!(fallback, slow);
        drop(fallback_guard);
    }

    #[sia_core_derive::cross_target_test]
    async fn a_small_pool_uses_a_slow_host_before_the_oldest_failure() {
        let hosts_manager = Hosts::new(Client::mock());
        let healthy = random_pubkey();
        let slow = random_pubkey();
        let older = random_pubkey();
        let newer = random_pubkey();
        let host = |public_key| Host {
            public_key,
            addresses: vec![],
            country_code: String::new(),
            latitude: 0.0,
            longitude: 0.0,
            good_for_upload: true,
            rank: None,
        };
        hosts_manager.update(
            vec![host(healthy), host(slow), host(older), host(newer)],
            true,
        );
        hosts_manager.mark_slow(slow);
        hosts_manager.mark_failed(older);
        crate::time::sleep(Duration::from_millis(30)).await;
        hosts_manager.mark_failed(newer);
        let mut queue = hosts_manager.upload_queue();
        let (first, first_guard) = queue.pick().expect("healthy");
        assert_eq!(first, healthy);
        drop(first_guard);
        let (second, second_guard) = queue.pick().expect("slow before failed");
        assert_eq!(second, slow);
        drop(second_guard);
        let (third, third_guard) = queue.pick().expect("oldest failure");
        assert_eq!(third, older);
        drop(third_guard);
        let (fourth, fourth_guard) = queue.pick().expect("newer failure");
        assert_eq!(fourth, newer);
        drop(fourth_guard);
    }

    #[sia_core_derive::cross_target_test]
    async fn a_racer_skips_a_host_marked_slow_a_second_earlier() {
        let hosts_manager = Hosts::new(Client::mock());
        let slow = random_pubkey();
        let healthy = random_pubkey();
        hosts_manager.update(vec![host(slow), host(healthy)], true);
        hosts_manager.record_write_sample(healthy, 4 * 1024 * 1024, Duration::from_millis(10));
        // The extra copy won, and this host was penalized. A second later
        // another piece's racer must not take it while a healthy host is free.
        hosts_manager.mark_slow(slow);
        crate::time::sleep(Duration::from_secs(1)).await;
        let mut queue = hosts_manager.upload_queue();
        let (picked, guard) = queue
            .choose(
                &[],
                ChooseRole::Racer {
                    budget: Duration::from_secs(30),
                    peers: 1,
                },
            )
            .expect("healthy host");
        assert_eq!(picked, healthy);
        drop(guard);
    }

    #[sia_core_derive::cross_target_test]
    fn a_slow_fallback_picks_the_faster_measured_host() {
        let hosts_manager = Hosts::new(Client::mock());
        let crawl = random_pubkey();
        let quicker = random_pubkey();
        // The slower host is first, which is what a binary slow flag would take.
        hosts_manager.update(vec![host(crawl), host(quicker)], true);
        hosts_manager.mark_slow_observed(crawl, SECTOR_SIZE as u64, Duration::from_secs(100), 2);
        hosts_manager.mark_slow_observed(quicker, SECTOR_SIZE as u64, Duration::from_secs(10), 2);
        let mut queue = hosts_manager.upload_queue();
        let (picked, guard) = queue
            .choose(&[], ChooseRole::Primary { peers: 2 })
            .expect("slow host");
        assert_eq!(picked, quicker, "the faster measurement has to win");
        drop(guard);
    }

    #[sia_core_derive::cross_target_test]
    async fn a_slow_tie_prefers_the_earlier_measurement() {
        let hosts_manager = Hosts::new(Client::mock());
        let earlier = random_pubkey();
        let recent = random_pubkey();
        // The recent host is first, which is what a binary flag would take.
        hosts_manager.update(vec![host(recent), host(earlier)], true);
        hosts_manager.mark_slow_observed(earlier, SECTOR_SIZE as u64, Duration::from_secs(40), 2);
        crate::time::sleep(Duration::from_millis(80)).await;
        hosts_manager.mark_slow_observed(recent, SECTOR_SIZE as u64, Duration::from_secs(40), 2);
        let mut queue = hosts_manager.upload_queue();
        let (picked, guard) = queue
            .choose(&[], ChooseRole::Primary { peers: 2 })
            .expect("slow host");
        assert_eq!(
            picked, earlier,
            "the same rate keeps the earlier measurement"
        );
        drop(guard);
    }

    #[sia_core_derive::cross_target_test]
    fn a_backup_never_uses_a_host_that_failed() {
        let hosts_manager = Hosts::new(Client::mock());
        let failed_early = random_pubkey();
        let failed_late = random_pubkey();
        let slow = random_pubkey();
        let healthy = random_pubkey();
        hosts_manager.update(
            vec![
                host(failed_early),
                host(failed_late),
                host(slow),
                host(healthy),
            ],
            true,
        );
        hosts_manager.mark_failed(failed_early);
        hosts_manager.mark_failed(failed_late);
        // Slower than the original has left, so it cannot be the backup either.
        hosts_manager.mark_slow_observed(slow, SECTOR_SIZE as u64, Duration::from_secs(200), 2);
        let mut queue = hosts_manager.upload_queue();
        let (picked, guard) = queue
            .choose(
                &[],
                ChooseRole::Racer {
                    budget: Duration::from_secs(40),
                    peers: 2,
                },
            )
            .expect("healthy host");
        assert_eq!(picked, healthy);
        drop(guard);
        assert!(
            queue
                .choose(
                    &[],
                    ChooseRole::Racer {
                        budget: Duration::from_secs(40),
                        peers: 2,
                    },
                )
                .is_none(),
            "a failed host must not be a backup, and a slow host that cannot win must not either"
        );
        let (picked, guard) = queue
            .choose(&[], ChooseRole::Primary { peers: 2 })
            .expect("slow host before a failed one");
        assert_eq!(picked, slow);
        drop(guard);
        let (picked, guard) = queue
            .choose(&[], ChooseRole::Primary { peers: 2 })
            .expect("oldest failure");
        assert_eq!(picked, failed_early);
        drop(guard);
    }

    #[sia_core_derive::cross_target_test]
    fn a_backup_is_not_started_when_it_cannot_beat_the_original() {
        let hosts_manager = Hosts::new(Client::mock());
        let crawl = random_pubkey();
        let quicker = random_pubkey();
        hosts_manager.update(vec![host(crawl)], true);
        // Marked a moment ago, and far slower than the original still has left.
        hosts_manager.mark_slow_observed(crawl, SECTOR_SIZE as u64, Duration::from_secs(200), 2);
        let mut queue = hosts_manager.upload_queue();
        let budget = Duration::from_secs(40);
        assert!(
            queue
                .choose(&[], ChooseRole::Racer { budget, peers: 2 })
                .is_none(),
            "a backup slower than the original's remaining time must not start"
        );
        hosts_manager.update(vec![host(quicker)], false);
        queue.extend([quicker]);
        hosts_manager.mark_slow_observed(quicker, SECTOR_SIZE as u64, Duration::from_secs(10), 2);
        let (picked, guard) = queue
            .choose(&[], ChooseRole::Racer { budget, peers: 2 })
            .expect("a backup that can finish first");
        assert_eq!(picked, quicker);
        drop(guard);
    }

    #[sia_core_derive::cross_target_test]
    fn a_saturated_sample_is_judged_by_its_share() {
        let hosts_manager = Hosts::new(Client::mock());
        let busy = random_pubkey();
        let crawl = random_pubkey();
        let fair = random_pubkey();
        hosts_manager.update(vec![host(crawl), host(busy)], true);
        // A finished piece at full concurrency. That is the fair share.
        hosts_manager.note_pace(fair, SECTOR_SIZE as u64, Duration::from_secs(40), 16, true);
        // Same wall time, but this host only had two pieces on the link.
        hosts_manager.mark_slow_observed(crawl, SECTOR_SIZE as u64, Duration::from_secs(40), 2);
        // This one was slow only because sixteen pieces shared the link.
        hosts_manager.mark_slow_observed(busy, SECTOR_SIZE as u64, Duration::from_secs(40), 16);
        let mut queue = hosts_manager.upload_queue();
        let (picked, guard) = queue
            .choose(
                &[],
                ChooseRole::Racer {
                    budget: Duration::from_secs(30),
                    peers: 2,
                },
            )
            .expect("the busy host's share fits");
        assert_eq!(picked, busy);
        drop(guard);
        // The leftover is the host that was slow on a quiet link. Its raw
        // time does not fit in the original's remaining budget.
        assert!(
            queue
                .choose(
                    &[],
                    ChooseRole::Racer {
                        budget: Duration::from_secs(30),
                        peers: 2,
                    },
                )
                .is_none()
        );
    }

    #[sia_core_derive::cross_target_test]
    fn a_refill_does_not_bring_back_slow_or_failed_hosts() {
        let hosts_manager = Hosts::new(Client::mock());
        let slow = random_pubkey();
        let failed = random_pubkey();
        let healthy = random_pubkey();
        let already = random_pubkey();
        hosts_manager.update(vec![host(already)], true);
        hosts_manager.mark_slow(slow);
        hosts_manager.mark_failed(failed);
        let mut queue = hosts_manager.upload_queue();
        // The refreshed list is known to the directory, then merged. The
        // slow and failed hosts are in that list and must not come back.
        hosts_manager.update(vec![host(slow), host(failed), host(healthy)], false);
        assert_eq!(
            queue.extend([slow, failed, healthy]),
            1,
            "a refresh must not put a slow or failed host back"
        );
        let (picked, guard) = queue
            .choose(
                &[],
                ChooseRole::Racer {
                    budget: Duration::from_secs(30),
                    peers: 1,
                },
            )
            .unwrap();
        assert_ne!(picked, slow);
        assert_ne!(picked, failed);
        drop(guard);
        let (next, guard) = queue.choose(&[], ChooseRole::Primary { peers: 1 }).unwrap();
        assert_ne!(next, slow);
        assert_ne!(next, failed);
        drop(guard);
    }

    #[sia_core_derive::cross_target_test]
    fn test_upload_score_orders_by_weighted_throughput() {
        // Same metric but different inflight: the less-loaded host wins.
        // This is UploadScore, unaffected by the download-side rank rework.
        let metric = {
            let mut m = HostMetric::default();
            m.add_write_sample(Transfer::new(1_000_000, Duration::from_secs(1)));
            m
        };
        let busy = UploadScore::new(&metric, 4);
        let idle = UploadScore::new(&metric, 0);
        assert!(idle > busy, "less-loaded host should outrank busy host");

        // A 10x faster host beats an idle slow host even when it has some load.
        let fast_metric = {
            let mut m = HostMetric::default();
            m.add_write_sample(Transfer::new(10_000_000, Duration::from_secs(1)));
            m
        };
        let fast_busy = UploadScore::new(&fast_metric, 4);
        let slow_idle = UploadScore::new(&metric, 0);
        assert!(
            fast_busy > slow_idle,
            "fast-but-busy should beat slow-and-idle when fast is >Nx faster",
        );

        // Failure rate trumps throughput.
        let failing = {
            let mut m = fast_metric.clone();
            for _ in 0..5 {
                m.add_failure();
            }
            m
        };
        let failing_score = UploadScore::new(&failing, 0);
        let healthy_score = UploadScore::new(&metric, 0);
        assert!(
            healthy_score > failing_score,
            "healthy host should outrank a failing fast host",
        );
    }

    #[sia_core_derive::cross_target_test]
    fn test_prioritize_orders_by_rank() {
        // Two hosts with identical failure rates but different rank
        // (egress price): prioritize() should put the cheaper one first,
        // with no throughput/inflight term involved at all.
        let hosts_manager = Hosts::new(Client::mock());
        let hk_cheap = random_pubkey();
        let hk_expensive = random_pubkey();
        hosts_manager.update(
            vec![
                Host {
                    public_key: hk_cheap,
                    addresses: vec![],
                    country_code: String::new(),
                    latitude: 0.0,
                    longitude: 0.0,
                    good_for_upload: true,
                    rank: Some(10),
                },
                Host {
                    public_key: hk_expensive,
                    addresses: vec![],
                    country_code: String::new(),
                    latitude: 0.0,
                    longitude: 0.0,
                    good_for_upload: true,
                    rank: Some(1000),
                },
            ],
            true,
        );
        hosts_manager
            .hosts
            .add_read_sample(hk_cheap, Transfer::new(1_000_000, Duration::from_secs(1)));
        hosts_manager.hosts.add_read_sample(
            hk_expensive,
            Transfer::new(1_000_000, Duration::from_secs(1)),
        );

        let mut items = vec![hk_expensive, hk_cheap];
        hosts_manager.hosts.prioritize(&mut items, |k| k);
        assert_eq!(items[0], hk_cheap, "cheaper host should sort first");
        assert_eq!(items[1], hk_expensive);
    }

    #[sia_core_derive::cross_target_test]
    fn test_prioritize_sorts_missing_rank_last() {
        // A host with no rank data (never scanned) sorts after a host
        // with any rank at all, all else equal.
        let hosts_manager = Hosts::new(Client::mock());
        let hk_ranked = random_pubkey();
        let hk_unranked = random_pubkey();
        hosts_manager.update(
            vec![
                Host {
                    public_key: hk_ranked,
                    addresses: vec![],
                    country_code: String::new(),
                    latitude: 0.0,
                    longitude: 0.0,
                    good_for_upload: true,
                    rank: Some(1_000_000),
                },
                Host {
                    public_key: hk_unranked,
                    addresses: vec![],
                    country_code: String::new(),
                    latitude: 0.0,
                    longitude: 0.0,
                    good_for_upload: true,
                    rank: None,
                },
            ],
            true,
        );
        hosts_manager
            .hosts
            .add_read_sample(hk_ranked, Transfer::new(1_000_000, Duration::from_secs(1)));
        hosts_manager.hosts.add_read_sample(
            hk_unranked,
            Transfer::new(1_000_000, Duration::from_secs(1)),
        );

        let mut items = vec![hk_unranked, hk_ranked];
        hosts_manager.hosts.prioritize(&mut items, |k| k);
        assert_eq!(items[0], hk_ranked, "ranked host should sort first");
        assert_eq!(items[1], hk_unranked);
    }

    #[sia_core_derive::cross_target_test]
    fn test_prioritize_drops_unknown_hosts() {
        let hosts_manager = Hosts::new(Client::mock());
        let known = random_pubkey();
        let unknown = random_pubkey();
        hosts_manager.update(
            vec![Host {
                public_key: known,
                addresses: vec![],
                country_code: String::new(),
                latitude: 0.0,
                longitude: 0.0,
                good_for_upload: true,
                rank: None,
            }],
            true,
        );
        let mut items = vec![unknown, known];
        hosts_manager.hosts.prioritize(&mut items, |k| k);
        assert_eq!(items, vec![known]);
    }

    fn host(key: sia_core::signing::PublicKey) -> Host {
        Host {
            public_key: key,
            addresses: vec![],
            country_code: String::new(),
            latitude: 0.0,
            longitude: 0.0,
            good_for_upload: true,
            rank: None,
        }
    }

    #[sia_core_derive::cross_target_test]
    fn backoff_doubles_from_two_seconds_up_to_two_minutes() {
        assert_eq!(backoff_delay(1), Duration::from_secs(2));
        assert_eq!(backoff_delay(2), Duration::from_secs(4));
        assert_eq!(backoff_delay(3), Duration::from_secs(8));
        assert_eq!(backoff_delay(20), Duration::from_secs(120));
    }

    #[sia_core_derive::cross_target_test]
    fn a_dropped_host_returns_after_backoff_and_a_new_host_can_join() {
        let hosts_manager = Hosts::new(Client::mock());
        let first = random_pubkey();
        hosts_manager.update(vec![host(first)], true);
        let mut queue = hosts_manager.upload_queue();
        let (picked, _guard) = queue.pick().unwrap();
        assert_eq!(picked, first);
        queue.park(picked, Duration::from_secs(60));
        assert_eq!(queue.usable(), 0);
        assert!(queue.pick().is_none(), "a host on backoff stays out");

        let extra = random_pubkey();
        hosts_manager.update(vec![host(extra)], false);
        assert_eq!(queue.extend([extra]), 1);
        assert_eq!(
            queue.extend([extra, first]),
            0,
            "claimed and cooling hosts stay out"
        );
        let (joined, _) = queue.pick().unwrap();
        assert_eq!(joined, extra);

        queue.park(picked, Duration::ZERO);
        let (returned, _) = queue.pick().unwrap();
        assert_eq!(returned, first);
    }

    #[test]
    fn test_host_deserializes_egress_rank() {
        let pk = "ed25519:0000000000000000000000000000000000000000000000000000000000000001";
        let base = |extra: &str| {
            format!(
                r#"{{"publicKey":"{pk}","addresses":[],"countryCode":"US","latitude":0.0,"longitude":0.0,"goodForUpload":true{extra}}}"#
            )
        };
        // The live wire name: indexd's object-host map publishes the egress
        // rank as `r1` (hosts.HostInfo.R1, `json:"r1,omitempty"`).
        let live: Host = serde_json::from_str(&base(r#","r1":7"#)).unwrap();
        assert_eq!(live.rank, Some(7));
        // The earlier `rank` spelling is still accepted.
        let legacy: Host = serde_json::from_str(&base(r#","rank":9"#)).unwrap();
        assert_eq!(legacy.rank, Some(9));
        // The live object-host map sends r1 beside the other rank fields.
        // The download rank is r1. The rest must not make decoding fail.
        let both: Host =
            serde_json::from_str(&base(r#","r1":3,"r2":11,"egressRank":3,"ingressRank":4"#))
                .unwrap();
        assert_eq!(both.rank, Some(3));
        let none: Host = serde_json::from_str(&base("")).unwrap();
        assert_eq!(none.rank, None, "an older indexd sends no rank at all");
        // Round-trip: what this crate hands back (mocks, cached maps) uses the
        // same wire name indexd uses.
        let json = serde_json::to_string(&live).unwrap();
        assert!(json.contains(r#""r1":7"#), "serialized as {json}");
    }

    #[sia_core_derive::cross_target_test]
    async fn a_slab_with_no_eligible_host_waits_and_recovers() {
        let hosts_manager = Hosts::new(Client::mock());
        let key = random_pubkey();
        hosts_manager.update(vec![host(key)], true);
        let mut queue = hosts_manager.upload_queue();
        let (picked, guard) = queue.pick().unwrap();
        drop(guard);
        queue.park(picked, Duration::from_millis(80));
        assert!(queue.pick().is_none(), "a cooled host is not eligible yet");
        let started = Instant::now();
        let mut recovered = None;
        while started.elapsed() < Duration::from_secs(2) {
            if let Some(pair) = queue.pick() {
                recovered = Some(pair);
                break;
            }
            let wait = queue
                .next_wake()
                .unwrap_or(Duration::from_millis(20))
                .max(Duration::from_millis(10));
            crate::time::sleep(wait).await;
        }
        let (again, _) = recovered.expect("the slab waits for the host instead of failing");
        assert_eq!(again, key);
    }

    #[sia_core_derive::cross_target_test]
    fn a_retry_uses_a_different_host_when_one_is_free() {
        let hosts_manager = Hosts::new(Client::mock());
        let slow = random_pubkey();
        let other = random_pubkey();
        hosts_manager.update(vec![host(slow), host(other)], true);
        let mut queue = hosts_manager.upload_queue();
        let (first, guard) = queue.pick().unwrap();
        drop(guard);
        assert!(queue.retry(first));
        let (next, _) = queue
            .pick_except(&[first])
            .expect("another host is eligible");
        assert_ne!(next, first);
        let mut alone = hosts_manager.upload_queue();
        alone.exclude(if next == slow { other } else { slow });
        let (only, guard) = alone.pick().unwrap();
        drop(guard);
        assert!(alone.retry(only));
        let (again, _) = alone
            .pick_except(&[only])
            .expect("the same host is used when it is the only one");
        assert_eq!(again, only);
    }

    #[sia_core_derive::cross_target_test]
    fn a_timeout_is_retried_then_cooled_and_comes_back() {
        let hosts_manager = Hosts::new(Client::mock());
        let key = random_pubkey();
        hosts_manager.update(vec![host(key)], true);
        let mut queue = hosts_manager.upload_queue();
        let (picked, guard) = queue.pick().unwrap();
        drop(guard);
        assert!(queue.retry(picked));
        let (again, guard) = queue.pick().unwrap();
        drop(guard);
        assert_eq!(again, key);
        assert!(queue.retry(again));
        let (third, guard) = queue.pick().unwrap();
        drop(guard);
        assert!(
            !queue.retry(third),
            "the third failure starts a cooldown instead of a ban"
        );
        queue.park(third, Duration::from_millis(40));
        assert!(queue.pick().is_none());
        std::thread::sleep(Duration::from_millis(50));
        let (back, _) = queue.pick().expect("the host rejoins after the cooldown");
        assert_eq!(back, key);
    }

    #[sia_core_derive::cross_target_test]
    fn a_refusal_stays_out_of_the_slab() {
        let hosts_manager = Hosts::new(Client::mock());
        let key = random_pubkey();
        hosts_manager.update(vec![host(key)], true);
        let mut queue = hosts_manager.upload_queue();
        let (picked, guard) = queue.pick().unwrap();
        drop(guard);
        queue.exclude(picked);
        std::thread::sleep(Duration::from_millis(40));
        assert!(
            queue.pick().is_none(),
            "a host that refused the write does not rejoin this slab"
        );
    }

    #[sia_core_derive::cross_target_test]
    fn a_total_outage_keeps_the_host_in_the_slab() {
        let hosts_manager = Hosts::new(Client::mock());
        let key = random_pubkey();
        hosts_manager.update(vec![host(key)], true);
        for _ in 0..7 {
            hosts_manager.note_transport_failure();
        }
        assert!(!hosts_manager.in_outage());
        hosts_manager.note_transport_failure();
        assert!(hosts_manager.in_outage());
        assert!(hosts_manager.try_begin_probe());
        assert!(!hosts_manager.try_begin_probe(), "one probe at a time");
        let mut queue = hosts_manager.upload_queue();
        let (picked, guard) = queue.pick().unwrap();
        drop(guard);
        queue.release(picked);
        hosts_manager.end_probe();
        let (again, _) = queue.pick().expect("an outage puts the host back");
        assert_eq!(again, key);
        hosts_manager.note_write_success();
        assert!(!hosts_manager.in_outage());
    }

    #[sia_core_derive::cross_target_test]
    async fn a_prices_expired_write_is_fetched_again() {
        use sia_core::types::v2::{NetAddress, Protocol};

        let transport = crate::rhp4::mock::Client::new();
        let key = random_pubkey();
        transport.expire_next_prices([key], 1);
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        hosts.update(
            vec![Host {
                public_key: key,
                addresses: vec![NetAddress {
                    protocol: Protocol::QUIC,
                    address: "127.0.0.1:9".to_string(),
                }],
                country_code: String::new(),
                latitude: 0.0,
                longitude: 0.0,
                good_for_upload: true,
                rank: None,
            }],
            true,
        );
        let account = PrivateKey::from_seed(&[7u8; 32]);
        let sector = bytes::Bytes::from(vec![0u8; SECTOR_SIZE]);
        hosts
            .write_sector(
                key,
                &account,
                sector,
                Duration::from_secs(5),
                Duration::from_secs(5),
                None,
            )
            .await
            .expect("an expired price is refreshed and the write is tried again");
        assert_eq!(transport.write_starts(), 2);
    }
}
