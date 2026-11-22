# WMF Control: Windows Mac Fan Control (Apple T2 Edition)

[![Release](https://img.shields.io/badge/release-v1.2.0-blue.svg)](https://github.com/Gleb200/WMF-Control-T2-Edition/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)
[![Platform: Windows 10 | 11 (x64)](https://img.shields.io/badge/Platform-Windows%2010%20%7C%2011%20(x64)-informational.svg)]()

**Lightweight, low-overhead fan control and temperature monitor for Intel Macs running Windows 10/11 through Boot Camp.** 

This fork is specifically enhanced and optimized for **Apple T2 chip models** (MacBook Pro 16" 2019, MacBook Pro 13"/15" 2018-2020, MacBook Air 2018-2020, iMac Pro, Mac mini 2018), while remaining fully compatible with older Intel Macs.

> **Original Author:** [melinoe-ux](https://github.com/melinoe-ux/bootcamp-mac-fan-control-windows) | **Fork & T2 Optimizations:** [Gleb200](https://github.com/Gleb200) | **License:** MIT

---

## What's New in v1.2.0

* **[AI] Adaptive Predictive Cooling (Feedforward Thermal Control):**
  Instead of waiting for physical silicon to overheat and throttle, the app anticipates thermal surges before heat saturates the copper heatsink.
  * **Multivariate Telemetry:** Continuously samples instantaneous CPU Package Power (Watts via SMC `PCPT`/`PCTR`/`PCPC`), real-time CPU load (% via microsecond `GetSystemTimes` with <0.01% overhead), and silicon heating rate ($dT/dt$).
  * **Virtual Predicted Temperature:** Feeds `Math.max(RealTemp, PredictedTemp)` to the fan curve engine:
    $$\text{PredictedTemp} = \text{RealTemp} + \text{ThermalGain} \cdot P_{\text{excess}} + \text{DerivativeGain} \cdot \max(0, dT/dt)$$
  * **Spike Immunity (Attack Delay ~1.5-2.0s):** Ignores transient 1-second micro-spikes (like opening browser tabs or files) so fans don't unnecessarily rev up.
  * **Smooth Release & Hold (4-6s):** When heavy load drops, holds fan speed to purge latent heat from heatsink fin stacks before gently decaying back to silent idle.
  * **Online Self-Calibration:** Automatically calibrates the thermal gain coefficient ($\text{ThermalGain}$) in the background to match your specific MacBook's thermal paste condition and heatsink airflow.
  * **Sensitivity Modes:** `Off`, `Silent` (max +10 °C boost), `Balanced` (max +14 °C boost, default), and `Aggressive` (instant response for 3D/gaming, max +18 °C boost).

* **1-Click Smart Auto-Setup (`Smart Setup`):**
  * One-click configuration button in the top bar (and automatically applied on clean first launch if no `config.json` exists).
  * Automatically scans SMC sensors and picks the most reliable CPU sensor (`TCXC` -> `TC0E`/`TC0F` -> `TC0P` -> `TC1C`).
  * Detects discrete GPU availability (`TG0D`/`TG0P` > 10 °C).
  * Sets optimal acoustic fan curves (62 °C -> 93 °C, ratio^1.4) tailored to CPU (Fan 1) and GPU (Fan 2) on dual-fan MacBook Pros, or CPU on single-fan models.
  * Activates `Profile::Custom` and `PredictiveMode::Balanced`, instantly saving to `config.json` with a confirmation banner.

* **Streamlined UI & Sensor Panel Redesign:**
  * **Compact Sensors View:** By default, only primary system thermals are shown (CPU PECI, CPU Die/Cores, GPU, Heatsink, Airflow, Palm Rest, Battery, DC In, and Package Power). A convenient "Show all sensors" toggle expands all 50+ raw SMC keys whenever needed.
  * **Color-Coded Temperatures:** Real-time visual thermal thresholds: Green (<65 °C), Yellow/Orange (65-82 °C), Red (>82 °C).
  * **Clean Font Rendering:** Eliminated missing glyph / tofu boxes (`[ ]`) by replacing non-standard unicode symbols with clean ASCII badges (`[AI]`, `->`, `[BOOST +X°C]`).
  * **Responsive Fan Card Layout:** Compact status line with strict column bounds and text truncation (`Label::truncate()`) prevents text from overlapping the Sensors panel. Detailed control information is available via hover tooltips.

---

## What's New in T2 Edition (v1.1.0)

* **Dual-Fan T2 Support (Fan 2 0x86 SMC Error Fix):**
  On Apple T2 machines (e.g. MacBookPro16,1), writing to minimum fan speed registers (`F0Mn`, `F1Mn`) is unsupported and returns hardware error `0x86`, which previously prevented Fan 2 from being controlled. T2 Edition completely eliminates `FnMn` writes, cleanly controlling both fans via target speed keys (`F0Tg`, `F1Tg`) in forced mode (`FnMd=1`) with big-endian `fpe2` encoding.
* **Ultra-Low Background CPU Usage (~0.1% - 0.3%):**
  When the app is minimized to the system tray, scanning of all 40+ dormant voltage, power, and secondary temperature keys is stopped. Background polling queries only the active curve sensor, tray indicator (`TCXC` / `TC0P`), emergency thermal guard, and live RPMs (`F0Ac`, `F1Ac`) at a relaxed 2000 ms interval. Full sweeps resume seamlessly whenever the main UI is opened.
* **Battery-Safe Windows Autostart:**
  Standard Windows Task Scheduler jobs created via `schtasks` have `DisallowStartIfOnBatteries=true` by default, causing fan control autostart to fail on laptops running on battery power (stuck in `Queued` state). T2 Edition configures `<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>`, `<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>`, and `<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>`.
* **Zero Console Window / Silent Tray Startup:**
  Compiled as a pure Windows GUI application (`#![windows_subsystem = "windows"]`, no `AllocConsole()`). Supports `--minimized` (or `/tray`) flag to launch directly into the system tray without any black terminal flashes or window flickering.
* **Shared Memory CPU Temp for External Widgets (`Local\WMF_CpuTemp`):**
  Every polling cycle writes the current CPU temperature into a Windows named shared memory section (`Local\WMF_CpuTemp`, 4-byte `f32`). External utilities, Rainmeter skins, and TouchBar tools can read real CPU thermals without needing kernel driver access.
* **Transient MMIO Timeout Caching:**
  Single-cycle bus timeouts or transient MMIO glitches on address `0xFE0B0000` cache and reuse the last valid reading instead of zeroing values out or dropping sensors.
* **Portable & Standard Config Support:**
  Looks for `config.json` next to the executable first (portable mode), falling back to `%APPDATA%\WMF Control\config.json`.

---

## Features

- Live RPM for every fan (current / min / max).
- Three control modes per fan:
  - **Auto**: default Apple SMC hardware control.
  - **Constant RPM**: fixed custom speed.
  - **Sensor-based**: linear temperature ramp between customizable min and max threshold temperatures.
- 50+ temperature, power (W), voltage, and current sensors read directly from SMC keys.
- **1-Click Smart Setup**: instant automated configuration tailored to Apple silicon and discrete GPUs.
- **Predictive Cooling**: feedforward thermal control with adaptive power/load anticipation.
- **Full Blast**: one-click toggle to spin all fans up to 100% max speed.
- **Overheat Guard**: safety threshold automatically boosts all fans to max speed if CPU/GPU reaches 90 °C, handing control back only when cooled below 85 °C.
- **Clean SMC Reset**: switching to Auto or closing the application cleanly restores default Apple SMC automatic fan management (`FnMd=0`).
- °C / °F units, customizable polling interval, and dark-themed interface built with `egui`.

---

## Installation & Quick Start

1. Download **`WMF-Control-T2-v1.2.0-win64.zip`** from [Releases](https://github.com/Gleb200/WMF-Control-T2-Edition/releases).
2. Extract the archive into a folder of your choice (e.g. `C:\Users\<YourUser>\AppData\Local\Programs\WMFControl` or any portable folder).
3. Right-click **`wmf-control.exe`** and select **Run as administrator** (or approve the UAC prompt). The included `inpoutx64.dll` driver provides physical MMIO access to the T2 chip.
4. Click **`Smart Setup`** (or let it configure automatically on initial launch) to apply recommended sensors and fan curves.
5. Check **Start with Windows (Task Scheduler, no UAC)** in Preferences to enable silent autostart on logon.

---

## Command Line Arguments

| Argument | Description |
|---|---|
| `--minimized`, `/tray` | Launch directly into the system tray without showing the main window. |
| `--demo` | Runs on simulated SMC sensor data (no administrator privileges or driver required). |
| `--dump` | Writes all detected SMC keys and raw values to `smc-dump.txt`. |
| `--no-mmio` | Forces legacy port I/O access (for pre-2018 non-T2 Macs). |
| `--selftest` | Performs diagnostic SMC write tests and writes results to `selftest.txt`. |

---

## Hardware Access & Drivers

| Driver | Port I/O | MMIO (Apple T2) |
|---|---|---|
| **inpoutx64.dll** (included) | Yes | Yes |
| WinRing0x64.dll | Yes | Blocked by Windows Defender / driver blocklist |

The SMC on Apple T2 Macs is mapped to physical memory via MMIO (`0xFE0B0000`, discovered via ACPI `APP0001`). `inpoutx64.dll` (by Phil Gibbons, highrez.co.uk) handles physical memory mapping (`MapPhysToLin`).

---

## Building from Source

Prerequisites:
- [Rust toolchain](https://rustup.rs/) (edition 2024 / 1.85+)
- MinGW or MSVC toolchain (`x86_64-pc-windows-gnu` / `x86_64-pc-windows-msvc`)

```powershell
# Clone the repository
git clone https://github.com/Gleb200/WMF-Control-T2-Edition.git
cd WMF-Control-T2-Edition

# Build release executable
cargo build --release
```
`build.rs` will automatically embed the required administrator manifest and copy `driver\inpoutx64.dll` next to the compiled `target\release\wmf-control.exe`.

---

## Support the Project

If you find WMF Control useful and would like to support independent open-source development and optimization for Intel & Apple T2 Macs on Windows:

* **Boosty (Bank Cards / International):**  
  [https://boosty.to/gringleb/donate](https://boosty.to/gringleb/donate)
* **NOWPayments (Crypto — USDT, TON, BTC, and 100+ coins):**  
  [https://nowpayments.io/donation/glebgrin](https://nowpayments.io/donation/glebgrin)

<a href="https://nowpayments.io/donation?api_key=88010831-497e-4981-af20-69e6dc850a90" target="_blank" rel="noreferrer noopener"><img src="https://nowpayments.io/images/embeds/donation-button-black.svg" alt="Crypto donation button by NOWPayments"></a>

---

## Acknowledgments & License

* **melinoe-ux** for the original [bootcamp-mac-fan-control-windows](https://github.com/melinoe-ux/bootcamp-mac-fan-control-windows) project.
* Phil Gibbons for the **InpOut32/64** driver ([driver/license.txt](driver/license.txt)).
* Linux `applesmc` kernel driver maintainers and the `t2linux` project for hardware research.

Licensed under the [MIT License](LICENSE).
