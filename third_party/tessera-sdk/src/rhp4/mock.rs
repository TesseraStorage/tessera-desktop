use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use bytes::Bytes;
use chrono::Utc;
use sia_core::rhp4::HostPrices;
use sia_core::signing::{PrivateKey, PublicKey, Signature};
use sia_core::types::{Currency, Hash256};

use super::{Error as RHP4Error, HostEndpoint, Transport};
use crate::time::{Duration, Instant, sleep};

#[derive(Clone)]
pub struct Client {
    sectors: Arc<RwLock<HashMap<PublicKey, HashMap<Hash256, Bytes>>>>,
    slow_hosts: Arc<RwLock<HashSet<PublicKey>>>,
    slow_delay: Arc<RwLock<Duration>>,
    /// Per-sector read delay. After each read, the delay is halved. Used to
    /// simulate out-of-order chunk completion.
    read_delays: Arc<RwLock<HashMap<Hash256, Duration>>>,
    initial_read_delay: Arc<RwLock<Option<Duration>>>,
    /// Hosts that fail every `read_sector` call with a fixed error, used to
    /// test the `ShardFailure` callback / substitution path end-to-end
    /// (added 2026-11-28 for the funding-floor refusal-telemetry work).
    failing_read_hosts: Arc<RwLock<HashSet<PublicKey>>>,
    /// Hosts whose `write_sector` fails immediately with a renter-account
    /// payment error. Used to prove an upload stops instead of retrying
    /// those hosts until the pool looks empty.
    failing_write_hosts: Arc<RwLock<HashSet<PublicKey>>>,
    /// Hosts whose writes fail immediately with a connection error, the
    /// usual way a host leaves an upload's pool.
    error_write_hosts: Arc<RwLock<HashSet<PublicKey>>>,
    /// Remaining immediate write failures per host. At zero the write succeeds.
    write_fail_budget: Arc<RwLock<HashMap<PublicKey, u32>>>,
    /// Remaining writes that fail once with an expired price, then succeed.
    price_expiry_budget: Arc<RwLock<HashMap<PublicKey, u32>>>,
    write_starts: Arc<AtomicUsize>,
    /// How many writes each host has been offered.
    writes_for: Arc<RwLock<HashMap<PublicKey, u32>>>,
    /// Hosts that wait, then fail. A connect timeout, not an immediate close.
    timeout_hosts: Arc<RwLock<HashSet<PublicKey>>>,
    timeout_delay: Arc<RwLock<Duration>>,
    /// When set, reads share one link instead of each sleeping on their own.
    link: Arc<RwLock<Option<Arc<SharedLink>>>>,
}

/// One pipe for every read. Hosts take a fair share of `mbps`, wait out a
/// round trip, and a fraction of them fail once so a retry has something to do.
pub struct SharedLink {
    mbps: f64,
    /// Each host's own TCP cap. Zero means a read's share is the whole
    /// link divided by every in-flight read.
    host_mbps: f64,
    rtt: Duration,
    jitter: Duration,
    /// Fail the first read when `mix % loss_denom == 0`. 50 is about 2%.
    loss_denom: u64,
    slow: HashSet<PublicKey>,
    slow_mult: f64,
    inflight: AtomicUsize,
    on_host: Mutex<HashMap<PublicKey, usize>>,
    failed_once: Mutex<HashSet<(PublicKey, Hash256)>>,
}

impl SharedLink {
    pub fn new(mbps: f64, rtt: Duration, jitter: Duration, loss_denom: u64) -> Self {
        Self {
            mbps,
            host_mbps: 0.0,
            rtt,
            jitter,
            loss_denom: loss_denom.max(1),
            slow: HashSet::new(),
            slow_mult: 1.0,
            inflight: AtomicUsize::new(0),
            on_host: Mutex::new(HashMap::new()),
            failed_once: Mutex::new(HashSet::new()),
        }
    }

    /// Cap each host the way one TCP connection is capped on a long, lossy
    /// round trip. Extra reads to the same host share that cap. Reads to
    /// other hosts add throughput until `mbps`.
    pub fn per_host(mut self, host_mbps: f64) -> Self {
        self.host_mbps = host_mbps.max(0.0);
        self
    }

    pub fn slow(mut self, hosts: impl IntoIterator<Item = PublicKey>, mult: f64) -> Self {
        self.slow.extend(hosts);
        self.slow_mult = mult.max(1.0);
        self
    }

