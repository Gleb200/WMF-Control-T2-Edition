# WMF Control — Windows Mac Fan Control for Apple T2 Macs (Boot Camp)

[![Release](https://img.shields.io/badge/release-v1.4.0-blue.svg)](https://github.com/Gleb200/WMF-Control-T2-Edition/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)
[![Platform: Windows 10 | 11 (x64)](https://img.shields.io/badge/Platform-Windows%2010%20%7C%2011%20(x64)-informational.svg)]()
[![AI Powered](https://img.shields.io/badge/AI-Predictive%20Cooling-00d2ff.svg)]()

**WMF Control is a Windows fan-control and thermal-management utility for Intel Macs running Boot Camp, with native Apple T2 SMC MMIO support.** It reads and writes the System Management Controller directly through physical memory (MMIO) on T2 chips, drives both fans with acoustic temperature curves, and adds an adaptive Predictive Cooling engine that raises the fans *before* the silicon heats up.

**Keywords:** Mac fan control Windows, Boot Camp fan control, Apple T2 SMC, MacBook Pro 16" fan speed, SMC MMIO 0xFE0B0000, InpOutX64 driver, macOS SMC monitor Windows, predictive cooling thermal management, CPU frequency limiter Windows, PROCFREQMAX thermal scaling, per-app CPU profiles, MacBook temperature tray icon, Task Scheduler UAC-free autostart.

Specially engineered for **Apple T2 chip models** (MacBook Pro 16" 2019, MacBook Pro 13"/15" 2018-2020, MacBook Air 2018-2020, iMac Pro, Mac mini 2018), while providing full backwards compatibility with earlier Intel Macs.

<img src="https://github.com/user-attachments/assets/1af05750-0a85-4532-87a8-2feeca81b707" />

> **WMF Control (Apple T2 & AI Thermal Edition)** | **License:** MIT

### At a glance

| Capability | How it works |
|---|---|
| **T2 SMC MMIO control** | Native physical-memory access to the T2 SMC (`0xFE0B0000`) through the bundled `inpoutx64.dll`; 50+ live sensors, both fans, no macOS involved. |
| **Predictive Cooling** | Feedforward AI engine that combines package power, CPU load and dT/dt to raise fan RPM *before* the temperature spike. |
| **CPU Clock Control** | `PROCFREQMAX` via the standard Windows Power Management API (`powrprof.dll`) — no registry hacks, no extra drivers, anti-cheat friendly. |
| **Thermal Frequency Scaling** | Linear ramp from unlimited boost down to a floor frequency as the hottest sensor climbs (default 78 °C → 90 °C → 2400 MHz). |
| **Per-App Frequency Profiles** | Foreground-window tracking (`GetForegroundWindow`) applies an executable-specific limit, e.g. `game.exe → 2500 MHz`, `Photoshop.exe → unlimited`. |
| **Auto-recovery watchdog** | Sleep/hibernate gaps, lost SMC connections and even a panic inside the worker are detected: the context is rebuilt, fans are re-applied, monitoring continues. |
| **UAC-free autostart** | A Task Scheduler entry starts the app elevated at logon — no UAC prompt, no console window. |
| **Numeric tray icon** | Live two-digit temperature in the notification area, colour-coded by heat, refreshed every ~2 seconds. |

---

## What's New in v1.4.0

### 🛡️ Auto-Recovery Watchdog & Panic-Safe Worker
The background worker is now protected end to end. A **watchdog** detects long gaps between two polling cycles (Sleep/Hibernate, a suspended VM, or an SMC that stopped answering) and transparently re-initialises the connection and re-applies the fan modes. Every tick runs inside a `catch_unwind` guard: if a panic occurs in the SMC parsing or the fan math, the worker rebuilds its context from scratch, re-applies the fan curves and keeps running instead of leaving the fans unmanaged. Failures to reopen the SMC are surfaced in the UI instead of silently freezing the readings.

### 🌡️ Virtual "Highest Temp Overall" Sensor
A new virtual temperature source that dynamically tracks the maximum temperature across all critical hot sensors (CPU PECI, CPU Die, CPU Package, dGPU Die, dGPU Proximity, PCH). Only live, plausible readings are used (`0 < T ≤ 125 °C`), so a missing or stale SMC value can never make the aggregate look cold. Fan curves and the Predictive Cooling engine can now target this aggregate value, ensuring neither CPU nor discrete GPU overheats on 15"/16" MacBook Pros. The sensor table shows it as `MAX`, and the UI names the component that is currently hottest (e.g., `Highest: 82°C (dGPU)`).

### 📟 Numeric Temperature in System Tray
Enable **Show temperature in system tray** in Preferences to display a live temperature reading directly in the Windows notification area. Choose which sensor to display (default: Highest Temp Overall). The icon updates every ~2 seconds - also while the window is hidden in the tray - and shows a large, crisp two-digit number rendered with the native Windows GDI (`Segoe UI` bold via `DrawTextW`) on a fully transparent background: green below 65 °C, yellow at 65 °C, orange at 75 °C, red at 85 °C and above. Every GDI object (`HDC`, `HBITMAP`, `HFONT`) is released after each frame and the previous `HICON` is destroyed by the tray library, so the icon can be refreshed endlessly without leaking handles.

### ⚙️ Automatic CPU Clock Control (Thermal & Per-App)
Uses the standard Windows Power Management API (`powrprof.dll`) to modify the hidden `PROCFREQMAX` setting (processor maximum frequency) in the active power scheme—no kernel drivers, no registry hacks, no anti-cheat triggers. All calls (`PowerGetActiveScheme`, `PowerWriteACValueIndex`, `PowerWriteDCValueIndex`, `PowerSetActiveScheme`) run on a dedicated background thread, so neither the UI nor the fan control can ever block on the power API; the scheme GUID returned by the API is released with `LocalFree`.

Two complementary modes:

1. **Thermal Frequency Scaling:** Smoothly lowers the CPU frequency ceiling as temperature rises. The hottest sensor (including the dGPU) is used as the input.
   - Configure start threshold (default 78 °C), floor threshold (default 90 °C), and minimum MHz (default 2400 MHz).
   - Below start temp → unlimited (0 MHz = hardware default, full boost).
   - Between start and floor → linear interpolation down to the minimum MHz.
   - Per-app limits and the thermal limit are combined; the lower one always wins.

2. **Per-App Frequency Profiles:** Assign frequency caps to specific executables (e.g., `game.exe → 2500 MHz`, `chrome.exe → 0/unlimited`). The foreground window is tracked via `GetForegroundWindow` + `GetWindowThreadProcessId`, and the executable name is matched against the table. Preset buttons for Games, Browsers, and Creative Apps (Photoshop, After Effects, Premiere) make setup instant; any other executable can be added by name.

**Safety:** the previous value of `PROCFREQMAX` is captured before the first change and restored when WMF Control exits (window close, tray *Quit*, Ctrl+C, or a new instance taking over). A small state file remembers that a limit was applied, so a limit left behind by a crash is removed automatically on the next start - the CPU never stays capped. The demo mode (`--demo`) never touches the real power plan.

### 🪟 UI & Stability Fixes
* **Preferences now live in their own window** instead of a menu popup, so the sensor drop-down stays open while you pick a value.
* **Graceful instance handover:** starting a second copy asks the running one to shut down cleanly (named event + `Ctrl+C`/console-close handler) instead of killing it, so fans and the CPU limit are always restored.
* **Demo mode is strictly opt-in** (`--demo`); the simulated SMC is never entered automatically, and the demo never touches the real power plan.
* **Configuration robustness:** a UTF-8 BOM in `config.json` no longer wipes your settings, and impossible CPU-scaling values are repaired automatically.
* **Debug logging is opt-in** via `--debug` (writes `wmf-control.log` next to the executable).

---

## Updating to v1.4.0

1. **Quit WMF Control** (tray icon → *Quit*). This hands the fans back to the SMC and restores any CPU frequency limit.
2. Download **`WMF-Control-T2-v1.4.0-win64.zip`** from the [Releases page](https://github.com/Gleb200/WMF-Control-T2-Edition/releases) and extract it over your existing installation folder (e.g. `C:\Users\<You>\AppData\Local\Programs\WMFControl`). Keep `inpoutx64.dll` next to `wmf-control.exe`.
3. Start **`wmf-control.exe`** once as administrator and approve the UAC prompt. This re-registers the Task Scheduler entry with the new path.
4. Your settings are migrated automatically — `config.json` stays in `%APPDATA%\WMF Control\`. New keys (`tray_show_temp`, `cpu_thermal_scaling_*`, `cpu_app_profiles`) are filled with safe defaults on first start.
5. Optional: in **Preferences → Tray Icon** switch on **Show temperature in system tray**, and open **CPU Clock Control** to configure thermal frequency scaling and per-app profiles.

> Rolling back to v1.3.0 is safe: the new configuration keys are simply ignored by the older build.

---

## What's New in v1.3.0: Adaptive Predictive AI Thermal Control

Traditional fan control is reactive: it waits for the silicon crystal to reach 85-95 °C and throttle before spinning up fans. Because copper heat pipes and aluminum heatsinks have significant thermal inertia, heat saturates the chassis long before the fans catch up.

**WMF Control v1.3.0 introduces an Adaptive Feedforward AI Thermal Engine** that anticipates heat surges in advance and ramps up cooling before silicon temperatures spike.

### Key AI & Thermal Features:

* **Multivariate Feedforward Telemetry:**
  Continuously monitors instantaneous CPU Package Power (Watts via SMC `PCPT`/`PCTR`/`PCPC`), real-time microsecond CPU load (`GetSystemTimes` with <0.01% overhead), and temperature rate of change ($dT/dt$ in °C/sec).

* **Virtual Predicted Temperature Engine:**
  Calculates an anticipatory virtual temperature fed directly into the fan curve:
  $$\text{PredictedTemp} = \text{RealTemp} + \text{ThermalGain} \cdot \max(0, P - P_{\text{idle}}) + \text{DerivativeGain} \cdot \max(0, dT/dt)$$

* **Smart Idle Power Deadzone (Silence in Daily Tasks):**
  A calibrated power threshold ($P_{\text{idle}}$: 20W in Balanced, 25W in Silent, 14W in Aggressive) ensures that transient browser tab opening, document editing, and 1080p video streaming maintain **0.0 °C boost**, keeping the fans at dead-silent idle (~1800 RPM).

* **Acoustic Power Curve ($\text{ratio}^{1.4}$):**
  Non-linear acoustic mapping replaces aggressive linear ramps. Between 60 °C and 75 °C, fans remain whispering quiet (2000-3400 RPM), seamlessly accelerating toward maximum power only when temperatures approach 85-95 °C under heavy sustained workload.

* **Spike Immunity (Attack Delay ~1.5-2.0s):**
  Ignores transient 1-second micro-spikes (like opening an app or searching a directory), preventing annoying fan revving cycles.

* **Smooth Release & Latent Heat Purge (4-6s):**
  When heavy workload ceases, the engine holds fan RPM momentarily to flush out latent heat trapped in the fin stacks before gently returning to base RPM.

* **Continuous Online Self-Calibration:**
  The AI engine continuously self-calibrates the thermal gain coefficient ($\text{ThermalGain}$) against physical heating deltas, automatically adapting to your MacBook's specific thermal paste condition, ambient temperature, and chassis airflow.

* **1-Click Smart AI Setup:**
  One click in the top bar automatically detects available SMC sensors, picks the optimal CPU sensor (`TCXC` PECI $\to$ `TC0E`/`TC0F` Die $\to$ `TC0P` Proximity $\to$ `TC1C`), identifies discrete GPUs (`TG0D`/`TG0P`), configures tailored acoustic fan curves (62 °C $\to$ 93 °C), activates Balanced AI mode, and saves to `config.json`.

* **Safe Overheat Guard (98 °C / 90 °C):**
  Monitors primary die sensors with hysteresis, safeguarding against thermal runaway without false-tripping on short Intel Turbo Boost single-core spikes.

* **Compact Color-Coded Sensors View:**
  Default clean view displays essential thermals and power rails with real-time color indicators: Green (<65 °C), Yellow/Orange (65-82 °C), Red (>82 °C), and a 1-click toggle to expand all 50+ raw SMC keys.

---

## T2 Hardware Architecture & Background Efficiency

* **Dual-Fan T2 Support (Fan 2 0x86 SMC Error Fix):**
  On Apple T2 machines (e.g. MacBookPro16,1), writing to minimum fan speed registers (`F0Mn`, `F1Mn`) is unsupported and returns hardware error `0x86`. WMF Control eliminates `FnMn` writes, controlling both fans via target speed keys (`F0Tg`, `F1Tg`) in forced mode (`FnMd=1`) with big-endian `fpe2` encoding.
* **Ultra-Low Background CPU Usage (~0.1% - 0.3%):**
  When minimized to tray, polling of dormant sensors halts entirely. Background monitoring checks only the active curve sensors, emergency guards, and live RPMs at a relaxed 2000 ms interval.
* **Battery-Safe Windows Autostart:**
  Task Scheduler configuration enforces `<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>` and `<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>`, guaranteeing startup on battery power without hanging in `Queued` state.
* **Zero Console Window / Silent Tray Startup:**
  Pure Windows GUI application (`#![windows_subsystem = "windows"]`, no `AllocConsole()`). Supports `--minimized` to launch directly into tray without flickering terminal boxes.
* **Shared Memory CPU Temp for External Widgets (`Local\WMF_CpuTemp`):**
  Writes current silicon temperature into a Windows named shared memory section (`Local\WMF_CpuTemp`, 4-byte `f32`) for Rainmeter skins and third-party monitoring utilities.

---

## Features

- Real-time RPM for each fan (current / min / max).
- Three control modes per fan:
  - **Auto**: default Apple SMC hardware control.
  - **Constant RPM**: fixed custom speed.
  - **Sensor-based**: smooth acoustic temperature curve between user-defined min and max thresholds.
- 50+ temperature, power (Watts), voltage, and current sensors read directly from SMC registers.
- **Virtual "Highest Temp Overall" Sensor**: dynamic max across CPU/GPU/PCH for fan curves & AI.
- **Adaptive Predictive AI Cooling**: feedforward thermal control with continuous self-calibration.
- **1-Click Smart Setup**: automated hardware sensor detection and curve optimization.
- **Numeric Tray Icon**: live temperature (2-digit) in Windows system tray with color coding.
- **CPU Clock Control**: thermal frequency scaling + per-app frequency profiles via `powrprof.dll` (`PROCFREQMAX`).
- **Auto-Recovery Watchdog**: detects sleep/hibernate gaps and panics, re-initialises the SMC and re-applies the fan modes.
- **UAC-Free Autostart**: Task Scheduler entry starts the app elevated at logon without a UAC prompt.
- **Full Blast**: instant toggle to spin all fans up to 100% max speed.
- **Emergency Overheat Guard**: safety threshold automatically boosts fans if silicon reaches 98 °C.
- **Clean SMC Reset**: switching to Auto or quitting cleanly restores default Apple SMC automatic management (`FnMd=0`).
- °C / °F units, configurable polling interval, and dark-themed interface built with `egui`.

---

## Installation & Quick Start

1. Download **`WMF-Control-T2-v1.4.0-win64.zip`** from [Releases](https://github.com/Gleb200/WMF-Control-T2-Edition/releases).
2. Extract the archive into a folder of your choice (e.g. `C:\Users\<YourUser>\AppData\Local\Programs\WMFControl` or any portable directory).
3. Right-click **`wmf-control.exe`** and select **Run as administrator** (or approve the UAC prompt). The included `inpoutx64.dll` driver provides physical MMIO access to the T2 chip (`0xFE0B0000`).
4. Click **`Smart Setup`** (or let it configure automatically on initial launch) to apply recommended sensors and acoustic fan curves.
5. Check **Start with Windows (Task Scheduler, no UAC)** in Preferences to enable silent autostart on logon.
6. **New in v1.4.0:** Enable **Show temperature in system tray** in Preferences → Tray Icon section. Open **CPU Clock Control** from the top bar to configure thermal frequency scaling and per-app profiles.

---

## Command Line Arguments

| Argument | Description |
|---|---|
| `--minimized`, `/tray` | Launch directly into the system tray without showing the main window. |
| `--demo` | Runs on simulated SMC sensor data (no administrator privileges or driver required). |
| `--debug` | Enables verbose logging to `wmf-control.log` next to the executable. |
| `--dump` | Writes all detected SMC keys and raw values to `smc-dump.txt`. |
| `--no-mmio` | Forces legacy port I/O access (for pre-2018 non-T2 Macs). |
| `--selftest` | Performs diagnostic SMC write tests and writes results to `selftest.txt`. |
| `--register-autostart` | Re-registers the Task Scheduler autostart entry for the current executable path. |

---

## Hardware Access & Drivers

| Driver | Port I/O | MMIO (Apple T2) |
|---|---|---|
| **inpoutx64.dll** (included) | Yes | Yes |
| WinRing0x64.dll | Yes | Blocked by Windows Defender / driver blocklist |

The SMC on Apple T2 Macs is mapped to physical memory via MMIO (`0xFE0B0000`, discovered via ACPI `APP0001`). `inpoutx64.dll` handles physical memory mapping (`MapPhysToLin`).

---

## Building from Source

Prerequisites:
- [Rust toolchain](https://rustup.rs/) (edition 2024 / 1.85+)
- MinGW or MSVC toolchain (`x86_64-pc-windows-gnu` / `x86_64-pc-windows-msvc`)

```powershell
# Clone repository
git clone https://github.com/Gleb200/WMF-Control-T2-Edition.git
cd WMF-Control-T2-Edition

# Build release executable
cargo build --release
```
`build.rs` will automatically embed the required administrator manifest and copy `driver\inpoutx64.dll` next to the compiled `target\release\wmf-control.exe`.

---

## Support the Project

If you find WMF Control useful and would like to support independent open-source development and hardware optimization for Intel & Apple T2 Macs on Windows:

* **Boosty (Bank Cards / International):**  
  [https://boosty.to/gringleb/donate](https://boosty.to/gringleb/donate)
* **NOWPayments (Crypto — USDT, TON, BTC, and 100+ coins):**  
  [https://nowpayments.io/donation/glebgrin](https://nowpayments.io/donation/glebgrin)

<a href="https://nowpayments.io/donation?api_key=88010831-497e-4981-af20-69e6dc850a90" target="_blank" rel="noreferrer noopener"><img src="https://nowpayments.io/images/embeds/donation-button-black.svg" alt="Crypto donation button by NOWPayments"></a>

---

## License

* Linux `applesmc` kernel driver maintainers and the `t2linux` project for hardware research.
* Licensed under the [MIT License](LICENSE).
