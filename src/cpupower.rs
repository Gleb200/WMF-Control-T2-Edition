// WMF Control (Windows Mac Fan Control) - MIT License
//! CPU frequency limits through the standard Windows power-management API.
//!
//! `PROCFREQMAX` (a hidden setting of the processor subgroup) is a *global*
//! power-plan limit, so it can only be applied per power plan, never per
//! process.  Every call into `powrprof.dll` happens on one dedicated
//! background thread so neither the UI nor the fan-control worker can ever
//! block on the power API.
//!
//! The limits are always written through the documented power API
//! (`PowerWriteACValueIndex` / `PowerWriteDCValueIndex` +
//! `PowerSetActiveScheme`); no registry keys and no drivers are touched.

use anyhow::{Result, anyhow, bail};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock, mpsc};

// Native GUID layout, including its required four-byte alignment.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Guid { data1: u32, data2: u16, data3: u16, data4: [u8; 8] }
const PROCESSOR: Guid = Guid { data1: 0x54533251, data2: 0x82be, data3: 0x4824, data4: [0x96, 0xc1, 0x47, 0xb6, 0x0b, 0x74, 0x0d, 0x00] };
const FREQ_MAX: Guid = Guid { data1: 0x75b0ae3f, data2: 0xbce0, data3: 0x45a7, data4: [0x8c, 0x89, 0xc9, 0x61, 0x1c, 0x25, 0xe1, 0x00] };

type WriteValue = unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid, *const Guid, u32) -> u32;
type ReadValue = unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid, *const Guid, *mut u32) -> u32;

struct PowerApi {
    _power: libloading::Library,
    _kernel: libloading::Library,
    get: unsafe extern "system" fn(*mut c_void, *mut *mut Guid) -> u32,
    set: unsafe extern "system" fn(*mut c_void, *const Guid) -> u32,
    ac: WriteValue,
    dc: WriteValue,
    read_ac: Option<ReadValue>,
    read_dc: Option<ReadValue>,
    free: unsafe extern "system" fn(*mut c_void) -> *mut c_void,
}

impl PowerApi {
    fn new() -> Result<Self> {
        let power = unsafe { libloading::Library::new("powrprof.dll") }?;
        let kernel = unsafe { libloading::Library::new("kernel32.dll") }?;
        unsafe {
            let get = *power.get(b"PowerGetActiveScheme\0")?;
            let set = *power.get(b"PowerSetActiveScheme\0")?;
            let ac = *power.get(b"PowerWriteACValueIndex\0")?;
            let dc = *power.get(b"PowerWriteDCValueIndex\0")?;
            let read_ac = power.get::<ReadValue>(b"PowerReadACValueIndex\0").ok().map(|s| *s);
            let read_dc = power.get::<ReadValue>(b"PowerReadDCValueIndex\0").ok().map(|s| *s);
            let free = *kernel.get(b"LocalFree\0")?;
            Ok(Self { _power: power, _kernel: kernel, get, set, ac, dc, read_ac, read_dc, free })
        }
    }

    /// The GUID of the currently active power scheme.
    fn active(&self) -> Result<Guid> {
        let mut p = std::ptr::null_mut();
        let code = unsafe { (self.get)(std::ptr::null_mut(), &mut p) };
        if code != 0 { bail!("PowerGetActiveScheme failed ({code})"); }
        if p.is_null() { bail!("PowerGetActiveScheme returned null"); }
        let result = unsafe { *p };
        // The scheme GUID is allocated by the power API and must be released.
        unsafe { (self.free)(p.cast()); }
        Ok(result)
    }

    /// Current AC / DC values of `PROCFREQMAX` (0 = no limit).
    fn read_values(&self, scheme: &Guid) -> (u32, u32) {
        let mut ac = 0u32;
        let mut dc = 0u32;
        if let Some(read) = self.read_ac {
            unsafe { read(std::ptr::null_mut(), scheme, &PROCESSOR, &FREQ_MAX, &mut ac) };
        }
        if let Some(read) = self.read_dc {
            unsafe { read(std::ptr::null_mut(), scheme, &PROCESSOR, &FREQ_MAX, &mut dc) };
        }
        (ac, dc)
    }