    async fn transfer(
        &self,
        host: &PublicKey,
        root: Hash256,
        nbytes: usize,
    ) -> Result<(), RHP4Error> {
        let host_b = host.as_ref().first().copied().unwrap_or(0) as u64;
        let root_b = <Hash256 as AsRef<[u8]>>::as_ref(&root)
            .first()
            .copied()
            .unwrap_or(0) as u64;
        let mix = host_b ^ root_b;
        if mix.is_multiple_of(self.loss_denom) {
            let mut seen = self.failed_once.lock().unwrap();
            if seen.insert((*host, root)) {
                return Err(RHP4Error::Transport("timed out".to_string()));
            }
        }
        self.inflight.fetch_add(1, Ordering::SeqCst);
        let on_this_host = {
            let mut hosts = self.on_host.lock().unwrap();
            let n = hosts.entry(*host).or_insert(0);
            *n += 1;
            *n
        };
        struct Leave<'a> {
            link: &'a SharedLink,
            host: PublicKey,
        }
        impl Drop for Leave<'_> {
            fn drop(&mut self) {
                self.link.inflight.fetch_sub(1, Ordering::SeqCst);
                let mut hosts = self.link.on_host.lock().unwrap();
                if let Some(n) = hosts.get_mut(&self.host) {
                    *n = n.saturating_sub(1);
                    if *n == 0 {
                        hosts.remove(&self.host);
                    }
                }
            }
        }
        let _leave = Leave {
            link: self,
            host: *host,
        };
        let swing = host.as_ref().get(1).copied().unwrap_or(0) as i64;
        let span = self.jitter.as_millis() as i64;
        let jitter_ms = if span == 0 {
            0
        } else {
            (swing % (span * 2 + 1)) - span
        };
        let rtt_ms = self.rtt.as_millis() as i64 + jitter_ms;
        if rtt_ms > 0 {
            sleep(Duration::from_millis(rtt_ms as u64)).await;
        }
        let busy = self.on_host.lock().unwrap().len().max(1) as f64;
        let link_share = self.mbps.max(0.001) / busy;
        let rate = if self.host_mbps > 0.0 {
            (self.host_mbps / on_this_host as f64).min(link_share)
        } else {
            self.mbps.max(0.001) / self.inflight.load(Ordering::SeqCst).max(1) as f64
        };
        let mut seconds = (nbytes.max(1) as f64) * 8.0 / (rate * 1_000_000.0);
        if self.slow.contains(host) {
            seconds *= self.slow_mult;
        }
        sleep(Duration::from_secs_f64(seconds)).await;
        Ok(())
    }
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    pub fn new() -> Self {
        Self {
            sectors: Arc::new(RwLock::new(HashMap::new())),
            slow_hosts: Arc::new(RwLock::new(HashSet::new())),
            slow_delay: Arc::new(RwLock::new(Duration::ZERO)),
            read_delays: Arc::new(RwLock::new(HashMap::new())),
            initial_read_delay: Arc::new(RwLock::new(None)),
            failing_read_hosts: Arc::new(RwLock::new(HashSet::new())),
            failing_write_hosts: Arc::new(RwLock::new(HashSet::new())),
            error_write_hosts: Arc::new(RwLock::new(HashSet::new())),
            write_fail_budget: Arc::new(RwLock::new(HashMap::new())),
            price_expiry_budget: Arc::new(RwLock::new(HashMap::new())),
            write_starts: Arc::new(AtomicUsize::new(0)),
            writes_for: Arc::new(RwLock::new(HashMap::new())),
            timeout_hosts: Arc::new(RwLock::new(HashSet::new())),
            timeout_delay: Arc::new(RwLock::new(Duration::ZERO)),
            link: Arc::new(RwLock::new(None)),
        }
    }

    /// Later reads share `link` instead of the per-host delay.
    pub fn set_shared_link(&self, link: Option<Arc<SharedLink>>) {
        *self.link.write().unwrap() = link;
    }

    /// Writes offered to one host, including failures.
    pub fn writes_for(&self, host: &PublicKey) -> u32 {
        self.writes_for
            .read()
            .unwrap()
            .get(host)
            .copied()
            .unwrap_or(0)
    }

    /// These hosts wait `delay`, then fail. That is a connect timeout.
    pub fn set_timeout_hosts(&self, hosts: impl IntoIterator<Item = PublicKey>, delay: Duration) {
        let mut set = self.timeout_hosts.write().unwrap();
        set.clear();
        set.extend(hosts);
        *self.timeout_delay.write().unwrap() = delay;
    }

    /// How many `write_sector` calls have started, including ones still in
    /// their slow-host delay. Tests use this to overlap a second upload
    /// with the first.
    pub fn write_starts(&self) -> usize {
        self.write_starts.load(Ordering::SeqCst)
    }

    /// Sets an initial per-sector read delay. After each read, the per-sector
    /// delay is halved. Used to simulate out-of-order chunk completion.
    /// Sectors written after this is set will start with `delay`.
    #[allow(dead_code)] // used in tests
    pub fn set_initial_read_delay(&self, delay: Duration) {
        *self.initial_read_delay.write().unwrap() = Some(delay);
    }

    pub fn clear(&self) {
        self.sectors.write().unwrap().clear();
    }

    /// Sets the given hosts as "slow" - they will sleep for the specified duration
    /// before completing any write_sector or read_sector operation.
    pub fn set_slow_hosts(&self, hosts: impl IntoIterator<Item = PublicKey>, delay: Duration) {
        let mut slow = self.slow_hosts.write().unwrap();
        slow.clear();
        slow.extend(hosts);
        *self.slow_delay.write().unwrap() = delay;
    }

    /// Makes `read_sector` fail every call for the given hosts with a fixed
    /// "insufficient funds" error, simulating a host refusing a shard read
    /// because the account's balance on it is depleted. The text is carried
    /// on the transport variant; `classify_rpc_error` still treats that
    /// wording as account exhaustion. Used to test the `ShardFailure`
    /// callback path (substitution onto a different shard/host within the
    /// same slab) end-to-end.
    #[allow(dead_code)] // used in tests
    pub fn set_failing_read_hosts(&self, hosts: impl IntoIterator<Item = PublicKey>) {
        let mut failing = self.failing_read_hosts.write().unwrap();
        failing.clear();
        failing.extend(hosts);
    }

    /// Makes `write_sector` fail immediately for these hosts with the
    /// payment wording real hosts use (`not enough funds (5)`).
    pub fn set_failing_write_hosts(&self, hosts: impl IntoIterator<Item = PublicKey>) {
        let mut failing = self.failing_write_hosts.write().unwrap();
        failing.clear();
        failing.extend(hosts);
    }

    /// Makes `write_sector` fail immediately with a closed connection.
    pub fn set_error_write_hosts(&self, hosts: impl IntoIterator<Item = PublicKey>) {
        let mut failing = self.error_write_hosts.write().unwrap();
        failing.clear();
        failing.extend(hosts);
    }

    /// The next `times` writes to these hosts fail with an expired price.
    pub fn expire_next_prices(&self, hosts: impl IntoIterator<Item = PublicKey>, times: u32) {
        let mut budget = self.price_expiry_budget.write().unwrap();
        for host in hosts {
            budget.insert(host, times);
        }
    }

    /// Each of these hosts fails its next `times` sector writes, then accepts them.
    pub fn fail_first_writes(&self, hosts: impl IntoIterator<Item = PublicKey>, times: u32) {
        let mut budget = self.write_fail_budget.write().unwrap();
        for host in hosts {
            budget.insert(host, times);
        }
    }

    /// Clears all slow host settings.
    pub fn reset_slow_hosts(&self) {
        self.slow_hosts.write().unwrap().clear();
        *self.slow_delay.write().unwrap() = Duration::ZERO;
    }
}

