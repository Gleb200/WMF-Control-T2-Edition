// WMF Control (Windows Mac Fan Control) - MIT License
//! Background worker: polls the SMC, applies fan rules, publishes snapshots to the UI.
//!
//! Control strategy: we never take the fan away from
//! the SMC. Instead we raise the fan's *minimum* speed (`FnMn`). The SMC keeps full
//! authority to spin faster when it needs to, so a crash of this program can never
//! leave the machine without cooling. If writing the minimum is refused, forced mode
//! (`FnMd` / `FS!` + `FnTg`) is used as a fallback.

use crate::config::{Config, FanMode, Profile};
use crate::cpupower::{update_cpu_clock, CpuClockSettings};
use crate::sensors::{self, Kind};
use crate::smc::{Key, Smc, key, key_str};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Virtual sensor key for "Highest Temp Overall".
pub const VIRTUAL_HIGHEST_KEY: &str = "__HIGHEST_TEMP__";

/// Find the hottest "hot" sensor and return (value, key, name).
/// Considers: CPU PECI (TCXC), CPU Die (TC0E/TC0F), CPU Package (TC0P/TC0D/TC1C),
/// dGPU Die (TG0D/TGDD), dGPU Proximity (TG0P), PCH (TPCD).
pub fn highest_hot_sensor(sensors: &[Sensor]) -> Option<(f64, String, String)> {
    // Only use live, plausible thermal readings.  In particular, zeroed or stale
    // SMC values must never make the MAX sensor appear cool.
    sensors
        .iter()
        .filter(|s| {
            s.kind == Kind::Temperature
                && s.value.is_finite()
                && s.value > 0.0
                && s.value <= 125.0
                && (s.key.starts_with("TC")
                    || s.key.starts_with("TG")
                    || matches!(s.key.as_str(), "TPCD" | "TN0P" | "TW0P" | "TM0P"))
        })
        .max_by(|a, b| a.value.partial_cmp(&b.value).unwrap_or(std::cmp::Ordering::Equal))
        .map(|s| (s.value, s.key.clone(), s.name.clone()))
}