    /// Write the AC and the DC value of `PROCFREQMAX` for one scheme.
    fn write_values(&self, scheme: &Guid, ac: u32, dc: u32) -> Result<()> {
        let ac_code = unsafe { (self.ac)(std::ptr::null_mut(), scheme, &PROCESSOR, &FREQ_MAX, ac) };
        let dc_code = unsafe { (self.dc)(std::ptr::null_mut(), scheme, &PROCESSOR, &FREQ_MAX, dc) };
        if ac_code != 0 || dc_code != 0 {
            bail!("PowerWrite frequency failed (AC={ac_code}, DC={dc_code})");
        }
        Ok(())
    }

    /// Re-activate the scheme so the new value takes effect, but never switch
    /// away from a plan the user selected in the meantime.
    fn activate(&self, scheme: &Guid) -> Result<()> {
        if self.active()? == *scheme {
            let code = unsafe { (self.set)(std::ptr::null_mut(), scheme) };
            if code != 0 { bail!("PowerSetActiveScheme failed ({code})"); }
        }
        Ok(())
    }
}

/// Status shown in the UI.
#[derive(Clone, Debug, Default)]
pub struct CpuClockControl {
    pub enabled: bool,
    /// Limit that is currently applied (MHz, 0 = unlimited).
    pub last_cpu_limit: u32,
    /// Limit that was requested by the policies (MHz, 0 = unlimited).
    pub requested_mhz: u32,
    pub error: Option<String>,
    /// Executable of the foreground window (per-app profiles).
    pub foreground_exe: Option<String>,
}

static STATUS: OnceLock<Arc<Mutex<CpuClockControl>>> = OnceLock::new();
pub fn get_cpu_clock_control() -> Arc<Mutex<CpuClockControl>> {
    STATUS.get_or_init(|| Arc::new(Mutex::new(CpuClockControl::default()))).clone()
}

/// Settings of both policies, forwarded to the power worker.
#[derive(Clone, Debug)]
pub struct CpuClockSettings {
    pub thermal_enabled: bool,
    pub start_c: f64,
    pub max_c: f64,
    pub min_mhz: u32,
    pub app_profiles: BTreeMap<String, u32>,
}

/// Frequency the ramp starts from once the temperature crosses `start_c`.
/// 0 means "unlimited" and is used below `start_c`.
const RAMP_TOP_MHZ: f64 = 4000.0;

/// Linear ramp: <= start_c => unlimited, >= max_c => min_mhz.
fn thermal_limit(temp: Option<f64>, settings: &CpuClockSettings) -> Result<u32> {
    if !settings.thermal_enabled { return Ok(0); }
    if !settings.start_c.is_finite() || !settings.max_c.is_finite()
        || settings.start_c >= settings.max_c
        || !(800..=5000).contains(&settings.min_mhz)
    {
        bail!("Invalid CPU thermal settings (start must be below max, minimum 800-5000 MHz)");
    }
    let temp = temp.filter(|v| v.is_finite() && *v >= 10.0 && *v <= 125.0)
        .ok_or_else(|| anyhow!("CPU temperature unavailable"))?;
    if temp <= settings.start_c { return Ok(0); }
    let ratio = ((temp - settings.start_c) / (settings.max_c - settings.start_c)).clamp(0.0, 1.0);
    let limit = settings.min_mhz as f64 + (RAMP_TOP_MHZ - settings.min_mhz as f64) * (1.0 - ratio);
    Ok(limit.round().clamp(settings.min_mhz as f64, RAMP_TOP_MHZ) as u32)
}

/// Combine two limits; 0 means "unlimited", the lower limit wins.
fn combine(a: u32, b: u32) -> u32 {
    match (a, b) { (0, x) | (x, 0) => x, (x, y) => x.min(y) }
}

/// Lowest limit configured for the given foreground executable.
fn app_limit(profiles: &BTreeMap<String, u32>, exe: Option<&str>) -> u32 {
    let Some(exe) = exe else { return 0 };
    profiles.iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case(exe))
        .map(|(_, &mhz)| mhz)
        .fold(0, combine)
}