impl Transport for Client {
    async fn host_prices(&self, _: &HostEndpoint) -> Result<(HostPrices, Duration), RHP4Error> {
        let start = Instant::now();
        let prices = HostPrices {
            contract_price: Currency::zero(),
            collateral: Currency::zero(),
            ingress_price: Currency::zero(),
            egress_price: Currency::zero(),
            storage_price: Currency::zero(),
            free_sector_price: Currency::zero(),
            tip_height: 1,
            signature: Signature::default(),
            valid_until: Utc::now() + chrono::Duration::days(1),
        };
        Ok((prices, start.elapsed()))
    }

    async fn write_sector(
        &self,
        host: &HostEndpoint,
        _: HostPrices,
        _: &PrivateKey,
        sector: Bytes,
    ) -> Result<(Hash256, Duration), RHP4Error> {
        if host.addresses.is_empty() {
            return Err(RHP4Error::Transport("host has no addresses".to_string()));
        }
        self.write_starts.fetch_add(1, Ordering::SeqCst);
        *self
            .writes_for
            .write()
            .unwrap()
            .entry(host.public_key)
            .or_default() += 1;
        if self
            .timeout_hosts
            .read()
            .unwrap()
            .contains(&host.public_key)
        {
            let delay = *self.timeout_delay.read().unwrap();
            if !delay.is_zero() {
                sleep(delay).await;
            }
            return Err(RHP4Error::Transport("timed out".to_string()));
        }
        {
            let mut budget = self.price_expiry_budget.write().unwrap();
            if let Some(left) = budget.get_mut(&host.public_key)
                && *left > 0
            {
                *left -= 1;
                return Err(RHP4Error::Transport("prices expired (3)".to_string()));
            }
        }
        {
            let mut budget = self.write_fail_budget.write().unwrap();
            if let Some(left) = budget.get_mut(&host.public_key)
                && *left > 0
            {
                *left -= 1;
                return Err(RHP4Error::Transport("timeout".to_string()));
            }
        }
        if self
            .error_write_hosts
            .read()
            .unwrap()
            .contains(&host.public_key)
        {
            return Err(RHP4Error::Transport(
                "peer closed underlying connection".to_string(),
            ));
        }
        if self
            .failing_write_hosts
            .read()
            .unwrap()
            .contains(&host.public_key)
        {
            return Err(RHP4Error::Transport("not enough funds (5)".to_string()));
        }
        let start = Instant::now();
        // Check if this host is configured as slow
        let slow_delay = {
            let slow_hosts = self.slow_hosts.read().unwrap();
            if slow_hosts.contains(&host.public_key) {
                Some(*self.slow_delay.read().unwrap())
            } else {
                None
            }
        };
        if let Some(delay) = slow_delay {
            sleep(delay).await;
        }

        sleep(Duration::from_millis(3)).await; // simulate network latency ~ 10Gbps
        let sector_root = sia_core::rhp4::sector_root(&sector);
        let mut sectors = self.sectors.write().unwrap();
        let host_sectors = sectors.entry(host.public_key).or_default();
        host_sectors.insert(sector_root, sector);
        if let Some(delay) = *self.initial_read_delay.read().unwrap() {
            self.read_delays.write().unwrap().insert(sector_root, delay);
        }
        Ok((sector_root, start.elapsed()))
    }

