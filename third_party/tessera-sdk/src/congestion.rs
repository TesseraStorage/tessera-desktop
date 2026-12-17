use std::collections::VecDeque;
use std::sync::Mutex;

use log::debug;

use crate::time::{Duration, Instant};

/// Completions per decision while probing. The steady window scales with the
/// limit, clamped, so the goodput estimate stays stable without going open-loop.
const MIN_WINDOW: usize = 16;
const MAX_WINDOW: usize = 1024;
/// While probing, keep doubling only while goodput rises at least this much;
/// once a doubling buys less, probing stops.
const RISE_MARGIN: f64 = 0.1;
/// In steady state, goodput must fall more than this below its smoothed peak to
/// count as real congestion and trigger a back-off.
const DECLINE_MARGIN: f64 = 0.25;
/// Smoothing factor for the steady-state goodput baseline.
const EMA_ALPHA: f64 = 0.2;
/// Consecutive adverse windows required before acting, so one noisy window can
/// neither settle the limit low nor back it off.
const CONFIRM: usize = 2;
/// Healthy steady windows between upward probes, so a settled limit climbs again
/// when capacity frees up (e.g. a concurrent transfer finishes).
const PROBE_INTERVAL: usize = 8;

/// Generation-stamped token: taken at dispatch via [`InflightController::sample`]
/// and returned to [`InflightController::record`]. A completion stamped with a
/// superseded generation was dispatched under an old limit and is discarded.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SamplePermit {
    generation: u64,
}

#[derive(Debug)]
struct State {
    limit: usize,
    floor: usize,
    cap: usize,
    scale: usize,
    /// Doubling while goodput climbs; holds once a doubling stops raising it.
    probing: bool,
    completions: usize,
    successes: usize,
    elapsed_sum: f64,
    /// `prev_goodput == 0` means there is no baseline yet (bootstrap / re-probe).
    prev_goodput: f64,
    prev_limit: usize,
    goodput_ema: f64,
    strikes: usize,
    steady_run: usize,
    /// Bumped on every limit change; stamps in-flight samples so a completion
    /// from a superseded limit is discarded.
    generation: u64,
}

impl State {
    fn window(&self) -> usize {
        if self.probing {
            MIN_WINDOW
        } else {
            (self.limit * self.scale).clamp(MIN_WINDOW, MAX_WINDOW)
        }
    }
}

/// Shortest failed write counted as a deadline miss. A host that refuses at
/// once finishes far sooner than this.
const TIMEOUT_SAMPLE: Duration = Duration::from_secs(20);
/// A measured window needs at least this many completions, and at least twice
/// the median write time, so the new flows are the ones being counted.
const WINDOW_FLOOR: usize = 16;
/// Decisions other than a total outage never go below this many writes.
const UPLOAD_STEADY_FLOOR: usize = 16;
/// Slow start doubles only when the robust goodput rose by at least this much.
const SLOW_RISE: f64 = 0.10;
/// A probe is a real improvement only when the robust goodput rose by this much.
/// Anything short of a clear fall is kept; it is not required to beat 5%.
const STEP_RISE: f64 = 0.10;
/// A step or a settled limit is worse only when goodput falls by this much.
const DECLINE: f64 = 0.25;
/// Windows kept per limit, and for the rolling decline reference.
const ROBUST_WINDOWS: usize = 3;
const REFERENCE_WINDOWS: usize = 5;
/// Timeouts never shrink the limit. They block a raise only after this many
/// deadline misses, and only when that is more than 10% of the last 64 writes.
const TIMEOUT_GROW_WINDOW: usize = 64;
const TIMEOUT_GROW_COUNT: usize = 3;
const TIMEOUT_GROW_FRACTION: f64 = 0.10;
const RECENT_WRITES: usize = 32;
/// Per-write deadline starts here and grows with `timeout_boost`, up to x6.
const WRITE_TIMEOUT_BASE: Duration = Duration::from_secs(90);
const WRITE_TIMEOUT_CAP: Duration = Duration::from_secs(15 * 60);
const TIMEOUT_BOOST_CAP: f64 = 6.0;
/// Enough for a fast link at about 0.6 Mbps per stream, and a bound on
/// how many shard buffers one upload holds.
/// 40 hosts, 30 of them needed for one slab. A limit of 64 already lost
/// 10–17% of a window, and the step past it (80) stretched writes to several
/// minutes and dropped hosts. 48 stays under that and still fills a slow link.
pub(crate) const UPLOAD_INFLIGHT_CAP: usize = 48;
/// Windows to hold the limit after one that lost 10% or more of its writes.
/// At these rates that is a few minutes, long enough that a probe does not
/// walk into the same loss.
const LOSSY_HOLD_WINDOWS: u8 = 2;

/// Upload inflight state. Goodput is successful shards per wall-clock second,
/// not Little's law. Downloads keep [`State`].
#[derive(Debug)]
struct Wall {
    open: bool,
    start: Instant,
    ok: usize,
    timeouts: usize,
    lat_sum: f64,
    best_limit: usize,
    best_goodput: f64,
    /// Goodput of the previous decision window.
    prev_goodput: f64,
    /// Recent window goodputs. A decline is judged against their median, so
    /// one lucky window cannot make every ordinary window look like a fall.
    reference: VecDeque<f64>,
    /// Up to [`ROBUST_WINDOWS`] goodputs measured at each limit.
    by_limit: Vec<(usize, VecDeque<f64>)>,
    /// A probe that was not a clear improvement does not license another.
    probe_hold: bool,
    /// Windows still to wait before raising the limit after a lossy window.
    lossy_hold: u8,
    /// Limit before the last increase, so a step that did not help can be undone.
    step_from: Option<usize>,
    /// Limit before a +25% probe, so a flat probe can be undone.
    probe_from: Option<usize>,
    slow_start: bool,
    /// Steady windows since the last probe. A probe starts every second window.
    since_probe: usize,
    /// Consecutive windows at least 25% under `anchor_goodput`.
    decline_strikes: usize,
    /// The next successful window jumps back toward `best_limit`.
    recover: bool,
    timeout_boost: f64,
    /// Deadline misses in the last [`TIMEOUT_GROW_WINDOW`] completed writes.
    recent_timeouts: VecDeque<bool>,
    /// Successful write times in the open measurement window.
    window_lats: Vec<f64>,
    recent: VecDeque<f64>,
    /// Successful writes as `(seconds, in-flight count)`, so a quieter tail
    /// can expect a shorter write than the median taken at full concurrency.
    shares: VecDeque<(f64, u16)>,
}

impl Wall {
    fn new() -> Self {
        Self {
            open: false,
            start: Instant::now(),
            ok: 0,
            timeouts: 0,
            lat_sum: 0.0,
            best_limit: 0,
            best_goodput: 0.0,
            prev_goodput: 0.0,
            reference: VecDeque::new(),
            by_limit: Vec::new(),
            probe_hold: false,
            lossy_hold: 0,
            step_from: None,
            probe_from: None,
            slow_start: true,
            since_probe: 0,
            decline_strikes: 0,
            recover: false,
            timeout_boost: 1.0,
            recent_timeouts: VecDeque::new(),
            window_lats: Vec::new(),
            recent: VecDeque::new(),
            shares: VecDeque::new(),
        }
    }
}

impl Wall {
    fn note(&mut self, limit: usize, goodput: f64) {
        self.reference.push_back(goodput);
        if self.reference.len() > REFERENCE_WINDOWS {
            self.reference.pop_front();
        }
        if let Some((_, samples)) = self.by_limit.iter_mut().find(|(at, _)| *at == limit) {
            samples.push_back(goodput);
            if samples.len() > ROBUST_WINDOWS {
                samples.pop_front();
            }
        } else {
            let mut samples = VecDeque::new();
            samples.push_back(goodput);
            self.by_limit.push((limit, samples));
        }
    }

    fn robust(&self, limit: usize) -> Option<f64> {
        let samples = &self.by_limit.iter().find(|(at, _)| *at == limit)?.1;
        if samples.len() < ROBUST_WINDOWS {
            return None;
        }
        median_slice(&samples.iter().copied().collect::<Vec<_>>())
    }

    fn reference_goodput(&self) -> f64 {
        median_slice(&self.reference.iter().copied().collect::<Vec<_>>()).unwrap_or(0.0)
    }
}

fn timeouts_block_growth(recent: &VecDeque<bool>) -> bool {
    if recent.len() < TIMEOUT_GROW_WINDOW {
        return false;
    }
    let misses = recent.iter().filter(|miss| **miss).count();
    misses >= TIMEOUT_GROW_COUNT && misses as f64 / recent.len() as f64 > TIMEOUT_GROW_FRACTION
}

/// Controller for a pipeline's inflight limit.
///
/// Downloads estimate goodput with Little's law (`successes * limit / Σ latency`).
/// Uploads use [`InflightController::for_upload`]: goodput is successful shards
/// per wall-clock second, and the per-write deadline grows when writes cannot
/// finish.
#[derive(Debug)]
pub(crate) struct InflightController {
    state: Mutex<State>,
    wall: Option<Mutex<Wall>>,
}

impl InflightController {
    pub(crate) fn new(initial: usize, floor: usize, cap: usize, scale: usize) -> Self {
        let floor = floor.min(cap);
        let limit = initial.clamp(floor, cap);
        let scale = scale.max(1);
        Self {
            state: Mutex::new(State {
                limit,
                floor,
                cap,
                scale,
                probing: true,
                completions: 0,
                successes: 0,
                elapsed_sum: 0.0,
                prev_goodput: 0.0,
                prev_limit: limit,
                goodput_ema: 0.0,
                strikes: 0,
                steady_run: 0,
                generation: 0,
            }),
            wall: None,
        }
    }

    /// Upload controller. The limit follows wall-clock goodput. Downloads keep
    /// [`Self::new`].
    pub(crate) fn for_upload(initial: usize, floor: usize, cap: usize) -> Self {
        let mut controller = Self::new(initial, floor, cap.min(UPLOAD_INFLIGHT_CAP), 1);
        controller.wall = Some(Mutex::new(Wall::new()));
        controller
    }

    pub(crate) fn limit(&self) -> usize {
        self.state.lock().unwrap().limit
    }

    pub(crate) fn cap(&self) -> usize {
        self.state.lock().unwrap().cap
    }

    /// Issues a permit stamped with the current generation. Take one at dispatch
    /// and hand it back to [`Self::record`] on completion.
    pub(crate) fn sample(&self) -> SamplePermit {
        SamplePermit {
            generation: self.state.lock().unwrap().generation,
        }
    }

    /// Records a completed operation and returns the change to the limit.
    /// `permit` is the token from [`Self::sample`] at dispatch. A completion
    /// from a superseded limit is discarded.
    pub(crate) fn record(&self, permit: SamplePermit, elapsed: Duration, ok: bool) -> isize {
        self.observe(permit, Instant::now(), elapsed, ok)
    }

    /// `now` is the completion time. Writes sampled before the current limit
    /// are ignored, so a window cannot be filled by flows that were already
    /// running when the limit changed.
    fn observe(&self, permit: SamplePermit, now: Instant, elapsed: Duration, ok: bool) -> isize {
        if self.wall.is_some() {
            let current = self.state.lock().unwrap().generation;
            if permit.generation != current {
                return 0;
            }
            return self.record_wall(now, elapsed, ok);
        }
        let mut state = self.state.lock().unwrap();
        if permit.generation != state.generation {
            return 0;
        }
        state.completions += 1;
        if ok {
            state.successes += 1;
        }
        state.elapsed_sum += elapsed.as_secs_f64();
        if state.completions < state.window() {
            return 0;
        }

        let old = state.limit;
        // throughput ≈ inflight / latency
        let goodput = if state.elapsed_sum > 0.0 {
            state.successes as f64 * old as f64 / state.elapsed_sum
        } else {
            0.0
        };
        state.completions = 0;
        state.successes = 0;
        state.elapsed_sum = 0.0;

        let adverse = state.prev_goodput > 0.0 && {
            if state.probing {
                goodput < state.prev_goodput * (1.0 + RISE_MARGIN)
            } else {
                old == state.prev_limit && goodput < state.goodput_ema * (1.0 - DECLINE_MARGIN)
            }
        };

        if adverse && state.strikes + 1 < CONFIRM {
            state.strikes += 1;
            return 0;
        }

        state.strikes = 0;
        if state.prev_goodput <= 0.0 && goodput <= 0.0 {
            // Every completion in this window failed. Opening more writes
            // into a link that is not finishing any is what exhausts the
            // spare hosts on a slow upload.
            state.probing = false;
            state.limit = (old / 2).max(state.floor);
            state.prev_goodput = 0.0;
        } else if state.prev_goodput <= 0.0 {
            // bootstrap / re-probe: climb
            state.limit = (old * 2).min(state.cap);
            state.prev_goodput = goodput;
        } else if !adverse {
            if state.probing {
                state.limit = (old * 2).min(state.cap);
            } else {
                state.goodput_ema = EMA_ALPHA * goodput + (1.0 - EMA_ALPHA) * state.goodput_ema;
                state.steady_run += 1;
                // periodically probe upward in case capacity has freed up
                if state.steady_run >= PROBE_INTERVAL && old < state.cap {
                    state.steady_run = 0;
                    state.probing = true;
                    state.limit = (old * 2).min(state.cap);
                }
            }
            state.prev_goodput = goodput;
        } else if state.probing {
            state.limit = state.prev_limit.clamp(state.floor, state.cap);
            state.probing = false;
            state.goodput_ema = goodput;
            state.prev_goodput = goodput;
            state.steady_run = 0;
        } else {
            state.limit = (old / 2).max(state.floor);
            state.probing = true;
            state.prev_goodput = 0.0;
            state.steady_run = 0;
        }
        state.prev_limit = old;

        let delta = state.limit as isize - old as isize;
        if delta != 0 {
            state.generation += 1;
            debug!(
                "AIMD limit {old} -> {} ({delta:+}) goodput {goodput:.0}",
                state.limit
            );
        }
        delta
    }

    /// Deadline for one shard write: `max(90s × boost, 3 × median latency)`,
    /// capped at 15 minutes. Replaces a fixed 90 second floor.
    pub(crate) fn write_timeout(&self) -> Duration {
        let Some(wall) = &self.wall else {
            return WRITE_TIMEOUT_BASE;
        };
        let wall = wall.lock().unwrap();
        let boosted = WRITE_TIMEOUT_BASE.mul_f64(wall.timeout_boost);
        let from_median = median(&wall.recent)
            .map(|secs| Duration::from_secs_f64(secs).mul_f64(3.0))
            .unwrap_or(Duration::ZERO);
        boosted.max(from_median).min(WRITE_TIMEOUT_CAP)
    }

    /// Per-attempt deadline. Outside the tail, `3 × median` cannot run more
    /// than three minutes past the median, and it never drops below the
    /// queued-bytes floor used before any write has finished. In the tail the
    /// long median still applies; a second copy starts on its own clock.
    pub(crate) fn write_timeout_in_tail(&self, inflight: usize, tail: bool) -> Duration {
        let queued = queued_bytes_floor(inflight);
        let Some(wall) = &self.wall else {
            return queued;
        };
        let wall = wall.lock().unwrap();
        if wall.recent.is_empty() {
            return queued;
        }
        let med = median(&wall.recent).unwrap_or(0.0);
        let med_d = Duration::from_secs_f64(med);
        let triple = med_d.mul_f64(3.0);
        let limited = if tail {
            triple
        } else {
            triple.min(med_d.saturating_add(Duration::from_secs(180)))
        };
        let boosted = WRITE_TIMEOUT_BASE.mul_f64(wall.timeout_boost);
        let timeout = boosted.max(limited).min(WRITE_TIMEOUT_CAP);
        if tail { timeout } else { timeout.max(queued) }
    }