/// Name of the foreground executable (None when it cannot be determined).
#[cfg(windows)]
fn foreground_exe() -> Option<String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() { return None; }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 { return None; }
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE { return None; }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = None;
        let mut ok = Process32FirstW(snapshot, &mut entry);
        while ok != 0 {
            if entry.th32ProcessID == pid {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                found = Some(String::from_utf16_lossy(&entry.szExeFile[..len]));
                break;
            }
            ok = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
        found
    }
}
#[cfg(not(windows))]
fn foreground_exe() -> Option<String> { None }

// ---------------------------------------------------------------------------
// Crash recovery
//
// A limit that is still active when the process dies (crash, "End task", hard
// kill) would keep the CPU capped forever.  A small state file remembers that
// we modified a plan, so the next start can undo it.
// ---------------------------------------------------------------------------

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct ClockState {
    /// True while a limit written by this app may still be active.
    dirty: bool,
    /// Values that were active before we touched the plan.
    saved_ac: u32,
    saved_dc: u32,
}

fn state_path() -> std::path::PathBuf {
    crate::config::Config::dir().join("cpu-clock-state.json")
}

fn read_state() -> ClockState {
    std::fs::read_to_string(state_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn write_state(state: &ClockState) {
    let path = state_path();
    if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
    if let Ok(s) = serde_json::to_string_pretty(state) { let _ = std::fs::write(path, s); }
}

// ---------------------------------------------------------------------------
// Worker
// ---------------------------------------------------------------------------

enum Message {
    Update { temp: Option<f64>, settings: CpuClockSettings },
    Reset(mpsc::Sender<Result<()>>),
}

static WORKER: OnceLock<mpsc::Sender<Message>> = OnceLock::new();

fn worker() -> &'static mpsc::Sender<Message> {
    WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("cpu-power-worker".into())
            .spawn(move || {
                let mut api: Option<PowerApi> = None;
                // (scheme, original AC, original DC) of every plan we touched.
                let mut touched: Vec<(Guid, u32, u32)> = Vec::new();
                let mut applied: Option<(Guid, u32)> = None;
                let mut recovered = false;

                while let Ok(message) = rx.recv() {
                    match message {
                        Message::Update { temp, settings } => {
                            let profiles_active = settings.app_profiles.values().any(|&v| v != 0);
                            // Only look at the foreground window when per-app profiles exist.
                            let exe = if profiles_active { foreground_exe() } else { None };
                            let thermal = thermal_limit(temp, &settings);
                            let config_error = thermal.as_ref().err().map(|e| format!("{e:#}"));
                            let app = app_limit(&settings.app_profiles, exe.as_deref());
                            // A lost sensor or an invalid configuration must never silently
                            // remove an existing cap.
                            let keep = applied.map_or(0, |x| x.1);
                            let desired = combine(thermal.unwrap_or(keep), app);

                            let result: Result<()> = (|| {
                                if api.is_none() {
                                    api = Some(PowerApi::new()?);
                                }
                                let power = api.as_ref().unwrap();
                                if !recovered {
                                    recovered = true;
                                    // Undo a limit that a previous (killed) run left behind.
                                    // This has to happen on every start, also when no
                                    // policy is active at the moment.
                                    let state = read_state();
                                    if state.dirty {
                                        let scheme = power.active()?;
                                        power.write_values(&scheme, 0, 0)?;
                                        power.activate(&scheme)?;
                                        write_state(&ClockState::default());
                                    }
                                }
                                if desired == 0 && touched.is_empty() { return Ok(()); }
                                let scheme = power.active()?;
                                if !touched.iter().any(|(g, _, _)| *g == scheme) {
                                    let (orig_ac, orig_dc) = power.read_values(&scheme);
                                    touched.push((scheme, orig_ac, orig_dc));
                                    write_state(&ClockState { dirty: true, saved_ac: orig_ac, saved_dc: orig_dc });
                                }
                                if applied != Some((scheme, desired)) {
                                    power.write_values(&scheme, desired, desired)?;
                                    power.activate(&scheme)?;
                                    applied = Some((scheme, desired));
                                }
                                Ok(())
                            })();

                            let status = get_cpu_clock_control();
                            let mut status = status.lock().unwrap_or_else(|e| e.into_inner());
                            status.enabled = settings.thermal_enabled || profiles_active;
                            status.requested_mhz = desired;
                            status.last_cpu_limit = applied.map_or(0, |x| x.1);
                            status.foreground_exe = exe;
                            status.error = result.err().map(|e| format!("{e:#}")).or(config_error);
                        }
                        Message::Reset(reply) => {
                            let mut errors = Vec::new();
                            if let Some(power) = &api {
                                for (scheme, orig_ac, orig_dc) in touched.drain(..) {
                                    if let Err(e) = power.write_values(&scheme, orig_ac, orig_dc) {
                                        errors.push(format!("{e:#}"));
                                        continue;
                                    }
                                    if let Err(e) = power.activate(&scheme) {
                                        errors.push(format!("{e:#}"));
                                    }
                                }
                            }
                            if errors.is_empty() {
                                applied = None;
                                write_state(&ClockState::default());
                            }
                            let result = if errors.is_empty() {
                                Ok(())
                            } else {
                                Err(anyhow!(errors.join("; ")))
                            };
                            let status = get_cpu_clock_control();
                            let mut status = status.lock().unwrap_or_else(|e| e.into_inner());
                            status.error = result.as_ref().err().map(|e| format!("{e:#}"));
                            if result.is_ok() {
                                status.last_cpu_limit = 0;
                                status.requested_mhz = 0;
                                status.enabled = false;
                            }
                            let _ = reply.send(result);
                        }
                    }
                }
            })
            .expect("spawn CPU power worker");
        tx
    })
}