    async fn read_sector(
        &self,
        host: &HostEndpoint,
        _: HostPrices,
        _: &PrivateKey,
        root: Hash256,
        offset: usize,
        length: usize,
    ) -> Result<(Bytes, Duration), RHP4Error> {
        if host.addresses.is_empty() {
            return Err(RHP4Error::Transport("host has no addresses".to_string()));
        }
        if self
            .failing_read_hosts
            .read()
            .unwrap()
            .contains(&host.public_key)
        {
            return Err(RHP4Error::Transport(
                "insufficient funds: account balance below marginal read cost".to_string(),
            ));
        }
        let start = Instant::now();
        let link = self.link.read().unwrap().clone();
        if let Some(link) = link {
            link.transfer(&host.public_key, root, length).await?;
            let sector = {
                let sectors = self.sectors.read().unwrap();
                let host_sectors = sectors
                    .get(&host.public_key)
                    .ok_or_else(|| RHP4Error::Transport("host not found".to_string()))?;
                let sector = host_sectors
                    .get(&root)
                    .ok_or_else(|| RHP4Error::Transport("sector not found".to_string()))?;
                Bytes::copy_from_slice(&sector[offset..offset + length])
            };
            return Ok((sector, start.elapsed()));
        }
        // Check if this host is configured as slow
        let slow_delay = {
            let slow_hosts = self.slow_hosts.read().unwrap();
            if slow_hosts.contains(&host.public_key) {
                Some(*self.slow_delay.read().unwrap())
            } else {
                None
            }
        };
        if let Some(delay) = slow_delay {
            sleep(delay).await;
        }

        // per-sector decreasing delay (used to simulate out-of-order chunk completion)
        let read_delay = {
            let mut delays = self.read_delays.write().unwrap();
            delays.get(&root).copied().inspect(|&delay| {
                delays.insert(root, delay / 2);
            })
        };
        if let Some(delay) = read_delay {
            sleep(delay).await;
        }

        let sector = {
            let sectors = self.sectors.read().unwrap();
            let host_sectors = sectors
                .get(&host.public_key)
                .ok_or_else(|| RHP4Error::Transport("host not found".to_string()))?;
            let sector = host_sectors
                .get(&root)
                .ok_or_else(|| RHP4Error::Transport("sector not found".to_string()))?;
            Bytes::copy_from_slice(&sector[offset..offset + length])
        };
        sleep(Duration::from_nanos(sector.len() as u64 * 8 / 10)).await; // simulate network latency ~ 10Gbps
        Ok((sector, start.elapsed()))
    }
}
