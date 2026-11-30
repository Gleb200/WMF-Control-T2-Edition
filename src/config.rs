// WMF Control (Windows Mac Fan Control) - MIT License
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode")]
pub enum FanMode {
    /// Let macOS-style SMC automatic control run the fan.
    Auto,
    /// Keep the fan at (at least) this RPM.
    Constant { rpm: f64 },
    /// Linear ramp: below `low` °C → minimum speed, above `high` °C → maximum.
    Sensor { key: String, low: f64, high: f64 },
}

impl Default for FanMode {
    fn default() -> Self {
        FanMode::Auto
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Profile {
    Auto,
    Custom,
    Silent,
    FullBlast,
}

impl Default for Profile {
    fn default() -> Self {
        Profile::Custom
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PredictiveMode {
    Off,
    Silent,
    Balanced,
    Aggressive,
}

impl Default for PredictiveMode {
    fn default() -> Self {
        PredictiveMode::Balanced
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Fan modes by fan index.
    pub fans: BTreeMap<u8, FanMode>,
    /// Active profile: Auto, Custom, Silent, FullBlast.
    pub profile: Profile,
    /// Factory minimum speeds, remembered while we have changed them so they can be
    /// restored even after a crash.
    pub saved_min: BTreeMap<u8, f64>,
    pub poll_ms: u64,
    pub fahrenheit: bool,
    pub show_all_sensors: bool,
    /// Minimizing hides the window to the system tray unless this is set.
    pub no_minimize_to_tray: bool,
    /// Launch directly into the system tray without showing the main window.
    pub start_minimized: bool,
    /// Adaptive Predictive Cooling sensitivity mode.
    pub predictive_mode: PredictiveMode,
    /// Self-calibrated online thermal gain (°C per Watt).
    pub predictive_thermal_gain: Option<f64>,
    /// Tray icon: show temperature numerically.
    pub tray_show_temp: bool,
    /// Tray icon: sensor key to display (empty = highest temp overall).
    pub tray_temp_sensor: String,
    /// CPU Clock Control: enable thermal frequency scaling.
    pub cpu_thermal_scaling_enabled: bool,
    /// CPU Clock Control: thermal scaling thresholds (°C).
    pub cpu_thermal_scaling_start: f64,
    pub cpu_thermal_scaling_max: f64,
    /// CPU Clock Control: minimum frequency limit when thermal scaling active (MHz, 0 = base freq).
    pub cpu_thermal_scaling_min_mhz: u32,
    /// CPU Clock Control: per-app profiles (exe name -> max MHz, 0 = unlimited).
    pub cpu_app_profiles: BTreeMap<String, u32>,
    /// Flag indicating if config file did not exist yet (triggers 1-Click Smart Setup).
    #[serde(skip)]
    pub is_first_run: bool,
}

/// Default thermal scaling thresholds (°C) and floor frequency (MHz).
pub const CPU_SCALING_START_C: f64 = 78.0;
pub const CPU_SCALING_MAX_C: f64 = 90.0;
pub const CPU_SCALING_MIN_MHZ: u32 = 2400;

/// Editors like Notepad or PowerShell may write a UTF-8 BOM; it would make
/// the JSON parser fail and silently reset all settings.
fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

impl Config {
    fn base() -> PathBuf {
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
    }

    /// Directory that holds the configuration files (portable mode: next to the exe).
    pub fn dir() -> PathBuf {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                if parent.join("config.json").exists() {
                    return parent.to_path_buf();
                }
            }
        }
        Self::base().join("WMF Control")
    }

    pub fn path() -> PathBuf {
        Self::dir().join("config.json")
    }

    pub fn load() -> Self {
        let p = Self::path();
        let old = Self::base().join("MacFan").join("config.json");
        let is_first_run = !p.exists() && !old.exists();
        let mut c: Config = std::fs::read_to_string(&p)
            .or_else(|_| std::fs::read_to_string(old))
            .ok()
            .and_then(|s| serde_json::from_str(strip_bom(&s)).ok())
            .unwrap_or_default();
        c.is_first_run = is_first_run;
        if c.poll_ms < 500 {
            c.poll_ms = 1000;
        }
        // Repair impossible thermal scaling settings (older configs stored 0.0 here).
        if !(30.0..=95.0).contains(&c.cpu_thermal_scaling_start) {
            c.cpu_thermal_scaling_start = CPU_SCALING_START_C;
        }
        if !(c.cpu_thermal_scaling_start + 1.0..=110.0).contains(&c.cpu_thermal_scaling_max) {
            c.cpu_thermal_scaling_max = CPU_SCALING_MAX_C;
        }
        if !(800..=5000).contains(&c.cpu_thermal_scaling_min_mhz) {
            c.cpu_thermal_scaling_min_mhz = CPU_SCALING_MIN_MHZ;
        }
        c
    }

    pub fn save(&self) {
        let p = Self::path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(p, s);
        }
    }
}