/// Queue a control update; all Windows power APIs run on the CPU worker.
pub fn update_cpu_clock(temp: Option<f64>, settings: CpuClockSettings) -> Result<()> {
    worker()
        .send(Message::Update { temp, settings })
        .map_err(|e| anyhow!("CPU power worker stopped: {e}"))
}

/// Restore every plan this process touched and wait for the result.
pub fn restore_cpu_clock_control() -> Result<()> {
    let Some(tx) = WORKER.get() else { return Ok(()); };
    let (reply, rx) = mpsc::channel();
    tx.send(Message::Reset(reply)).map_err(|e| anyhow!("CPU power worker stopped: {e}"))?;
    rx.recv().map_err(|e| anyhow!("CPU power worker stopped: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    fn settings() -> CpuClockSettings {
        CpuClockSettings { thermal_enabled: true, start_c: 78.0, max_c: 90.0, min_mhz: 2400, app_profiles: BTreeMap::new() }
    }

    #[test]
    fn thermal_curve_and_bad_inputs() {
        let s = settings();
        // Below the start temperature the CPU is unlimited.
        assert_eq!(thermal_limit(Some(70.0), &s).unwrap(), 0);
        assert_eq!(thermal_limit(Some(78.0), &s).unwrap(), 0);
        // Half way between start and max the limit sits in the middle of the ramp.
        let mid = thermal_limit(Some(84.0), &s).unwrap();
        assert_eq!(mid, 3200);
        // At the maximum temperature the floor frequency is reached.
        assert_eq!(thermal_limit(Some(95.0), &s).unwrap(), 2400);
        assert!(thermal_limit(None, &s).is_err());
        assert!(thermal_limit(Some(500.0), &s).is_err());
        let mut bad = s.clone();
        bad.max_c = bad.start_c;
        assert!(thermal_limit(Some(80.0), &bad).is_err());
        let mut off = s.clone();
        off.thermal_enabled = false;
        assert_eq!(thermal_limit(Some(95.0), &off).unwrap(), 0);
    }

    #[test]
    fn foreground_profiles_combine_without_overriding_thermal() {
        let mut p = BTreeMap::new();
        p.insert("GAME.EXE".into(), 1800);
        p.insert("game.exe".into(), 1200);
        assert_eq!(app_limit(&p, Some("game.exe")), 1200);
        assert_eq!(app_limit(&p, Some("other.exe")), 0);
        assert_eq!(app_limit(&p, None), 0);
        assert_eq!(combine(0, 1200), 1200);
        assert_eq!(combine(1000, 1200), 1000);
    }
}