#[derive(Clone, Debug)]
pub struct FanState {
    pub index: u8,
    pub actual: f64,
    pub min: f64,
    pub max: f64,
    pub default_min: f64,
    /// Speed we are currently requesting (None = automatic).
    pub requested: Option<f64>,
    pub mode: FanMode,
    pub method: &'static str,
    pub predictive_boost: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct Sensor {
    pub key: String,
    pub name: String,
    pub kind: Kind,
    pub value: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub transport: String,
    pub error: Option<String>,
    pub warnings: Vec<String>,
    pub fans: Vec<FanState>,
    pub sensors: Vec<Sensor>,
    pub key_total: u32,
    pub ready: bool,
    pub poll: Duration,
    pub full_blast: bool,
    pub profile: Profile,
    pub predictive: crate::predictive::PredictiveState,
    pub smart_setup_msg: Option<String>,
}

pub enum Command {
    SetMode(u8, FanMode),
    /// Run every fan at maximum RPM (overrides the per-fan modes while on).
    FullBlast(bool),
    SetProfile(Profile),
    SetPredictiveMode(crate::config::PredictiveMode),
    SmartSetup,
    Reinit,
    SetPoll(u64),
    SetPrefs { fahrenheit: bool, show_all: bool, tray: bool },
    SetCpuClock(CpuClockSettings),
    Quit,
}

/// Cheap, cloneable handle to the worker thread (the tray handler holds one too).
#[derive(Clone)]
pub struct Worker {
    pub tx: Sender<Command>,
    pub shared: Arc<Mutex<Snapshot>>,
    handle: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl Worker {
    pub fn spawn(
        // The closure has to be callable more than once: the worker reopens the
        // SMC when it recovers from a panic or a lost connection.
        open: impl Fn() -> anyhow::Result<Smc> + Send + 'static,
        repaint: impl Fn() + Send + 'static,
        is_hidden: Arc<AtomicBool>,
        no_mmio: bool,
        allow_cpu_clock: bool,
    ) -> Self {
        let (tx, rx) = channel();
        let shared = Arc::new(Mutex::new(Snapshot::default()));
        let sh = shared.clone();
        let handle = std::thread::Builder::new()
            .name("smc-worker".into())
            .spawn(move || run(open, rx, sh, repaint, is_hidden, no_mmio, allow_cpu_clock))
            .expect("spawn worker");
        Worker { tx, shared, handle: Arc::new(Mutex::new(Some(handle))) }
    }

    /// Restore automatic control and wait for the worker to finish.
    pub fn shutdown(&self) {
        let _ = self.tx.send(Command::Quit);
        let h = self.handle.lock().unwrap().take();
        if let Some(h) = h {
            let _ = h.join();
        }
    }
}

fn fkey(i: u8, suffix: &str) -> Key {
    key(&format!("F{i}{suffix}"))
}

#[derive(Clone, Copy, PartialEq)]
enum Method {
    ForcedMd,
    ForcedFs,
}

struct Fan {
    index: u8,
    default_min: f64,
    max: f64,
    method: Method,
    applied: Option<f64>,
}

#[derive(Clone, Copy)]
struct CachedReading {
    value: f64,
    stale_count: u8,
}

struct Ctx {
    smc: Smc,
    cfg: Config,
    fans: Vec<Fan>,
    sensor_keys: Vec<(Key, Kind, String)>,
    warnings: Vec<String>,
    overheat: bool,
    full_blast: bool,
    no_mmio: bool,
    cache: HashMap<Key, CachedReading>,
    shmem: crate::shmem::SharedMem,
    smoothed_targets: HashMap<u8, f64>,
    peak_temps: HashMap<u8, f64>,
    last_tick: Instant,
    predictive_engine: crate::predictive::PredictiveThermalEngine,
    predictive_state: crate::predictive::PredictiveState,
    smart_setup_msg: Option<(String, Instant)>,
    /// CPU Clock Control: thermal frequency scaling active
    cpu_clock_active: bool,
    /// Last applied CPU frequency limit (MHz, 0 = unlimited)
    last_cpu_limit: u32,
    /// True while a CPU limit may be applied (a final update has to release it).
    cpu_clock_requested: bool,
    /// True after the first update was sent to the power worker.
    cpu_clock_started: bool,
    /// False in demo mode: the simulated SMC must never touch the real power plan.
    allow_cpu_clock: bool,
    /// Failed raw SMC reads in the current tick.
    smc_read_failures: u32,
    /// Successful raw SMC reads in the current tick.
    smc_read_successes: u32,
}

const OVERHEAT_ON: f64 = 98.0;
const OVERHEAT_OFF: f64 = 90.0;
/// A gap of more than this many seconds between two ticks means that the
/// system was suspended or that the SMC stopped answering.
const WATCHDOG_GAP: Duration = Duration::from_secs(10);
/// Consecutive ticks without a readable fan speed before the SMC is rebuilt.
const SMC_ERROR_LIMIT: u32 = 3;

/// Build a fresh worker context (opens the SMC and discovers the fans).
fn build_ctx(
    open: &impl Fn() -> anyhow::Result<Smc>,
    no_mmio: bool,
    allow_cpu_clock: bool,
) -> anyhow::Result<Ctx> {
    let smc = open()?;
    let cfg = Config::load();
    let predictive_engine = crate::predictive::PredictiveThermalEngine::new(
        cfg.predictive_mode,
        cfg.predictive_thermal_gain,
    );
    let mut cx = Ctx {
        smc,
        cfg,
        fans: vec![],
        sensor_keys: vec![],
        warnings: vec![],
        overheat: false,
        full_blast: false,
        no_mmio,
        cache: HashMap::new(),
        shmem: crate::shmem::SharedMem::new(),
        smoothed_targets: HashMap::new(),
        peak_temps: HashMap::new(),
        last_tick: Instant::now(),
        predictive_engine,
        predictive_state: crate::predictive::PredictiveState::default(),
        smart_setup_msg: None,
        cpu_clock_active: false,
        last_cpu_limit: 0,
        cpu_clock_requested: false,
        cpu_clock_started: false,
        allow_cpu_clock,
        smc_read_failures: 0,
        smc_read_successes: 0,
    };
    cx.discover();
    Ok(cx)
}

/// Result of a protected (panic-safe) tick.
enum TickOutcome {
    /// The tick completed normally.
    Snapshot(Snapshot),
    /// The tick panicked; the worker was restarted with a fresh SMC.
    Restarted,
    /// The tick panicked and the SMC could not be reopened.
    Failed(anyhow::Error),
}

/// True when the gap between two ticks is too large: the system was
/// suspended (Sleep/Hibernate) or the SMC stopped answering.
fn watchdog_expired(last_tick: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_tick) > WATCHDOG_GAP
}

/// Run one tick with panic protection.
///
/// A panic inside the tick (a bug in the SMC parsing, in the fan
/// calculation or in any other worker code) must not kill the worker thread
/// for good: the context is rebuilt from scratch, the fan modes are applied
/// again and the worker continues with a fresh SMC.
fn guarded_tick<F>(
    cx: &mut Ctx,
    tick: F,
    open: &impl Fn() -> anyhow::Result<Smc>,
    no_mmio: bool,
    allow_cpu_clock: bool,
) -> TickOutcome
where
    F: FnOnce(&mut Ctx) -> Snapshot,
{
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tick(cx))) {
        Ok(snap) => TickOutcome::Snapshot(snap),
        Err(_) => {
            crate::debug_log("SMC worker panicked - restarting it");
            std::thread::sleep(Duration::from_secs(2));
            match build_ctx(open, no_mmio, allow_cpu_clock) {
                Ok(mut fresh) => {
                    fresh.reapply_fans();
                    *cx = fresh;
                    TickOutcome::Restarted
                }
                Err(e) => TickOutcome::Failed(e),
            }
        }
    }
}