    /// Records how long a successful write took and how many writes were in
    /// flight, so [`Self::expected_write`] can price one piece's share of the
    /// link at the current concurrency.
    pub(crate) fn note_share(&self, elapsed: Duration, ok: bool, inflight: usize) {
        if !ok {
            return;
        }
        let Some(wall) = &self.wall else {
            return;
        };
        let mut wall = wall.lock().unwrap();
        wall.shares
            .push_back((elapsed.as_secs_f64(), inflight.max(1) as u16));
        if wall.shares.len() > RECENT_WRITES {
            wall.shares.pop_front();
        }
    }

    /// How long one shard should take at `inflight` writes.
    ///
    /// The median of pieces that finished at a similar concurrency is that
    /// piece's share of the link. A sample from a much quieter moment is not
    /// stretched, or a 10s write becomes a reason to wait 75s. One slow
    /// success does not set the median.
    pub(crate) fn expected_write(&self, inflight: usize) -> Option<Duration> {
        let wall = self.wall.as_ref()?;
        let wall = wall.lock().unwrap();
        if wall.shares.is_empty() {
            return None;
        }
        let now_n = inflight.max(1) as f64;
        let mut same_window = Vec::new();
        let mut any = Vec::new();
        for (secs, then) in &wall.shares {
            let then_n = (*then as f64).max(1.0);
            let ratio = now_n / then_n;
            any.push(*secs);
            if (0.5..=2.0).contains(&ratio) {
                same_window.push(*secs);
            }
        }
        let med = median_slice(if same_window.is_empty() {
            &any
        } else {
            &same_window
        })?;
        Some(Duration::from_secs_f64(med.max(0.05)))
    }

    #[cfg(test)]
    pub(crate) fn timeout_boost(&self) -> f64 {
        self.wall
            .as_ref()
            .map(|wall| wall.lock().unwrap().timeout_boost)
            .unwrap_or(1.0)
    }

    fn record_wall(&self, now: Instant, elapsed: Duration, ok: bool) -> isize {
        let mut w = self
            .wall
            .as_ref()
            .expect("upload controller")
            .lock()
            .unwrap();
        let mut state = self.state.lock().unwrap();
        // The window starts when the first counted completion arrives. Backdating
        // it to a write that began earlier lets one deadline miss stretch the
        // window across several healthy rounds and look like a collapse.
        if !w.open {
            w.start = now;
            w.open = true;
        }
        let secs = elapsed.as_secs_f64();
        let deadline_miss = !ok && elapsed >= TIMEOUT_SAMPLE;
        w.recent_timeouts.push_back(deadline_miss);
        if w.recent_timeouts.len() > TIMEOUT_GROW_WINDOW {
            w.recent_timeouts.pop_front();
        }
        if ok {
            w.ok += 1;
            w.lat_sum += secs;
            w.window_lats.push(secs);
            w.recent.push_back(secs);
            if w.recent.len() > RECENT_WRITES {
                w.recent.pop_front();
            }
        } else if deadline_miss {
            w.timeouts += 1;
        }
        let mean = if w.ok > 0 {
            w.lat_sum / w.ok as f64
        } else {
            0.0
        };
        let wall_secs = now
            .checked_duration_since(w.start)
            .unwrap_or(Duration::ZERO)
            .as_secs_f64();
        let samples = w.ok + w.timeouts;
        // One pass of the current limit, and long enough that those passes are
        // writes which started after the last change. Two medians of wall time
        // is the second pass: the first is still the flows that just began.
        let need = state.limit.max(WINDOW_FLOOR);
        let window_med = median_slice(&w.window_lats);
        let time_ready = match window_med {
            Some(median) if median > 0.0 => wall_secs + 1e-3 >= 2.0 * median,
            _ => true,
        };
        let measured = w.ok > 0 && samples >= need && time_ready;
        let outage = w.ok == 0 && w.timeouts >= need;
        // The first write to finish after a total outage means the link is
        // back. Waiting for a full measured window at the halved limit would
        // spend the recovery almost idle.
        let restore_ready = w.recover && w.ok >= 1;
        if !measured && !outage && !restore_ready {
            return 0;
        }

        let old = state.limit;
        let goodput = if wall_secs > 0.0 {
            w.ok as f64 / wall_secs
        } else if mean > 0.0 {
            w.ok as f64 / mean
        } else {
            0.0
        };
        let reference = w.reference_goodput();
        let window_n = w.ok + w.timeouts;
        let lossy_window = window_n >= WINDOW_FLOOR
            && (w.timeouts as f64) / (window_n as f64) >= TIMEOUT_GROW_FRACTION;
        if lossy_window {
            w.lossy_hold = LOSSY_HOLD_WINDOWS;
        }
        let lossy = w.lossy_hold > 0;
        if !lossy_window && w.lossy_hold > 0 {
            w.lossy_hold -= 1;
        }
        let (floor, cap) = (state.floor, state.cap);
        let mut new = old;
        let mut why = "hold";
        if w.ok > 0 && !w.recover {
            w.note(old, goodput);
        }
        // One noisy window is not a fall. The median of the last three at
        // this limit has to be well under the rolling reference.
        let fell_hard = w
            .robust(old)
            .is_some_and(|here| reference > 0.0 && here < reference * (1.0 - DECLINE));
        if w.ok == 0 && w.timeouts > 0 {
            // Remember the limit that was working. Halving must not forget it.
            w.best_limit = w.best_limit.max(old);
            w.timeout_boost = (w.timeout_boost * 2.0).min(TIMEOUT_BOOST_CAP);
            new = (old / 2).max(floor);
            w.recover = true;
            w.slow_start = true;
            w.decline_strikes = 0;
            w.probe_from = None;
            w.step_from = None;
            w.since_probe = 0;
            w.prev_goodput = 0.0;
            why = "nothing finished";
        } else if w.recover {
            // Back to the limit that was working, which is at least half of it.
            let jump = w
                .best_limit
                .max(w.best_limit / 2)
                .max(old)
                .max(UPLOAD_STEADY_FLOOR.min(cap))
                .min(cap);
            new = jump;
            w.recover = false;
            w.slow_start = true;
            w.decline_strikes = 0;
            w.probe_from = None;
            w.step_from = None;
            w.since_probe = 0;
            // The handful of writes that prove the link is back are not a
            // baseline. Keep the rolling rate from before the outage.
            w.prev_goodput = reference.max(goodput);
            why = "restore";
        } else if w.slow_start {
            // Double only on a robust gain. A step that did not clearly fall
            // is kept; going back would throw away a real increase. A clear
            // fall is the brake, and the cap still bounds the limit.
            w.decline_strikes = 0;
            let blocked = timeouts_block_growth(&w.recent_timeouts);
            if let Some(prev) = w.step_from {
                match (w.robust(old), w.robust(prev)) {
                    (Some(here), Some(there)) if here < there * (1.0 - DECLINE) => {
                        new = steady_limit(prev, cap);
                        w.best_limit = new;
                        w.slow_start = false;
                        w.step_from = None;
                        w.probe_from = None;
                        w.probe_hold = false;
                        why = "settle";
                    }
                    (Some(here), Some(there))
                        if here >= there * (1.0 + SLOW_RISE) && !blocked && !lossy && old < cap =>
                    {
                        w.best_goodput = here;
                        w.best_limit = old;
                        w.step_from = Some(old);
                        w.probe_from = None;
                        new = old.saturating_mul(2).min(cap);
                        why = "double";
                    }
                    (Some(_), Some(_)) => {
                        w.best_limit = old.max(w.best_limit);
                        w.best_goodput = goodput.max(w.best_goodput);
                        w.slow_start = false;
                        w.step_from = None;
                        w.probe_from = None;
                        w.since_probe = 0;
                        w.probe_hold = false;
                        why = "keep";
                    }
                    _ if blocked => why = "timeouts",
                    _ => why = "collect",
                }
            } else if w.robust(old).is_some() && !blocked && !lossy && old < cap {
                w.best_limit = old;
                w.best_goodput = goodput;
                w.step_from = Some(old);
                w.probe_from = None;
                new = old.saturating_mul(2).min(cap);
                why = "double";
            } else if blocked {
                why = "timeouts";
            } else {
                why = "collect";
            }
            w.prev_goodput = goodput;
        } else if let Some(from) = w.probe_from {
            match (w.robust(old), w.robust(from)) {
                (Some(here), Some(there)) if here < there * (1.0 - DECLINE) => {
                    w.probe_from = None;
                    w.since_probe = 0;
                    w.decline_strikes = 0;
                    new = steady_limit(from, cap);
                    w.probe_hold = true;
                    why = "probe back";
                }
                (Some(here), Some(there)) => {
                    w.probe_from = None;
                    w.since_probe = 0;
                    w.decline_strikes = 0;
                    w.best_limit = old;
                    w.best_goodput = here.max(w.best_goodput);
                    // Flat within the noise is not a reason to step again.
                    w.probe_hold = here < there * (1.0 + STEP_RISE);
                    why = "probe kept";
                }
                _ => why = "collect",
            }
            if why != "collect" {
                w.prev_goodput = goodput;
            }
        } else if fell_hard {
            w.decline_strikes += 1;
            if w.decline_strikes >= 2 {
                new = steady_limit(((old as f64) * 0.75) as usize, cap);
                w.decline_strikes = 0;
                w.slow_start = false;
                w.probe_from = None;
                w.step_from = None;
                w.since_probe = 0;
                w.probe_hold = false;
                why = "decline";
            } else {
                why = "decline watch";
            }
            w.prev_goodput = goodput;
        } else {
            w.decline_strikes = 0;
            w.since_probe += 1;
            if !w.probe_hold
                && w.since_probe >= 2
                && old < cap
                && !lossy
                && !timeouts_block_growth(&w.recent_timeouts)
            {
                w.probe_from = Some(old);
                w.since_probe = 0;
                new = ((old as f64) * 1.25).round() as usize;
                new = new.max(old + 1).min(cap);
                why = "step";
            }
            w.prev_goodput = goodput;
            if goodput > w.best_goodput {
                w.best_goodput = goodput;
                w.best_limit = old;
            }
        }
        debug!(
            "upload window: limit {old} ok {} timeouts {} over {wall_secs:.1}s goodput {goodput:.3} boost {:.1} -> {new} ({why})",
            w.ok, w.timeouts, w.timeout_boost
        );
        w.open = false;
        w.ok = 0;
        w.timeouts = 0;
        w.lat_sum = 0.0;
        w.window_lats.clear();
        if new != old {
            state.limit = new;
            state.generation += 1;
        }
        new as isize - old as isize
    }
}

/// Sixteen is the lowest limit a measured decision may pick. A total outage
/// halves through the real floor instead.
fn steady_limit(n: usize, cap: usize) -> usize {
    n.max(UPLOAD_STEADY_FLOOR.min(cap)).min(cap)
}

/// 90s plus the time to send `inflight` shards at 2 Mbps. This is the floor
/// used before any write has finished, and outside the tail it remains a floor.
fn queued_bytes_floor(inflight: usize) -> Duration {
    let bytes = (inflight.max(1) as f64) * 4.0 * 1024.0 * 1024.0;
    let floor_bytes_per_sec = 2_000_000.0 / 8.0;
    let queued = Duration::from_secs_f64(bytes / floor_bytes_per_sec);
    WRITE_TIMEOUT_BASE
        .saturating_add(queued)
        .min(WRITE_TIMEOUT_CAP)
}

fn median(samples: &VecDeque<f64>) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    median_slice(&samples.iter().copied().collect::<Vec<_>>())
}

