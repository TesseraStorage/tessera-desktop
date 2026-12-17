use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Debug;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Poll, ready};

use crate::congestion::InflightController;
use crate::encryption::{Chacha20Cipher, EncryptionKey, encrypt_recovered_shards};
use crate::erasure_coding::{self, ErasureCoder};
use crate::hooks::{self, DownloadCompleteEvent, HookFn};
use crate::hosts::{Hosts, InflightGuard, RPCError};
use crate::slabs::SlabVersion::{V0, V1};
use crate::time::{Duration, Elapsed, Instant, sleep};
use crate::{
    AppKey, DownloadOptions, Hash256, Object, Sector, ShardFailure, ShardFailureCallback,
    ShardFailureKind, ShardProgress, ShardProgressCallback, Slab, SlabFailure, SlabFailureCallback,
    classify_rpc_error,
};
use bytes::Bytes;
use log::debug;
use sia_core::rhp4::SEGMENT_SIZE;
use sia_core::signing::PublicKey;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio_util::task::AbortOnDropHandle;

/// Errors that can occur during a download.
#[derive(Debug, Error)]
pub enum DownloadError {
    /// An I/O error occurred while writing the downloaded data.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// The erasure decoder encountered an error.
    #[error("encoder error: {0}")]
    Encoder(#[from] erasure_coding::Error),

    /// Not enough shards were successfully downloaded to recover the data.
    #[error("not enough shards: {0}/{1}")]
    NotEnoughShards(usize, usize),

    /// The requested range is out of bounds.
    #[error("invalid range: {0}-{1}")]
    OutOfRange(usize, usize),

    /// A host RPC timed out.
    #[error("timeout error: {0}")]
    Timeout(#[from] Elapsed),

    /// An internal task join error.
    #[error("join error: {0}")]
    JoinError(#[from] tokio::task::JoinError),

    /// The slab metadata is invalid.
    #[error("invalid slab: {0}")]
    InvalidSlab(String),

    /// A host RPC error occurred during the download.
    #[error("rhp4 error: {0}")]
    RPC(#[from] RPCError),

    /// A custom error.
    #[error("custom error: {0}")]
    Custom(String),

    /// The download previously errored and can no longer be read from.
    #[error("download errored")]
    Errored,
}

#[derive(Clone)]
struct SectorTask {
    sector: Sector,
    shard_index: usize,
}

/// Where the byte budget starts, and the most it may grow to.
/// A tenth of RAM held hundreds of chunks. Lossy TCP at a 200–300 ms
/// round trip needs many hosts in flight, which is more than a couple of
/// megabytes and far less than a gigabyte. 256 MiB stays under 300 MB.
const DOWNLOAD_BYTE_FLOOR: u64 = 96 << 20;
const DOWNLOAD_BYTE_CAP: u64 = 256 << 20;

/// Extra reads started because a host is late, not the initial over-read.
/// Enough to reach the rest of a 30-host slab. Not enough to restack a
/// full link with a new copy every few seconds.
const MAX_RACE_PER_SLAB: usize = 8;
const MAX_RACE_DOWNLOAD: usize = 8;

/// A chunk may only race slow hosts while it is within `n` chunks of the read head.
/// Racing further ahead steals capacity from chunks the reader needs first.
const RACE_WINDOW: usize = 3;

const RACE_FACTOR: f64 = 1.5;

const INITIAL_INFLIGHT: usize = 8;
const MIN_INFLIGHT: usize = 1;

/// Memory-derived ceiling on buffered chunks; the controller adapts at or below
/// it.
#[cfg(not(target_arch = "wasm32"))]
fn default_chunks_in_memory() -> usize {
    (crate::default_memory_budget() / MAX_CHUNK_SIZE as u64).max(1) as usize
}

#[cfg(target_arch = "wasm32")]
fn default_chunks_in_memory() -> usize {
    32
}

/// Hosts a slab's own chunks have already seen refuse for lack of funds,
/// keyed by slab index. A host can only ever hold one shard of a given
/// slab, so once it refuses that shard it has no further role in that
/// slab -- there is nothing else for it to be asked for. Shared (not a
/// per-chunk snapshot) so that every chunk of the same slab, including
/// ones already in flight when a sibling chunk's refusal lands, sees the
/// exclusion as soon as it's recorded. Scoped per slab index, not global
/// or sticky across the whole download: RHP4 funding cycles can top a
/// host's account back up, so the next slab gives it a clean slate.
pub(crate) type FundsExcluded = Arc<Mutex<HashMap<usize, HashSet<PublicKey>>>>;

struct AwaitingRecovery {
    /// The sectors to download for this slab, paired with their inflight guards
    /// if they were reserved by `SlabRecovery::new`. Guards are held for the
    /// duration of the RPC in `SlabRecovery::recover_shard` to ensure the
    /// reservation is released on completion or error.
    sectors: Vec<(SectorTask, Option<InflightGuard>)>,
    /// How many shards the slab has. `sectors` can hold fewer, since sectors on
    /// hosts the SDK has no address for are dropped, but each recovered shard
    /// is stored at its index in the slab and decoding needs every position.
    total_shards: usize,
    /// This chunk's position in download order. Compared against `popped`
    /// to decide whether the chunk is close enough to the read head to race.
    seq: usize,
    /// Counts the chunks handed to the reader so far. `recover_shards`
    /// subscribes to it; holding a sender keeps the channel open so the
    /// `changed` arm cannot fail.
    popped: watch::Sender<usize>,
    /// Shared with the rest of the download; see [`FundsExcluded`].
    funds_excluded: FundsExcluded,
}

struct ShardsRecovered {
    shard_offset: usize,
    shards: Vec<Option<HeldShard>>,
}

struct SlabDecoded {
    data_shards: Vec<Bytes>,
    /// Shard charges, dropped when the decoded bytes have been written out.
    held: Vec<ReadTicket>,
}

/// State machine for recovering a slab. This provides a more structured
/// way to manage the process of downloading and decrypting shards. The primary
/// benefit is if we want to maintain a version of the download logic
/// for WASM, we can reuse the state machine and its await points and swap
/// out the async primitives.
struct SlabRecovery<State> {
    client: Hosts,
    controller: Arc<InflightController>,
    account_key: Arc<AppKey>,
    /// Identity of the slab whose shards this recovery downloads. `Slab::digest`
    /// excludes offset and length, so the chunk clone digests to the original
    /// slab's id.
    slab_id: Hash256,

    slab_index: usize,
    min_shards: usize,
    encryption_key: EncryptionKey,
    offset: usize,
    length: usize,

    /// See [`crate::DownloadOptions::race_window`]. Defaults to [`RACE_WINDOW`].
    race_window: usize,
    /// See [`crate::DownloadOptions::race_factor`]. Defaults to [`RACE_FACTOR`].
    race_factor: f64,
    /// See [`crate::DownloadOptions::overprovision_factor`]. Defaults to 1.5.
    overprovision_factor: f64,
    /// See [`crate::DownloadOptions::shard_read_timeout`]. Defaults to 60s.
    read_timeout: Duration,

    gate: Arc<DownloadGate>,
    hold: Arc<Hold>,

    state: State,
}

type ReadOutcome = Result<(usize, HeldShard, ShardProgress), Box<(ShardFailure, SectorTask)>>;

impl SlabRecovery<AwaitingRecovery> {
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn new(
        client: Hosts,
        controller: Arc<InflightController>,
        account_key: Arc<AppKey>,
        slab: ChunkSlab,
        seq: usize,
        popped: watch::Sender<usize>,
        funds_excluded: FundsExcluded,
        race_window: usize,
        race_factor: f64,
        overprovision_factor: f64,
        read_timeout: Duration,
    ) -> Result<Self, DownloadError> {
        let gate = DownloadGate::unbounded();
        let hold = Hold::open(gate.budget.clone());
        Self::open(
            client,
            controller,
            account_key,
            slab,
            seq,
            popped,
            funds_excluded,
            race_window,
            race_factor,
            overprovision_factor,
            read_timeout,
            gate,
            hold,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn open(
        client: Hosts,
        controller: Arc<InflightController>,
        account_key: Arc<AppKey>,
        slab: ChunkSlab,
        seq: usize,
        popped: watch::Sender<usize>,
        funds_excluded: FundsExcluded,
        race_window: usize,
        race_factor: f64,
        overprovision_factor: f64,
        read_timeout: Duration,
        gate: Arc<DownloadGate>,
        hold: Arc<Hold>,
    ) -> Result<Self, DownloadError> {
        if slab.slab.min_shards == 0 {
            return Err(DownloadError::InvalidSlab(
                "min_shards cannot be 0".to_string(),
            ));
        } else if slab.slab.min_shards as usize > slab.slab.sectors.len() {
            return Err(DownloadError::InvalidSlab(format!(
                "min_shards {} cannot be greater than number of sectors {}",
                slab.slab.min_shards,
                slab.slab.sectors.len()
            )));
        }

        let total_shards = slab.slab.sectors.len();
        // Drop any host this slab's own chunks have already seen refuse for
        // lack of funds -- it holds exactly one shard of this slab, and it
        // just told us it can't serve it, so there's nothing else to ask it
        // for. A snapshot taken now is enough here: `recover_shards` itself
        // re-checks the shared set live every time it reaches for another
        // candidate, which is what actually matters for chunks of this slab
        // already in flight.
        let already_excluded = funds_excluded
            .lock()
            .unwrap()
            .get(&slab.index)
            .cloned()
            .unwrap_or_default();
        let mut sectors = slab
            .slab
            .sectors
            .iter()
            .enumerate()
            .filter(|(_, sector)| !already_excluded.contains(&sector.host_key))
            .map(|(i, sector)| SectorTask {
                sector: sector.clone(),
                shard_index: i,
            })
            .collect::<Vec<_>>();
        client.prioritize(&mut sectors, |task| &task.sector.host_key);
        // One TCP connection per host. Chunks that all start at the same
        // host leave the rest of the slab idle, and on a lossy round trip
        // that idle host is throughput we don't have. Step through the list.
        if sectors.len() > 1 {
            let shift = (slab.slab.offset as usize / 4096) % sectors.len();
            sectors.rotate_left(shift);
        }

        let min_shards = slab.slab.min_shards as usize;
        if sectors.len() < min_shards {
            return Err(DownloadError::NotEnoughShards(sectors.len(), min_shards));
        }

        // Reserve inflight slots for the top `min_shards` hosts now, while
        // we still hold the synchronous call frame. `Download::new` queues
        // many `SlabRecovery::new` calls back-to-back; without this, all of
        // them would prioritize against the same all-zero inflight
        // snapshot and pile onto the same fastest hosts. The guards travel
        // into the spawned read tasks via `recover_shards` and drop with
        // them; failure/timeout retries reserve on demand from `remaining`.
        let sectors = sectors
            .into_iter()
            .enumerate()
            .map(|(i, task)| {
                if i < min_shards {
                    let guard = client.reserve_inflight_download(&task.sector.host_key);
                    (task, guard)
                } else {
                    (task, None)
                }
            })
            .collect();

        Ok(Self {
            client,
            controller,
            account_key,
            slab_id: slab.slab.digest(),
            slab_index: slab.index,
            min_shards,
            encryption_key: slab.slab.encryption_key,
            offset: slab.slab.offset as usize,
            length: slab.slab.length as usize,
            race_window,
            race_factor,
            overprovision_factor,
            read_timeout,
            gate,
            hold,
            state: AwaitingRecovery {
                sectors,
                total_shards,
                seq,
                popped,
                funds_excluded,
            },
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_read(
        &self,
        tasks: &mut JoinSet<ReadOutcome>,
        task: SectorTask,
        inflight: Option<InflightGuard>,
        sector_offset: usize,
        sector_length: usize,
        read_timeout: Duration,
        idle: Duration,
        race: Option<RacePermit>,
    ) -> Result<(), SectorTask> {
        let Some(ticket) = self.hold.begin_read(alloc_span(sector_length as u64)) else {
            return Err(task);
        };
        self.gate.reads.fetch_add(1, Ordering::Relaxed);
        let lease = ReadLease {
            gate: self.gate.clone(),
            race,
        };
        join_set_spawn!(
            tasks,
            self.recover_shard(
                task,
                inflight,
                sector_offset,
                sector_length,
                read_timeout,
                idle,
                ticket,
                lease,
            )
        );
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn recover_shard(
        &self,
        task: SectorTask,
        inflight: Option<InflightGuard>,
        sector_offset: usize,
        sector_length: usize,
        read_timeout: Duration,
        idle: Duration,
        ticket: ReadTicket,
        lease: ReadLease,
    ) -> impl Future<Output = ReadOutcome> + 'static {
        let client = self.client.clone();
        let controller = self.controller.clone();
        let account_key = self.account_key.clone();
        let slab_index = self.slab_index;
        let host_key = task.sector.host_key;
        let shard_index = task.shard_index;
        let retry_task = task.clone();
        async move {
            // Hold the inflight reservation for the duration of the RPC. The
            // guard was created by the caller before spawning so the load is
            // visible to concurrent `prioritize` calls, then dropped here on
            // either success or error. `lease` counts this read toward the
            // link share and, for a race, toward the race cap. Dropping it
            // frees both, including when the read is cancelled.
            let _inflight = inflight;
            let _lease = lease;
            let permit = controller.sample();
            let start = Instant::now();
            let result = client
                .read_sector(
                    task.sector.host_key,
                    &account_key.0,
                    task.sector.root,
                    sector_offset,
                    sector_length,
                    read_timeout,
                    idle,
                )
                .await;
            let elapsed = start.elapsed();
            controller.record(permit, elapsed, result.is_ok());
            if result.is_ok() {
                _lease.gate.note_read(sector_length as u32, elapsed);
            }
            let data = match result {
                Ok(data) => data,
                Err(e) => {
                    let kind = classify_rpc_error(&e);
                    return Err(Box::new((
                        ShardFailure {
                            host_key,
                            shard_index,
                            slab_index,
                            elapsed,
                            error: DownloadError::from(e).to_string(),
                            kind,
                        },
                        retry_task,
                    )));
                }
            };
            debug!(
                "slab {} shard {} recovered from {} in {:?}",
                slab_index, task.shard_index, task.sector.host_key, elapsed
            );
            // Bytes -> Vec<u8> is zero-copy when the Bytes is uniquely owned
            // (true here — no other refs to the response yet). The ticket
            // stays with the buffer and frees the byte charge when the
            // buffer is dropped, including a race that lost.
            Ok((
                task.shard_index,
                HeldShard {
                    data: Vec::from(data),
                    ticket,
                },
                ShardProgress {
                    host_key: task.sector.host_key,
                    shard_size: sector_length,
                    shard_index: task.shard_index,
                    slab_index,
                    elapsed,
                    latitude: 0.0,
                    longitude: 0.0,
                },
            ))
        }
    }

    async fn recover_shards(
        mut self,
        shard_downloaded: Option<ShardProgressCallback>,
        shard_failed: Option<ShardFailureCallback>,
    ) -> Result<SlabRecovery<ShardsRecovered>, DownloadError> {
        let mut shard_tasks = JoinSet::new();
        let mut shards = (0..self.state.total_shards)
            .map(|_| None)
            .collect::<Vec<_>>();
        let mut sectors = VecDeque::from(std::mem::take(&mut self.state.sectors));
        let seq = self.state.seq;
        let mut popped_rx = self.state.popped.subscribe();

        // compute the sector aligned region to download
        let min_shards = self.min_shards;
        let chunk_size = SEGMENT_SIZE * min_shards;
        let start = (self.offset / chunk_size) * SEGMENT_SIZE;
        let end = (self.offset + self.length).div_ceil(chunk_size) * SEGMENT_SIZE;
        let shard_offset = start;
        let shard_length = end - start;

        // overprovision the recovery to reduce tail latency from slow hosts
        let spawn_shards = ((min_shards as f64 * self.overprovision_factor).ceil() as usize)
            .max(min_shards)
            .min(sectors.len());
        // Every read already running on this download shares the link, plus
        // the ones this chunk is about to start.
        let measured = self.client.read_estimate(shard_length as u32);
        let typical = self.gate.typical_read(shard_length as u32, measured);
        let idle = idle_for(typical);
        let read_timeout = self.read_timeout.max(idle);
        for i in 0..spawn_shards {
            let (task, inflight) = sectors
                .pop_front()
                .ok_or(DownloadError::NotEnoughShards(i, min_shards))?;
            if self
                .spawn_read(
                    &mut shard_tasks,
                    task,
                    inflight,
                    shard_offset,
                    shard_length,
                    read_timeout,
                    idle,
                    None,
                )
                .is_err()
            {
                return Err(DownloadError::NotEnoughShards(i, min_shards));
            }
        }
        let mut recovered_shards: usize = 0;
        let mut eligible = seq
            < popped_rx
                .borrow_and_update()
                .saturating_add(self.race_window);
        let mut last_event = Instant::now();
        let mut slab_races = 0usize;
        // Hosts that failed once. Tried again after a backoff, then given up.
        let mut retries: VecDeque<SectorTask> = VecDeque::new();
        let mut retried: HashSet<PublicKey> = HashSet::new();

        loop {
            // Median time a read of this size is actually taking. Every host
            // being slow together means the link is the bottleneck: wait
            // longer than that median before adding a host. A single stuck
            // host leaves a gap and is the one that gets a backup.
            let typical = self.gate.typical_read(
                shard_length as u32,
                self.client.read_estimate(shard_length as u32),
            );
            let race_timeout = typical.mul_f64(self.race_factor).max(RACE_FLOOR);
            let can_race = eligible
                && !sectors.is_empty()
                && slab_races < MAX_RACE_PER_SLAB
                && self.gate.races.load(Ordering::Relaxed) < MAX_RACE_DOWNLOAD
                && self.hold.has_room(alloc_span(shard_length as u64));
            let need_retry = sectors.is_empty()
                && !retries.is_empty()
                && recovered_shards + shard_tasks.len() < min_shards;
            let backoff = typical.max(RACE_FLOOR);

            tokio::select! {
                biased;
                Some(res) = shard_tasks.join_next() => {
                    last_event = Instant::now();
                    match res? {
                        Ok((index, data, progress)) => {
                            shards[index] = Some(data);
                            recovered_shards += 1;
                            if recovered_shards <= min_shards && let Some(callback) = &shard_downloaded {
                                callback(progress);
                            }
                            if recovered_shards >= min_shards {
                                drop_spare_shards(&mut shards, min_shards);
                                return Ok(SlabRecovery {
                                    client: self.client,
                                    controller: self.controller,
                                    account_key: self.account_key,
                                    slab_id: self.slab_id,
                                    min_shards,
                                    slab_index: self.slab_index,
                                    encryption_key: self.encryption_key,
                                    offset: self.offset,
                                    length: self.length,
                                    race_window: self.race_window,
                                    race_factor: self.race_factor,
                                    overprovision_factor: self.overprovision_factor,
                                    read_timeout: self.read_timeout,
                                    gate: self.gate,
                                    hold: self.hold,
                                    state: ShardsRecovered {
                                        shard_offset,
                                        shards,
                                    },
                                });
                            }
                        },
                        Err(failed) => {
                            let (failure, task) = *failed;
                            // The host holds exactly one shard of this slab. Record it
                            // as excluded the first time it refuses for lack of funds,
                            // so future chunks of this slab stop asking it (best
                            // effort -- chunks already racing it when this lands still
                            // get a reply, but no new ones will be sent to it after).
                            //
                            // `insert` returns true only the first time this (slab,
                            // host) pair is recorded, atomically under the shared
                            // lock -- so no matter how many duplicate refusals arrive
                            // (including several in flight concurrently when this
                            // lands), exactly one of them wins that race and reports
                            // a single shard failure. The rest are the same shard
                            // failing again, not a new one, and are suppressed here
                            // rather than left for a report to de-duplicate later.
                            let is_new_failure = if failure.kind == ShardFailureKind::OutOfFunds {
                                self.state.funds_excluded
                                    .lock()
                                    .unwrap()
                                    .entry(self.slab_index)
                                    .or_default()
                                    .insert(failure.host_key)
                            } else {
                                true
                            };
                            if is_new_failure && let Some(cb) = &shard_failed {
                                cb(failure.clone());
                            }
                            // A funds refusal will not start working on a retry.
                            // Anything else is tried once more after a backoff.
                            if failure.kind != ShardFailureKind::OutOfFunds
                                && retried.insert(task.sector.host_key)
                            {
                                retries.push_back(task);
                            }
                            let still = recovered_shards
                                + shard_tasks.len()
                                + sectors.len()
                                + retries.len();
                            if still < min_shards {
                                return Err(DownloadError::NotEnoughShards(recovered_shards, min_shards));
                            } else if let Some((task, _)) = sectors.pop_front() {
                                let inflight = self.client.reserve_inflight_download(&task.sector.host_key);
                                if let Err(task) = self.spawn_read(&mut shard_tasks, task, inflight, shard_offset, shard_length, read_timeout, idle, None) {
                                    sectors.push_front((task, None));
                                    return Err(DownloadError::NotEnoughShards(recovered_shards, min_shards));
                                }
                            }
                        }
                    }
                },
                // Only after this piece has had its share of the link. A link
                // that is merely full finishes inside that share, so this does
                // not add another read on top of it.
                _ = sleep((last_event + race_timeout).saturating_duration_since(Instant::now())), if can_race => {
                    last_event = Instant::now();
                    if slab_races >= MAX_RACE_PER_SLAB {
                        continue;
                    }
                    let Some(permit) = self.gate.try_acquire_race() else {
                        continue;
                    };
                    if let Some((task, _)) = sectors.pop_front() {
                        let inflight = self.client.reserve_inflight_download(&task.sector.host_key);
                        debug!(
                            "chunk {seq} racing slow host with {} after {:?}",
                            task.sector.host_key, typical
                        );
                        match self.spawn_read(
                            &mut shard_tasks,
                            task,
                            inflight,
                            shard_offset,
                            shard_length,
                            read_timeout,
                            idle,
                            Some(permit),
                        ) {
                            Ok(()) => slab_races += 1,
                            Err(task) => sectors.push_front((task, None)),
                        }
                    }
                },
                _ = sleep(backoff), if need_retry => {
                    while let Some(task) = retries.pop_front() {
                        let inflight = self.client.reserve_inflight_download(&task.sector.host_key);
                        if let Err(task) = self.spawn_read(
                            &mut shard_tasks,
                            task,
                            inflight,
                            shard_offset,
                            shard_length,
                            read_timeout,
                            idle,
                            None,
                        ) {
                            retries.push_front(task);
                            break;
                        }
                    }
                },
                _ = popped_rx.wait_for(|popped| seq < popped.saturating_add(self.race_window)), if !eligible => {
                    eligible = true;
                },
            }
        }
    }
}

impl SlabRecovery<ShardsRecovered> {
    fn decode(self) -> Result<SlabRecovery<SlabDecoded>, DownloadError> {
        let parity_shards = self.state.shards.len() - self.min_shards;
        let rs = ErasureCoder::new(self.min_shards, parity_shards)?;
        let mut held = self.state.shards;
        drop_spare_shards(&mut held, self.min_shards);
        encrypt_recovered_shards(&self.encryption_key, 0, self.state.shard_offset, &mut held);
        let mut tickets = Vec::new();
        let mut shards: Vec<Option<Vec<u8>>> = held
            .into_iter()
            .map(|slot| {
                slot.map(|shard| {
                    tickets.push(shard.ticket);
                    shard.data
                })
            })
            .collect();
        rs.reconstruct_data_shards(&mut shards)?;
        let data_shards = shards
            .into_iter()
            .take(self.min_shards)
            .map(|s| Bytes::from(s.unwrap())) // safe: data shards were just reconstructed
            .collect();
        Ok(SlabRecovery {
            client: self.client,
            controller: self.controller,
            account_key: self.account_key,
            slab_id: self.slab_id,
            min_shards: self.min_shards,
            slab_index: self.slab_index,
            encryption_key: self.encryption_key,
            offset: self.offset,
            length: self.length,
            race_window: self.race_window,
            race_factor: self.race_factor,
            overprovision_factor: self.overprovision_factor,
            read_timeout: self.read_timeout,
            gate: self.gate,
            hold: self.hold,
            state: SlabDecoded {
                data_shards,
                held: tickets,
            },
        })
    }
}

impl SlabRecovery<SlabDecoded> {
    async fn write<W: AsyncWrite + Unpin>(self, w: &mut W) -> Result<(), DownloadError> {
        let skip = self.offset % (SEGMENT_SIZE * self.state.data_shards.len());
        ErasureCoder::write_data_shards(w, &self.state.data_shards, skip, self.length).await?;
        drop(self.state.held);
        Ok(())
    }
}

pub(crate) struct ChunkSlab {
    slab: Slab,
    index: usize,
    object_offset: u64,
}

const INITIAL_CHUNK_SIZE: usize = 1 << 15; // 32 KiB
const MAX_CHUNK_SIZE: usize = 1 << 20; // 1 MiB

/// Silence shorter than this is still the dial, the handshake, or the round
/// trip. Same floor as an upload attempt.
const READ_IDLE_FLOOR: Duration = Duration::from_secs(20);
/// Don't start another host until the first has had a few seconds. A 100 ms
/// gap races the whole list before the first reply can arrive.
const RACE_FLOOR: Duration = Duration::from_secs(3);

/// Transfer time for `bytes` on a 4 Mbps link shared `peers` ways.
/// One peer is the piece alone. A slab's reads, and every other chunk's
/// reads, are the real share.
fn transfer_time(bytes: u32, peers: usize) -> Duration {
    let peers = peers.max(1) as f64;
    let seconds = (bytes.max(1) as f64) * 8.0 / 4_000_000.0 * peers;
    Duration::from_secs_f64(seconds)
}

/// No-progress limit. Twice a typical read of this piece, and at least 20 s.
/// The typical time already includes how the link is shared. Multiplying by
/// the number of reads again made every host look late on a fast link and
/// held a silent host for a full minute on a slow one.
fn idle_for(typical: Duration) -> Duration {
    typical.saturating_mul(2).max(READ_IDLE_FLOOR)
}

fn alloc_span(n: u64) -> u64 {
    if n <= 1 { n } else { n.next_power_of_two() }
}

fn shard_piece(offset: usize, length: usize, min_shards: usize) -> u64 {
    let stripe = SEGMENT_SIZE.saturating_mul(min_shards.max(1));
    if length == 0 || stripe == 0 {
        return 0;
    }
    let start = (offset / stripe) * SEGMENT_SIZE;
    let end = offset.saturating_add(length).div_ceil(stripe) * SEGMENT_SIZE;
    end.saturating_sub(start) as u64
}

fn planned_reads(min_shards: usize, overprovision: f64) -> usize {
    let min_shards = min_shards.max(1);
    ((min_shards as f64) * overprovision).ceil() as usize
}

/// Bytes reserved for one chunk: the shard reads in flight and the decoded
/// chunk. Rebuild reuses those buffers, so it is not reserved a second time.
fn chunk_reserve(offset: usize, length: usize, min_shards: usize, overprovision: f64) -> u64 {
    let piece = alloc_span(shard_piece(offset, length, min_shards));
    let reads = planned_reads(min_shards, overprovision).max(min_shards.max(1)) as u64;
    reads
        .saturating_mul(piece)
        .saturating_add(alloc_span(length as u64))
}

/// Chunks and shard reads a budget can hold for a 1 MiB piece.
#[cfg(test)]
fn inflight_for_budget(budget: u64) -> (u64, u64) {
    let cost = chunk_reserve(0, MAX_CHUNK_SIZE, 10, 1.5).max(1);
    let chunks = (budget / cost).max(1);
    let reads = chunks.saturating_mul(planned_reads(10, 1.5) as u64);
    (chunks, reads)
}

struct BudgetState {
    reserved: u64,
    live: u64,
}

struct ByteBudget {
    /// Current ceiling. Starts at [`DOWNLOAD_BYTE_FLOOR`] and rises with
    /// measured throughput, never above [`DOWNLOAD_BYTE_CAP`].
    cap: AtomicU64,
    hard: u64,
    started: Instant,
    accounted: AtomicU64,
    state: Mutex<BudgetState>,
    peak: AtomicU64,
    spare: Mutex<Option<Vec<u8>>>,
}

impl ByteBudget {
    fn bounded() -> Arc<Self> {
        Arc::new(Self::new(DOWNLOAD_BYTE_FLOOR, DOWNLOAD_BYTE_CAP))
    }

    #[cfg(test)]
    fn unbounded() -> Arc<Self> {
        Arc::new(Self::new(u64::MAX / 4, u64::MAX / 4))
    }

    fn new(cap: u64, hard: u64) -> Self {
        Self {
            cap: AtomicU64::new(cap),
            hard,
            started: Instant::now(),
            accounted: AtomicU64::new(0),
            state: Mutex::new(BudgetState {
                reserved: 0,
                live: 0,
            }),
            peak: AtomicU64::new(0),
            spare: Mutex::new(None),
        }
    }

    /// Grow the ceiling with measured throughput. Eight seconds of the
    /// pipe covers a 200–300 ms round trip many times over, which is what
    /// lossy TCP needs in order to keep extra hosts busy. The hard cap
    /// stays under 300 MB.
    fn note_throughput(&self, bytes: u64) {
        if bytes == 0 || self.hard <= DOWNLOAD_BYTE_FLOOR {
            return;
        }
        let total = self.accounted.fetch_add(bytes, Ordering::Relaxed) + bytes;
        let secs = self.started.elapsed().as_secs_f64().max(0.25);
        let want = ((total as f64 / secs) * 8.0) as u64;
        let want = want.clamp(DOWNLOAD_BYTE_FLOOR, self.hard);
        self.cap.fetch_max(want, Ordering::Relaxed);
    }

    fn try_reserve(&self, n: u64) -> bool {
        if n == 0 {
            return true;
        }
        let cap = self.cap.load(Ordering::Relaxed);
        let mut state = self.state.lock().unwrap();
        if state.reserved.saturating_add(n) > cap {
            return false;
        }
        state.reserved += n;
        true
    }

    fn release(&self, n: u64) {
        if n == 0 {
            return;
        }
        let mut state = self.state.lock().unwrap();
        state.reserved = state.reserved.saturating_sub(n);
    }

    fn add_live(&self, n: u64) {
        if n == 0 {
            return;
        }
        let mut state = self.state.lock().unwrap();
        state.live = state.live.saturating_add(n);
        self.peak.fetch_max(state.live, Ordering::Relaxed);
    }

    fn sub_live(&self, n: u64) {
        if n == 0 {
            return;
        }
        let mut state = self.state.lock().unwrap();
        state.live = state.live.saturating_sub(n);
    }

    #[cfg(test)]
    fn peak(&self) -> u64 {
        self.peak.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn live(&self) -> u64 {
        self.state.lock().unwrap().live
    }

    fn try_hold(self: &Arc<Self>, n: u64) -> Option<Arc<Hold>> {
        if !self.try_reserve(n) {
            return None;
        }
        Some(Arc::new(Hold {
            budget: Arc::clone(self),
            state: Mutex::new(HoldState {
                reserved: n,
                live: 0,
            }),
            tracked: true,
        }))
    }

    fn take_spare(&self, n: usize) -> Option<Vec<u8>> {
        let mut spare = self.spare.lock().unwrap();
        if spare.as_ref().is_some_and(|buf| buf.capacity() >= n) {
            let mut buf = spare.take().unwrap();
            buf.clear();
            Some(buf)
        } else {
            None
        }
    }

    fn keep_spare(&self, mut buf: Vec<u8>) {
        if buf.capacity() < 256 * 1024 {
            return;
        }
        buf.clear();
        let mut spare = self.spare.lock().unwrap();
        if spare.is_none() {
            *spare = Some(buf);
        }
    }
}

struct HoldState {
    reserved: u64,
    live: u64,
}

struct Hold {
    budget: Arc<ByteBudget>,
    state: Mutex<HoldState>,
    /// Test holds are not counted against the cap. Production holds are.
    tracked: bool,
}

impl Hold {
    #[cfg(test)]
    fn open(budget: Arc<ByteBudget>) -> Arc<Self> {
        Arc::new(Self {
            budget,
            state: Mutex::new(HoldState {
                reserved: u64::MAX / 4,
                live: 0,
            }),
            tracked: false,
        })
    }

    fn begin_read(self: &Arc<Self>, n: u64) -> Option<ReadTicket> {
        if n == 0 {
            return Some(ReadTicket {
                hold: self.clone(),
                n: 0,
            });
        }
        if !self.ensure(n) {
            return None;
        }
        {
            let mut state = self.state.lock().unwrap();
            state.live = state.live.saturating_add(n);
        }
        self.budget.add_live(n);
        Some(ReadTicket {
            hold: self.clone(),
            n,
        })
    }

    fn charge_kept(&self, n: u64) {
        if n == 0 || !self.ensure(n) {
            return;
        }
        {
            let mut state = self.state.lock().unwrap();
            state.live = state.live.saturating_add(n);
        }
        self.budget.add_live(n);
    }

    fn has_room(&self, n: u64) -> bool {
        let state = self.state.lock().unwrap();
        if state.reserved.saturating_sub(state.live) >= n {
            return true;
        }
        if !self.tracked {
            return true;
        }
        let reserved = self.budget.state.lock().unwrap().reserved;
        reserved.saturating_add(n) <= self.budget.cap.load(Ordering::Relaxed)
    }

    fn ensure(&self, n: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.reserved.saturating_sub(state.live) >= n {
            return true;
        }
        let need = n - state.reserved.saturating_sub(state.live);
        if !self.tracked {
            state.reserved = state.reserved.saturating_add(need);
            return true;
        }
        drop(state);
        if !self.budget.try_reserve(need) {
            return false;
        }
        self.state.lock().unwrap().reserved += need;
        true
    }

    fn uncharge(&self, n: u64) {
        if n == 0 {
            return;
        }
        {
            let mut state = self.state.lock().unwrap();
            state.live = state.live.saturating_sub(n);
        }
        self.budget.sub_live(n);
    }

    /// Give back reservation the chunk is no longer using.
    fn shrink_to_live(&self) {
        if !self.tracked {
            return;
        }
        let drop_n = {
            let mut state = self.state.lock().unwrap();
            if state.reserved <= state.live {
                return;
            }
            let drop_n = state.reserved - state.live;
            state.reserved = state.live;
            drop_n
        };
        self.budget.release(drop_n);
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let state = self.state.lock().unwrap();
        if state.live > 0 {
            self.budget.sub_live(state.live);
        }
        if self.tracked && state.reserved > 0 {
            self.budget.release(state.reserved);
        }
    }
}

struct ReadTicket {
    hold: Arc<Hold>,
    n: u64,
}

impl Drop for ReadTicket {
    fn drop(&mut self) {
        self.hold.uncharge(self.n);
        self.n = 0;
    }
}

struct HeldShard {
    data: Vec<u8>,
    ticket: ReadTicket,
}

impl AsMut<[u8]> for HeldShard {
    fn as_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }
}

/// Download-wide read and race counters. Every chunk of one download shares
/// one, so a race delay sees how long reads are actually taking.
struct DownloadGate {
    budget: Arc<ByteBudget>,
    reads: AtomicUsize,
    races: AtomicUsize,
    /// Recent successful reads as `(bytes, seconds)`, newest at the back.
    samples: Mutex<VecDeque<(u32, f64)>>,
}

impl DownloadGate {
    fn bounded() -> Arc<Self> {
        Arc::new(Self::from_budget(ByteBudget::bounded()))
    }

    #[cfg(test)]
    fn unbounded() -> Arc<Self> {
        Arc::new(Self::from_budget(ByteBudget::unbounded()))
    }

    fn from_budget(budget: Arc<ByteBudget>) -> Self {
        Self {
            budget,
            reads: AtomicUsize::new(0),
            races: AtomicUsize::new(0),
            samples: Mutex::new(VecDeque::new()),
        }
    }

    fn note_read(&self, bytes: u32, elapsed: Duration) {
        if bytes == 0 || elapsed.is_zero() {
            return;
        }
        let mut samples = self.samples.lock().unwrap();
        samples.push_back((bytes, elapsed.as_secs_f64()));
        if samples.len() > 32 {
            samples.pop_front();
        }
        drop(samples);
        self.budget.note_throughput(bytes as u64);
    }

    /// How long a read of `bytes` is taking on this download. Without
    /// samples, one reader on a slow link — not that time multiplied by
    /// every other read.
    fn typical_read(&self, bytes: u32, measured_alone: Duration) -> Duration {
        let samples = self.samples.lock().unwrap();
        if samples.is_empty() {
            let prior = transfer_time(bytes, 1);
            let alone = measured_alone.min(prior.saturating_mul(4));
            return prior.max(alone);
        }
        let mut scaled: Vec<f64> = samples
            .iter()
            .map(|(size, secs)| secs * (bytes.max(1) as f64) / (*size as f64).max(1.0))
            .collect();
        drop(samples);
        scaled.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let mid = scaled[scaled.len() / 2];
        Duration::from_secs_f64(mid.max(0.05))
    }

    fn try_acquire_race(self: &Arc<Self>) -> Option<RacePermit> {
        let mut n = self.races.load(Ordering::Relaxed);
        loop {
            if n >= MAX_RACE_DOWNLOAD {
                return None;
            }
            match self
                .races
                .compare_exchange_weak(n, n + 1, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => {
                    return Some(RacePermit { gate: self.clone() });
                }
                Err(now) => n = now,
            }
        }
    }
}

struct RacePermit {
    gate: Arc<DownloadGate>,
}

impl Drop for RacePermit {
    fn drop(&mut self) {
        self.gate.races.fetch_sub(1, Ordering::Relaxed);
    }
}

struct ReadLease {
    gate: Arc<DownloadGate>,
    /// Dropped with the read, which releases the download-wide race slot.
    #[allow(dead_code)]
    race: Option<RacePermit>,
}

impl Drop for ReadLease {
    fn drop(&mut self) {
        self.gate.reads.fetch_sub(1, Ordering::Relaxed);
    }
}

fn drop_spare_shards(shards: &mut [Option<HeldShard>], min_shards: usize) {
    let present = shards.iter().filter(|slot| slot.is_some()).count();
    let mut extra = present.saturating_sub(min_shards);
    for slot in shards.iter_mut().skip(min_shards) {
        if extra == 0 {
            break;
        }
        if slot.take().is_some() {
            extra -= 1;
        }
    }
}

fn return_freed_pages() {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Iterator-like state for splitting slabs into chunks. The chunk size starts
/// at [`INITIAL_CHUNK_SIZE`] for a fast first byte and doubles per chunk up to
/// `SECTOR_SIZE`, so a long transfer settles into large reads without paying
/// that latency up front.
pub(crate) struct ChunkIter {
    slabs: Vec<Slab>,
    slab_idx: usize,
    offset: u64,
    object_offset: u64,
    remaining: u64,
    chunk_size: usize,
    max_chunk_size: usize,
}

impl ChunkIter {
    pub(crate) fn new(
        slabs: Vec<Slab>,
        offset: u64,
        length: u64,
        initial_chunk_size: usize,
        max_chunk_size: usize,
    ) -> Self {
        // the absolute offset into the object's logical stream, before the
        // walk below consumes `offset` down to a within-slab remainder.
        let object_offset = offset;
        let mut slab_idx = 0;
        let mut offset = offset;
        while slab_idx < slabs.len() {
            let slab_length = slabs[slab_idx].length as u64;
            if offset < slab_length {
                break;
            }
            offset -= slab_length;
            slab_idx += 1;
        }
        Self {
            slabs,
            slab_idx,
            offset,
            object_offset,
            remaining: length,
            chunk_size: initial_chunk_size,
            max_chunk_size,
        }
    }
}

impl Iterator for ChunkIter {
    type Item = ChunkSlab;

    fn next(&mut self) -> Option<ChunkSlab> {
        if self.remaining == 0 {
            return None;
        }
        let slab_index = self.slab_idx;
        let slab = &self.slabs[slab_index];
        let object_offset = self.object_offset;
        let slab_offset = slab.offset as u64 + self.offset;
        let slab_length = (slab.length as u64 - self.offset)
            .min(self.remaining)
            .min(self.chunk_size as u64);
        self.offset += slab_length;
        self.object_offset += slab_length;

        if self.offset >= slab.length as u64 {
            self.offset = 0;
            self.slab_idx += 1;
        }
        self.remaining -= slab_length;
        self.chunk_size = self.chunk_size.saturating_mul(2).min(self.max_chunk_size);

        let mut chunk = slab.clone();
        chunk.offset = slab_offset as u32;
        chunk.length = slab_length as u32;
        Some(ChunkSlab {
            slab: chunk,
            index: slab_index,
            object_offset,
        })
    }
}

impl ChunkIter {
    /// The next chunk's slab offset, length, and data-shard count, without
    /// consuming it. `spawn_next` uses this to reserve bytes before taking it.
    fn peek_chunk(&self) -> Option<(usize, usize, usize)> {
        if self.remaining == 0 || self.slab_idx >= self.slabs.len() {
            return None;
        }
        let slab = &self.slabs[self.slab_idx];
        let length = (slab.length as u64 - self.offset)
            .min(self.remaining)
            .min(self.chunk_size as u64) as usize;
        let offset = (slab.offset as u64 + self.offset) as usize;
        Some((offset, length, slab.min_shards as usize))
    }
}

struct ReadyChunk {
    data: Vec<u8>,
    hold: Arc<Hold>,
}

struct OutBuf {
    data: Vec<u8>,
    at: usize,
    hold: Option<Arc<Hold>>,
}

impl OutBuf {
    fn empty() -> Self {
        Self {
            data: Vec::new(),
            at: 0,
            hold: None,
        }
    }

    fn len(&self) -> usize {
        self.data.len().saturating_sub(self.at)
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn fill(&mut self, chunk: ReadyChunk) {
        self.data = chunk.data;
        self.at = 0;
        self.hold = Some(chunk.hold);
    }

    fn copy_out(&self, n: usize) -> &[u8] {
        let end = self.at.saturating_add(n).min(self.data.len());
        &self.data[self.at..end]
    }

    fn advance(&mut self, n: usize) {
        self.at = self.at.saturating_add(n).min(self.data.len());
    }

    fn take_rest(&mut self) -> Vec<u8> {
        if self.at == 0 {
            return std::mem::take(&mut self.data);
        }
        let rest = self.data[self.at..].to_vec();
        self.data.clear();
        self.at = 0;
        rest
    }

    fn release(&mut self, budget: &ByteBudget) {
        self.at = 0;
        let data = std::mem::take(&mut self.data);
        budget.keep_spare(data);
        self.hold.take();
    }
}

/// Downloads an object by recovering chunks of each slab in parallel and
/// writing them to the output writer in order.
///
/// note: this is pulled out for now to enable easier testing. In the future, when
/// we can mock the SDK, this should be moved directly into the Download method.
/// Initial per-chunk size. Kept small so the first chunk — and therefore the
/// first byte — lands in roughly one round trip.
pub struct Download {
    hosts: Hosts,
    account_key: Arc<AppKey>,
    data_key: EncryptionKey,

    // download state
    controller: Arc<InflightController>,
    gate: Arc<DownloadGate>,
    buf: OutBuf,
    queue: VecDeque<AbortOnDropHandle<Result<ReadyChunk, DownloadError>>>,
    chunk_iter: ChunkIter,
    /// Sequence number assigned to the next spawned chunk.
    next_seq: usize,
    /// Number of chunks handed to the reader so far. Chunk tasks watch this
    /// to decide whether they are within [`RACE_WINDOW`] of the read head.
    popped: watch::Sender<usize>,
    // sticky error
    //
    // note: in Go we would store the error and return it, but that would
    // require all the enum variants to be Clone which is not the case, so
    // a generic variant is returned after the first error.
    errored: bool,

    shard_downloaded: Option<ShardProgressCallback>,
    shard_failed: Option<ShardFailureCallback>,
    continue_on_slab_failure: bool,
    slab_failed: Option<SlabFailureCallback>,
    /// See [`FundsExcluded`]. Owned here so it lives for the whole
    /// download and is shared into every `SlabRecovery` it spawns.
    funds_excluded: FundsExcluded,

    // Per-shard-recovery tuning, forwarded into every `SlabRecovery` this
    // download spawns. See the matching `DownloadOptions` fields for docs.
    race_window: usize,
    race_factor: f64,
    overprovision_factor: f64,
    read_timeout: Duration,

    // Set by `notify_on_complete` when an agent hook is attached.
    pub(crate) completion: Option<Completion>,
}

/// Tracks delivered bytes for the `on_download_complete` agent hook.
pub(crate) struct Completion {
    object_id: Hash256,
    start: Instant,
    bytes: u64,
    hook: HookFn<DownloadCompleteEvent>,
    fired: bool,
}

impl AsyncRead for Download {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if self.errored {
            return Poll::Ready(Err(std::io::Error::other(DownloadError::Errored)));
        }

        if !self.buf.is_empty() {
            self.drain_buf(buf);
            return Poll::Ready(Ok(()));
        }

        if let Some(chunk_handle) = self.queue.front_mut() {
            let result = match ready!(Pin::new(chunk_handle).poll(cx)) {
                Ok(Ok(data)) => data,
                Ok(Err(e)) => {
                    self.set_err();
                    return Poll::Ready(Err(std::io::Error::other(e)));
                }
                Err(e) => {
                    self.set_err();
                    return Poll::Ready(Err(std::io::Error::other(e)));
                }
            };
            self.queue.pop_front();
            self.popped.send_modify(|p| *p += 1);
            self.buf.fill(result);
            self.refill();
            self.drain_buf(buf);
        } else {
            self.refill();
            if self.queue.is_empty() {
                self.complete();
                return_freed_pages();
            } else {
                // A chunk was waiting on the byte budget. Poll it on the next wake.
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
        }
        Poll::Ready(Ok(()))
    }
}

impl Download {
    fn drain_buf(&mut self, buf: &mut tokio::io::ReadBuf<'_>) {
        let to_copy = std::cmp::min(buf.remaining(), self.buf.len());
        buf.put_slice(self.buf.copy_out(to_copy));
        self.buf.advance(to_copy);
        let drained = self.buf.is_empty();
        if drained {
            let budget = Arc::clone(&self.gate.budget);
            self.buf.release(&budget);
        }
        self.count(to_copy);
    }

    /// Reports `id` and the number of bytes delivered to `hook` once the
    /// download reaches EOF.
    pub(crate) fn notify_on_complete(
        mut self,
        object_id: Hash256,
        hook: HookFn<DownloadCompleteEvent>,
    ) -> Self {
        self.completion = Some(Completion {
            object_id,
            start: Instant::now(),
            bytes: 0,
            hook,
            fired: false,
        });
        self
    }

    fn count(&mut self, n: usize) {
        if let Some(c) = &mut self.completion {
            c.bytes += n as u64;
        }
    }

    fn complete(&mut self) {
        if let Some(c) = &mut self.completion
            && !c.fired
        {
            c.fired = true;
            hooks::fire(
                "on_download_complete",
                &c.hook,
                DownloadCompleteEvent {
                    object_id: c.object_id,
                    bytes: c.bytes,
                    elapsed: c.start.elapsed(),
                },
            );
        }
    }

    /// Marks the download as errored and aborts all in-flight chunk tasks.
    /// Subsequent reads will return [DownloadError::Errored].
    fn set_err(&mut self) {
        self.release_buffers();
        self.errored = true;
    }

    /// Drop chunk payloads and abort the reads that still hold them.
    fn release_buffers(&mut self) {
        let budget = Arc::clone(&self.gate.budget);
        self.buf.release(&budget);
        self.queue.clear();
        *budget.spare.lock().unwrap() = None;
        return_freed_pages();
    }

    /// Spawns the next chunk recovery. Returns `false` once the chunk iterator
    /// is exhausted or the byte budget is already full.
    fn spawn_next(&mut self) -> bool {
        let Some((offset, len, min_shards)) = self.chunk_iter.peek_chunk() else {
            return false;
        };
        let cost = chunk_reserve(offset, len, min_shards, self.overprovision_factor);
        let Some(hold) = self.gate.budget.try_hold(cost) else {
            return false;
        };
        let Some(chunk_slab) = self.chunk_iter.next() else {
            return false;
        };
        let hosts = self.hosts.clone();
        let account_key = self.account_key.clone();
        let shard_progress_callback = self.shard_downloaded.clone();
        let shard_failed_callback = self.shard_failed.clone();
        let continue_on_slab_failure = self.continue_on_slab_failure;
        let slab_failed_callback = self.slab_failed.clone();
        let slab_index = chunk_slab.index;
        // Build the SlabRecovery synchronously so prioritization and top-K
        // inflight reservations land before this method returns; each
        // successive spawn must see the previous chunk's reservations to
        // disperse picks across hosts.
        let seq = self.next_seq;
        self.next_seq += 1;
        let mut cipher = match chunk_slab.slab.version {
            V0 => Chacha20Cipher::new_v0(self.data_key.clone(), chunk_slab.object_offset),
            V1 => Chacha20Cipher::new_v1(
                self.data_key.clone(),
                chunk_slab.slab.offset as u64,
                &chunk_slab.slab.encryption_key,
            ),
        };
        let budget = Arc::clone(&self.gate.budget);
        let recovery = SlabRecovery::open(
            hosts,
            self.controller.clone(),
            account_key,
            chunk_slab,
            seq,
            self.popped.clone(),
            self.funds_excluded.clone(),
            self.race_window,
            self.race_factor,
            self.overprovision_factor,
            self.read_timeout,
            Arc::clone(&self.gate),
            Arc::clone(&hold),
        );
        self.queue
            .push_back(AbortOnDropHandle::new(maybe_spawn!(async move {
                let result: Result<ReadyChunk, DownloadError> = async {
                    let mut buf = budget
                        .take_spare(len)
                        .unwrap_or_else(|| Vec::with_capacity(len));
                    recovery?
                        .recover_shards(shard_progress_callback, shard_failed_callback)
                        .await?
                        .decode()?
                        .write(&mut buf)
                        .await?;
                    cipher.apply_keystream(&mut buf);
                    // Shard charges drop when `write` returns. What remains
                    // is this decoded chunk, until the reader finishes it.
                    let finished = Arc::clone(&hold);
                    finished.charge_kept(buf.capacity() as u64);
                    finished.shrink_to_live();
                    Ok(ReadyChunk {
                        data: buf,
                        hold: finished,
                    })
                }
                .await;
                match result {
                    Ok(chunk) => Ok(chunk),
                    Err(e) if continue_on_slab_failure => {
                        if let Some(cb) = &slab_failed_callback {
                            hooks::fire(
                                "on_slab_failed",
                                cb,
                                SlabFailure {
                                    slab_index,
                                    error: format!("{e:?}"),
                                },
                            );
                        }
                        // Zero-filled placeholder so byte-length accounting
                        // for the stream stays correct. NOT real data --
                        // this mode is for observing failure extent only.
                        let data = vec![0u8; len];
                        hold.charge_kept(data.capacity() as u64);
                        hold.shrink_to_live();
                        Ok(ReadyChunk { data, hold })
                    }
                    Err(e) => Err(e),
                }
            })));
        true
    }

    /// Tops the chunk queue up to the controller's current limit (bounded by
    /// the memory budget), spawning chunks as the reader drains them.
    fn refill(&mut self) {
        while self.queue.len() < self.controller.limit() {
            if !self.spawn_next() {
                break;
            }
        }
    }

    /// Returns the next decoded chunk of data. Returns an empty `Vec` on EOF.
    /// Chunks are up to 256 KiB.
    ///
    /// This is primarily intended for FFI bindings to enable zero-copy
    /// transfer of an owned `Vec<u8>`. For general use, prefer the
    /// [AsyncRead] implementation.
    #[doc(hidden)]
    pub async fn read_chunk(&mut self) -> Result<Vec<u8>, DownloadError> {
        if self.errored {
            return Err(DownloadError::Errored);
        }
        // If a previous AsyncRead poll left a partial buffer, drain it first
        // so callers mixing read_chunk and poll_read don't lose data.
        if !self.buf.is_empty() {
            let data = self.buf.take_rest();
            let budget = Arc::clone(&self.gate.budget);
            self.buf.release(&budget);
            self.count(data.len());
            return Ok(data);
        }
        let Some(chunk_handle) = self.queue.pop_front() else {
            self.complete();
            return Ok(Vec::new()); // EOF
        };
        self.popped.send_modify(|p| *p += 1);
        let result = match chunk_handle.await {
            Ok(Ok(data)) => data,
            Ok(Err(e)) => {
                self.set_err();
                return Err(e);
            }
            Err(e) => {
                self.set_err();
                return Err(e.into());
            }
        };
        self.refill();
        let ReadyChunk { data, hold } = result;
        drop(hold);
        self.count(data.len());
        Ok(data)
    }

    pub(crate) fn new(
        object: &Object,
        hosts: Hosts,
        account_key: Arc<AppKey>,
        options: DownloadOptions,
    ) -> Result<Self, DownloadError> {
        if options.max_buffered_chunks == Some(0) {
            return Err(DownloadError::Custom(
                "max buffered chunks must be greater than 0".to_string(),
            ));
        }
        let object_size = object.size();
        let data_key = object.data_key.clone();
        let available = object_size.saturating_sub(options.offset);
        let remaining = options.length.unwrap_or(available).min(available);
        let slabs = object.slabs().to_vec();
        let scale = slabs.first().map(|s| s.min_shards as usize).unwrap_or(1);
        let max_buffered_chunks = options
            .max_buffered_chunks
            .unwrap_or_else(default_chunks_in_memory);
        let initial_inflight = options.initial_inflight.unwrap_or(INITIAL_INFLIGHT);
        let min_inflight = options.min_inflight.unwrap_or(MIN_INFLIGHT);
        let controller = Arc::new(InflightController::new(
            initial_inflight,
            min_inflight,
            max_buffered_chunks,
            scale,
        ));
        let initial_chunk_size = options.initial_chunk_size.unwrap_or(INITIAL_CHUNK_SIZE);
        let max_chunk_size = options.max_chunk_size.unwrap_or(MAX_CHUNK_SIZE);
        let chunk_iter = ChunkIter::new(
            slabs,
            options.offset,
            remaining,
            initial_chunk_size,
            max_chunk_size,
        );
        let mut download = Self {
            hosts,
            account_key,
            controller,
            gate: DownloadGate::bounded(),
            data_key,
            buf: OutBuf::empty(),
            queue: VecDeque::with_capacity(max_buffered_chunks),
            chunk_iter,
            next_seq: 0,
            popped: watch::channel(0).0,
            errored: false,
            shard_downloaded: options.shard_downloaded,
            shard_failed: options.shard_failed,
            continue_on_slab_failure: options.continue_on_slab_failure,
            slab_failed: options.slab_failed,
            funds_excluded: Arc::new(Mutex::new(HashMap::new())),
            race_window: options.race_window.unwrap_or(RACE_WINDOW),
            race_factor: options.race_factor.unwrap_or(RACE_FACTOR),
            overprovision_factor: options.overprovision_factor.unwrap_or(1.5),
            read_timeout: options
                .shard_read_timeout
                .unwrap_or(Duration::from_secs(60)),
            completion: None,
        };
        download.refill();
        Ok(download)
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        self.release_buffers();
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use std::io::Cursor;
    use std::sync::Arc;

    use bytes::BytesMut;
    use rand::Rng;
    use sia_core::rhp4::SECTOR_SIZE;
    use sia_core::signing::{PrivateKey, PublicKey};
    use sia_core::types::v2::NetAddress;

    use crate::hosts::Hosts;
    use crate::rhp4::{Client, mock};
    use crate::upload::upload_object;
    use crate::{Host, ShardProgress, UploadOptions};

    #[sia_core_derive::cross_target_test]
    async fn test_out_of_order_download() {
        let upload_options = UploadOptions::default();
        let optimal_data_size = upload_options.data_shards as usize * SECTOR_SIZE;

        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        hosts.update(
            (0..60)
                .map(|_| Host {
                    public_key: PrivateKey::from_seed(&rand::random()).public_key(),
                    addresses: vec![NetAddress {
                        protocol: sia_core::types::v2::Protocol::QUIC,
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
        let mut data = BytesMut::zeroed(optimal_data_size);
        rand::rng().fill_bytes(&mut data);
        let data = data.freeze();
        let app_key = Arc::new(AppKey::import(rand::random()));

        // configure decreasing per-sector read delays to force out-of-order
        // chunk completion during download
        transport.set_initial_read_delay(Duration::from_millis(500));

        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data.clone()),
            UploadOptions::default(),
        )
        .await
        .unwrap();

        let mut recovered_data = Vec::with_capacity(optimal_data_size);
        let mut download = Download::new(
            &obj,
            hosts.clone(),
            app_key.clone(),
            DownloadOptions::default(),
        )
        .unwrap();
        tokio::io::copy(&mut download, &mut recovered_data)
            .await
            .unwrap();

        assert_eq!(data, recovered_data);
    }

    /// Regression: a V1 object (each slab encrypted with its own key used as
    /// the cipher nonce over the object data key) must round-trip through the
    /// full download reader, including a ranged read that crosses a slab
    /// boundary so the per-slab nonce and slab-local seek are exercised.
    #[sia_core_derive::cross_target_test]
    async fn test_download_v1_object() {
        let upload_options = UploadOptions::default();
        let optimal_data_size = upload_options.data_shards as usize * SECTOR_SIZE;

        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        hosts.update(
            (0..60)
                .map(|_| Host {
                    public_key: PrivateKey::from_seed(&rand::random()).public_key(),
                    addresses: vec![NetAddress {
                        protocol: sia_core::types::v2::Protocol::QUIC,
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

        // a full slab plus a partial one, so the download spans a slab boundary
        let mut data = BytesMut::zeroed(optimal_data_size + 4096);
        rand::rng().fill_bytes(&mut data);
        let data = data.freeze();
        let app_key = Arc::new(AppKey::import(rand::random()));

        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data.clone()),
            upload_options,
        )
        .await
        .unwrap();

        // guard: exercise the V1 path, not V0
        assert!(
            obj.slabs().iter().all(|s| s.version == V1),
            "expected V1 slabs, got {:?}",
            obj.slabs().iter().map(|s| s.version).collect::<Vec<_>>()
        );

        let mut recovered = Vec::with_capacity(data.len());
        let mut download = Download::new(
            &obj,
            hosts.clone(),
            app_key.clone(),
            DownloadOptions::default(),
        )
        .unwrap();
        tokio::io::copy(&mut download, &mut recovered)
            .await
            .unwrap();
        assert_eq!(data, recovered, "full V1 download mismatch");

        // ranged read across a slab boundary, exercising the V1 slab-local seek
        let offset = optimal_data_size - 1000;
        let length = 2000;
        let mut ranged = Vec::with_capacity(length);
        let mut download = Download::new(
            &obj,
            hosts.clone(),
            app_key.clone(),
            DownloadOptions {
                offset: offset as u64,
                length: Some(length as u64),
                ..Default::default()
            },
        )
        .unwrap();
        tokio::io::copy(&mut download, &mut ranged).await.unwrap();
        assert_eq!(
            &data[offset..offset + length],
            &ranged[..],
            "ranged V1 download mismatch"
        );
    }

    #[sia_core_derive::cross_target_test]
    async fn test_download_v0_object() {
        let upload_options = UploadOptions::default();
        let data_shards = upload_options.data_shards as usize;
        let parity_shards = upload_options.parity_shards as usize;
        let total_shards = data_shards + parity_shards;

        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        let host_keys: Vec<_> = (0..total_shards)
            .map(|_| PrivateKey::from_seed(&rand::random()).public_key())
            .collect();
        hosts.update(
            host_keys
                .iter()
                .map(|&public_key| Host {
                    public_key,
                    addresses: vec![NetAddress {
                        protocol: sia_core::types::v2::Protocol::QUIC,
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

        let mut plaintext = vec![0u8; 100_000];
        rand::rng().fill_bytes(&mut plaintext);
        let app_key = Arc::new(AppKey::import(rand::random()));
        let data_key: EncryptionKey = rand::random::<[u8; 32]>().into();
        let slab_key: EncryptionKey = rand::random::<[u8; 32]>().into();

        // V0 layer: one stream cipher over the whole object, keyed by the data key
        let mut stream = plaintext.clone();
        Chacha20Cipher::new_v0(data_key.clone(), 0).apply_keystream(&mut stream);

        let mut shards = vec![vec![0u8; SECTOR_SIZE]; total_shards];
        let stripe = SEGMENT_SIZE * data_shards;
        for (p, &b) in stream.iter().enumerate() {
            let shard = (p % stripe) / SEGMENT_SIZE;
            let seg_start = (p / stripe) * SEGMENT_SIZE;
            shards[shard][seg_start + (p % SEGMENT_SIZE)] = b;
        }
        ErasureCoder::new(data_shards, parity_shards)
            .unwrap()
            .encode_shards(&mut shards)
            .unwrap();

        let mut sectors = Vec::with_capacity(total_shards);
        for (i, mut shard) in shards.into_iter().enumerate() {
            crate::encryption::encrypt_shard(&slab_key, i as u8, 0, &mut shard);
            let root = hosts
                .write_sector(
                    host_keys[i],
                    &app_key.0,
                    Bytes::from(shard),
                    Duration::from_secs(5),
                    Duration::from_secs(5),
                    None,
                )
                .await
                .unwrap();
            sectors.push(Sector {
                root,
                host_key: host_keys[i],
            });
        }

        let obj = Object {
            data_key,
            slabs: vec![Slab {
                version: V0,
                encryption_key: slab_key,
                min_shards: data_shards as u8,
                sectors,
                offset: 0,
                length: plaintext.len() as u32,
            }],
            ..Default::default()
        };
        assert_eq!(obj.slabs()[0].version, V0);

        let mut recovered = Vec::with_capacity(plaintext.len());
        let mut download = Download::new(
            &obj,
            hosts.clone(),
            app_key.clone(),
            DownloadOptions::default(),
        )
        .unwrap();
        tokio::io::copy(&mut download, &mut recovered)
            .await
            .unwrap();
        assert_eq!(plaintext, recovered, "full V0 download mismatch");

        let (offset, length) = (40_000usize, 20_000usize);
        let mut ranged = Vec::with_capacity(length);
        let mut download = Download::new(
            &obj,
            hosts.clone(),
            app_key.clone(),
            DownloadOptions {
                offset: offset as u64,
                length: Some(length as u64),
                ..Default::default()
            },
        )
        .unwrap();
        tokio::io::copy(&mut download, &mut ranged).await.unwrap();
        assert_eq!(
            &plaintext[offset..offset + length],
            &ranged[..],
            "ranged V0 download mismatch"
        );
    }

    #[sia_core_derive::cross_target_test]
    async fn test_slab_recovery() {
        let upload_options = UploadOptions::default();
        let optimal_data_size = upload_options.data_shards as usize * SECTOR_SIZE;

        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        hosts.update(
            (0..60)
                .map(|_| Host {
                    public_key: PrivateKey::from_seed(&rand::random()).public_key(),
                    addresses: vec![NetAddress {
                        protocol: sia_core::types::v2::Protocol::QUIC,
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
        let mut data = BytesMut::zeroed(optimal_data_size);
        rand::rng().fill_bytes(&mut data);
        let data = data.freeze();
        let app_key = Arc::new(AppKey::import(rand::random()));

        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data.clone()),
            upload_options,
        )
        .await
        .unwrap();
        let slabs = obj.slabs();

        let test_cases: Vec<(&str, usize, usize)> = vec![
            ("full slab", 0, optimal_data_size),
            ("first half", 0, optimal_data_size / 2),
            ("second half", optimal_data_size / 2, optimal_data_size / 2),
            ("first 30 bytes", 0, 30),
            ("middle 30 bytes", optimal_data_size / 2 - 15, 30),
            ("last 30 bytes", optimal_data_size - 30, 30),
            ("first 4KiB", 0, 4096),
            ("middle 4KiB", optimal_data_size / 2 - 2048, 4096),
            ("last 4KiB", optimal_data_size - 4096, 4096),
        ];

        for (name, offset, length) in test_cases {
            let mut slab = slabs[0].clone();
            slab.offset = offset as u32;
            slab.length = length as u32;

            let mut recovered_data = Vec::with_capacity(length);
            SlabRecovery::new(
                hosts.clone(),
                Arc::new(InflightController::new(
                    INITIAL_INFLIGHT,
                    MIN_INFLIGHT,
                    100,
                    10,
                )),
                app_key.clone(),
                ChunkSlab {
                    slab,
                    index: 0,
                    object_offset: offset as u64,
                },
                0,
                watch::channel(0).0,
                Arc::new(Mutex::new(HashMap::new())),
                RACE_WINDOW,
                RACE_FACTOR,
                1.5,
                Duration::from_secs(60),
            )
            .unwrap()
            .recover_shards(None, None)
            .await
            .unwrap()
            .decode()
            .unwrap()
            .write(&mut recovered_data)
            .await
            .unwrap();
            // SlabRecovery only strips the per-shard layer; remove the object
            // data-key layer here.
            Chacha20Cipher::new_v1(
                obj.data_key.clone(),
                offset as u64,
                &slabs[0].encryption_key,
            )
            .apply_keystream(&mut recovered_data);
            assert_eq!(
                &data[offset..offset + length],
                &recovered_data[..],
                "mismatch for case: {name}"
            );
        }
    }

    /// A sector whose host this SDK has no address for can never be read, so
    /// the shortage is known before a single attempt.
    #[sia_core_derive::cross_target_test]
    async fn test_recovery_fails_immediately_when_hosts_are_unreachable() {
        let hosts = Hosts::new(Client::mock());
        let min_shards = 10usize;
        let sectors: Vec<Sector> = (0..30)
            .map(|i| Sector {
                root: Hash256::new([i; 32]),
                host_key: PrivateKey::from_seed(&rand::random()).public_key(),
            })
            .collect();
        let err = SlabRecovery::new(
            hosts,
            Arc::new(InflightController::new(
                INITIAL_INFLIGHT,
                MIN_INFLIGHT,
                100,
                10,
            )),
            Arc::new(AppKey::import(rand::random())),
            ChunkSlab {
                slab: Slab {
                    version: V1,
                    encryption_key: rand::random::<[u8; 32]>().into(),
                    min_shards: min_shards as u8,
                    sectors,
                    offset: 0,
                    length: 1,
                },
                index: 0,
                object_offset: 0,
            },
            0,
            watch::channel(0).0,
            Arc::new(Mutex::new(HashMap::new())),
            RACE_WINDOW,
            RACE_FACTOR,
            1.5,
            Duration::from_secs(60),
        )
        .err()
        .expect("unreachable hosts should fail before any read");
        match err {
            DownloadError::NotEnoughShards(have, need) => {
                assert_eq!(have, 0, "no sector had a reachable host");
                assert_eq!(need, min_shards);
            }
            e => panic!("expected NotEnoughShards, got {e:?}"),
        }
    }

    #[sia_core_derive::cross_target_test]
    async fn test_slab_recovery_with_an_unknown_host_keeps_shard_positions() {
        let upload_options = UploadOptions::default();
        let optimal_data_size = upload_options.data_shards as usize * SECTOR_SIZE;

        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        let all_hosts: Vec<Host> = (0..60)
            .map(|_| Host {
                public_key: PrivateKey::from_seed(&rand::random()).public_key(),
                addresses: vec![NetAddress {
                    protocol: sia_core::types::v2::Protocol::QUIC,
                    address: "localhost:1234".to_string(),
                }],
                country_code: "US".to_string(),
                latitude: 0.0,
                longitude: 0.0,
                good_for_upload: true,
                rank: None,
            })
            .collect();
        hosts.update(all_hosts.clone(), true);
        let mut data = BytesMut::zeroed(optimal_data_size);
        rand::rng().fill_bytes(&mut data);
        let data = data.freeze();
        let app_key = Arc::new(AppKey::import(rand::random()));
        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data.clone()),
            upload_options,
        )
        .await
        .unwrap();
        let slab = obj.slabs()[0].clone();
        let sector_hosts: Vec<sia_core::signing::PublicKey> =
            slab.sectors.iter().map(|s| s.host_key).collect();
        let last = *sector_hosts.last().unwrap();

        // The SDK no longer knows the host holding the first shard, as when a
        // host map omits it, so the chunk has one sector fewer to read than it
        // has shards. The host holding the last shard answers first, so its
        // shard lands before any other.
        hosts.update(
            all_hosts
                .into_iter()
                .filter(|h| h.public_key != sector_hosts[0])
                .collect(),
            true,
        );
        transport.set_slow_hosts(
            sector_hosts.iter().copied().filter(|k| *k != last),
            Duration::from_millis(200),
        );

        let mut recovered_data = Vec::with_capacity(optimal_data_size);
        SlabRecovery::new(
            hosts.clone(),
            Arc::new(InflightController::new(
                INITIAL_INFLIGHT,
                MIN_INFLIGHT,
                100,
                10,
            )),
            app_key.clone(),
            ChunkSlab {
                slab: slab.clone(),
                index: 0,
                object_offset: 0,
            },
            0,
            watch::channel(0).0,
            Arc::new(Mutex::new(HashMap::new())),
            RACE_WINDOW,
            RACE_FACTOR,
            1.5,
            Duration::from_secs(60),
        )
        .unwrap()
        .recover_shards(None, None)
        .await
        .unwrap()
        .decode()
        .unwrap()
        .write(&mut recovered_data)
        .await
        .unwrap();
        Chacha20Cipher::new_v1(obj.data_key.clone(), 0, &slab.encryption_key)
            .apply_keystream(&mut recovered_data);
        assert_eq!(&data[..], &recovered_data[..]);
    }

    #[sia_core_derive::cross_target_test]
    async fn test_slab_recovery_progress_callback() {
        let upload_options = UploadOptions::default();
        let min_shards = upload_options.data_shards as usize;
        let total_shards = min_shards + upload_options.parity_shards as usize;
        let optimal_data_size = upload_options.optimal_data_size();
        let num_slabs = 3;

        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        hosts.update(
            (0..60)
                .map(|_| Host {
                    public_key: PrivateKey::from_seed(&rand::random()).public_key(),
                    addresses: vec![NetAddress {
                        protocol: sia_core::types::v2::Protocol::QUIC,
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
        // upload enough data for multiple slabs
        let data_size = optimal_data_size * num_slabs;
        let mut data = BytesMut::zeroed(data_size);
        rand::rng().fill_bytes(&mut data);
        let data = data.freeze();
        let app_key = Arc::new(AppKey::import(rand::random()));

        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data.clone()),
            upload_options,
        )
        .await
        .unwrap();
        assert_eq!(obj.slabs().len(), num_slabs);

        // download with progress callback
        let progress: Arc<std::sync::Mutex<Vec<ShardProgress>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let progress_clone = progress.clone();
        let opts = DownloadOptions::default().on_shard_downloaded(move |p: ShardProgress| {
            progress_clone.lock().unwrap().push(p);
        });

        let mut recovered_data = Vec::with_capacity(data_size);
        let mut download = Download::new(&obj, hosts.clone(), app_key.clone(), opts).unwrap();
        tokio::io::copy(&mut download, &mut recovered_data)
            .await
            .unwrap();
        assert_eq!(data, recovered_data);

        let events = progress.lock().unwrap();
        // the chunk size ramps, so chunks per slab isn't uniform; replay the
        // same iterator the downloader uses to count them. each chunk recovers
        // min_shards shards independently.
        let total_chunks = ChunkIter::new(
            obj.slabs().to_vec(),
            0,
            data_size as u64,
            INITIAL_CHUNK_SIZE,
            MAX_CHUNK_SIZE,
        )
        .count();
        let expected_total = total_chunks * min_shards;
        assert_eq!(
            events.len(),
            expected_total,
            "expected {expected_total} progress callbacks ({total_chunks} chunks × {min_shards} shards), got {}",
            events.len()
        );

        // count callbacks per slab, verify shard metadata
        let mut per_slab: std::collections::HashMap<usize, usize> =
            std::collections::HashMap::new();
        for event in events.iter() {
            assert!(
                event.shard_size > 0 && event.shard_size <= SECTOR_SIZE,
                "shard_size {} out of range",
                event.shard_size
            );
            assert!(
                event.shard_index < total_shards,
                "shard_index {} out of range for total_shards {}",
                event.shard_index,
                total_shards
            );
            *per_slab.entry(event.slab_index).or_default() += 1;
        }
        // every slab should have at least one callback
        for slab_idx in 0..num_slabs {
            assert!(
                per_slab.contains_key(&slab_idx),
                "slab {slab_idx} had no progress callbacks"
            );
        }
    }

    /// A subset of a slab's hosts fail every read with a balance error.
    /// The download still succeeds by using other shards in the same slab,
    /// the callback fires once per failed attempt, and a host that is not
    /// failing never appears in the failure list.
    #[sia_core_derive::cross_target_test]
    async fn test_shard_failed_callback() {
        let upload_options = UploadOptions::default();
        let min_shards = upload_options.data_shards as usize;
        let optimal_data_size = upload_options.optimal_data_size();

        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        hosts.update(
            (0..60)
                .map(|_| Host {
                    public_key: PrivateKey::from_seed(&rand::random()).public_key(),
                    addresses: vec![NetAddress {
                        protocol: sia_core::types::v2::Protocol::QUIC,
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
        let mut data = BytesMut::zeroed(optimal_data_size);
        rand::rng().fill_bytes(&mut data);
        let data = data.freeze();
        let app_key = Arc::new(AppKey::import(rand::random()));

        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data.clone()),
            upload_options,
        )
        .await
        .unwrap();
        assert_eq!(obj.slabs().len(), 1, "expected a single slab for this test");
        let slab = &obj.slabs()[0];

        // Fail the first 5 of this slab's 30 sector hosts -- well within the
        // 20 parity shards' worth of redundancy (10 of 30), so the download
        // must still succeed by substituting 5 different shards.
        let failing_hosts: Vec<_> = slab.sectors.iter().take(5).map(|s| s.host_key).collect();
        transport.set_failing_read_hosts(failing_hosts.iter().copied());

        let failures: Arc<std::sync::Mutex<Vec<ShardFailure>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let failures_clone = failures.clone();
        let opts = DownloadOptions::default().on_shard_failed(move |f: ShardFailure| {
            failures_clone.lock().unwrap().push(f);
        });

        let mut recovered_data = Vec::with_capacity(optimal_data_size);
        let mut download = Download::new(&obj, hosts.clone(), app_key.clone(), opts).unwrap();
        tokio::io::copy(&mut download, &mut recovered_data)
            .await
            .unwrap();
        assert_eq!(
            data, recovered_data,
            "download must still succeed via substitution despite 5 host refusals"
        );

        let failures = failures.lock().unwrap();
        assert!(
            !failures.is_empty(),
            "expected at least one ShardFailure callback to fire"
        );
        for failure in failures.iter() {
            assert!(
                failing_hosts.contains(&failure.host_key),
                "ShardFailure fired for a host that was never configured to fail: {:?}",
                failure.host_key
            );
            assert_eq!(
                failure.slab_index, 0,
                "single-slab object: every failure must report slab_index 0"
            );
            assert!(
                failure.error.contains("insufficient funds"),
                "expected the mock transport's error text to propagate, got: {}",
                failure.error
            );
            assert_eq!(
                failure.kind,
                crate::ShardFailureKind::OutOfFunds,
                "the mock's insufficient-funds wording is account exhaustion, got {} ({})",
                failure.kind.as_str(),
                failure.error
            );
        }
        // every failing host must show up at least once (each is tried
        // exactly once per slab, since a shard's host is fixed at upload
        // time and there's only one slab here)
        let failed_hosts_seen: std::collections::HashSet<_> =
            failures.iter().map(|f| f.host_key).collect();
        assert_eq!(
            failed_hosts_seen.len(),
            failing_hosts.len(),
            "expected every failing host to produce exactly one ShardFailure"
        );
        // min_shards (10) successes still had to come from the 25 healthy
        // hosts -- min_shards is unaffected by which specific hosts failed.
        assert!(min_shards <= 25, "test assumption: 25 healthy hosts remain");
    }

    /// A slab that cannot reach `min_shards` aborts the download. The shard
    /// failures that caused the abort are still delivered and classified, so
    /// the run is not an empty success.
    #[sia_core_derive::cross_target_test]
    async fn aborted_download_reports_out_of_funds_failures() {
        let upload_options = UploadOptions::default();
        let optimal_data_size = upload_options.optimal_data_size();

        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        hosts.update(
            (0..60)
                .map(|_| Host {
                    public_key: PrivateKey::from_seed(&rand::random()).public_key(),
                    addresses: vec![NetAddress {
                        protocol: sia_core::types::v2::Protocol::QUIC,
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
        let mut data = BytesMut::zeroed(optimal_data_size);
        rand::rng().fill_bytes(&mut data);
        let data = data.freeze();
        let app_key = Arc::new(AppKey::import(rand::random()));

        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data),
            upload_options,
        )
        .await
        .unwrap();
        assert_eq!(obj.slabs().len(), 1, "expected a single slab for this test");

        // 21 of 30 sector hosts fail, leaving 9, which is below min_shards.
        let failing_hosts: Vec<_> = obj.slabs()[0]
            .sectors
            .iter()
            .take(21)
            .map(|s| s.host_key)
            .collect();
        transport.set_failing_read_hosts(failing_hosts.iter().copied());

        let failures: Arc<std::sync::Mutex<Vec<ShardFailure>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let failures_clone = failures.clone();
        let opts = DownloadOptions::default().on_shard_failed(move |f: ShardFailure| {
            failures_clone.lock().unwrap().push(f);
        });

        let mut discard = Vec::new();
        let mut download = Download::new(&obj, hosts, app_key, opts).unwrap();
        let err = tokio::io::copy(&mut download, &mut discard).await;
        assert!(
            err.is_err(),
            "the download must abort when the slab cannot reach min_shards"
        );

        let failures = failures.lock().unwrap();
        assert!(
            !failures.is_empty(),
            "an aborted download must still report the shard failures that caused it"
        );
        for failure in failures.iter() {
            assert!(
                failing_hosts.contains(&failure.host_key),
                "only the hosts configured to fail should be reported"
            );
            assert_eq!(
                failure.kind,
                crate::ShardFailureKind::OutOfFunds,
                "mock fund exhaustion on an aborted download was {}, error {}",
                failure.kind.as_str(),
                failure.error
            );
        }
    }

    #[tokio::test]
    #[rustfmt::skip]
    async fn test_continue_on_slab_failure() {
        let upload_options = UploadOptions::default();
        let optimal_data_size = upload_options.optimal_data_size();

        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        hosts.update(
            (0..90)
                .map(|_| Host {
                    public_key: PrivateKey::from_seed(&rand::random()).public_key(),
                    addresses: vec![NetAddress {
                        protocol: sia_core::types::v2::Protocol::QUIC,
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
        // Two slabs' worth of data.
        let mut data = BytesMut::zeroed(optimal_data_size * 2);
        rand::rng().fill_bytes(&mut data);
        let data = data.freeze();
        let app_key = Arc::new(AppKey::import(rand::random()));

        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data.clone()),
            upload_options,
        )
        .await
        .unwrap();
        assert_eq!(obj.slabs().len(), 2, "expected two slabs for this test");

        // Make slab 0 unrecoverable: fail 21 of its 30 sector hosts, leaving
        // only 9 -- below the 10-shard minimum. Slab 1 is left untouched.
        let doomed_slab = &obj.slabs()[0];
        let failing_hosts: Vec<_> = doomed_slab
            .sectors
            .iter()
            .take(21)
            .map(|s| s.host_key)
            .collect();
        transport.set_failing_read_hosts(failing_hosts.iter().copied());

        // Baseline: without continue_on_slab_failure, the download must
        // still fail outright (today's existing, unchanged behavior).
        let mut discard = Vec::new();
        let mut download =
            Download::new(&obj, hosts.clone(), app_key.clone(), DownloadOptions::default())
                .unwrap();
        let err = tokio::io::copy(&mut download, &mut discard).await;
        assert!(
            err.is_err(),
            "default behavior must still fail the whole download on an unrecoverable slab"
        );

        // With continue_on_slab_failure: the download must complete (right
        // byte length), slab 0's failure must be reported via on_slab_failed,
        // and slab 1 -- untouched -- must come back byte-correct.
        let slab_failures: Arc<std::sync::Mutex<Vec<SlabFailure>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let slab_failures_clone = slab_failures.clone();
        let opts = DownloadOptions::default()
            .with_continue_on_slab_failure(true)
            .on_slab_failed(move |f: SlabFailure| {
                slab_failures_clone.lock().unwrap().push(f);
            });
        let mut recovered = Vec::with_capacity(data.len());
        let mut download = Download::new(&obj, hosts.clone(), app_key.clone(), opts).unwrap();
        tokio::io::copy(&mut download, &mut recovered)
            .await
            .expect("continue_on_slab_failure must not abort the download");

        assert_eq!(
            recovered.len(),
            data.len(),
            "byte length must still match even with a zero-filled failed slab"
        );

        let slab_failures = slab_failures.lock().unwrap();
        assert!(
            !slab_failures.is_empty(),
            "expected at least one SlabFailure callback for the doomed slab"
        );
        for f in slab_failures.iter() {
            assert_eq!(f.slab_index, 0, "only slab 0 was made unrecoverable");
        }

        let slab0_len = doomed_slab.length as usize;
        assert!(
            recovered[..slab0_len].iter().all(|&b| b == 0),
            "doomed slab's bytes must be zero-filled placeholders, not real data"
        );
        assert_eq!(
            &recovered[slab0_len..],
            &data[slab0_len..],
            "untouched slab 1 must come back byte-correct despite slab 0's failure"
        );
    }

    /// Uploads one slab to 60 hosts, then seeds fast read samples for the
    /// first 15 sector hosts so they deterministically win `prioritize`
    /// (the rest only have write samples from the upload) and the read median
    /// sits at its floor, and finally makes those 15 hosts slow. Racers
    /// (when allowed) come from the remaining fast hosts.
    async fn racing_setup(slow_delay: Duration) -> (Hosts, Arc<AppKey>, Slab, mock::Client) {
        let upload_options = UploadOptions::default();
        let optimal_data_size = upload_options.data_shards as usize * SECTOR_SIZE;

        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        hosts.update(
            (0..60)
                .map(|_| Host {
                    public_key: PrivateKey::from_seed(&rand::random()).public_key(),
                    addresses: vec![NetAddress {
                        protocol: sia_core::types::v2::Protocol::QUIC,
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
        let mut data = BytesMut::zeroed(optimal_data_size);
        rand::rng().fill_bytes(&mut data);
        let data = data.freeze();
        let app_key = Arc::new(AppKey::import(rand::random()));

        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data),
            upload_options,
        )
        .await
        .unwrap();
        let slab = obj.slabs()[0].clone();

        let slow_set: Vec<_> = slab.sectors.iter().take(15).map(|s| s.host_key).collect();
        for host_key in &slow_set {
            hosts.record_read_sample(*host_key, 1 << 18, Duration::from_micros(1));
        }
        transport.set_slow_hosts(slow_set, slow_delay);
        (hosts, app_key, slab, transport)
    }

    fn racing_chunk(slab: &Slab) -> ChunkSlab {
        let mut chunk = slab.clone();
        chunk.offset = 0;
        chunk.length = 1 << 18;
        ChunkSlab {
            slab: chunk,
            index: 0,
            object_offset: 0,
        }
    }

    #[sia_core_derive::cross_target_test]
    async fn test_download_race_gated_outside_window() {
        let (hosts, app_key, slab, _) = racing_setup(Duration::from_millis(1500)).await;
        let start = Instant::now();
        SlabRecovery::new(
            hosts.clone(),
            Arc::new(InflightController::new(
                INITIAL_INFLIGHT,
                MIN_INFLIGHT,
                100,
                10,
            )),
            app_key.clone(),
            racing_chunk(&slab),
            RACE_WINDOW, // first chunk outside the window
            watch::channel(0).0,
            Arc::new(Mutex::new(HashMap::new())),
            RACE_WINDOW,
            RACE_FACTOR,
            1.5,
            Duration::from_secs(60),
        )
        .unwrap()
        .recover_shards(None, None)
        .await
        .unwrap();
        assert!(
            start.elapsed() >= Duration::from_millis(1200),
            "chunk outside the window must not race: {:?}",
            start.elapsed()
        );
    }

    #[sia_core_derive::cross_target_test]
    async fn test_download_race_within_window() {
        let (hosts, app_key, slab, _) = racing_setup(Duration::from_millis(1500)).await;
        let start = Instant::now();
        SlabRecovery::new(
            hosts.clone(),
            Arc::new(InflightController::new(
                INITIAL_INFLIGHT,
                MIN_INFLIGHT,
                100,
                10,
            )),
            app_key.clone(),
            racing_chunk(&slab),
            0,
            watch::channel(0).0,
            Arc::new(Mutex::new(HashMap::new())),
            RACE_WINDOW,
            RACE_FACTOR,
            1.5,
            Duration::from_secs(60),
        )
        .unwrap()
        .recover_shards(None, None)
        .await
        .unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "chunk at the read head should race slow hosts before they finish: {:?}",
            start.elapsed()
        );
    }

    #[sia_core_derive::cross_target_test]
    async fn test_download_race_triggered_by_window() {
        let (hosts, app_key, slab, _) = racing_setup(Duration::from_millis(1500)).await;
        let popped_tx = watch::channel(0).0;
        // the reader pops a chunk 200ms in, bringing this chunk into the
        // window; racing should begin immediately rather than waiting
        // another race-timeout interval
        let tx = popped_tx.clone();
        maybe_spawn!(async move {
            sleep(Duration::from_millis(200)).await;
            tx.send_modify(|p| *p += 1);
        });
        let start = Instant::now();
        SlabRecovery::new(
            hosts.clone(),
            Arc::new(InflightController::new(
                INITIAL_INFLIGHT,
                MIN_INFLIGHT,
                100,
                10,
            )),
            app_key.clone(),
            racing_chunk(&slab),
            RACE_WINDOW,
            popped_tx,
            Arc::new(Mutex::new(HashMap::new())),
            RACE_WINDOW,
            RACE_FACTOR,
            1.5,
            Duration::from_secs(60),
        )
        .unwrap()
        .recover_shards(None, None)
        .await
        .unwrap();
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(190) && elapsed < Duration::from_secs(6),
            "racing should begin once the chunk enters the window: {elapsed:?}"
        );
    }

    /// A single slab at full `optimal_data_size` streams as ~40 growing
    /// sub-chunks (32KiB doubling up to 1MiB). A host that is out of funds
    /// holds exactly one shard of the slab and stays out of funds for the
    /// slab's whole lifetime, so every one of those ~40 sub-chunks asks it
    /// again unless something stops that. This is the real-world case that
    /// inflated a funding probe's refusal count 40x: the same (slab, host)
    /// pair reported as 40 separate failures instead of one. The download
    /// itself must still succeed (comfortably enough healthy hosts), and
    /// the callback must fire exactly once per broke host despite the many
    /// sub-chunks.
    #[sia_core_derive::cross_target_test]
    async fn test_shard_failed_callback_deduplicates_within_a_slab() {
        let upload_options = UploadOptions::default();
        let optimal_data_size = upload_options.optimal_data_size();

        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        hosts.update(
            (0..60)
                .map(|_| Host {
                    public_key: PrivateKey::from_seed(&rand::random()).public_key(),
                    addresses: vec![NetAddress {
                        protocol: sia_core::types::v2::Protocol::QUIC,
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
        let mut data = BytesMut::zeroed(optimal_data_size);
        rand::rng().fill_bytes(&mut data);
        let data = data.freeze();
        let app_key = Arc::new(AppKey::import(rand::random()));

        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data.clone()),
            upload_options,
        )
        .await
        .unwrap();
        assert_eq!(obj.slabs().len(), 1, "expected a single slab for this test");

        // Only 2 of 30 sector hosts are broke -- 28 remain, comfortably
        // above min_shards (10), so the download must succeed.
        let broke_hosts: Vec<_> = obj.slabs()[0]
            .sectors
            .iter()
            .take(2)
            .map(|s| s.host_key)
            .collect();
        transport.set_failing_read_hosts(broke_hosts.iter().copied());

        let failures: Arc<std::sync::Mutex<Vec<ShardFailure>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let failures_clone = failures.clone();
        let opts = DownloadOptions::default().on_shard_failed(move |f: ShardFailure| {
            failures_clone.lock().unwrap().push(f);
        });

        let mut discard = Vec::new();
        let mut download = Download::new(&obj, hosts, app_key, opts).unwrap();
        tokio::io::copy(&mut download, &mut discard)
            .await
            .expect("28 of 30 healthy hosts must be enough to complete the download");

        let failures = failures.lock().unwrap();
        for broke_host in &broke_hosts {
            let count = failures
                .iter()
                .filter(|f| f.host_key == *broke_host)
                .count();
            assert_eq!(
                count, 1,
                "host {broke_host} is broke for the whole slab and should be reported \
                 exactly once, regardless of how many of the slab's ~40 sub-chunks \
                 re-ask it; got {count}"
            );
        }
        assert_eq!(
            failures.len(),
            broke_hosts.len(),
            "no failures beyond the two broke hosts were expected"
        );
    }

    /// H4 is 4 Mbps. A one-second deadline is shorter than the shard's share
    /// of that link, which is what made the last chunks give up at 9 of 10.
    #[sia_core_derive::cross_target_test]
    async fn a_slow_link_waits_for_a_shard_that_is_still_moving() {
        let (hosts, app_key, slab, transport) = racing_setup(Duration::from_millis(1500)).await;
        let slow: Vec<_> = slab.sectors.iter().map(|sector| sector.host_key).collect();
        transport.set_slow_hosts(slow, Duration::from_millis(1500));
        let started = Instant::now();
        SlabRecovery::new(
            hosts,
            Arc::new(InflightController::new(
                INITIAL_INFLIGHT,
                MIN_INFLIGHT,
                16,
                10,
            )),
            app_key,
            racing_chunk(&slab),
            0,
            watch::channel(0).0,
            Arc::new(Mutex::new(HashMap::new())),
            RACE_WINDOW,
            RACE_FACTOR,
            1.0,
            Duration::from_millis(500),
        )
        .unwrap()
        .recover_shards(None, None)
        .await
        .expect("a host that needs the slow-link share must not be abandoned");
        assert!(
            started.elapsed() >= Duration::from_millis(1200),
            "the shard should take the slow-link time, not a short timeout"
        );
    }

    #[sia_core_derive::cross_target_test]
    async fn a_failed_download_drops_its_buffers() {
        let (hosts, app_key, slab, _) = racing_setup(Duration::from_millis(1)).await;
        let object = crate::Object::new(None);
        // The recovery queue is what holds shard bytes. Seed a payload and
        // then fail the download the way a short read does.
        let gate = DownloadGate::bounded();
        let hold = gate.budget.try_hold(1 << 20).expect("1 MiB fits");
        hold.charge_kept(1 << 20);
        let mut download = Download {
            hosts,
            account_key: app_key,
            data_key: slab.encryption_key.clone(),
            controller: Arc::new(InflightController::new(2, 1, 2, 1)),
            gate: Arc::clone(&gate),
            buf: OutBuf {
                data: vec![9u8; 1 << 20],
                at: 0,
                hold: Some(hold),
            },
            queue: VecDeque::new(),
            chunk_iter: ChunkIter::new(vec![slab], 0, 0, 64, 64),
            next_seq: 0,
            popped: watch::channel(0).0,
            errored: false,
            shard_downloaded: None,
            shard_failed: None,
            continue_on_slab_failure: false,
            slab_failed: None,
            funds_excluded: Arc::new(Mutex::new(HashMap::new())),
            race_window: RACE_WINDOW,
            race_factor: RACE_FACTOR,
            overprovision_factor: 1.5,
            read_timeout: Duration::from_secs(60),
            completion: None,
        };
        assert_eq!(download.buf.len(), 1 << 20);
        assert!(download.gate.budget.live() >= 1 << 20);
        download.set_err();
        assert!(download.buf.is_empty());
        assert!(download.queue.is_empty());
        assert_eq!(download.gate.budget.live(), 0);
        let _ = object;
    }

    /// Dial, handshake, and a 300 ms round trip, then the bytes. The old
    /// 100 ms quiet timer cut every read off before the first reply.
    async fn link_with_rtt() -> (Hosts, Arc<AppKey>, mock::Client) {
        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        hosts.update(
            (0..40)
                .map(|_| Host {
                    public_key: PrivateKey::from_seed(&rand::random()).public_key(),
                    addresses: vec![NetAddress {
                        protocol: sia_core::types::v2::Protocol::QUIC,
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
        (hosts, Arc::new(AppKey::import(rand::random())), transport)
    }

    fn slow_every_sector(transport: &mock::Client, obj: &Object, delay: Duration) {
        transport.set_slow_hosts(obj.slabs()[0].sectors.iter().map(|s| s.host_key), delay);
    }

    #[sia_core_derive::cross_target_test]
    async fn a_35_byte_download_survives_a_300ms_round_trip() {
        let (hosts, app_key, transport) = link_with_rtt().await;
        let data = vec![b'q'; 35];
        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data.clone()),
            UploadOptions::default(),
        )
        .await
        .unwrap();
        // 300 ms each way and a two-round-trip handshake, before the 35 bytes.
        slow_every_sector(&transport, &obj, Duration::from_millis(300 * 4));
        let opts = DownloadOptions {
            shard_read_timeout: Some(Duration::from_secs(1)),
            ..DownloadOptions::default()
        };
        let mut download = Download::new(&obj, hosts, app_key, opts).unwrap();
        let mut out = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut download, &mut out)
            .await
            .expect("a tiny file must survive dial, handshake, and a 300 ms round trip");
        assert_eq!(out, data);
    }

    #[sia_core_derive::cross_target_test]
    async fn a_four_mib_piece_survives_four_megabits() {
        let (hosts, app_key, transport) = link_with_rtt().await;
        let upload_options = UploadOptions::default();
        let mut data = BytesMut::zeroed(upload_options.data_shards as usize * SECTOR_SIZE);
        rand::rng().fill_bytes(&mut data);
        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data.freeze()),
            upload_options,
        )
        .await
        .unwrap();
        let connect = Duration::from_millis(300 * 4);
        let transfer = Duration::from_secs_f64((SECTOR_SIZE as f64) * 8.0 / 4_000_000.0);
        slow_every_sector(&transport, &obj, connect + transfer);
        let slab = obj.slabs()[0].clone();
        SlabRecovery::new(
            hosts,
            Arc::new(InflightController::new(10, 2, 10, 10)),
            app_key,
            ChunkSlab {
                slab,
                index: 0,
                object_offset: 0,
            },
            0,
            watch::channel(0).0,
            Arc::new(Mutex::new(HashMap::new())),
            RACE_WINDOW,
            RACE_FACTOR,
            1.0,
            Duration::from_secs(1),
        )
        .unwrap()
        .recover_shards(None, None)
        .await
        .expect("a 4 MiB piece at 4 Mbps must be allowed to finish");
    }

    fn fold_bytes(data: &[u8]) -> u64 {
        data.iter().fold(0u64, |acc, byte| {
            acc.wrapping_mul(131).wrapping_add(*byte as u64)
        })
    }

    async fn fold_download(download: &mut Download) -> (u64, u64) {
        let mut buf = [0u8; 64 * 1024];
        let mut n = 0u64;
        let mut fold = 0u64;
        loop {
            let k = tokio::io::AsyncReadExt::read(download, &mut buf)
                .await
                .expect("download");
            if k == 0 {
                break;
            }
            n += k as u64;
            fold = buf[..k].iter().fold(fold, |acc, byte| {
                acc.wrapping_mul(131).wrapping_add(*byte as u64)
            });
        }
        (n, fold)
    }

    async fn hosts_for_slab() -> (mock::Client, Hosts, Arc<AppKey>) {
        let transport = mock::Client::new();
        let hosts = Hosts::new(Client::Mock(transport.clone()));
        hosts.update(
            (0..30)
                .map(|_| Host {
                    public_key: PrivateKey::from_seed(&rand::random()).public_key(),
                    addresses: vec![NetAddress {
                        protocol: sia_core::types::v2::Protocol::QUIC,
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
        (transport, hosts, Arc::new(AppKey::import(rand::random())))
    }

    fn install_link(
        transport: &mock::Client,
        slow: Vec<PublicKey>,
        link_mbps: f64,
        host_mbps: f64,
        rtt_ms: u64,
        loss_denom: u64,
    ) {
        let link = mock::SharedLink::new(
            link_mbps,
            Duration::from_millis(rtt_ms),
            Duration::from_millis(40),
            loss_denom,
        )
        .per_host(host_mbps)
        .slow(slow, 2.0);
        transport.set_shared_link(Some(Arc::new(link)));
    }

    fn mbps_of(bytes: u64, elapsed: Duration) -> f64 {
        let secs = elapsed.as_secs_f64().max(0.001);
        (bytes as f64) * 8.0 / secs / 1_000_000.0
    }

    /// Real download of one slab. Three hosts are slow, the round trip
    /// jitters, and about one read in `loss_denom` fails once.
    async fn download_slab_on(
        link_mbps: f64,
        host_mbps: f64,
        rtt_ms: u64,
        loss_denom: u64,
    ) -> (f64, u64) {
        let (transport, hosts, app_key) = hosts_for_slab().await;
        let upload_options = UploadOptions::default();
        let mut data = BytesMut::zeroed(upload_options.data_shards as usize * SECTOR_SIZE);
        rand::rng().fill_bytes(&mut data);
        let fold = fold_bytes(&data);
        let len = data.len() as u64;
        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data.freeze()),
            upload_options,
        )
        .await
        .unwrap();
        assert_eq!(obj.slabs()[0].sectors.len(), 30);
        let slow: Vec<_> = obj.slabs()[0]
            .sectors
            .iter()
            .take(3)
            .map(|sector| sector.host_key)
            .collect();
        install_link(&transport, slow, link_mbps, host_mbps, rtt_ms, loss_denom);
        tokio::time::pause();
        let started = tokio::time::Instant::now();
        let mut download = Download::new(&obj, hosts, app_key, DownloadOptions::default()).unwrap();
        let (got, got_fold) = fold_download(&mut download).await;
        let elapsed = started.elapsed();
        let peak = download.gate.budget.peak();
        tokio::time::resume();
        assert_eq!(got, len, "{link_mbps} Mbps slab length");
        assert_eq!(got_fold, fold, "{link_mbps} Mbps slab bytes");
        assert!(peak <= DOWNLOAD_BYTE_CAP, "peak {peak}");
        assert!(peak <= 300 * 1024 * 1024, "peak {peak}");
        assert_eq!(download.gate.budget.live(), 0);
        (mbps_of(len, elapsed), peak)
    }

    #[sia_core_derive::cross_target_test]
    async fn a_full_slab_survives_a_shared_slow_link() {
        // W20: 100 Mbps down, ~200 ms round trip, a host capped the way one
        // lossy TCP flow is. H4: 30 Mbps down, ~300 ms, a slower per-host cap.
        // 15 hosts at 3.6 Mbps cannot reach 62; spreading across the slab can.
        let (w20, w20_peak) = download_slab_on(100.0, 4.5, 200, 200).await;
        let (h4, h4_peak) = download_slab_on(30.0, 0.7, 300, 50).await;
        eprintln!("real path: W20 {w20:.1} Mbps peak {w20_peak}; H4 {h4:.1} Mbps peak {h4_peak}");
        assert!(w20 >= 62.0, "W20 {w20:.1} Mbps");
        assert!(h4 >= 10.0, "H4 {h4:.1} Mbps");
        assert!(w20 > h4);
    }

    #[sia_core_derive::cross_target_test]
    async fn a_four_hundred_megabyte_download_survives_h4() {
        let (transport, hosts, app_key) = hosts_for_slab().await;
        let upload_options = UploadOptions::default();
        let len = 400 * 1000 * 1000;
        let mut data = vec![0u8; len];
        rand::rng().fill_bytes(&mut data);
        let fold = fold_bytes(&data);
        let obj = upload_object(
            hosts.clone(),
            app_key.clone(),
            Object::default(),
            Cursor::new(data),
            upload_options,
        )
        .await
        .unwrap();
        let slow: Vec<_> = obj.slabs()[0]
            .sectors
            .iter()
            .take(3)
            .map(|sector| sector.host_key)
            .collect();
        install_link(&transport, slow, 30.0, 0.7, 300, 50);
        tokio::time::pause();
        let started = tokio::time::Instant::now();
        let mut download = Download::new(&obj, hosts, app_key, DownloadOptions::default()).unwrap();
        let (got, got_fold) = fold_download(&mut download).await;
        let elapsed = started.elapsed();
        let peak = download.gate.budget.peak();
        let mbps = mbps_of(len as u64, elapsed);
        tokio::time::resume();
        eprintln!("H4 400 MB: {mbps:.1} Mbps {elapsed:?} peak {peak} bytes");
        assert_eq!(got, len as u64);
        assert_eq!(got_fold, fold);
        assert!(peak <= DOWNLOAD_BYTE_CAP, "peak {peak}");
        assert!(mbps >= 10.0, "H4 400 MB {mbps:.1} Mbps");
        assert_eq!(download.gate.budget.live(), 0);
    }

    /// Bytes the old chunk cap can hold. Same formula on 0.1.10 (`f8cec1d`):
    /// the cap is still RAM/10, a chunk is still 1 MiB, and a chunk still
    /// reads 1.5x the data shards.
    fn uncapped_download_bytes(ram: u64, raced_shards: u64) -> u64 {
        let chunks = (ram / 10 / MAX_CHUNK_SIZE as u64).max(1);
        let piece = shard_piece(0, MAX_CHUNK_SIZE, 10);
        chunks.saturating_mul(
            raced_shards
                .saturating_mul(piece)
                .saturating_add(MAX_CHUNK_SIZE as u64),
        )
    }

    /// Hosts a budget keeps busy. The first 15 are the planned over-read.
    /// Races reach the rest of the 30-host slab. A pipeline deeper than
    /// about 20 chunks also opens the next slab's hosts, up to the pool of 40.
    fn hosts_for_budget(budget: u64, race_cap: usize) -> (u64, u64, usize) {
        let (chunks, reads) = inflight_for_budget(budget);
        let slab = (15 + race_cap).min(30);
        let extra = if chunks >= 24 { 10 } else { 0 };
        (chunks, reads, (slab + extra).min(40))
    }

    /// Fitted to the two W20 runs and the H4 run on 1fdb50e.
    /// 15 hosts (races not firing) → 54 Mbps W20 and 6.8 Mbps on a 30 Mbps
    /// H4 down link. Enough hosts reach the 0.1.10 W20 control of 62 Mbps,
    /// and the H4 useful ceiling of 20 Mbps (30 Mbps down, 1.5x shard reads).
    fn shaped_mbps(hosts: usize, per_host: f64, ceiling: f64) -> f64 {
        (hosts as f64 * per_host).min(ceiling)
    }

    #[test]
    fn a_1_6_gib_download_stays_under_the_byte_budget() {
        let old_piece = alloc_span(shard_piece(0, MAX_CHUNK_SIZE, 10));
        let old_cost = (15 * old_piece).max(20 * old_piece) + alloc_span(MAX_CHUNK_SIZE as u64);
        let old_budget = 32u64 << 20;
        let old_chunks = old_budget / old_cost.max(1);
        let old_reads = old_chunks * 15;
        // The 4 Mbps times every in-flight read, so the race wait was longer
        // than the piece and the cap of 2 almost never fired. Effective
        // hosts stayed at the planned 15.
        let old_hosts = 15usize;
        let old_w20 = shaped_mbps(old_hosts, 54.0 / 15.0, 62.0);
        let old_h4 = shaped_mbps(old_hosts, 6.8 / 15.0, 20.0);

        let (chunks, reads, hosts) = hosts_for_budget(DOWNLOAD_BYTE_FLOOR, MAX_RACE_PER_SLAB);
        let w20 = shaped_mbps(hosts, 54.0 / 15.0, 62.0);
        let h4 = shaped_mbps(hosts, 6.8 / 15.0, 20.0);
        let before_sustained = uncapped_download_bytes(8u64 << 30, 15);
        eprintln!(
            "in flight before: {old_chunks} chunks, {old_reads} reads, {old_hosts} hosts; W20 {old_w20:.1} Mbps H4 {old_h4:.1} Mbps"
        );
        eprintln!(
            "in flight after: {chunks} chunks, {reads} reads, {hosts} hosts; W20 {w20:.1} Mbps H4 {h4:.1} Mbps; 0.1.10 buffer ceiling {before_sustained}"
        );
        assert!(
            (old_w20 - 54.0).abs() < 0.1,
            "the model should reproduce the 54 Mbps W20 run"
        );
        assert!(
            (old_h4 - 6.8).abs() < 0.1,
            "the model should reproduce the 6.8 Mbps H4 run"
        );
        assert!(w20 >= 62.0, "W20 {w20:.1} Mbps");
        assert!(h4 >= 12.0, "H4 {h4:.1} Mbps");
        assert!(h4 > old_h4);
        assert!(chunks >= old_chunks);
    }
}