fn run(
    open: impl Fn() -> anyhow::Result<Smc> + Send + 'static,
    rx: Receiver<Command>,
    shared: Arc<Mutex<Snapshot>>,
    repaint: impl Fn(),
    is_hidden: Arc<AtomicBool>,
    no_mmio: bool,
    allow_cpu_clock: bool,
) {
    let mut cx = match build_ctx(&open, no_mmio, allow_cpu_clock) {
        Ok(cx) => cx,
        Err(e) => {
            let mut s = shared.lock().unwrap();
            s.error = Some(format!("{e:#}"));
            s.ready = true;
            drop(s);
            repaint();
            return;
        }
    };
    let mut transport = cx.smc.transport_name();
    let mut key_total = cx.smc.key_count().unwrap_or(0);

    loop {
        let hidden = is_hidden.load(Ordering::Relaxed);
        let start = Instant::now();

        // Watchdog: a long gap between two ticks means that the system was
        // suspended (Sleep/Hibernate) or that the SMC stopped answering.
        // The connection is rebuilt and the fan modes are applied again.
        if watchdog_expired(cx.last_tick, start) {
            crate::debug_log("SMC watchdog: long gap between ticks, reinitialising the SMC");
            cx.force_reinit();
        }

        // A panic inside the tick must not kill the worker for good.
        let snap = match guarded_tick(
            &mut cx,
            |cx| cx.tick(hidden),
            &open,
            no_mmio,
            allow_cpu_clock,
        ) {
            TickOutcome::Snapshot(snap) => snap,
            TickOutcome::Restarted => {
                transport = cx.smc.transport_name();
                key_total = cx.smc.key_count().unwrap_or(0);
                continue;
            }
            TickOutcome::Failed(e) => {
                let mut s = shared.lock().unwrap();
                s.error = Some(format!("{e:#}"));
                s.ready = true;
                drop(s);
                repaint();
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        {
            let mut s = shared.lock().unwrap();
            *s = snap;
            s.transport = transport.clone();
            s.key_total = key_total;
            s.ready = true;
        }
        // The UI thread is woken up on every cycle - also while the window is
        // hidden in the tray, because the numeric tray icon has to keep updating.
        repaint();

        let poll_ms = if hidden {
            cx.cfg.poll_ms.max(2000)
        } else {
            cx.cfg.poll_ms.clamp(1000, 1500)
        };
        let poll = Duration::from_millis(poll_ms);
        let deadline = start + poll;
        loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(wait) {
                Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => {
                    cx.restore_all();
                    return;
                }
                Ok(Command::SetMode(i, m)) => {
                    cx.cfg.fans.insert(i, m);
                    cx.cfg.save();
                    break; // apply immediately
                }
                Ok(Command::FullBlast(on)) => {
                    cx.full_blast = on;
                    if on {
                        cx.cfg.profile = Profile::FullBlast;
                    } else if cx.cfg.profile == Profile::FullBlast {
                        cx.cfg.profile = Profile::Custom;
                    }
                    cx.cfg.save();
                    break;
                }
                Ok(Command::SetProfile(p)) => {
                    cx.cfg.profile = p;
                    cx.full_blast = p == Profile::FullBlast;
                    cx.cfg.save();
                    break;
                }
                Ok(Command::SetPredictiveMode(m)) => {
                    cx.predictive_engine.set_mode(m);
                    cx.cfg.predictive_mode = m;
                    cx.cfg.save();
                    break;
                }
                Ok(Command::SmartSetup) => {
                    let msg = cx.perform_smart_setup();
                    cx.smart_setup_msg = Some((msg, Instant::now()));
                    break;
                }
                Ok(Command::Reinit) => {
                    let _ = cx.smc.reinit(!cx.no_mmio);
                    cx.discover();
                    break;
                }
                Ok(Command::SetPoll(ms)) => {
                    cx.cfg.poll_ms = ms.max(500);
                    cx.cfg.save();
                }
                Ok(Command::SetPrefs { fahrenheit, show_all, tray }) => {
                    cx.cfg.no_minimize_to_tray = !tray;
                    cx.cfg.fahrenheit = fahrenheit;
                    cx.cfg.show_all_sensors = show_all;
                    cx.cfg.save();
                    cx.discover_sensors();
                    break;
                }
                Ok(Command::SetCpuClock(settings)) => {
                    cx.cfg.cpu_thermal_scaling_enabled = settings.thermal_enabled;
                    cx.cfg.cpu_thermal_scaling_start = settings.start_c;
                    cx.cfg.cpu_thermal_scaling_max = settings.max_c;
                    cx.cfg.cpu_thermal_scaling_min_mhz = settings.min_mhz;
                    cx.cfg.cpu_app_profiles = settings.app_profiles;
                    cx.cfg.save();
                    break;
                }
                Err(RecvTimeoutError::Timeout) => break,
            }
        }
    }
}

impl Ctx {
    fn write_with_retry(&mut self, k: &Key, val: f64) -> anyhow::Result<()> {
        let mut last_err = None;
        for _ in 0..3 {
            match self.smc.write_f64(k, val) {
                Ok(()) => {
                    std::thread::sleep(Duration::from_millis(5));
                    return Ok(());
                }
                Err(e) => {
                    last_err = Some(e);
                    std::thread::sleep(Duration::from_millis(8));
                }
            }
        }
        if let Some(e) = last_err {
            Err(e)
        } else {
            anyhow::bail!("Write failed for key {}", key_str(k))
        }
    }

    fn discover(&mut self) {
        let _ = self.smc.reinit(!self.no_mmio);
        let count = self.smc.read_f64(&key("FNum")).unwrap_or(0.0) as u8;
        let has_md = self.smc.key_info(&fkey(0, "Md")).is_some();
        let has_fs = self.smc.key_info(&key("FS! ")).is_some();
        self.fans.clear();
        for i in 0..count.min(8) {
            let cur_min = self.smc.read_f64(&fkey(i, "Mn")).unwrap_or(1800.0);
            let default_min = if cur_min > 0.0 { cur_min } else { 1800.0 };
            let max = self.smc.read_f64(&fkey(i, "Mx")).unwrap_or(6000.0);
            // On Apple T2 / Intel Macs, control is ALWAYS done via forced target RPM (FnMd / FS! + FnTg)
            // FnMn is strictly read-only (error 0x86).
            let method = if self.smc.key_info(&fkey(i, "Md")).is_some() || has_md {
                Method::ForcedMd
            } else if has_fs {
                Method::ForcedFs
            } else {
                Method::ForcedMd
            };
            self.fans.push(Fan { index: i, default_min, max, method, applied: None });
        }
        if count == 0 {
            self.warnings.push("SMC reports no fans (FNum = 0)".into());
        }
        // Release any forced modes from a previous crashed run. NEVER write to FnMn!
        for i in 0..count.min(8) {
            let _ = self.write_with_retry(&fkey(i, "Md"), 0.0);
        }
        if has_fs {
            let _ = self.write_with_retry(&key("FS! "), 0.0);
        }
        self.cfg.saved_min.clear();
        self.cfg.save();
        self.discover_sensors();
        if self.cfg.is_first_run {
            self.cfg.is_first_run = false;
            let msg = self.perform_smart_setup();
            self.smart_setup_msg = Some((msg, Instant::now()));
        }
    }

    fn perform_smart_setup(&mut self) -> String {
        // 1. Scan available sensors to find best CPU and GPU sensors
        // Priority: TCXC (PECI) -> TC0E / TC0F (Die) -> TC0P -> TC1C..TC8C
        let cpu_sensor_key = self.sensor_keys.iter()
            .find(|(k, _, _)| key_str(k) == "TCXC")
            .or_else(|| self.sensor_keys.iter().find(|(k, _, _)| key_str(k) == "TC0E" || key_str(k) == "TC0F"))
            .or_else(|| self.sensor_keys.iter().find(|(k, _, _)| key_str(k) == "TC0P"))
            .or_else(|| self.sensor_keys.iter().find(|(k, _, _)| key_str(k) == "TC1C"))
            .map(|(k, _, _)| key_str(k))
            .unwrap_or_else(|| "TCXC".to_string());

        // Check if discrete GPU sensor is present with valid temperature > 10 °C
        let gpu_sensor_key = self.sensor_keys.iter()
            .find(|(k, _, _)| key_str(k) == "TG0D" || key_str(k) == "TGDD")
            .or_else(|| self.sensor_keys.iter().find(|(k, _, _)| key_str(k) == "TG0P"))
            .map(|(k, _, _)| key_str(k));

        let has_gpu = if let Some(ref gk_str) = gpu_sensor_key {
            let gk = crate::smc::key(gk_str);
            self.read_f64_cached(&gk).unwrap_or(0.0) > 10.0
        } else {
            false
        };

        // 2. Configure fan curves: start ramping at 62 �C, reach 100% at 93 �C
        let low = 62.0;
        let high = 93.0;
        let mut summary_parts = Vec::new();

        for i in 0..self.fans.len() {
            let fan_idx = self.fans[i].index;
            let chosen_key = if i == 1 && has_gpu {
                // Fan 2 (right fan) assigned to GPU on dual-fan MacBook Pros
                gpu_sensor_key.clone().unwrap()
            } else {
                cpu_sensor_key.clone()
            };

            let mode = FanMode::Sensor {
                key: chosen_key.clone(),
                low,
                high,
            };
            self.cfg.fans.insert(fan_idx, mode);
            let s_name = crate::sensors::name(&chosen_key).unwrap_or_else(|| chosen_key.clone());
            summary_parts.push(format!("Fan {} ({} {:.0}�C -> {:.0}�C)", fan_idx + 1, s_name, low, high));
        }

        // 3. Set profile to Custom & Predictive Cooling to Balanced
        self.cfg.profile = Profile::Custom;
        self.full_blast = false;
        self.cfg.predictive_mode = crate::config::PredictiveMode::Balanced;
        self.predictive_engine.set_mode(crate::config::PredictiveMode::Balanced);

        self.cfg.save();

        let desc = summary_parts.join(", ");
        format!("Auto-configured: {desc} + Predictive Balanced")
    }

    /// Hottest CPU / GPU temperature, used by the overheat guard.
    fn hottest(sensors: &[Sensor]) -> f64 {
        sensors
            .iter()
            .filter(|s| {
                s.kind == Kind::Temperature
                    && (s.key == "TCXC" || s.key == "TC0P" || s.key == "TC0D" || s.key == "TG0D" || s.key == "TG0P")
            })
            .map(|s| s.value)
            .fold(0.0, f64::max)
    }

    fn discover_sensors(&mut self) {
        self.sensor_keys.clear();
        let show_all = self.cfg.show_all_sensors;
        for k in self.smc.all_keys() {
            let ks = key_str(&k);
            let Some(kind) = Kind::from_key(&ks) else { continue };
            let Some(info) = self.smc.key_info(&k) else { continue };
            if info.len > 8 {
                continue;
            }
            // Retry up to 3 times with 8ms delay so sensor list is complete and stable
            let mut read_val = None;
            for _ in 0..3 {
                if let Some(v) = self.smc.read_f64(&k) {
                    read_val = Some(v);
                    break;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            let Some(v) = read_val else { continue };
            if !kind.plausible(v) {
                continue;
            }
            let named = sensors::name(&ks);
            if named.is_none() && !show_all {
                continue;
            }
            let name = named.unwrap_or_else(|| ks.clone());
            self.sensor_keys.push((k, kind, name));
        }
        self.sensor_keys.sort_by(|a, b| a.1.cmp(&b.1).then(a.2.cmp(&b.2)));
    }

    fn read_f64_cached(&mut self, k: &Key) -> Option<f64> {
        match self.smc.read_f64(k) {
            Some(v) => {
                self.smc_read_successes += 1;
                self.cache.insert(*k, CachedReading { value: v, stale_count: 0 });
                Some(v)
            }
            None => {
                // Count the raw failures: the cache below hides up to three
                // of them, but the watchdog has to see the real number.
                self.smc_read_failures += 1;
                if let Some(entry) = self.cache.get_mut(k) {
                    if entry.stale_count < 3 {
                        entry.stale_count += 1;
                        Some(entry.value)
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
        }
    }

    /// Rebuild the SMC connection and apply the fan modes again.
    ///
    /// Used after a suspend/resume cycle and when the SMC stopped answering:
    /// the caches are dropped and every fan gets its current mode written to
    /// the SMC once more (manual target or automatic control).
    fn force_reinit(&mut self) {
        if let Err(e) = self.smc.reinit(!self.no_mmio) {
            crate::debug_log(&format!("SMC watchdog: reinit failed: {e:#}"));
        }
        self.cache.clear();
        self.smoothed_targets.clear();
        self.peak_temps.clear();
        self.smc_read_failures = 0;
        self.smc_read_successes = 0;
        self.reapply_fans();
    }

    /// Write the current fan modes to the SMC again.
    fn reapply_fans(&mut self) {
        for fi in 0..self.fans.len() {
            let (i, method, applied) = (
                self.fans[fi].index,
                self.fans[fi].method,
                self.fans[fi].applied,
            );
            // Some(rpm) re-enters forced mode with the current target,
            // None hands the fan back to the automatic SMC control.
            let _ = self.write_target(i, method, applied);
        }
    }

    fn tick(&mut self, hidden: bool) -> Snapshot {
        let now = Instant::now();
        // The watchdog in `run()` compares this timestamp with the next tick.
        self.last_tick = now;
        // The read counters describe the current tick only.
        self.smc_read_failures = 0;
        self.smc_read_successes = 0;

        // 1. In the very beginning of the sensor update cycle (before fan control commands):
        // Read CPU PECI (TCXC, fallback to TC1C or TC0P) and immediately write to Local\WMF_CpuTemp (4-byte float)
        let cpu_temp = self.read_f64_cached(&key("TCXC"))
            .or_else(|| self.read_f64_cached(&key("TC1C")))
            .or_else(|| self.read_f64_cached(&key("TC0P")))
            .unwrap_or(0.0);
        self.shmem.write_cpu_temp(cpu_temp);

        let mut needed_keys: Vec<Key> = Vec::new();
        if hidden {
            // Poll every plausible hot-point key even in tray/background mode. MAX
            // must be based on a fresh SMC transaction, never an old cache entry.
            for (k, kind, _) in &self.sensor_keys {
                if *kind == Kind::Temperature {
                    let ks = key_str(k);
                    if ks.starts_with("TC") || ks.starts_with("TG")
                        || matches!(ks.as_str(), "TPCD" | "TN0P" | "TW0P" | "TM0P") {
                        needed_keys.push(*k);
                    }
                }
            }
            // Essential keys for tray icon & CPU temp
            needed_keys.push(key("TC0P"));
            needed_keys.push(key("TCXC"));
            needed_keys.push(key("TC1C"));
            // Overheat protection sensors
            needed_keys.push(key("TG0P"));
            needed_keys.push(key("TG0D"));
            // Power telemetry for predictive cooling
            needed_keys.push(key("PCPT"));
            needed_keys.push(key("PCTR"));
            needed_keys.push(key("PCPC"));
            needed_keys.push(key("PC0R"));
            needed_keys.push(key("PG0R"));
            needed_keys.push(key("PSTR"));
            // Active fan curve sensor(s)
            for fi in 0..self.fans.len() {
                let mode = self.cfg.fans.get(&self.fans[fi].index).cloned().unwrap_or_default();
                if let FanMode::Sensor { ref key, .. } = mode {
                    needed_keys.push(crate::smc::key(key));
                }
            }
        }

        let mut sensors = Vec::with_capacity(self.sensor_keys.len() + 1);
        let mut fresh_hot_sensors = Vec::new();
        let sensor_keys = self.sensor_keys.clone();
        for (k, kind, name) in &sensor_keys {
            if hidden && !needed_keys.contains(k) {
                // Background mode: reuse cached value if available, avoid bus transaction
                if let Some(entry) = self.cache.get(k) {
                    sensors.push(Sensor { key: key_str(k), name: name.clone(), kind: *kind, value: entry.value });
                }
                continue;
            }
            if let Some(v) = self.read_f64_cached(k) {
                let sensor = Sensor { key: key_str(k), name: name.clone(), kind: *kind, value: v };
                if self.cache.get(k).is_some_and(|entry| entry.stale_count == 0) {
                    fresh_hot_sensors.push(sensor.clone());
                }
                sensors.push(sensor);
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        // Virtual sensor: Highest Temp Overall (maximum of hot CPU/GPU sensors)
        if let Some((val, key, name)) = highest_hot_sensor(&fresh_hot_sensors) {
            sensors.push(Sensor {
                key: VIRTUAL_HIGHEST_KEY.to_string(),
                name: format!("Highest Temp Overall ({key}: {name})"),
                kind: Kind::Temperature,
                value: val,
            });
        }

        // 2. Predictive Thermal Engine update:
        // Read CPU Package / System power from SMC (fallback to load-based estimate)
        let cpu_pwr = self.read_f64_cached(&key("PCPT"))
            .or_else(|| self.read_f64_cached(&key("PCTR")))
            .or_else(|| self.read_f64_cached(&key("PCPC")))
            .or_else(|| self.read_f64_cached(&key("PC0R")))
            .or_else(|| self.read_f64_cached(&key("PSTR")));
        let gpu_pwr = self.read_f64_cached(&key("PG0R"))
            .or_else(|| self.read_f64_cached(&key("PGTR")))
            .unwrap_or(0.0);
        let total_pwr = cpu_pwr.map(|p| p + gpu_pwr);

        self.predictive_state = self.predictive_engine.update(cpu_temp, total_pwr);
        if self.predictive_engine.check_and_clear_save_request() {
            self.cfg.predictive_thermal_gain = Some(self.predictive_engine.current_gain());
            self.cfg.save();
        }

        // Overheat guard (hysteresis 90 �C on / 85 �C off)
        let hot = Self::hottest(&sensors).max(cpu_temp);
        if hot >= OVERHEAT_ON {
            self.overheat = true;
        } else if hot < OVERHEAT_OFF {
            self.overheat = false;
        }

        // The separate CPU worker applies both policies without blocking fan control.
        let settings = CpuClockSettings {
            thermal_enabled: self.cfg.cpu_thermal_scaling_enabled,
            start_c: self.cfg.cpu_thermal_scaling_start,
            max_c: self.cfg.cpu_thermal_scaling_max,
            min_mhz: self.cfg.cpu_thermal_scaling_min_mhz,
            app_profiles: self.cfg.cpu_app_profiles.clone(),
        };
        // In demo mode the simulated SMC must never touch the real power plan.
        let cpu_wanted = self.allow_cpu_clock
            && (settings.thermal_enabled || settings.app_profiles.values().any(|&v| v != 0));
        let cpu_result = if cpu_wanted {
            self.cpu_clock_requested = true;
            self.cpu_clock_started = true;
            update_cpu_clock(highest_hot_sensor(&fresh_hot_sensors).map(|x| x.0), settings)
        } else if self.cpu_clock_requested {
            // The feature was switched off: release a limit that is still applied.
            self.cpu_clock_requested = false;
            update_cpu_clock(None, settings)
        } else if self.allow_cpu_clock && !self.cpu_clock_started {
            // First start: let the power worker clean up a limit that a previous
            // (killed) run may have left behind.
            self.cpu_clock_started = true;
            update_cpu_clock(None, settings)
        } else {
            Ok(())
        };
        let status = crate::cpupower::get_cpu_clock_control();
        let status = status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.cpu_clock_active = status.enabled;
        self.last_cpu_limit = status.last_cpu_limit;

        let mut fans = Vec::new();
        let mut errors = Vec::new();
        if let Err(e) = cpu_result { errors.push(format!("CPU clock control: {e:#}")); }
        if let Some(e) = status.error { errors.push(format!("CPU clock control: {e}")); }
        if self.overheat {
            errors.push(format!("Overheat guard active ({hot:.0} �C): fans at maximum"));
        }

        let active_profile = self.cfg.profile;
        let is_blast = self.full_blast || active_profile == Profile::FullBlast;

        for fi in 0..self.fans.len() {
            let mode = self.cfg.fans.get(&self.fans[fi].index).cloned().unwrap_or_default();
            let target = match active_profile {
                _ if is_blast => Some(self.fans[fi].max),
                _ if self.overheat => Some(self.fans[fi].max),
                Profile::Auto => None,
                Profile::Silent => Some(self.fans[fi].default_min),
                Profile::FullBlast => Some(self.fans[fi].max),
                Profile::Custom => self.target_for(fi, &mode, &sensors),
            };
            if let Err(e) = self.apply(fi, target) {
                errors.push(format!("Fan {}: {e:#}", self.fans[fi].index + 1));
            }
            let (idx, default_min, max, applied, method) = {
                let f = &self.fans[fi];
                (f.index, f.default_min, f.max, f.applied, f.method)
            };
            let actual_read = self.read_f64_cached(&fkey(idx, "Ac"));
            let actual = actual_read.unwrap_or(0.0);
            std::thread::sleep(Duration::from_millis(2));
            let min = self.read_f64_cached(&fkey(idx, "Mn")).unwrap_or(default_min);
            std::thread::sleep(Duration::from_millis(2));

            let predictive_boost = if self.predictive_engine.is_enabled()
                && self.predictive_state.boost_c > 0.5
                && matches!(mode, FanMode::Sensor { .. })
            {
                Some(self.predictive_state.boost_c)
            } else {
                None
            };

            fans.push(FanState {
                index: idx,
                actual,
                min,
                max,
                default_min,
                requested: applied,
                mode,
                method: match method {
                    Method::ForcedMd => "forced (FnMd)",
                    Method::ForcedFs => "forced (FS!)",
                },
                predictive_boost,
            });
        }

        // The SMC stopped answering: not a single read succeeded in this tick
        // and several reads failed -> rebuild the connection and apply the
        // fan modes again.
        if self.smc_read_successes == 0 && self.smc_read_failures >= SMC_ERROR_LIMIT {
            crate::debug_log("SMC watchdog: no readable SMC data, reinitialising the SMC");
            self.force_reinit();
        }

        // Update full status in Windows Named Shared Memory Local\WMF_CpuTemp
        let fan1 = fans.get(0).map(|f| f.actual).unwrap_or(0.0);
        let fan2 = fans.get(1).map(|f| f.actual).unwrap_or(0.0);
        self.shmem.write_status(cpu_temp, fan1, fan2);

        let mut warnings = self.warnings.clone();
        warnings.extend(errors);
        let poll_ms = if hidden {
            self.cfg.poll_ms.max(2000)
        } else {
            self.cfg.poll_ms.clamp(1000, 1500)
        };
        let smart_msg = if let Some((msg, created)) = &self.smart_setup_msg {
            if created.elapsed() < Duration::from_secs(8) {
                Some(msg.clone())
            } else {
                None
            }
        } else {
            None
        };
        Snapshot {
            fans,
            sensors,
            warnings,
            poll: Duration::from_millis(poll_ms),
            full_blast: is_blast,
            profile: active_profile,
            predictive: self.predictive_state.clone(),
            smart_setup_msg: smart_msg,
            ..Default::default()
        }
    }

    fn target_for(&mut self, fi: usize, mode: &FanMode, sensors: &[Sensor]) -> Option<f64> {
        let (idx, default_min, max) = {
            let f = &self.fans[fi];
            (f.index, f.default_min, f.max)
        };
        match mode {
            FanMode::Auto => None,
            FanMode::Constant { rpm } => {
                let clamped = rpm.clamp(default_min, max);
                self.smoothed_targets.insert(idx, clamped);
                Some(clamped)
            }
            FanMode::Sensor { key, low, high } => {
                // Fail safe: if the sensor disappears, run at full speed.
                // Virtual sensor: __HIGHEST_TEMP__ -> use highest hot sensor
                let t = if key == VIRTUAL_HIGHEST_KEY {
                    highest_hot_sensor(sensors).map(|(v, _, _)| v)
                } else {
                    sensors.iter().find(|s| &s.key == key).map(|s| s.value)
                };
                let Some(t) = t else {
                    return Some(max);
                };

                // Adaptive Predictive Cooling: feedforward ahead of silicon temperature rise
                let effective_input_t = if self.predictive_engine.is_enabled()
                    && (key.starts_with("TC") || key.starts_with("TG") || key == VIRTUAL_HIGHEST_KEY)
                {
                    t + self.predictive_state.boost_c
                } else {
                    t
                };

                // Hysteresis: only lower the tracked temperature after a 2.5 �C cooldown
                let peak = self.peak_temps.entry(idx).or_insert(effective_input_t);
                if effective_input_t > *peak {
                    *peak = effective_input_t;
                } else if effective_input_t < *peak - 2.5 {
                    *peak = effective_input_t + 2.5;
                }
                let effective_t = (*peak).max(effective_input_t);
                let span = (high - low).max(1.0);
                let r = ((effective_t - low) / span).clamp(0.0, 1.0);
                // Acoustic power curve ratio.powf(1.4) keeps fans quiet (2000-3400 RPM) at 60-75�C
                let ratio = r.powf(1.4);
                let raw_target = default_min + (max - default_min) * ratio;
                let target_clamped = raw_target.clamp(default_min, max);

                // Smooth RPM ramping: max +250 RPM up, max -80 RPM down per cycle
                let prev = self.smoothed_targets.entry(idx).or_insert(target_clamped);
                if target_clamped > *prev {
                    *prev = (*prev + 250.0).min(target_clamped);
                } else if target_clamped < *prev {
                    *prev = (*prev - 80.0).max(target_clamped);
                }
                Some(*prev)
            }
        }
    }

    fn apply(&mut self, fi: usize, target: Option<f64>) -> anyhow::Result<()> {
        let (index, method, applied) = {
            let f = &self.fans[fi];
            (f.index, f.method, f.applied)
        };
        // Skip tiny changes to avoid hammering the SMC.
        let changed = match (applied, target) {
            (None, None) => false,
            (Some(a), Some(t)) => (a - t).abs() >= 25.0,
            _ => true,
        };
        if !changed {
            return Ok(());
        }
        let res = self.write_target(index, method, target);
        if res.is_ok() {
            self.fans[fi].applied = target;
        }
        res
    }

    fn write_target(&mut self, i: u8, method: Method, target: Option<f64>) -> anyhow::Result<()> {
        match (method, target) {
            (Method::ForcedMd, Some(rpm)) => {
                // 1. Enable forced mode for fan i: FnMd = 1.0
                let _ = self.write_with_retry(&fkey(i, "Md"), 1.0);
                // 2. Set target RPM for fan i: FnTg = rpm
                self.write_with_retry(&fkey(i, "Tg"), rpm)
            }
            (Method::ForcedMd, None) => {
                // Return fan i to automatic SMC hardware control: FnMd = 0.0
                self.write_with_retry(&fkey(i, "Md"), 0.0)
            }
            (Method::ForcedFs, Some(rpm)) => {
                let cur = self.smc.read_f64(&key("FS! ")).unwrap_or(0.0) as u16;
                let bit = 1u16 << i;
                let next = cur | bit;
                let _ = self.write_with_retry(&key("FS! "), next as f64);
                self.write_with_retry(&fkey(i, "Tg"), rpm)
            }
            (Method::ForcedFs, None) => {
                let cur = self.smc.read_f64(&key("FS! ")).unwrap_or(0.0) as u16;
                let bit = 1u16 << i;
                let next = cur & !bit;
                self.write_with_retry(&key("FS! "), next as f64)
            }
        }
    }

    /// Hand every fan back to the SMC.
    fn restore_all(&mut self) {
        for fi in 0..self.fans.len() {
            let (i, m) = (self.fans[fi].index, self.fans[fi].method);
            let _ = self.write_target(i, m, None);
            self.fans[fi].applied = None;
        }
        if self.smc.key_info(&key("FS! ")).is_some() {
            let _ = self.write_with_retry(&key("FS! "), 0.0);
        }
        // Restore CPU clock control to original settings
        let _ = crate::cpupower::restore_cpu_clock_control();
        self.cfg.saved_min.clear();
        self.cfg.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for(w: &Worker, pred: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let start = Instant::now();
        loop {
            let s = w.shared.lock().unwrap().clone();
            if s.ready && pred(&s) {
                return s;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "timeout: {s:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn modes_and_restore() {
        let dir = std::env::temp_dir().join("wmf-control-test");
        let _ = std::fs::remove_dir_all(&dir);
        unsafe { std::env::set_var("APPDATA", &dir) };

        // The simulated SMC never touches the real power plan.
        let w = Worker::spawn(|| Ok(Smc::simulated()), || {}, Arc::new(AtomicBool::new(false)), false, false);
        let s = wait_for(&w, |s| s.fans.len() == 2);
        assert_eq!(s.fans[0].min, 1800.0);
        assert!(s.sensors.iter().any(|x| x.key == "TC0P"));

        // constant: target speed set
        w.tx.send(Command::SetMode(0, FanMode::Constant { rpm: 4000.0 })).unwrap();
        let s = wait_for(&w, |s| s.fans[0].requested == Some(4000.0));
        assert_eq!(s.fans[0].requested, Some(4000.0));

        // clamped to [default_min, max]
        w.tx.send(Command::SetMode(1, FanMode::Constant { rpm: 99999.0 })).unwrap();
        wait_for(&w, |s| s.fans[1].requested == Some(5800.0));

        // sensor based: TC0P is between 20 and 200 -> somewhere between min and max
        w.tx.send(Command::SetMode(0, FanMode::Sensor { key: "TC0P".into(), low: 20.0, high: 200.0 })).unwrap();
        let s = wait_for(&w, |s| matches!(s.fans[0].mode, FanMode::Sensor { .. }));
        let r = s.fans[0].requested.unwrap();
        assert!(r > 1800.0 && r < 5300.0, "{r}");

        // missing sensor -> fail safe to max
        w.tx.send(Command::SetMode(0, FanMode::Sensor { key: "NONE".into(), low: 40.0, high: 80.0 })).unwrap();
        wait_for(&w, |s| s.fans[0].requested == Some(5300.0));

        // full blast: every fan at max, then back to its own mode
        w.tx.send(Command::SetMode(1, FanMode::Auto)).unwrap();
        wait_for(&w, |s| s.fans[1].requested.is_none());
        w.tx.send(Command::FullBlast(true)).unwrap();
        wait_for(&w, |s| s.full_blast && s.fans[0].requested == Some(5300.0) && s.fans[1].requested == Some(5800.0));
        w.tx.send(Command::FullBlast(false)).unwrap();
        wait_for(&w, |s| !s.full_blast && s.fans[1].requested.is_none());

        // auto restores factory min
        w.tx.send(Command::SetMode(0, FanMode::Auto)).unwrap();
        let s = wait_for(&w, |s| s.fans[0].requested.is_none());
        assert_eq!(s.fans[0].min, 1800.0);

        // shutdown restores everything and clears the crash-recovery record
        w.shutdown();
        assert!(Config::load().saved_min.is_empty());
    }

    #[test]
    fn watchdog_detects_long_gaps() {
        let now = Instant::now();
        // A normal poll interval (1-2 s) must not trigger the watchdog.
        assert!(!watchdog_expired(now - Duration::from_millis(1500), now));
        // A suspend/resume (gap > 10 s) has to trigger it.
        assert!(watchdog_expired(now - Duration::from_secs(11), now));
        assert!(watchdog_expired(now - Duration::from_secs(120), now));
    }

    #[test]
    fn panicking_tick_restarts_the_worker() {
        let dir = std::env::temp_dir().join("wmf-control-test-watchdog");
        let _ = std::fs::remove_dir_all(&dir);
        unsafe { std::env::set_var("APPDATA", &dir) };

        let mut cx = build_ctx(&|| Ok(Smc::simulated()), false, false).expect("ctx");
        assert_eq!(cx.fans.len(), 2);

        // A panic inside the tick must be caught, the context must be rebuilt
        // and the worker has to continue working afterwards.
        let outcome = guarded_tick(
            &mut cx,
            |_| panic!("simulated panic inside the tick"),
            &|| Ok(Smc::simulated()),
            false,
            false,
        );
        assert!(matches!(outcome, TickOutcome::Restarted), "unexpected outcome");
        assert_eq!(cx.fans.len(), 2, "the SMC has to be rediscovered");
        assert!(!cx.smc.transport_name().is_empty());

        // The rebuilt context still ticks normally.
        let outcome = guarded_tick(&mut cx, |cx| cx.tick(true), &|| Ok(Smc::simulated()), false, false);
        match outcome {
            TickOutcome::Snapshot(s) => {
                assert_eq!(s.fans.len(), 2);
                assert!(s.error.is_none(), "{:?}", s.error);
            }
            _ => panic!("the tick after the restart has to work"),
        }
    }

    #[test]
    fn failed_smc_reopen_is_reported() {
        let dir = std::env::temp_dir().join("wmf-control-test-watchdog-fail");
        let _ = std::fs::remove_dir_all(&dir);
        unsafe { std::env::set_var("APPDATA", &dir) };

        let mut cx = build_ctx(&|| Ok(Smc::simulated()), false, false).expect("ctx");
        let outcome = guarded_tick(
            &mut cx,
            |_| panic!("simulated panic"),
            &|| Err(anyhow::anyhow!("SMC unavailable")),
            false,
            false,
        );
        assert!(matches!(outcome, TickOutcome::Failed(_)), "unexpected outcome");
    }
}