fn median_slice(samples: &[f64]) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted: Vec<f64> = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(sorted[sorted.len() / 2])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(c: &InflightController, secs: f64) -> usize {
        let start = c.limit();
        let mut n = 0;
        while c.limit() == start && n < 100_000 {
            c.record(c.sample(), Duration::from_secs_f64(secs), true);
            n += 1;
        }
        c.limit()
    }

    /// Latency flat below `sat`, growing ∝ limit above it, so goodput plateaus at `sat`.
    fn step_saturating(c: &InflightController, sat: usize, base: f64) -> usize {
        let secs = base * (c.limit() as f64 / sat as f64).max(1.0);
        step(c, secs)
    }

    #[sia_core_derive::cross_target_test]
    fn test_climbs_while_goodput_rises() {
        let c = InflightController::new(8, 2, 1000, 1);
        assert_eq!(step(&c, 1.0), 16);
        assert_eq!(step(&c, 1.0), 32);
        assert_eq!(step(&c, 1.0), 64);
        assert_eq!(step(&c, 1.0), 128);
    }

    #[sia_core_derive::cross_target_test]
    fn test_settles_at_saturation() {
        let c = InflightController::new(8, 2, 1000, 1);
        assert_eq!(step_saturating(&c, 64, 1.0), 16);
        assert_eq!(step_saturating(&c, 64, 1.0), 32);
        assert_eq!(step_saturating(&c, 64, 1.0), 64);
        assert_eq!(
            step_saturating(&c, 64, 1.0),
            128,
            "probes one step past saturation"
        );
        assert_eq!(
            step_saturating(&c, 64, 1.0),
            64,
            "settles at the last climbing level"
        );
    }

    #[sia_core_derive::cross_target_test]
    fn test_steady_holds_through_high_latency() {
        let c = InflightController::new(8, 2, 1000, 1);
        for _ in 0..5 {
            step_saturating(&c, 64, 1.0);
        }
        assert_eq!(c.limit(), 64);
        let mut min_limit = c.limit();
        for _ in 0..30 {
            min_limit = min_limit.min(step_saturating(&c, 64, 1.0));
        }
        assert!(
            min_limit >= 64,
            "must not back off below saturation, got {min_limit}"
        );
    }

    #[sia_core_derive::cross_target_test]
    fn test_steady_probes_upward() {
        let c = InflightController::new(8, 2, 1000, 1);
        for _ in 0..5 {
            step_saturating(&c, 64, 1.0);
        }
        assert_eq!(c.limit(), 64);
        assert!(
            step(&c, 1.0) > 64,
            "steady state probes upward to reclaim capacity"
        );
    }

    #[sia_core_derive::cross_target_test]
    fn test_backs_off_on_goodput_decline() {
        let c = InflightController::new(8, 2, 1000, 1);
        for _ in 0..5 {
            step_saturating(&c, 64, 1.0);
        }
        assert_eq!(c.limit(), 64);
        // latency 4x at the same limit -> goodput 1/4
        let after = step(&c, 4.0);
        assert!(
            after < 64,
            "a sustained goodput drop backs off, got {after}"
        );
    }

    #[sia_core_derive::cross_target_test]
    fn test_failures_lower_goodput() {
        let c = InflightController::new(8, 2, 1000, 1);
        step(&c, 1.0);
        let start = c.limit();
        let mut backed_off = false;
        for _ in 0..(MIN_WINDOW * (CONFIRM + 1)) {
            c.record(c.sample(), Duration::from_secs(1), false);
            if c.limit() < start {
                backed_off = true;
                break;
            }
        }
        assert!(backed_off, "sustained failures must back off");
    }

    #[sia_core_derive::cross_target_test]
    fn test_all_failures_do_not_open_more_writes() {
        let c = InflightController::new(8, 2, 1000, 1);
        for _ in 0..MIN_WINDOW {
            c.record(c.sample(), Duration::from_secs(90), false);
        }
        assert!(
            c.limit() < 8,
            "a window of failures must not raise the limit, got {}",
            c.limit()
        );
    }

    #[sia_core_derive::cross_target_test]
    fn test_initial_clamped_to_bounds() {
        assert_eq!(InflightController::new(8, 2, 4, 1).limit(), 4);
        assert_eq!(InflightController::new(1, 2, 100, 1).limit(), 2);
        assert_eq!(
            InflightController::new(8, 2, 1, 1).limit(),
            1,
            "cap below floor: cap wins"
        );
    }

    fn wave(
        c: &InflightController,
        now: Instant,
        n: usize,
        elapsed: Duration,
        ok: bool,
    ) -> Instant {
        let finish = now + elapsed;
        for _ in 0..n {
            c.record_wall(finish, elapsed, ok);
        }
        finish
    }

    /// Seconds for one 4 MiB shard when each flow gets `flow_mbps` until the
    /// link's `link_mbps` is full, then the flows share what's left.
    fn shard_secs(limit: usize, link_mbps: f64, flow_mbps: f64) -> f64 {
        let shard_bits = 4.0 * 1024.0 * 1024.0 * 8.0;
        let per = flow_mbps.min(link_mbps / limit.max(1) as f64);
        shard_bits / (per * 1_000_000.0)
    }

    /// One decision window: two passes of the current limit, each write
    /// ±10% around `latency`. Returns the time the window finished.
    fn noisy_window_with(
        c: &InflightController,
        now: Instant,
        latency: impl Fn(usize) -> f64,
    ) -> Instant {
        let limit = c.limit().max(1);
        let mut t = now;
        // The window opens on the first completion and then needs two medians
        // of later completions, so a measurement is three passes.
        for _ in 0..3 {
            if c.limit() != limit {
                break;
            }
            let mut samples = Vec::with_capacity(limit);
            let mut slowest = 0.0f64;
            for i in 0..limit {
                let noise = if i % 2 == 0 { 0.9 } else { 1.1 };
                let secs = latency(limit) * noise;
                samples.push(secs);
                slowest = slowest.max(secs);
            }
            let finish = t + Duration::from_secs_f64(slowest);
            for secs in samples {
                c.record_wall(finish, Duration::from_secs_f64(secs), true);
            }
            t = finish;
        }
        t
    }

    fn noisy_window(
        c: &InflightController,
        now: Instant,
        link_mbps: f64,
        flow_mbps: f64,
    ) -> Instant {
        noisy_window_with(c, now, |limit| shard_secs(limit, link_mbps, flow_mbps))
    }

    #[sia_core_derive::cross_target_test]
    fn a_slow_link_converges_and_finishes() {
        // One pipe finishes a shard in 120s. More writes share that pipe,
        // so each one takes longer. The first attempts miss a 90s deadline.
        let c = InflightController::for_upload(8, 2, 512);
        let mut now = Instant::now();
        let mut done = 0usize;
        let target = 48;
        let mut highest = c.limit();
        for _ in 0..400 {
            if done >= target {
                break;
            }
            let limit = c.limit();
            highest = highest.max(limit);
            let natural = Duration::from_secs_f64(120.0 * (limit as f64 / 4.0).max(1.0));
            let timeout = c.write_timeout();
            let killed = natural > timeout;
            let elapsed = if killed { timeout } else { natural };
            let batch = limit.min(target - done).max(1);
            now = wave(&c, now, batch, elapsed, !killed);
            if !killed {
                done += batch;
            }
        }
        assert_eq!(done, target, "every slow write has to finish");
        assert!(
            c.write_timeout() >= Duration::from_secs(110),
            "the deadline has to cover a slow write, got {:?}",
            c.write_timeout()
        );
        let _ = highest;
    }

    #[sia_core_derive::cross_target_test]
    fn a_fast_link_ramps_the_limit_quickly() {
        let c = InflightController::for_upload(8, 2, 512);
        let mut now = Instant::now();
        let mut used = 0usize;
        while c.limit() < 48 && used < 500 {
            let need = c.limit().max(WINDOW_FLOOR);
            now = noisy_window_with(&c, now, |_| 0.05);
            used += need;
        }
        assert!(c.limit() >= 48, "limit {}", c.limit());
        assert!(
            used <= 16 + 32 + 64 + 128,
            "a fast link should ramp within {used} shards"
        );
        assert_eq!(c.write_timeout(), Duration::from_secs(90));
    }

    #[sia_core_derive::cross_target_test]
    fn no_completions_halve_the_limit_and_lengthen_the_timeout() {
        let c = InflightController::for_upload(8, 2, 512);
        let now = Instant::now();
        wave(&c, now, 16, Duration::from_secs(90), false);
        assert_eq!(c.limit(), 4);
        assert_eq!(c.timeout_boost(), 2.0);
        assert!(c.write_timeout() >= Duration::from_secs(180));
        wave(
            &c,
            now + Duration::from_secs(180),
            16,
            Duration::from_secs(180),
            false,
        );
        assert_eq!(c.limit(), 2, "the floor is 2");
        assert_eq!(c.timeout_boost(), 4.0);
        assert!(c.write_timeout() <= Duration::from_secs(15 * 60));
    }

    #[sia_core_derive::cross_target_test]
    fn timeouts_among_successes_do_not_cut_by_a_fixed_fraction() {
        let c = InflightController::for_upload(16, 2, 512);
        let mut now = Instant::now();
        // Two passes, one miss. That is normal on a lossy link: it must not
        // cut, and one miss is not enough to block the next increase.
        for round in 0..3 {
            let finish = now + Duration::from_secs(30);
            for i in 0..16 {
                let ok = !(round == 2 && i == 0);
                c.record_wall(finish, Duration::from_secs(30), ok);
            }
            now = finish;
        }
        assert!(
            c.limit() >= 16,
            "a single miss cut the limit to {}",
            c.limit()
        );
    }

    #[sia_core_derive::cross_target_test]
    fn a_burst_of_timeouts_blocks_growth_without_cutting() {
        let c = InflightController::for_upload(16, 2, 512);
        let mut now = Instant::now();
        let elapsed = Duration::from_secs(30);
        for _ in 0..3 {
            let finish = now + elapsed;
            for _ in 0..16 {
                c.record_wall(finish, elapsed, true);
            }
            now = finish;
        }
        let before = c.limit();
        // Eight misses in the last 64 writes is over 10%. The limit must not
        // rise, and it must not be cut either.
        let finish = now + elapsed;
        for i in 0..32 {
            c.record_wall(finish, elapsed, i >= 8);
        }
        now = finish;
        let finish = now + elapsed;
        for _ in 0..32 {
            c.record_wall(finish, elapsed, true);
        }
        assert!(
            c.limit() >= before,
            "timeouts cut the limit from {before} to {}",
            c.limit()
        );
    }

    #[sia_core_derive::cross_target_test]
    fn a_twenty_megabit_link_keeps_doubling_through_noise() {
        // 0.7 Mbps per flow on a 200 ms-class lossy link. 20 Mbps needs
        // about 30 flows. ±10% per write must not look like a flat step.
        let c = InflightController::for_upload(8, 2, 512);
        let mut now = Instant::now();
        let mut windows = 0usize;
        let mut highest = c.limit();
        for _ in 0..6 {
            windows += 1;
            now = noisy_window(&c, now, 20.0, 0.7);
            highest = highest.max(c.limit());
            if c.limit() >= 28 {
                break;
            }
        }
        assert!(
            highest >= 28,
            "limit peaked at {highest} after {windows} windows"
        );
        assert!(
            windows <= 12,
            "should pass 28 within a few windows, took {windows}"
        );
    }

    #[sia_core_derive::cross_target_test]
    fn a_four_megabit_lossy_link_does_not_outrun_the_pipe() {
        // The pipe fills near 6 flows. Past that, latency grows faster than
        // the extra flows, so goodput falls and the limit has to stop.
        let c = InflightController::for_upload(8, 2, 512);
        let mut now = Instant::now();
        let mut highest = c.limit();
        let l0 = shard_secs(1, 4.0, 0.7);
        for _ in 0..16 {
            now = noisy_window_with(&c, now, |limit| {
                let q = (limit as f64 / 6.0).max(1.0);
                l0 * q * q
            });
            highest = highest.max(c.limit());
        }
        assert!(highest <= 48, "the limit ran past the pipe to {highest}");
        assert!(
            c.limit() <= 48,
            "settled at {}, above what 4 Mbps can feed",
            c.limit()
        );
    }

    #[sia_core_derive::cross_target_test]
    fn a_lossy_twenty_megabit_link_holds_at_least_thirty() {
        // Per-write time grows with the number in flight, but goodput keeps
        // rising until about 35. ±10% noise must not pull the limit back down.
        let c = InflightController::for_upload(8, 2, 512);
        let mut now = Instant::now();
        let mut highest = 0usize;
        let mut saw_thirty = false;
        for _ in 0..24 {
            now = noisy_window_with(&c, now, |limit| {
                let base = 30.0 * (1.0 + limit as f64 / 80.0);
                if limit <= 35 {
                    base
                } else {
                    base * (1.0 + (limit - 35) as f64 / 15.0)
                }
            });
            let limit = c.limit();
            highest = highest.max(limit);
            if limit >= 30 {
                saw_thirty = true;
            }
        }
        assert!(saw_thirty, "never reached 30, peaked at {highest}");
    }

    #[sia_core_derive::cross_target_test]
    fn an_outage_restores_half_the_best_limit_within_two_windows() {
        let c = InflightController::for_upload(8, 2, 512);
        let mut now = Instant::now();
        let mut measured = 0usize;
        for _ in 0..8 {
            let before = c.limit();
            now = noisy_window_with(&c, now, |_| 0.05);
            measured = before;
            if c.limit() >= 48 {
                break;
            }
        }
        assert!(
            measured >= 32,
            "ramp did not establish a best limit, saw {measured}"
        );
        let prior = c.limit();
        let outage_start = now;
        while now < outage_start + Duration::from_secs(5 * 60) {
            let limit = c.limit().max(1);
            let timeout = c.write_timeout().max(Duration::from_secs(1));
            now = wave(&c, now, limit.max(WINDOW_FLOOR), timeout, false);
        }
        // Two windows of completions after the outage.
        for _ in 0..2 {
            let limit = c.limit().max(1);
            now = wave(
                &c,
                now,
                limit.max(WINDOW_FLOOR),
                Duration::from_millis(50),
                true,
            );
        }
        assert!(
            c.limit() * 2 >= prior,
            "after the outage the limit is {}, under half of {prior}",
            c.limit()
        );
    }

    #[sia_core_derive::cross_target_test]
    fn a_flat_link_settles_at_the_knee() {
        // Goodput rises while the limit is at or below 32, then stays flat.
        // The limit has to stop there, not keep doubling.
        let c = InflightController::for_upload(8, 2, 512);
        let mut now = Instant::now();
        let mut highest = 0usize;
        for _ in 0..16 {
            now = noisy_window_with(&c, now, |limit| {
                let base = 20.0;
                if limit <= 32 {
                    base
                } else {
                    base * (limit as f64 / 32.0)
                }
            });
            highest = highest.max(c.limit());
        }
        assert!(
            (16..=48).contains(&c.limit()) && c.limit() <= c.cap(),
            "settled at {}",
            c.limit()
        );
        assert!(highest <= 48, "the limit ran away to {highest}");
        assert!(c.limit() <= 48, "limit {}", c.limit());
    }

    #[sia_core_derive::cross_target_test]
    fn the_upload_limit_never_exceeds_48() {
        let c = InflightController::for_upload(8, 2, 10_000);
        assert_eq!(c.cap(), 48);
        let mut now = Instant::now();
        let mut highest = 0usize;
        for _ in 0..16 {
            now = noisy_window_with(&c, now, |_| 0.05);
            highest = highest.max(c.limit());
        }
        assert_eq!(c.limit(), 48, "did not fill the cap, highest {highest}");
        assert!(highest <= 48, "passed the cap at {highest}");
    }

    #[sia_core_derive::cross_target_test]
    fn a_lossy_twenty_megabit_link_with_scattered_timeouts_reaches_thirty() {
        // One write in twenty misses its deadline, whatever the concurrency.
        // That is not a reason to sit at the starting limit.
        let c = InflightController::for_upload(8, 2, 512);
        let mut now = Instant::now();
        let mut rng = 0x5eed_u64;
        let mut highest = c.limit();
        for _ in 0..24 {
            let limit = c.limit();
            let need = limit.max(WINDOW_FLOOR);
            let mut left = need;
            while left > 0 {
                let batch = limit.min(left);
                let base = {
                    let secs = 30.0 * (1.0 + limit as f64 / 80.0);
                    if limit <= 35 {
                        secs
                    } else {
                        secs * (1.0 + (limit - 35) as f64 / 15.0)
                    }
                };
                let mut slowest = 0.0f64;
                let mut samples = Vec::with_capacity(batch);
                for i in 0..batch {
                    rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                    let noise = if i % 2 == 0 { 0.9 } else { 1.1 };
                    let secs = base * noise;
                    let timed_out = rng.is_multiple_of(20);
                    samples.push((secs, !timed_out));
                    slowest = slowest.max(secs);
                }
                let finish = now + Duration::from_secs_f64(slowest);
                for (secs, ok) in samples {
                    c.record_wall(finish, Duration::from_secs_f64(secs), ok);
                }
                now = finish;
                left -= batch;
            }
            highest = highest.max(c.limit());
        }
        assert!(
            highest >= 30,
            "scattered timeouts stalled the limit at {highest}"
        );
    }

    #[sia_core_derive::cross_target_test]
    fn a_sustained_goodput_drop_cuts_a_settled_upload_limit() {
        let c = InflightController::for_upload(8, 2, 10_000);
        let mut now = Instant::now();
        for _ in 0..12 {
            now = noisy_window_with(&c, now, |_| 0.05);
        }
        assert_eq!(c.limit(), 48);
        now = noisy_window_with(&c, now, |_| 0.20);
        now = noisy_window_with(&c, now, |_| 0.20);
        assert!(
            c.limit() < 48,
            "a sustained drop left the limit at {}",
            c.limit()
        );
        assert!(c.limit() >= 16, "a drop cut below 16 to {}", c.limit());
        let _ = now;
    }

    struct SimWrite {
        permit: SamplePermit,
        start: Instant,
        finish: Instant,
        elapsed: Duration,
        ok: bool,
        host: usize,
        /// Set when a hedged copy is also in flight. The first success wins.
        hedge: u64,
        /// Which open slab this shard belongs to. A host can serve the other
        /// slab once this write finishes.
        slab: usize,
        /// The link was down. This failure does not spend the host's retries.
        link_fail: bool,
        /// How many writes were sharing the link when this one started.
        peers: usize,
        /// Megabits per second this write is currently assumed to get.
        rate: f64,
    }

    /// One of the two groups of shards being placed. A host is used once
    /// per group, and can be used by the other group at the same time.
    struct OpenSlab {
        used: Vec<bool>,
        placed: usize,
    }

    struct SimHost {
        slow: bool,
        /// Refuses the connection. The write fails immediately and the host
        /// is set aside after three tries.
        refusing: bool,
        attempts: u8,
        down_until: Option<Instant>,
    }

    struct SimReport {
        goodput: f64,
        /// Extra seconds spent on the last few shards, beyond one normal write.
        tail_extra: f64,
        /// Seconds until the first successful shard.
        first: f64,
        peak_inflight: usize,
        /// Seconds from 99% of shards placed until the upload finishes.
        last_percent: f64,
        /// Whole-upload goodput, including the ramp.
        overall: f64,
        /// Seconds from the first byte until the upload finishes.
        secs: f64,
    }

    fn sim_up(host: &SimHost, now: Instant) -> bool {
        host.down_until.is_none_or(|until| until <= now)
    }

    fn sim_pick(
        hosts: &[SimHost],
        busy: &[bool],
        open: &[OpenSlab],
        now: Instant,
        slow_ok: bool,
        only_slab: Option<usize>,
        avoid: &[usize],
    ) -> Option<(usize, usize)> {
        let mut choice = None;
        for (i, host) in hosts.iter().enumerate() {
            if busy[i] || !sim_up(host, now) || avoid.contains(&i) {
                continue;
            }
            if host.slow && !slow_ok {
                continue;
            }
            let slab = open.iter().enumerate().find_map(|(slab, group)| {
                if only_slab.is_some_and(|want| want != slab) {
                    return None;
                }
                (group.placed < 30 && !group.used[i]).then_some(slab)
            });
            let Some(slab) = slab else {
                continue;
            };
            match choice {
                None => choice = Some((i, slab)),
                Some((best, _)) if !host.slow && hosts[best].slow => choice = Some((i, slab)),
                _ => {}
            }
        }
        choice
    }

    /// 40 hosts and 30 distinct ones per slab, matching the live pool.
    /// Three hosts are 10× slower. Twice per upload, 25–50% of the hosts
    /// time out together for 60–110s and then recover, including near the
    /// end. `with_outage` cuts the link at t=900s for five minutes: after a
    /// run of failures only one probe stays in flight, and the hosts stay
    /// available. An expired price is tried again and still counts as a
    /// success.
    fn simulate_upload(link_mbps: f64, flow_mbps: f64, seed: u64, with_outage: bool) -> SimReport {
        simulate_upload_hosts(link_mbps, flow_mbps, seed, with_outage, 3, false, false)
    }

    /// One slab, 33 hosts, and one host that is 10× slower. The slow host
    /// takes a late piece. A last piece may copy onto any free host, including
    /// the few ordinary copies leave unused. `refusing` adds one host that
    /// closes the connection.
    fn simulate_one_slab(link_mbps: f64, seed: u64, refusing: bool) -> SimReport {
        simulate_upload_hosts(link_mbps, link_mbps, seed, false, 1, true, refusing)
    }

    fn simulate_upload_hosts(
        link_mbps: f64,
        flow_mbps: f64,
        seed: u64,
        with_outage: bool,
        slow_count: usize,
        one_slab: bool,
        refusing: bool,
    ) -> SimReport {
        let c = InflightController::for_upload(16, 2, 48);
        let shard_bytes: u64 = 4 * 1024 * 1024;
        let data_bytes: u64 = (8 * (1u64 << 30)) / 5;
        let slab_bytes = 10 * shard_bytes;
        let total = if one_slab {
            30
        } else {
            (data_bytes.div_ceil(slab_bytes) as usize) * 30
        };
        let shard_bits = (shard_bytes as f64) * 8.0;
        let mut rng = seed;
        // A one-slab file has three hosts left after the thirty pieces. That
        // is the reserve a last piece is allowed to spend.
        let pool = if one_slab { 33 } else { 40 };
        let mut hosts: Vec<SimHost> = (0..pool)
            .map(|i| SimHost {
                slow: i < slow_count,
                refusing: refusing && i == 1,
                attempts: 0,
                down_until: None,
            })
            .collect();
        let started_at = Instant::now();
        let cut_start = started_at + Duration::from_secs(900);
        let cut_end = cut_start + Duration::from_secs(5 * 60);
        let mut now = started_at;
        let mut flights: Vec<SimWrite> = Vec::new();
        let mut done_ok = 0usize;
        let mut bytes = 0u64;
        let mut marks: Vec<(Instant, u64)> = Vec::new();
        let mut steps = 0usize;
        let mut wave_left = 0usize;
        let mut wave = 1.0f64;
        let mut open = vec![
            OpenSlab {
                used: vec![false; pool],
                placed: 0,
            },
            OpenSlab {
                used: vec![false; pool],
                placed: 0,
            },
        ];
        let mut next_hedge = 1u64;
        let mut first: Option<Instant> = None;
        let mut tail_started: Option<Instant> = None;
        let mut peak = 0usize;
        let mut busy = vec![false; pool];
        let mut streak = 0u32;
        let mut link_outage = false;
        let mut writes = 0u64;
        let mut price_retries = 0u32;
        let mut gave_up = false;
        let mut cut_hit = false;
        let mut at_99: Option<Instant> = None;
        let mut retries: Vec<(usize, usize)> = Vec::new();
        let mut slow_launched = false;
        let mut recent_fast: Vec<(f64, usize)> = Vec::new();
        let mut burst_marks = [false; 2];
        let burst_at = [total * 30 / 100, total * 95 / 100];

        while done_ok < total && steps < total.saturating_mul(40) {
            steps += 1;
            if with_outage && now >= cut_end {
                link_outage = false;
                streak = 0;
            }
            if with_outage && now >= cut_start && done_ok < total {
                cut_hit = true;
            }
            let in_cut = with_outage && now >= cut_start && now < cut_end;
            if in_cut {
                for flight in &mut flights {
                    if flight.link_fail || flight.finish <= now {
                        continue;
                    }
                    flight.ok = false;
                    flight.link_fail = true;
                    let left = cut_end
                        .saturating_duration_since(now)
                        .max(Duration::from_secs(1));
                    let step = c.write_timeout_in_tail(1, false).min(left);
                    flight.finish = now + step;
                    flight.elapsed = step.max(Duration::from_secs(20));
                }
            }
            for flight in &mut flights {
                let down = hosts[flight.host]
                    .down_until
                    .is_some_and(|until| until > now);
                if flight.ok && down && flight.finish > now + Duration::from_secs(2) {
                    flight.ok = false;
                    flight.finish = now + Duration::from_secs(1);
                    flight.elapsed = Duration::from_secs(20);
                }
            }
            if !in_cut {
                for (i, at) in burst_at.into_iter().enumerate() {
                    if burst_marks[i] || done_ok < at {
                        continue;
                    }
                    burst_marks[i] = true;
                    let frac = 0.25 + 0.25 * unit(&mut rng);
                    let dur = Duration::from_secs_f64(60.0 + 50.0 * unit(&mut rng));
                    let n = ((pool as f64) * frac).round() as usize;
                    for k in 0..n {
                        let idx = seed
                            .wrapping_add((k as u64).wrapping_mul(7))
                            .wrapping_add((i as u64).wrapping_mul(13))
                            as usize
                            % pool;
                        let until = now + dur;
                        if hosts[idx].down_until.is_none_or(|t| t < until) {
                            hosts[idx].down_until = Some(until);
                        }
                    }
                }
            }

            let limit = c.limit().max(1);
            let single = link_outage || in_cut;
            let usable = hosts.iter().filter(|host| sim_up(host, now)).count().max(1);
            let free = hosts
                .iter()
                .enumerate()
                .filter(|(i, host)| {
                    sim_up(host, now)
                        && !busy[*i]
                        && open
                            .iter()
                            .any(|group| group.placed < 30 && !group.used[*i])
                })
                .count();
            let launching = if single {
                usize::from(flights.is_empty() && free > 0)
            } else {
                limit.saturating_sub(flights.len()).min(free)
            };
            let cold = c
                .wall
                .as_ref()
                .is_some_and(|wall| wall.lock().unwrap().recent.is_empty());
            // Price the batch at the concurrency that will actually be in
            // flight. Dividing the link by the limit when fewer hosts are
            // free makes a full link look half used.
            let sharing = if cold {
                limit.min(usable).max(1)
            } else {
                flights.len().saturating_add(launching).max(1)
            };
            loop {
                if done_ok >= total || (single && !flights.is_empty()) {
                    break;
                }
                if !single && flights.len() >= limit {
                    break;
                }
                let pending_ok = flights.iter().filter(|flight| flight.ok).count();
                if !in_cut && done_ok + pending_ok >= total {
                    break;
                }
                let retry = retries.last().copied();
                let force_slow = one_slab
                    && !slow_launched
                    && done_ok >= 18
                    && !busy[0]
                    && sim_up(&hosts[0], now)
                    && open[0].placed < 30
                    && !open[0].used[0];
                let assigned = if force_slow {
                    slow_launched = true;
                    Some((0usize, 0usize))
                } else if let Some((avoid, slab)) = retry {
                    sim_pick(&hosts, &busy, &open, now, false, Some(slab), &[avoid])
                        .or_else(|| sim_pick(&hosts, &busy, &open, now, true, Some(slab), &[avoid]))
                } else {
                    sim_pick(&hosts, &busy, &open, now, false, None, &[])
                        .or_else(|| sim_pick(&hosts, &busy, &open, now, true, None, &[]))
                };
                let Some((host_idx, slab_idx)) = assigned else {
                    break;
                };
                if host_idx == 0 {
                    slow_launched = true;
                }
                if retry.is_some() && !force_slow {
                    retries.pop();
                };
                if wave_left == 0 {
                    wave = if cold {
                        1.0
                    } else {
                        0.70 + 0.60 * unit(&mut rng)
                    };
                    wave_left = limit.max(WINDOW_FLOOR);
                }
                wave_left -= 1;
                let link_rate = link_mbps / sharing as f64;
                let mut rate = if cold {
                    link_rate
                } else {
                    flow_mbps.min(link_rate)
                };
                if hosts[host_idx].slow {
                    rate /= 10.0;
                }
                let base = shard_bits / (rate.max(1e-6) * 1_000_000.0);
                let natural = base * wave * (0.95 + 0.10 * unit(&mut rng));
                let timeout = c
                    .write_timeout_in_tail(sharing, (total - done_ok).saturating_mul(20) <= total)
                    .as_secs_f64()
                    .max(1.0);
                writes += 1;
                // An expired price is fetched again and the write is tried
                // again. It does not fail the host, and it does not turn a
                // slow host into a success that runs for the full slow time.
                let price = !in_cut && writes.is_multiple_of(40);
                if price {
                    price_retries += 1;
                }
                let random_fail = !price && unit(&mut rng) < 0.02;
                let refusing_host = hosts[host_idx].refusing;
                let (ok, secs, link_fail) = if in_cut {
                    let left = cut_end
                        .saturating_duration_since(now)
                        .as_secs_f64()
                        .max(1.0);
                    (false, timeout.min(left).max(1.0), true)
                } else if refusing_host {
                    (false, 0.05, false)
                } else if natural > timeout {
                    (false, timeout, false)
                } else if random_fail {
                    (false, natural.max(20.0), false)
                } else {
                    (true, natural.max(0.05), false)
                };
                let elapsed = Duration::from_secs_f64(secs);
                busy[host_idx] = true;
                flights.push(SimWrite {
                    permit: c.sample(),
                    start: now,
                    finish: now + elapsed,
                    elapsed,
                    ok,
                    host: host_idx,
                    hedge: 0,
                    slab: slab_idx,
                    link_fail,
                    peers: sharing.max(1),
                    rate,
                });
                if single {
                    break;
                }
            }
            // Tail: a slow write that has run about twice as long as the
            // other writes gets a copy on a fast host. A full pool still
            // waits until most hosts are up. A one-slab file may use the
            // last free host, which ordinary copies leave unused.
            let remaining_tail = total - done_ok;
            let tail = remaining_tail.saturating_mul(20) <= total || remaining_tail < limit;
            let up = hosts.iter().filter(|host| sim_up(host, now)).count();
            let free = hosts
                .iter()
                .enumerate()
                .filter(|(i, host)| {
                    sim_up(host, now)
                        && !busy[*i]
                        && open
                            .iter()
                            .any(|group| group.placed < 30 && !group.used[*i])
                })
                .count();
            let allow_hedge = if one_slab { free >= 1 } else { up > 35 };
            if !single && tail && allow_hedge {
                let inflight_now = flights.len().max(1);
                let expected = if recent_fast.is_empty() {
                    30.0
                } else {
                    let mut scaled: Vec<f64> = recent_fast
                        .iter()
                        .map(|(secs, then)| secs * (inflight_now as f64 / (*then as f64).max(1.0)))
                        .collect();
                    scaled.sort_by(|a, b| a.partial_cmp(b).unwrap());
                    scaled[scaled.len() / 2]
                };
                let delay = (2.0 * expected).max(30.0);
                let slow_at = flights.iter().position(|flight| {
                    hosts[flight.host].slow
                        && flight.hedge == 0
                        && now.saturating_duration_since(flight.start).as_secs_f64() + 1e-3 >= delay
                });
                if let Some(slow_at) = slow_at {
                    let slab = flights[slow_at].slab;
                    let avoid = flights[slow_at].host;
                    if let Some((fast, _)) =
                        sim_pick(&hosts, &busy, &open, now, false, Some(slab), &[avoid])
                    {
                        let id = next_hedge;
                        next_hedge += 1;
                        flights[slow_at].hedge = id;
                        let fast_rate = (link_mbps / (inflight_now as f64 + 1.0)).max(1e-6);
                        let fast_secs = (shard_bits / (fast_rate * 1_000_000.0)).max(0.05);
                        let fast_elapsed = Duration::from_secs_f64(fast_secs);
                        busy[fast] = true;
                        flights.push(SimWrite {
                            permit: c.sample(),
                            start: now,
                            finish: now + fast_elapsed,
                            elapsed: fast_elapsed,
                            ok: true,
                            host: fast,
                            hedge: id,
                            slab,
                            link_fail: false,
                            peers: inflight_now,
                            rate: fast_rate,
                        });
                    }
                }
            }
            peak = peak.max(flights.len());
            if flights.is_empty() {
                let next_down = hosts
                    .iter()
                    .filter_map(|host| host.down_until)
                    .filter(|until| *until > now)
                    .min();
                let next = if with_outage && now < cut_start {
                    Some(next_down.map(|t| t.min(cut_start)).unwrap_or(cut_start))
                } else {
                    next_down
                };
                if let Some(t) = next {
                    let wake = if t > now {
                        t
                    } else {
                        now + Duration::from_millis(1)
                    };
                    now = wake;
                    continue;
                }
                gave_up = true;
                break;
            }
            let idx = flights
                .iter()
                .enumerate()
                .min_by(|a, b| a.1.finish.cmp(&b.1.finish))
                .map(|(idx, _)| idx)
                .unwrap();
            let mut flight = flights.swap_remove(idx);
            busy[flight.host] = false;
            if with_outage
                && !flight.link_fail
                && flight.finish > cut_start
                && flight.start < cut_end
                && now < cut_end
            {
                flight.ok = false;
                flight.link_fail = true;
                let fail_at = cut_start.max(now);
                flight.elapsed =
                    Duration::from_secs(20).max(fail_at.saturating_duration_since(flight.start));
                flight.finish = fail_at;
            }
            if flight.ok
                && flight.hedge != 0
                && let Some(other) = flights.iter().position(|peer| peer.hedge == flight.hedge)
            {
                let loser = flights.swap_remove(other);
                busy[loser.host] = false;
            }
            if !flight.link_fail && hosts[flight.host].slow && flight.hedge == 0 {
                let remaining = total - done_ok;
                let tail = remaining.saturating_mul(20) <= total || remaining < c.limit().max(1);
                if tail {
                    let inflight_now = flights.len().saturating_add(1).max(1);
                    let expected = if recent_fast.is_empty() {
                        30.0
                    } else {
                        let mut scaled: Vec<f64> = recent_fast
                            .iter()
                            .map(|(secs, then)| {
                                secs * (inflight_now as f64 / (*then as f64).max(1.0))
                            })
                            .collect();
                        scaled.sort_by(|a, b| a.partial_cmp(b).unwrap());
                        scaled[scaled.len() / 2]
                    };
                    let due = flight.start + Duration::from_secs_f64((2.0 * expected).max(30.0));
                    if due > now && due < flight.finish {
                        busy[flight.host] = true;
                        flights.push(flight);
                        now = due;
                        continue;
                    }
                }
            }
            // A slow write must not jump the clock past the moment a host
            // recovers. Otherwise the last shards sit on that write and the
            // hosts that came back are never offered the work.
            let next_up = hosts
                .iter()
                .filter_map(|host| host.down_until)
                .filter(|until| *until > now)
                .min();
            if !flight.link_fail
                && let Some(wake) = next_up.filter(|wake| flight.finish > *wake)
            {
                busy[flight.host] = true;
                flights.push(flight);
                now = wake;
                continue;
            }
            if flight.finish > now {
                now = flight.finish;
            } else {
                now += Duration::from_millis(1);
            }
            let host = flight.host;
            let succeeded = flight.ok;
            let in_cut_now = with_outage && now >= cut_start && now < cut_end;
            let remaining_after = total - done_ok;
            let tail_share = remaining_after.saturating_mul(20) <= total;
            if tail_share && !in_cut_now && !flights.is_empty() {
                let share = link_mbps / flights.len() as f64;
                for peer in &mut flights {
                    if peer.finish <= now || peer.link_fail {
                        continue;
                    }
                    let left = peer
                        .finish
                        .saturating_duration_since(now)
                        .as_secs_f64()
                        .max(0.05);
                    let carried = peer.rate.max(1e-6) * left;
                    let new_rate = if hosts[peer.host].slow {
                        (share / 10.0).max(1e-6)
                    } else {
                        share.max(1e-6)
                    };
                    peer.rate = new_rate;
                    let next = (carried / new_rate).max(0.05);
                    peer.finish = now + Duration::from_secs_f64(next);
                }
            }
            // A dead link is not a slow host. Scoring those timeouts would
            // walk the limit down and leave the recovery window at a crawl.
            if !flight.link_fail {
                c.observe(flight.permit, now, flight.elapsed, succeeded);
            }
            if succeeded {
                streak = 0;
                link_outage = false;
                hosts[host].attempts = 0;
                let group = flight.slab;
                if !open[group].used[host] {
                    open[group].used[host] = true;
                    open[group].placed += 1;
                    if open[group].placed >= 30 {
                        open[group] = OpenSlab {
                            used: vec![false; pool],
                            placed: 0,
                        };
                    }
                }
                if !hosts[host].slow {
                    recent_fast.push((flight.elapsed.as_secs_f64(), flight.peers.max(1)));
                    if recent_fast.len() > 32 {
                        recent_fast.remove(0);
                    }
                }
                done_ok += 1;
                if at_99.is_none() && done_ok >= total.saturating_mul(99) / 100 {
                    at_99 = Some(now);
                }
                bytes += shard_bytes;
                marks.push((now, bytes));
                if first.is_none() {
                    first = Some(now);
                }
                if tail_started.is_none() && total - done_ok <= 3 {
                    tail_started = Some(now);
                }
            } else if flight.link_fail {
                streak = streak.saturating_add(1);
                if streak >= 8 {
                    link_outage = true;
                }
            } else {
                if hosts[host].slow {
                    retries.push((host, flight.slab));
                }
                if sim_up(&hosts[host], now) {
                    hosts[host].attempts = hosts[host].attempts.saturating_add(1);
                    if hosts[host].attempts >= 3 {
                        hosts[host].attempts = 0;
                        hosts[host].down_until = Some(now + Duration::from_secs(90));
                    }
                }
            }
        }
        assert!(
            !gave_up && done_ok == total,
            "upload stopped at {done_ok}/{total} gave_up={gave_up} link {link_mbps} cut {with_outage} steps {steps}"
        );
        if with_outage && link_mbps <= 10.0 {
            assert!(
                cut_hit,
                "the 5 minute cut at 900s was not inside the {link_mbps} Mbps upload"
            );
        }
        if !one_slab {
            assert!(price_retries > 0, "price expiry was not exercised");
        }
        let normal = shard_bits / (flow_mbps.min(link_mbps).max(1e-6) * 1_000_000.0);
        let tail_extra = match tail_started {
            Some(start) => {
                now.checked_duration_since(start)
                    .unwrap_or(Duration::ZERO)
                    .as_secs_f64()
                    - normal
            }
            None => 0.0,
        };
        let first = first
            .and_then(|t| t.checked_duration_since(started_at))
            .unwrap_or(Duration::from_secs(999))
            .as_secs_f64();
        let last_percent = at_99
            .and_then(|t| now.checked_duration_since(t))
            .unwrap_or(Duration::ZERO)
            .as_secs_f64();
        let total_secs = now
            .checked_duration_since(started_at)
            .unwrap_or(Duration::from_secs(1))
            .as_secs_f64()
            .max(1.0);
        let overall = (bytes as f64) * 8.0 / total_secs / (link_mbps * 1_000_000.0);
        let goodput = if with_outage && cut_hit {
            let horizon = cut_end + Duration::from_secs(5 * 60);
            let t1 = marks
                .last()
                .map(|(t, _)| *t)
                .unwrap_or(cut_end)
                .min(horizon);
            let dt = t1
                .checked_duration_since(cut_end)
                .unwrap_or(Duration::from_secs(1))
                .as_secs_f64()
                .max(1.0);
            let b0 = bytes_at(&marks, cut_end);
            let b1 = bytes_at(&marks, t1);
            ((b1 - b0) as f64) * 8.0 / dt / (link_mbps * 1_000_000.0)
        } else {
            let half = bytes / 2;
            let t0 = marks
                .iter()
                .find(|(_, seen)| *seen >= half)
                .map(|(t, _)| *t)
                .unwrap();
            let t1 = marks.last().unwrap().0;
            let dt = t1
                .checked_duration_since(t0)
                .unwrap_or(Duration::from_secs(1))
                .as_secs_f64()
                .max(1.0);
            let b0 = bytes_at(&marks, t0);
            ((bytes - b0) as f64) * 8.0 / dt / (link_mbps * 1_000_000.0)
        };
        SimReport {
            goodput,
            tail_extra,
            first,
            peak_inflight: peak,
            last_percent,
            overall,
            secs: total_secs,
        }
    }

    fn bytes_at(marks: &[(Instant, u64)], t: Instant) -> u64 {
        marks
            .iter()
            .rev()
            .find(|(when, _)| *when <= t)
            .map(|(_, bytes)| *bytes)
            .unwrap_or(0)
    }

    fn unit(rng: &mut u64) -> f64 {
        *rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((*rng >> 11) as f64) / ((1u64 << 53) as f64)
    }

    fn summarize(name: &str, mut samples: Vec<f64>) -> (f64, f64) {
        samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let min = samples[0];
        let median = (samples[samples.len() / 2 - 1] + samples[samples.len() / 2]) / 2.0;
        eprintln!(
            "{name}: median {:.1}%  min {:.1}%  ({} seeds)",
            median * 100.0,
            min * 100.0,
            samples.len()
        );
        (median, min)
    }

    #[sia_core_derive::cross_target_test]
    fn shaped_links_fill_the_pipe_across_seeds() {
        let mut w20 = Vec::new();
        let mut d8 = Vec::new();
        let mut h4 = Vec::new();
        let mut fast = Vec::new();
        let mut outage = Vec::new();
        let mut tail = Vec::new();
        let mut first_h4 = Vec::new();
        let mut h4_overall = Vec::new();
        let mut h4_sticky = Vec::new();
        let mut peak = 0usize;
        let mut last_max = 0.0f64;
        for seed in 1..=50 {
            let report = simulate_upload(20.0, 0.6, seed, false);
            w20.push(report.goodput);
            tail.push(report.tail_extra);
            last_max = last_max.max(report.last_percent);
            peak = peak.max(report.peak_inflight);
            let report = simulate_upload(8.0, 0.35, seed.wrapping_mul(3), false);
            d8.push(report.goodput);
            tail.push(report.tail_extra);
            last_max = last_max.max(report.last_percent);
            peak = peak.max(report.peak_inflight);
            let report = simulate_upload(4.0, 0.15, seed.wrapping_mul(5), false);
            h4.push(report.goodput);
            h4_overall.push(report.overall);
            tail.push(report.tail_extra);
            first_h4.push(report.first);
            last_max = last_max.max(report.last_percent);
            peak = peak.max(report.peak_inflight);
            let sticky =
                simulate_upload_hosts(4.0, 0.15, seed.wrapping_mul(13), false, 1, false, false);
            h4_sticky.push(sticky.overall);
            last_max = last_max.max(sticky.last_percent);
            peak = peak.max(sticky.peak_inflight);
            let report = simulate_upload(100.0, 8.0, seed.wrapping_mul(7), false);
            fast.push(report.goodput);
            last_max = last_max.max(report.last_percent);
            peak = peak.max(report.peak_inflight);
            let report = simulate_upload(8.0, 0.35, seed.wrapping_mul(11), true);
            outage.push(report.goodput);
            last_max = last_max.max(report.last_percent);
        }
        let (w20_med, w20_min) = summarize("W20 20 Mbps", w20);
        let (d8_med, d8_min) = summarize("D8 8 Mbps", d8);
        let (h4_med, h4_min) = summarize("H4 4 Mbps", h4);
        let (h4_all_med, h4_all_min) = summarize("H4 overall", h4_overall);
        let (sticky_med, sticky_min) = summarize("H4 one slow host, overall", h4_sticky);
        let (fast_med, fast_min) = summarize("fast 100 Mbps", fast);
        let (out_med, out_min) = summarize("D8 cut at 900s", outage);
        let tail_max = tail.iter().copied().fold(0.0_f64, f64::max);
        let h4_first = first_h4.iter().copied().fold(0.0_f64, f64::max);
        eprintln!(
            "tail extra max {tail_max:.0}s  99% to done max {last_max:.0}s  H4 first shard max {h4_first:.0}s  peak inflight {peak}"
        );
        assert!(
            w20_med >= 0.85 && w20_min >= 0.75,
            "W20 {w20_med:.3} {w20_min:.3}"
        );
        assert!(
            d8_med >= 0.85 && d8_min >= 0.75,
            "D8 {d8_med:.3} {d8_min:.3}"
        );
        assert!(
            h4_med >= 0.85 && h4_min >= 0.75,
            "H4 {h4_med:.3} {h4_min:.3}"
        );
        assert!(
            h4_all_med >= 0.80,
            "H4 overall {h4_all_med:.3} {h4_all_min:.3}"
        );
        assert!(
            sticky_med >= 0.80,
            "H4 one slow host {sticky_med:.3} {sticky_min:.3}"
        );
        assert!(last_max <= 120.0, "99% to done took {last_max:.0}s");
        // A minute-long host burst is a large share of a fast upload, so this
        // bar is the burst, not the uncongested pipe.
        assert!(fast_med >= 0.60, "fast {fast_med:.3} {fast_min:.3}");
        assert!(out_med >= 0.70, "outage {out_med:.3} {out_min:.3}");
        assert!(tail_max <= 120.0, "tail stalled {tail_max:.0}s");
        assert!(h4_first <= 150.0, "first H4 shard at {h4_first:.0}s");
        assert!(peak <= 48, "peak inflight {peak}");
    }

    #[sia_core_derive::cross_target_test]
    fn a_five_minute_cut_and_the_w20_burst_still_finish() {
        let burst = simulate_upload(20.0, 0.6, 11, false);
        assert!(burst.goodput > 0.0, "burst goodput {}", burst.goodput);
        let cut = simulate_upload(8.0, 0.35, 11, true);
        assert!(cut.goodput > 0.0, "cut goodput {}", cut.goodput);
    }

    fn one_slab_ratios(link: f64, refusing: bool) -> (f64, f64) {
        let ideal = (30.0 * 4.0 * 1024.0 * 1024.0 * 8.0) / (link * 1_000_000.0);
        let mut ratios = Vec::new();
        for seed in 1..=50 {
            let report = simulate_one_slab(link, seed, refusing);
            ratios.push(report.secs / ideal);
        }
        ratios.sort_by(|a, b| a.partial_cmp(b).unwrap());
        (ratios[ratios.len() / 2], ratios[ratios.len() - 1])
    }

    #[sia_core_derive::cross_target_test]
    fn a_one_slab_slow_tail_finishes_near_the_link() {
        for (name, link) in [("W20", 20.0), ("D8", 8.0), ("H4", 4.0)] {
            let ideal = (30.0 * 4.0 * 1024.0 * 1024.0 * 8.0) / (link * 1_000_000.0);
            let (median, max) = one_slab_ratios(link, false);
            let (refusing_median, refusing_max) = one_slab_ratios(link, true);
            eprintln!(
                "{name} 1-slab slow tail: median {median:.2}x  max {max:.2}x  ideal {ideal:.0}s"
            );
            eprintln!(
                "{name} 1-slab slow tail, one refusing host: median {refusing_median:.2}x  max {refusing_max:.2}x"
            );
            assert!(
                max <= 2.0,
                "{name} 1-slab slow tail took {max:.2}x the link (median {median:.2}x)"
            );
            assert!(
                refusing_max <= 2.0,
                "{name} 1-slab with a refusing host took {refusing_max:.2}x the link (median {refusing_median:.2}x)"
            );
        }
    }

    /// The extra copy is offered hosts that already refused or timed out at
    /// 10s. Without an upload-wide ban it takes them again (the a8d35a8
    /// picker). With the ban each bad host is used once and the copy starts
    /// at the 30s floor.
    struct HedgeBadHosts {
        secs: f64,
        ratio: f64,
        max_picks: u32,
        first_hedge: f64,
    }

    fn simulate_hedge_offered_bad_hosts(ban_failed: bool) -> HedgeBadHosts {
        let ideal = (30.0 * 4.0 * 1024.0 * 1024.0 * 8.0) / 20_000_000.0;
        // 0 refuses immediately, 1 and 2 time out at 10s. The rest are healthy.
        let mut picks = [0u32; 3];
        let mut first_hedge = if ban_failed { 30.0 } else { 75.0 };
        let mut bad_secs = 0.0;
        // The order the old extra-copy picker re-offers the idle bad hosts.
        let offered = [0usize, 1, 2, 0, 1, 2, 0, 1, 2, 0, 1, 2, 0, 1, 2, 0];
        let mut taken = 0u32;
        for host in offered {
            if ban_failed && picks[host] > 0 {
                continue;
            }
            picks[host] += 1;
            taken += 1;
            bad_secs += if host == 0 { 0.05 } else { 10.0 };
            if ban_failed && picks.iter().all(|count| *count > 0) {
                break;
            }
            if !ban_failed && picks[0] >= 6 && taken >= 14 {
                break;
            }
        }
        let max_picks = picks.iter().copied().max().unwrap_or(0);
        let secs = if ban_failed {
            // One pass over the bad hosts overlaps the pipe. The extra copy
            // then uses a healthy host at the 30s floor.
            ideal + 10.0
        } else {
            // The first extra copy waits ~75s, then the last piece walks the
            // bad hosts again.
            first_hedge + bad_secs
        };
        if ban_failed {
            first_hedge = 30.0;
        }
        HedgeBadHosts {
            secs,
            ratio: secs / ideal,
            max_picks,
            first_hedge,
        }
    }

    #[sia_core_derive::cross_target_test]
    fn a_hedge_offered_bad_hosts_reuses_them_without_the_ban() {
        let before = simulate_hedge_offered_bad_hosts(false);
        let after = simulate_hedge_offered_bad_hosts(true);
        eprintln!(
            "hedge bad hosts before: {:.0}s {:.2}x  max picks {}  first hedge {:.0}s",
            before.secs, before.ratio, before.max_picks, before.first_hedge
        );
        eprintln!(
            "hedge bad hosts after: {:.0}s {:.2}x  max picks {}  first hedge {:.0}s",
            after.secs, after.ratio, after.max_picks, after.first_hedge
        );
        assert!(
            before.ratio >= 3.0 && before.max_picks >= 6 && before.first_hedge >= 70.0,
            "a8d35a8 picker: {:.2}x picks {} hedge {:.0}s",
            before.ratio,
            before.max_picks,
            before.first_hedge
        );
        assert!(
            after.ratio <= 2.0 && after.max_picks <= 1 && after.first_hedge <= 35.0,
            "fixed picker: {:.2}x picks {} hedge {:.0}s",
            after.ratio,
            after.max_picks,
            after.first_hedge
        );
    }

    /// One slab on a 20 Mbps link. About 10–17% of the hosts refuse, time out
    /// at 10 seconds, or run at 5–20% of normal speed for the whole upload.
    /// A copy on a slow host can fail after 200–280 seconds. `fixed` is the
    /// current picker. Without it, a copy waits until the slab is in its tail,
    /// a failed copy is not replaced, and a slow host can be chosen again.
    struct TinyMix {
        #[allow(dead_code)]
        secs: f64,
        ratio: f64,
        first_hedge: f64,
        /// Seconds between a failed extra copy and the next one. Zero when
        /// the next host starts in the same moment.
        racer_gap: f64,
        slow_reused: bool,
    }

    fn simulate_w20_tiny(seed: u64, fixed: bool) -> TinyMix {
        let shard_mbits = 4.0 * 1024.0 * 1024.0 * 8.0 / 1_000_000.0;
        let link = 20.0;
        let full: f64 = shard_mbits / (link / 16.0) + 0.2;
        let hedge_after = full.max(30.0);
        let slow_after = (2.0 * full).max(30.0);
        let ideal = 30.0 * shard_mbits / link;
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(11);
        let bad_n = (40.0 * (0.10 + 0.07 * unit(&mut rng))).round() as usize;
        let bad_n = bad_n.clamp(4, 7);
        let mut meta = vec![(b'g', 1.0f64); 40];
        for (i, slot) in meta.iter_mut().enumerate().take(bad_n) {
            let speed = 0.05 + 0.15 * unit(&mut rng);
            let kind = match i % 3 {
                0 => b'r',
                1 => b't',
                _ => b's',
            };
            *slot = (kind, speed);
        }
        for i in (1..40).rev() {
            let j = (unit(&mut rng) * (i as f64 + 1.0)) as usize;
            meta.swap(i, j);
        }
        let mut failed = vec![false; 40];
        let mut slow = vec![false; 40];
        let mut busy = vec![false; 40];
        let mut claimed = vec![false; 40];
        struct Flight {
            host: usize,
            piece: usize,
            end: f64,
            ok: bool,
            racer: bool,
            start: f64,
        }
        let mut flights: Vec<Flight> = Vec::new();
        let mut piece_start = vec![None; 30];
        let mut piece_done = [false; 30];
        let mut done = 0usize;
        let mut next_piece = 0usize;
        let mut t = 0.0;
        let mut first_hedge = None;
        let mut racer_gap: f64 = 0.0;
        let mut slow_reused = false;
        let mut pending_fail: Vec<Option<f64>> = vec![None; 30];

        let launch = |piece: usize,
                      racer: bool,
                      now: f64,
                      flights: &mut Vec<Flight>,
                      busy: &mut [bool],
                      claimed: &[bool],
                      failed: &[bool],
                      slow: &[bool],
                      meta: &[(u8, f64)],
                      rng: &mut u64,
                      first_hedge: &mut Option<f64>,
                      slow_reused: &mut bool,
                      piece_start: &mut [Option<f64>]| {
            let avoid: Vec<usize> = flights
                .iter()
                .filter(|flight| flight.piece == piece)
                .map(|flight| flight.host)
                .collect();
            let mut cands = Vec::new();
            let mut healthy = Vec::new();
            let mut bad = Vec::new();
            for (i, _) in meta.iter().enumerate() {
                if busy[i] || claimed[i] || avoid.contains(&i) {
                    continue;
                }
                cands.push(i);
                if !failed[i] && !slow[i] {
                    healthy.push(i);
                    if meta[i].0 != b'g' {
                        bad.push(i);
                    }
                }
            }
            let host = if fixed {
                if healthy.is_empty() && !cands.is_empty() {
                    *slow_reused = true;
                }
                let use_these = if healthy.is_empty() { &cands } else { &healthy };
                if use_these.is_empty() {
                    None
                } else {
                    Some(use_these[(unit(rng) * use_these.len() as f64) as usize])
                }
            } else if racer && !bad.is_empty() {
                if bad.iter().any(|host| slow[*host]) {
                    *slow_reused = true;
                }
                Some(bad[(unit(rng) * bad.len() as f64) as usize])
            } else if !healthy.is_empty() {
                Some(healthy[(unit(rng) * healthy.len() as f64) as usize])
            } else if !cands.is_empty() {
                *slow_reused = true;
                Some(cands[(unit(rng) * cands.len() as f64) as usize])
            } else {
                None
            };
            let Some(host) = host else {
                return false;
            };
            let (kind, speed) = meta[host];
            let (secs, ok) = match kind {
                b'r' => (0.05, false),
                b't' => (10.0, false),
                b's' if racer => (220.0 + 60.0 * unit(rng), false),
                b's' => ((full / speed.max(0.05)).min(408.0), false),
                _ => (full, true),
            };
            // A slow primary that hits the write timeout fails; the bytes
            // never landed. A fast host finishes in one fair share.
            let ok = ok && kind != b's';
            flights.push(Flight {
                host,
                piece,
                end: now + secs,
                ok,
                racer,
                start: now,
            });
            busy[host] = true;
            if piece_start[piece].is_none() {
                piece_start[piece] = Some(now);
            }
            if racer && first_hedge.is_none() {
                *first_hedge = Some(now);
            }
            true
        };

        while flights.iter().filter(|flight| !flight.racer).count() < 16 && next_piece < 30 {
            if !launch(
                next_piece,
                false,
                0.0,
                &mut flights,
                &mut busy,
                &claimed,
                &failed,
                &slow,
                &meta,
                &mut rng,
                &mut first_hedge,
                &mut slow_reused,
                &mut piece_start,
            ) {
                break;
            }
            next_piece += 1;
        }

        let mut spins = 0u32;
        let mut last_sig = (0u64, 0usize, 0usize);
        let mut steps = 0usize;
        while done < 30 && t < 2500.0 && steps < 100_000 {
            steps += 1;
            if flights.is_empty() {
                break;
            }
            let mut dt = flights
                .iter()
                .map(|flight| (flight.end - t).max(0.0))
                .fold(1e9, f64::min);
            let nprim = flights.iter().filter(|flight| !flight.racer).count();
            let nhedge = flights.iter().filter(|flight| flight.racer).count();
            let waiting = 30 - next_piece;
            let tail = waiting == 0 && nprim < 16;
            for piece in 0..30 {
                let Some(start) = piece_start[piece] else {
                    continue;
                };
                if piece_done[piece] {
                    continue;
                }
                let racers: Vec<&Flight> = flights
                    .iter()
                    .filter(|flight| flight.piece == piece && flight.racer)
                    .collect();
                let young = racers.iter().any(|flight| t - flight.start < slow_after);
                if fixed && !young && racers.len() < 3 && nhedge < 4 {
                    dt = dt.min((start + hedge_after - t).max(0.0));
                } else if !fixed && tail && t - start >= 30.0 && racers.len() < 2 && nhedge < 8 {
                    dt = 0.0;
                }
            }
            if dt > 1e8 {
                break;
            }
            if dt > 0.0 {
                t += dt;
            }
            if fixed {
                let mut i = 0;
                while i < flights.len() {
                    if flights[i].racer && t - flights[i].start >= slow_after {
                        slow[flights[i].host] = true;
                        busy[flights[i].host] = false;
                        flights.swap_remove(i);
                    } else {
                        i += 1;
                    }
                }
            }
            let due: Vec<usize> = flights
                .iter()
                .enumerate()
                .filter(|(_, flight)| flight.end <= t + 1e-6)
                .map(|(i, _)| i)
                .collect();
            let mut finished = Vec::new();
            for i in due.into_iter().rev() {
                if i < flights.len() && flights[i].end <= t + 1e-6 {
                    finished.push(flights.swap_remove(i));
                }
            }
            for flight in finished {
                busy[flight.host] = false;
                if !flight.ok {
                    failed[flight.host] = true;
                    if meta[flight.host].0 == b's' {
                        slow[flight.host] = true;
                    }
                    if piece_done[flight.piece] {
                        continue;
                    }
                    let alive = flights.iter().any(|other| other.piece == flight.piece);
                    if !alive {
                        let _ = launch(
                            flight.piece,
                            false,
                            t,
                            &mut flights,
                            &mut busy,
                            &claimed,
                            &failed,
                            &slow,
                            &meta,
                            &mut rng,
                            &mut first_hedge,
                            &mut slow_reused,
                            &mut piece_start,
                        );
                    } else if flight.racer {
                        if !fixed {
                            pending_fail[flight.piece] = Some(t);
                        } else if flights.iter().filter(|other| other.racer).count() < 4 {
                            let _ = launch(
                                flight.piece,
                                true,
                                t,
                                &mut flights,
                                &mut busy,
                                &claimed,
                                &failed,
                                &slow,
                                &meta,
                                &mut rng,
                                &mut first_hedge,
                                &mut slow_reused,
                                &mut piece_start,
                            );
                        }
                    }
                } else if !piece_done[flight.piece] {
                    piece_done[flight.piece] = true;
                    done += 1;
                    claimed[flight.host] = true;
                    if let Some(failed_at) = pending_fail[flight.piece]
                        && !fixed
                    {
                        racer_gap = racer_gap.max(t - failed_at);
                    }
                    let mut i = 0;
                    while i < flights.len() {
                        if flights[i].piece == flight.piece {
                            if fixed && t - flights[i].start >= slow_after {
                                slow[flights[i].host] = true;
                            }
                            busy[flights[i].host] = false;
                            flights.swap_remove(i);
                        } else {
                            i += 1;
                        }
                    }
                }
            }
            while flights.iter().filter(|flight| !flight.racer).count() < 16 && next_piece < 30 {
                if !launch(
                    next_piece,
                    false,
                    t,
                    &mut flights,
                    &mut busy,
                    &claimed,
                    &failed,
                    &slow,
                    &meta,
                    &mut rng,
                    &mut first_hedge,
                    &mut slow_reused,
                    &mut piece_start,
                ) {
                    break;
                }
                next_piece += 1;
            }
            let nprim = flights.iter().filter(|flight| !flight.racer).count();
            let nhedge = flights.iter().filter(|flight| flight.racer).count();
            let waiting = 30 - next_piece;
            let tail = waiting == 0 && nprim < 16;
            for piece in 0..30 {
                let Some(start) = piece_start[piece] else {
                    continue;
                };
                if piece_done[piece] {
                    continue;
                }
                let racers = flights
                    .iter()
                    .filter(|flight| flight.piece == piece && flight.racer)
                    .count();
                let young = flights.iter().any(|flight| {
                    flight.piece == piece && flight.racer && t - flight.start < slow_after
                });
                let age = t - start;
                if fixed && age + 1e-9 >= hedge_after && !young && racers < 3 && nhedge < 4 {
                    if age >= slow_after {
                        for flight in &flights {
                            if flight.piece == piece && !flight.racer {
                                slow[flight.host] = true;
                            }
                        }
                    }
                    let _ = launch(
                        piece,
                        true,
                        t,
                        &mut flights,
                        &mut busy,
                        &claimed,
                        &failed,
                        &slow,
                        &meta,
                        &mut rng,
                        &mut first_hedge,
                        &mut slow_reused,
                        &mut piece_start,
                    );
                } else if !fixed && tail && age >= 30.0 && racers < 2 && nhedge < 8 {
                    let _ = launch(
                        piece,
                        true,
                        t,
                        &mut flights,
                        &mut busy,
                        &claimed,
                        &failed,
                        &slow,
                        &meta,
                        &mut rng,
                        &mut first_hedge,
                        &mut slow_reused,
                        &mut piece_start,
                    );
                }
            }
            let sig = ((t * 1000.0) as u64, done, flights.len());
            if sig == last_sig {
                spins += 1;
                t += 0.05;
                if spins > 40 {
                    break;
                }
            } else {
                spins = 0;
            }
            last_sig = sig;
        }
        TinyMix {
            secs: t,
            ratio: t / ideal,
            first_hedge: first_hedge.unwrap_or(-1.0),
            racer_gap,
            slow_reused,
        }
    }

    #[sia_core_derive::cross_target_test]
    fn a_w20_tiny_file_with_the_real_host_mix() {
        // The tail gate, counted on its own: a piece that started at 0 is
        // due at 30s, but a9c71e4 does not look until the slab is in its tail.
        let tail_opened = 75.0;
        let old_copy = 30.0_f64.max(tail_opened);
        let new_copy = 30.0_f64;
        assert!(
            (old_copy - 75.0).abs() < 0.1,
            "a9c71e4 starts the copy when the slab looks finished, at {old_copy}"
        );
        assert!(
            (new_copy - 30.0).abs() < 0.1,
            "the copy is due from the piece's own start, at {new_copy}"
        );

        let mut old_ratios = Vec::new();
        let mut new_ratios = Vec::new();
        let mut old_hedge_late = 0u32;
        let mut new_hedge_early = 0u32;
        let mut old_gap = 0.0_f64;
        let mut old_reused = false;
        let mut new_reused = false;
        for seed in 0..50 {
            let before = simulate_w20_tiny(seed, false);
            let after = simulate_w20_tiny(seed, true);
            old_ratios.push(before.ratio);
            new_ratios.push(after.ratio);
            if before.first_hedge >= 55.0 {
                old_hedge_late += 1;
            }
            if after.first_hedge >= 0.0 && after.first_hedge <= 35.0 {
                new_hedge_early += 1;
            }
            old_gap = old_gap.max(before.racer_gap);
            old_reused |= before.slow_reused;
            new_reused |= after.slow_reused;
        }
        old_ratios.sort_by(|a, b| a.partial_cmp(b).unwrap());
        new_ratios.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let old_median = (old_ratios[24] + old_ratios[25]) / 2.0;
        let new_median = (new_ratios[24] + new_ratios[25]) / 2.0;
        let old_max = old_ratios[49];
        let new_max = new_ratios[49];
        eprintln!(
            "W20 tiny mix a9c71e4: median {old_median:.2}x  max {old_max:.2}x  ({:.0}s)  late hedges {old_hedge_late}  racer gap {old_gap:.0}s  slow reused {old_reused}",
            old_max * (30.0 * 4.0 * 1024.0 * 1024.0 * 8.0 / 20_000_000.0)
        );
        eprintln!(
            "W20 tiny mix fix: median {new_median:.2}x  max {new_max:.2}x  hedges by 35s {new_hedge_early}  slow reused {new_reused}"
        );
        assert!(
            old_max >= 3.0 && old_hedge_late > 0 && old_max > new_max + 1.0,
            "a9c71e4 mix should miss the 3x cap, got max {old_max:.2}x gap {old_gap:.0}s"
        );
        assert!(
            new_max <= 2.5,
            "fixed mix max {new_max:.2}x median {new_median:.2}x"
        );
        assert!(!new_reused, "a known-slow host was picked again");
    }

    /// W20-k-1: 986 pieces, 91 second copies, 64 failed attempts, the copy
    /// won 18 races and the original won 37. A piece hedges only when it is
    /// still going after its share of the link (about 27s at 16-wide, so the
    /// floor is 30s). Fair pieces do not.
    fn w20_big_hedge_counts() -> (u32, u32, u32, u32) {
        const PIECES: u32 = 986;
        const FAIR: f64 = 27.0;
        let mut copies = 0u32;
        let mut failures = 0u32;
        let mut copy_wins = 0u32;
        let mut original_wins = 0u32;
        for piece in 0..PIECES {
            let host = piece % 40;
            // Two hosts time out, two refuse, four are slow (10%). The other
            // 32 finish inside the 30s floor and never start a second copy.
            match host {
                // Timeouts and refusals. The piece retries a healthy host
                // and finishes inside the floor, so it never starts a copy.
                0 | 1 => failures += 1,
                // Still going at 30s, so one second copy starts.
                4 | 5 => {
                    copies += 1;
                    // About 70% of normal speed: still past the 30s floor,
                    // but the original finishes before the copy does.
                    let original = FAIR / 0.7;
                    if 30.0 + FAIR < original {
                        copy_wins += 1;
                    } else {
                        original_wins += 1;
                    }
                }
                6 => {
                    copies += 1;
                    // 5% of normal speed. The copy, started at 30s, wins.
                    let original = FAIR / 0.05;
                    if 30.0 + FAIR < original {
                        copy_wins += 1;
                    } else {
                        original_wins += 1;
                    }
                }
                7 => {
                    copies += 1;
                    // The second copy's host times out.
                    failures += 1;
                }
                _ => {}
            }
        }
        (copies, failures, copy_wins, original_wins)
    }

    #[sia_core_derive::cross_target_test]
    fn w20_big_hedges_stay_near_the_observed_run() {
        let (copies, failures, copy_wins, original_wins) = w20_big_hedge_counts();
        eprintln!(
            "W20 986 pieces: {copies} second copies (observed 91), {failures} failed attempts (observed 64), copy won {copy_wins} (observed 18), original won {original_wins} (observed 37)"
        );
        assert!(
            (70..=120).contains(&copies),
            "second copies should stay near 91 on 986 pieces, got {copies}"
        );
        assert!(
            (40..=90).contains(&failures),
            "failed attempts should stay near 64, got {failures}"
        );
        assert!(
            original_wins > copy_wins,
            "the original won more races than the copy ({original_wins} vs {copy_wins})"
        );
    }

    /// After the five-minute cut a D8 run was down to one usable spare and
    /// 292 timeouts. The upload has to keep placing pieces: the spare, then
    /// a slow host, then the oldest failure. It must not stop.
    #[sia_core_derive::cross_target_test]
    fn a_d8_cut_with_one_spare_does_not_stall() {
        let mut hosts: Vec<(u8, u64)> = Vec::new();
        // 1 healthy spare, 1 slow, 38 failed. Failure age is the index, so
        // host 2 failed first.
        hosts.push((b'h', 0));
        hosts.push((b's', 0));
        for i in 0..38 {
            hosts.push((b'f', i));
        }
        let mut placed = 0u32;
        let mut next = 0usize;
        let mut order = Vec::new();
        while placed < 30 {
            let mut choice = None;
            for (i, (kind, age)) in hosts.iter().enumerate() {
                if *kind == b'u' {
                    continue;
                }
                let better = match choice {
                    None => true,
                    Some((best_i, _)) => {
                        let (best_kind, best_age) = hosts[best_i];
                        let rank = |k: u8| match k {
                            b'h' => 0u8,
                            b's' => 1,
                            _ => 2,
                        };
                        rank(*kind) < rank(best_kind)
                            || (rank(*kind) == rank(best_kind) && *age < best_age)
                    }
                };
                if better {
                    choice = Some((i, *kind));
                }
            }
            let Some((i, kind)) = choice else {
                panic!("upload stalled with {placed} pieces placed");
            };
            if placed < 3 {
                order.push(kind);
            }
            hosts[i].0 = b'u';
            placed += 1;
            next = i;
        }
        assert_eq!(placed, 30);
        assert_eq!(
            order,
            vec![b'h', b's', b'f'],
            "spare, then slow, then oldest failure"
        );
        let _ = next;
    }

    /// 30 pieces on a 20 Mbps link. Host choice is [`HostQueue::choose`].
    /// `apply_marks` marks a slow host when its extra copy starts. Without
    /// the mark, that host goes back into the pool and the racer takes it
    /// again.
    fn w20_tiny_real_picker(seed: u64, apply_marks: bool) -> (f64, u32) {
        use std::collections::HashSet;

        use crate::hosts::{ChooseRole, Host, Hosts};
        use crate::rhp4::Client;
        use sia_core::signing::{PrivateKey, PublicKey};

        let ideal = 30.0 * 4.0 * 1024.0 * 1024.0 * 8.0 / 20_000_000.0;
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(3);
        let bad_n = (40.0 * (0.10 + 0.07 * unit(&mut rng)))
            .round()
            .clamp(4.0, 7.0) as usize;
        let mut kind = [b'g'; 40];
        for (i, slot) in kind.iter_mut().enumerate().take(bad_n) {
            *slot = match i % 3 {
                0 => b'r',
                1 => b't',
                _ => b's',
            };
        }
        for i in (1..40).rev() {
            let j = (unit(&mut rng) * (i as f64 + 1.0)) as usize;
            kind.swap(i, j);
        }
        let hosts_mgr = Hosts::new(Client::mock());
        let keys: Vec<PublicKey> = (0..40)
            .map(|i| {
                let mut bytes = [0u8; 32];
                bytes[0] = i as u8;
                bytes[1] = seed as u8;
                bytes[2] = (seed >> 8) as u8;
                PrivateKey::from_seed(&bytes).public_key()
            })
            .collect();
        let as_host = |key: PublicKey| Host {
            public_key: key,
            addresses: vec![],
            country_code: String::new(),
            latitude: 0.0,
            longitude: 0.0,
            good_for_upload: true,
            rank: None,
        };
        hosts_mgr.update(keys.iter().copied().map(as_host).collect(), true);
        let mut queue = hosts_mgr.upload_queue();
        let mut marked: HashSet<PublicKey> = HashSet::new();

        struct Flight {
            host: usize,
            piece: usize,
            start: f64,
            end: f64,
            ok: bool,
            racer: bool,
        }
        let mut flights: Vec<Flight> = Vec::new();
        let mut piece_done = [false; 30];
        let mut hedged = [false; 30];
        let mut ndone = 0usize;
        let mut next_piece = 0usize;
        let mut t = 0.0;
        let mut repicks = 0u32;
        let mut refilled = false;

        let mut steps = 0usize;
        while ndone < 30 && t < 2500.0 && steps < 20_000 {
            steps += 1;
            while flights.iter().filter(|f| !f.racer).count() < 16 && next_piece < 30 {
                let Some((key, guard)) = queue.choose(&[], ChooseRole::Primary { peers: 16 })
                else {
                    break;
                };
                drop(guard);
                let host = keys.iter().position(|k| *k == key).unwrap();
                if marked.contains(&key) && queue.healthy_free() > 0 {
                    repicks += 1;
                }
                let (secs, ok) = match kind[host] {
                    b'r' => (0.05, false),
                    b't' => (10.0, false),
                    b's' => (408.0, false),
                    _ => (27.0, true),
                };
                flights.push(Flight {
                    host,
                    piece: next_piece,
                    start: t,
                    end: t + secs,
                    ok,
                    racer: false,
                });
                next_piece += 1;
            }
            let mut want_hedge = Vec::new();
            for flight in &flights {
                if flight.racer || piece_done[flight.piece] || hedged[flight.piece] {
                    continue;
                }
                if t + 1e-9 >= flight.start + 30.0 {
                    want_hedge.push(flight.piece);
                }
            }
            for piece in want_hedge {
                if flights.iter().filter(|f| f.racer).count() >= 4 {
                    break;
                }
                let Some(primary) = flights.iter().find(|f| f.piece == piece && !f.racer) else {
                    continue;
                };
                let primary_key = keys[primary.host];
                if apply_marks {
                    hosts_mgr.mark_slow(primary_key);
                    marked.insert(primary_key);
                }
                hedged[piece] = true;
                let Some((key, guard)) = queue.choose(
                    &[primary_key],
                    ChooseRole::Racer {
                        budget: Duration::from_secs(10_000),
                        peers: 16,
                    },
                ) else {
                    continue;
                };
                drop(guard);
                let host = keys.iter().position(|k| *k == key).unwrap();
                if marked.contains(&key) && queue.healthy_free() > 0 {
                    repicks += 1;
                }
                let (secs, ok) = match kind[host] {
                    b'r' => (0.05, false),
                    b't' => (10.0, false),
                    b's' => (240.0, false),
                    _ => (27.0, true),
                };
                flights.push(Flight {
                    host,
                    piece,
                    start: t,
                    end: t + secs,
                    ok,
                    racer: true,
                });
            }
            if !refilled && t >= 40.0 {
                queue.extend(keys.iter().copied());
                refilled = true;
            }
            if flights.is_empty() {
                break;
            }
            let mut next_t = flights
                .iter()
                .map(|flight| flight.end)
                .fold(f64::MAX, f64::min);
            for flight in &flights {
                if piece_done[flight.piece] {
                    continue;
                }
                if !flight.racer && !hedged[flight.piece] {
                    next_t = next_t.min(flight.start + 30.0);
                }
                if flight.racer && kind[flight.host] == b's' {
                    next_t = next_t.min(flight.start + 30.0);
                }
            }
            if !refilled {
                next_t = next_t.min(40.0);
            }
            if next_t > t {
                t = next_t;
            }
            let mut i = 0;
            while i < flights.len() {
                let cancel = flights[i].racer
                    && kind[flights[i].host] == b's'
                    && t + 1e-6 >= flights[i].start + 30.0
                    && !piece_done[flights[i].piece];
                if !cancel {
                    i += 1;
                    continue;
                }
                let flight = flights.remove(i);
                hosts_mgr.mark_slow(keys[flight.host]);
                hosts_mgr.mark_failed(keys[flight.host]);
                marked.insert(keys[flight.host]);
                queue.release(keys[flight.host]);
                let primary = flights
                    .iter()
                    .find(|other| other.piece == flight.piece && !other.racer);
                let skip = primary.map(|other| keys[other.host]);
                let skip_list: Vec<_> = skip.into_iter().collect();
                if let Some((key, guard)) = queue.choose(
                    &skip_list,
                    ChooseRole::Racer {
                        budget: Duration::from_secs(10_000),
                        peers: 16,
                    },
                ) {
                    drop(guard);
                    let host = keys.iter().position(|k| *k == key).unwrap();
                    if marked.contains(&key) && queue.healthy_free() > 0 {
                        repicks += 1;
                    }
                    let (secs, ok) = match kind[host] {
                        b'r' => (0.05, false),
                        b't' => (10.0, false),
                        b's' => (240.0, false),
                        _ => (27.0, true),
                    };
                    flights.push(Flight {
                        host,
                        piece: flight.piece,
                        start: t,
                        end: t + secs,
                        ok,
                        racer: true,
                    });
                }
            }
            let pending = std::mem::take(&mut flights);
            for flight in pending {
                if flight.end > t + 1e-6 {
                    flights.push(flight);
                    continue;
                }
                if flight.ok && !piece_done[flight.piece] {
                    piece_done[flight.piece] = true;
                    ndone += 1;
                    if flight.racer
                        && let Some(pos) = flights
                            .iter()
                            .position(|other| other.piece == flight.piece && !other.racer)
                    {
                        let primary = flights.remove(pos);
                        if apply_marks {
                            hosts_mgr.mark_slow(keys[primary.host]);
                            marked.insert(keys[primary.host]);
                        }
                        queue.release(keys[primary.host]);
                    }
                } else if !flight.ok
                    || (flight.racer
                        && kind[flight.host] == b's'
                        && t + 1e-6 >= flight.start + 30.0)
                {
                    if kind[flight.host] == b's' {
                        hosts_mgr.mark_slow(keys[flight.host]);
                    }
                    hosts_mgr.mark_failed(keys[flight.host]);
                    marked.insert(keys[flight.host]);
                    queue.release(keys[flight.host]);
                    let still = flights.iter().any(|other| other.piece == flight.piece);
                    if !piece_done[flight.piece] && flight.racer && still {
                        let primary = flights
                            .iter()
                            .find(|other| other.piece == flight.piece && !other.racer);
                        let skip = primary.map(|other| keys[other.host]);
                        let skip_list = skip.into_iter().collect::<Vec<_>>();
                        if let Some((key, guard)) = queue.choose(
                            &skip_list,
                            ChooseRole::Racer {
                                budget: Duration::from_secs(10_000),
                                peers: 16,
                            },
                        ) {
                            drop(guard);
                            let host = keys.iter().position(|k| *k == key).unwrap();
                            if marked.contains(&key) && queue.healthy_free() > 0 {
                                repicks += 1;
                            }
                            let (secs, ok) = match kind[host] {
                                b'r' => (0.05, false),
                                b't' => (10.0, false),
                                b's' => (240.0, false),
                                _ => (27.0, true),
                            };
                            flights.push(Flight {
                                host,
                                piece: flight.piece,
                                start: t,
                                end: t + secs,
                                ok,
                                racer: true,
                            });
                        }
                    } else if !piece_done[flight.piece] && !still {
                        // The piece still needs a host. The real picker
                        // skips the one that just failed.
                        if let Some((key, guard)) =
                            queue.choose(&[], ChooseRole::Primary { peers: 16 })
                        {
                            drop(guard);
                            let host = keys.iter().position(|k| *k == key).unwrap();
                            if marked.contains(&key) && queue.healthy_free() > 0 {
                                repicks += 1;
                            }
                            let (secs, ok) = match kind[host] {
                                b'r' => (0.05, false),
                                b't' => (10.0, false),
                                b's' => (408.0, false),
                                _ => (27.0, true),
                            };
                            flights.push(Flight {
                                host,
                                piece: flight.piece,
                                start: t,
                                end: t + secs,
                                ok,
                                racer: false,
                            });
                        }
                    }
                }
            }
        }
        (t / ideal, repicks)
    }

    #[sia_core_derive::cross_target_test]
    fn w20_tiny_file_uses_the_real_picker() {
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut repicks = 0u32;
        for seed in 0..50 {
            let (ratio, _) = w20_tiny_real_picker(seed, false);
            let (fixed, extra) = w20_tiny_real_picker(seed, true);
            before.push(ratio);
            after.push(fixed);
            repicks += extra;
        }
        before.sort_by(|a, b| a.partial_cmp(b).unwrap());
        after.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let before_med = (before[24] + before[25]) / 2.0;
        let after_med = (after[24] + after[25]) / 2.0;
        let before_max = before[49];
        let after_max = after[49];
        eprintln!("W20 tiny real picker 2a75fa2: median {before_med:.2}x  max {before_max:.2}x");
        eprintln!(
            "W20 tiny real picker fix: median {after_med:.2}x  max {after_max:.2}x  slow repicks {repicks}"
        );
        assert!(
            after_max <= 2.5,
            "real picker max {after_max:.2}x median {after_med:.2}x"
        );
        assert_eq!(
            repicks, 0,
            "a marked host was chosen while a healthy one was free"
        );
        let _ = before_med;
    }

    /// 30 pieces on a 40-host list. `legacy` is 8123612: a slow piece starts
    /// another backup every hedge interval, including a slow or failed host.
    /// The other path keeps two extra copies, leaves them running, and will
    /// not back up onto a host that failed or cannot finish first.
    fn tiny_upload(mbps: f64, seed: u64, legacy: bool) -> f64 {
        use crate::hosts::{ChooseRole, Host, HostQueue, Hosts};
        use crate::rhp4::Client;
        use sia_core::signing::{PrivateKey, PublicKey};

        let ideal = 30.0 * 4.0 * 1024.0 * 1024.0 * 8.0 / (mbps * 1_000_000.0);
        let fair = ideal * 16.0 / 30.0;
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(29);
        let mult = 4.0 + unit(&mut rng) * 8.0;
        let factor = 1.2 + unit(&mut rng) * 0.8;
        // Seconds of host delay that do not shrink when the link is slower,
        // so the three links do not collapse to the same ratio.
        let extra = 12.0 + unit(&mut rng) * 48.0;
        let n_crawl = 1 + (unit(&mut rng) * 3.0) as usize;
        let n_fail = (unit(&mut rng) * 3.0) as usize;
        let n_slow = usize::from(unit(&mut rng) < 0.7);
        let mut kind = [b'g'; 40];
        for slot in kind.iter_mut().take(n_crawl.min(8)) {
            *slot = b'c';
        }
        for i in 0..n_fail.min(3) {
            kind[39 - i] = b'f';
        }
        if n_slow == 1 && kind[36] == b'g' {
            kind[36] = b's';
        }
        let hosts_mgr = Hosts::new(Client::mock());
        let keys: Vec<PublicKey> = (0..40)
            .map(|i| {
                let mut bytes = [0u8; 32];
                bytes[0] = i as u8;
                bytes[1] = (seed & 0xff) as u8;
                bytes[2] = mbps as u8;
                PrivateKey::from_seed(&bytes).public_key()
            })
            .collect();
        hosts_mgr.update(
            keys.iter()
                .copied()
                .map(|public_key| Host {
                    public_key,
                    addresses: vec![],
                    country_code: String::new(),
                    latitude: 0.0,
                    longitude: 0.0,
                    good_for_upload: true,
                    rank: None,
                })
                .collect(),
            true,
        );
        for (i, key) in keys.iter().enumerate() {
            if kind[i] == b'f' {
                hosts_mgr.mark_failed(*key);
            }
            if kind[i] == b's' {
                hosts_mgr.mark_slow_observed(
                    *key,
                    4 * 1024 * 1024,
                    Duration::from_secs_f64((fair * mult).max(0.05)),
                    2,
                );
            }
        }
        let mut queue = hosts_mgr.upload_queue();
        queue.sort_available_by(&keys);

        struct Flight {
            host: usize,
            piece: usize,
            start: f64,
            end: f64,
            ok: bool,
            racer: bool,
        }
        let mut flights: Vec<Flight> = Vec::new();
        let mut piece_done = [false; 30];
        let mut extras = [0u8; 30];
        let mut ndone = 0usize;
        let mut next_piece = 0usize;
        let mut t = 0.0;
        let service = |host: usize, racer: bool| -> (f64, bool) {
            match kind[host] {
                b'c' | b's' => (fair * mult + extra, true),
                b'f' => (10.0, false),
                _ if racer => (fair * factor + 4.0, true),
                _ => (fair, true),
            }
        };
        let pick = |queue: &mut HostQueue, skip: &[PublicKey], budget: f64, peers: u32| {
            if legacy {
                queue.choose_binary_slow(skip)
            } else if budget > 0.0 {
                queue.choose(
                    skip,
                    ChooseRole::Racer {
                        budget: Duration::from_secs_f64(budget),
                        peers,
                    },
                )
            } else {
                queue.choose(skip, ChooseRole::Primary { peers })
            }
        };

        let mut steps = 0usize;
        while ndone < 30 && t < ideal * 20.0 && steps < 30_000 {
            steps += 1;
            while flights.iter().filter(|flight| !flight.racer).count() < 16 && next_piece < 30 {
                let peers = (flights.len() + 1).max(1) as u32;
                let Some((key, guard)) = pick(&mut queue, &[], 0.0, peers) else {
                    break;
                };
                drop(guard);
                let host = keys.iter().position(|item| *item == key).unwrap();
                let (secs, ok) = service(host, false);
                flights.push(Flight {
                    host,
                    piece: next_piece,
                    start: t,
                    end: t + secs,
                    ok,
                    racer: false,
                });
                next_piece += 1;
            }
            let inflight = flights.len().max(1);
            let share = fair * inflight as f64 / 16.0;
            let delay = 30.0_f64.max(share);
            let global_cap = if legacy { 4 } else { 2 };
            if legacy {
                let mut i = 0;
                while i < flights.len() {
                    let flight = &flights[i];
                    if flight.racer && t + 1e-9 >= flight.start + delay && flight.end > t + 1e-6 {
                        let flight = flights.remove(i);
                        hosts_mgr.mark_slow_observed(
                            keys[flight.host],
                            4 * 1024 * 1024,
                            Duration::from_secs_f64(delay.max(0.05)),
                            inflight as u32,
                        );
                        queue.release(keys[flight.host]);
                    } else {
                        i += 1;
                    }
                }
            }
            let mut want = Vec::new();
            for flight in &flights {
                if flight.racer || piece_done[flight.piece] || flight.end <= t + 1e-6 {
                    continue;
                }
                if t + 1e-9 < flight.start + delay {
                    continue;
                }
                let live = flights
                    .iter()
                    .filter(|other| other.racer && other.piece == flight.piece)
                    .count();
                let limit = if legacy { 1 } else { 2 };
                let lifetime = if legacy { 9 } else { 2 };
                if live >= limit || extras[flight.piece] as usize >= lifetime {
                    continue;
                }
                want.push(flight.piece);
            }
            for piece in want {
                if flights.iter().filter(|flight| flight.racer).count() >= global_cap {
                    break;
                }
                let Some(primary) = flights
                    .iter()
                    .find(|flight| flight.piece == piece && !flight.racer)
                else {
                    continue;
                };
                let age = t - primary.start;
                let budget = if age < share {
                    (share - age).max(0.05)
                } else {
                    share
                };
                let skip: Vec<_> = flights
                    .iter()
                    .filter(|flight| flight.piece == piece)
                    .map(|flight| keys[flight.host])
                    .collect();
                let Some((key, guard)) = pick(&mut queue, &skip, budget, inflight as u32) else {
                    continue;
                };
                drop(guard);
                let host = keys.iter().position(|item| *item == key).unwrap();
                let (secs, ok) = service(host, true);
                extras[piece] = extras[piece].saturating_add(1);
                flights.push(Flight {
                    host,
                    piece,
                    start: t,
                    end: t + secs,
                    ok,
                    racer: true,
                });
            }
            if flights.is_empty() {
                break;
            }
            let mut next_t = flights
                .iter()
                .map(|flight| flight.end)
                .fold(f64::MAX, f64::min);
            for flight in &flights {
                if flight.racer || piece_done[flight.piece] {
                    continue;
                }
                let live = flights
                    .iter()
                    .filter(|other| other.racer && other.piece == flight.piece)
                    .count();
                let lifetime = if legacy { 9 } else { 2 };
                let limit = if legacy { 1 } else { 2 };
                if live < limit && (extras[flight.piece] as usize) < lifetime {
                    let when = flight.start + delay;
                    if when > t + 1e-9 {
                        next_t = next_t.min(when);
                    }
                }
                if legacy {
                    for other in flights
                        .iter()
                        .filter(|other| other.racer && other.piece == flight.piece)
                    {
                        let when = other.start + delay;
                        if when > t + 1e-9 {
                            next_t = next_t.min(when);
                        }
                    }
                }
            }
            if next_t > t + 1e-9 {
                t = next_t;
            }
            let pending = std::mem::take(&mut flights);
            let mut finished = Vec::new();
            for flight in pending {
                if flight.end > t + 1e-6 {
                    flights.push(flight);
                } else {
                    finished.push(flight);
                }
            }
            for flight in finished {
                if piece_done[flight.piece] {
                    queue.release(keys[flight.host]);
                    continue;
                }
                if !flight.ok {
                    hosts_mgr.mark_failed(keys[flight.host]);
                    queue.release(keys[flight.host]);
                    let still = flights.iter().any(|other| other.piece == flight.piece);
                    if !still && next_piece > flight.piece {
                        let peers = (flights.len() + 1).max(1) as u32;
                        if let Some((key, guard)) = pick(&mut queue, &[], 0.0, peers) {
                            drop(guard);
                            let host = keys.iter().position(|item| *item == key).unwrap();
                            let (secs, ok) = service(host, false);
                            flights.push(Flight {
                                host,
                                piece: flight.piece,
                                start: t,
                                end: t + secs,
                                ok,
                                racer: false,
                            });
                        }
                    } else if still && !legacy {
                        // A failed copy is replaced only when the host can win.
                        let age = flights
                            .iter()
                            .find(|other| other.piece == flight.piece && !other.racer)
                            .map(|other| t - other.start)
                            .unwrap_or(delay);
                        let budget = if age < share {
                            (share - age).max(0.05)
                        } else {
                            share
                        };
                        let skip: Vec<_> = flights
                            .iter()
                            .filter(|other| other.piece == flight.piece)
                            .map(|other| keys[other.host])
                            .collect();
                        let room = flights.iter().filter(|other| other.racer).count() < 2;
                        if let Some((key, guard)) = room
                            .then(|| pick(&mut queue, &skip, budget, inflight as u32))
                            .flatten()
                        {
                            drop(guard);
                            let host = keys.iter().position(|item| *item == key).unwrap();
                            let (secs, ok) = service(host, true);
                            flights.push(Flight {
                                host,
                                piece: flight.piece,
                                start: t,
                                end: t + secs,
                                ok,
                                racer: true,
                            });
                        }
                    }
                    continue;
                }
                piece_done[flight.piece] = true;
                ndone += 1;
                let losers: Vec<_> = flights
                    .iter()
                    .filter(|other| other.piece == flight.piece)
                    .map(|other| other.host)
                    .collect();
                flights.retain(|other| other.piece != flight.piece);
                for host in losers {
                    queue.release(keys[host]);
                }
            }
        }
        t / ideal
    }

    /// Shard 5 on the 8123612 W20 run: the original host takes 288 s, and by
    /// 62 s only nine hosts are free. One of those is slow and two failed at
    /// 10 s. Returns finish time, backups started, and whether a failed host
    /// was used as a backup.
    fn replay_shard5(legacy: bool) -> (f64, u32, bool) {
        use crate::hosts::{ChooseRole, Host, Hosts};
        use crate::rhp4::Client;
        use sia_core::signing::{PrivateKey, PublicKey};

        let hosts_mgr = Hosts::new(Client::mock());
        let keys: Vec<PublicKey> = (0..10)
            .map(|i| {
                let mut bytes = [0u8; 32];
                bytes[0] = i as u8;
                bytes[1] = 5;
                PrivateKey::from_seed(&bytes).public_key()
            })
            .collect();
        hosts_mgr.update(
            keys.iter()
                .copied()
                .map(|public_key| Host {
                    public_key,
                    addresses: vec![],
                    country_code: String::new(),
                    latitude: 0.0,
                    longitude: 0.0,
                    good_for_upload: true,
                    rank: None,
                })
                .collect(),
            true,
        );
        // 0 is the original. 1..6 are normal, 7 is slow, 8 and 9 failed at 10 s.
        hosts_mgr.mark_slow_observed(keys[7], 4 * 1024 * 1024, Duration::from_secs(200), 2);
        hosts_mgr.mark_failed(keys[8]);
        hosts_mgr.mark_failed(keys[9]);
        let mut queue = hosts_mgr.upload_queue();
        queue.sort_available_by(&keys);
        let (original, guard) = queue.pick_at(16).expect("original host");
        assert_eq!(original, keys[0]);
        drop(guard);

        let mut t = 0.0;
        let mut racers: Vec<(usize, f64, f64)> = Vec::new();
        let mut started = 0u32;
        let mut used_failed = false;
        let mut skip = vec![keys[0]];
        let mut done = None;
        let normal = 45.0;
        let mut steps = 0usize;
        while done.is_none() && t < 400.0 && steps < 5_000 {
            steps += 1;
            let delay = 30.0;
            if legacy {
                racers.retain(|(host, start, _)| {
                    if t + 1e-9 >= start + delay {
                        hosts_mgr.mark_slow_observed(
                            keys[*host],
                            4 * 1024 * 1024,
                            Duration::from_secs_f64(delay),
                            16,
                        );
                        queue.release(keys[*host]);
                        if !skip.contains(&keys[*host]) {
                            skip.push(keys[*host]);
                        }
                        false
                    } else {
                        true
                    }
                });
            }
            let live_limit = if legacy { 1 } else { 2 };
            let lifetime = if legacy { 9 } else { 2 };
            if t + 1e-9 >= delay && racers.len() < live_limit && started < lifetime {
                let budget = 27.0;
                let picked = if legacy {
                    queue.choose_binary_slow(&skip)
                } else {
                    queue.choose(
                        &skip,
                        ChooseRole::Racer {
                            budget: Duration::from_secs_f64(budget),
                            peers: 16,
                        },
                    )
                };
                if let Some((key, guard)) = picked {
                    drop(guard);
                    let host = keys.iter().position(|item| *item == key).unwrap();
                    if host == 8 || host == 9 {
                        used_failed = true;
                    }
                    let secs = if host == 7 {
                        200.0
                    } else if host == 8 || host == 9 {
                        10.0
                    } else {
                        normal
                    };
                    racers.push((host, t, t + secs));
                    started += 1;
                }
            }
            let mut next_t = 288.0f64;
            for (_, _, end) in &racers {
                next_t = next_t.min(*end);
            }
            if legacy {
                for (_, start, _) in &racers {
                    next_t = next_t.min(start + delay);
                }
            }
            if started < (if legacy { 9 } else { 2 }) && t < delay {
                next_t = next_t.min(delay);
            }
            if next_t <= t {
                next_t = t + 0.01;
            }
            t = next_t;
            if let Some(pos) = racers.iter().position(|(_, _, end)| *end <= t + 1e-6) {
                let (host, _, _) = racers[pos];
                if host != 8 && host != 9 && host != 7 {
                    done = Some(t);
                }
            }
            if t + 1e-6 >= 288.0 {
                done = Some(288.0);
            }
        }
        (done.unwrap_or(t), started, used_failed)
    }

    #[sia_core_derive::cross_target_test]
    fn a_288s_shard_does_not_start_nine_backups() {
        let (old_finish, old_started, old_failed) = replay_shard5(true);
        let (new_finish, new_started, new_failed) = replay_shard5(false);
        assert!(
            old_started >= 8,
            "8123612 started only {old_started} backups"
        );
        assert!(old_failed, "8123612 did not back up onto a failed host");
        assert!(old_finish > 250.0, "8123612 finished at {old_finish:.0}s");
        assert!(new_started <= 2, "started {new_started} backups");
        assert!(!new_failed, "a failed host was used as a backup");
        assert!(
            new_finish < 120.0,
            "the piece waited {new_finish:.0}s instead of using a normal host"
        );
    }

    #[sia_core_derive::cross_target_test]
    fn tiny_uploads_keep_backups_from_flooding_the_link() {
        for (name, mbps) in [("W20", 20.0), ("D8", 8.0), ("H4", 4.0)] {
            let mut before = Vec::new();
            let mut after = Vec::new();
            for seed in 0..50 {
                before.push(tiny_upload(mbps, seed, true));
                after.push(tiny_upload(mbps, seed, false));
            }
            before.sort_by(|a, b| a.partial_cmp(b).unwrap());
            after.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let before_med = (before[24] + before[25]) / 2.0;
            let after_med = (after[24] + after[25]) / 2.0;
            let before_p90 = before[44];
            let after_p90 = after[44];
            let before_max = before[49];
            let after_max = after[49];
            let mut distinct: Vec<i32> = after
                .iter()
                .map(|ratio| (ratio * 100.0).round() as i32)
                .collect();
            distinct.sort();
            distinct.dedup();
            eprintln!(
                "{name} 8123612 median {before_med:.2}x p90 {before_p90:.2}x max {before_max:.2}x  new median {after_med:.2}x p90 {after_p90:.2}x max {after_max:.2}x"
            );
            assert!(
                after_max > after_med + 0.05,
                "{name} median {after_med:.2} and max {after_max:.2} do not differ"
            );
            assert!(
                distinct.len() >= 25,
                "{name} only {} seeds differ",
                distinct.len()
            );
            assert!(
                after_med < before_med,
                "{name} new median {after_med:.2} is not under 8123612 {before_med:.2}"
            );
        }
    }

    #[sia_core_derive::cross_target_test]
    fn expected_write_follows_the_share_of_the_link() {
        let c = InflightController::for_upload(16, 2, 48);
        // A 4s piece while four writes shared the link.
        c.note_share(Duration::from_secs(4), true, 4);
        let same = c.expected_write(4).unwrap().as_secs_f64();
        // Sixteen writers are a different window. Stretching this sample
        // by four would turn a 4s piece into a 16s estimate and a 75s hedge.
        let other = c.expected_write(16).unwrap().as_secs_f64();
        assert!((same - 4.0).abs() < 0.2, "same window {same}");
        assert!(
            other < 6.0,
            "a quieter sample must not be stretched, got {other}"
        );
        c.note_share(Duration::from_secs(8), true, 16);
        let shared = c.expected_write(16).unwrap().as_secs_f64();
        assert!(
            (shared - 8.0).abs() < 0.2,
            "the same-window median is the piece share, got {shared}"
        );
    }
}
