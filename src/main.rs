//! WMF Control - Windows Mac Fan Control
//! Fan control and sensor monitor for Intel Macs running Windows (Boot Camp).
//! License: MIT

#![windows_subsystem = "windows"]

mod app;

pub const APP_NAME: &str = "WMF Control";
pub const APP_FULL_NAME: &str = "Windows Mac Fan Control (T2 Edition)";
pub const REPO_URL: &str = "https://github.com/Gleb200/WMF-Control-T2-Edition";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
mod config;
mod control;
mod cpupower;
mod io;
mod predictive;
mod sensors;
mod shmem;
mod sim;
mod smc;
mod tray;

use eframe::egui;

/// Set to true when the program is started with `--debug`.
pub static DEBUG_LOG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Append a line to the debug log (next to the executable).
///
/// Used by the background workers, which have no access to the logger of
/// `main`.  Does nothing unless `--debug` was given.
pub fn debug_log(msg: &str) {
    if !DEBUG_LOG.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let Some(path) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("wmf-control.log")))
    else {
        return;
    };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = writeln!(f, "[{msg}]");
        let _ = f.flush();
    }
}

/// Named event used for a graceful handover between two instances.
///
/// A second instance must not simply kill the running one: the running one
/// still has to hand the fans back to the SMC and reset the CPU frequency
/// limit.  Both instances therefore share this event - the newcomer signals it
/// and waits until the old process is gone.
#[cfg(windows)]
mod handover {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, OpenEventW, ResetEvent, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
    };

    pub const EVENT_NAME: &str = "Local\\WMFControlQuitRequest";
    /// `INFINITE` for WaitForSingleObject.
    const INFINITE: u32 = 0xFFFF_FFFF;

    fn wide(name: &str) -> Vec<u16> { name.encode_utf16().chain(Some(0)).collect() }

    /// Create (or open) the event this instance listens on.
    pub fn create() -> Option<isize> {
        let name = wide(EVENT_NAME);
        let handle = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, name.as_ptr()) };
        if handle.is_null() {
            None
        } else {
            // The event may still exist from a previous instance and could be
            // left in the signalled state; reset it so this instance does not
            // shut itself down immediately.
            unsafe { ResetEvent(handle) };
            Some(handle as isize)
        }
    }

    /// Ask a running instance to shut down.  Returns false when there is none.
    pub fn request_quit() -> bool {
        let name = wide(EVENT_NAME);
        let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
        if handle.is_null() { return false; }
        let ok = unsafe { SetEvent(handle) } != 0;
        unsafe { CloseHandle(handle) };
        ok
    }

    /// Block until somebody requests the shutdown.
    pub fn wait_forever(event: isize) {
        unsafe { WaitForSingleObject(event as HANDLE, INFINITE) };
        let _ = WAIT_OBJECT_0;
    }
}

/// Handle of the shutdown event, used by the console control handler.
#[cfg(windows)]
static QUIT_EVENT: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Ctrl+C / console close: request a graceful shutdown instead of being killed.
#[cfg(windows)]
unsafe extern "system" fn console_ctrl_handler(event: u32) -> i32 {
    // CTRL_C_EVENT (0), CTRL_BREAK_EVENT (1), CTRL_CLOSE_EVENT (2), CTRL_SHUTDOWN_EVENT (5)
    if matches!(event, 0 | 1 | 2 | 5) {
        let handle = QUIT_EVENT.load(std::sync::atomic::Ordering::Relaxed);
        if handle != 0 {
            unsafe { windows_sys::Win32::System::Threading::SetEvent(handle as windows_sys::Win32::Foundation::HANDLE) };
        }
    }
    1 // TRUE: the event was handled, keep running until the shutdown finished
}

/// Register the console control handler.
///
/// `SetConsoleCtrlHandler` is resolved dynamically so that no additional
/// `windows-sys` feature is required.
#[cfg(windows)]
fn install_console_handler() -> bool {
    type SetConsoleCtrlHandler =
        unsafe extern "system" fn(Option<unsafe extern "system" fn(u32) -> i32>, i32) -> i32;
    unsafe {
        // The library is leaked on purpose: the handler stays registered for the
        // whole lifetime of the process.
        let Ok(lib) = libloading::Library::new("kernel32.dll") else { return false };
        let lib = Box::leak(Box::new(lib));
        let Ok(func) = lib.get::<SetConsoleCtrlHandler>(b"SetConsoleCtrlHandler\0") else { return false };
        func(Some(console_ctrl_handler), 1) != 0
    }
}

/// PIDs of all other running instances of this program.
#[cfg(windows)]
fn other_instance_pids() -> Vec<u32> {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::Foundation::CloseHandle;

    let mut pids = Vec::new();
    unsafe {
        let current_pid = GetCurrentProcessId();
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap as isize == -1 {
            return pids;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                if entry.th32ProcessID != current_pid {
                    let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase();
                    if name == "wmf-control.exe" {
                        pids.push(entry.th32ProcessID);
                    }
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    pids
}

#[cfg(not(windows))]
fn other_instance_pids() -> Vec<u32> { Vec::new() }

/// Last resort: kill instances that did not react to the shutdown request.
#[cfg(windows)]
fn terminate_instances(pids: &[u32]) {
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    use windows_sys::Win32::Foundation::CloseHandle;
    unsafe {
        for pid in pids {
            let h = OpenProcess(PROCESS_TERMINATE, 0, *pid);
            if !h.is_null() {
                TerminateProcess(h, 0);
                CloseHandle(h);
            }
        }
    }
}

#[cfg(not(windows))]
fn terminate_instances(_pids: &[u32]) {}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    // The simulated SMC is only ever used when the flag is given explicitly.
    let demo = args.iter().any(|a| a == "--demo");
    let no_mmio = args.iter().any(|a| a == "--no-mmio");
    let start_minimized_arg = args.iter().any(|a| a == "--minimized" || a == "-minimized" || a == "/tray" || a == "--tray");
    let debug = args.iter().any(|a| a == "--debug");
    DEBUG_LOG.store(debug, std::sync::atomic::Ordering::Relaxed);

    // Optional log file (only with --debug): the app itself has no console.
    static LOG_FILE: std::sync::OnceLock<Option<std::sync::Arc<std::sync::Mutex<std::fs::File>>>> =
        std::sync::OnceLock::new();
    let log_file: Option<std::sync::Arc<std::sync::Mutex<std::fs::File>>> = if debug {
        let path = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("wmf-control.log")))
            .unwrap_or_else(|| std::path::PathBuf::from("wmf-control.log"));
        std::fs::OpenOptions::new().create(true).append(true).open(&path).ok()
            .map(|f| std::sync::Arc::new(std::sync::Mutex::new(f)))
    } else {
        None
    };
    let _ = LOG_FILE.set(log_file);

    macro_rules! log {
        ($($arg:tt)*) => {{
            if let Some(Some(file)) = LOG_FILE.get() {
                let msg = format!($($arg)*);
                if let Ok(mut f) = file.lock() {
                    use std::io::Write;
                    let _ = writeln!(f, "{}", msg);
                    let _ = f.flush();
                }
            }
        }};
    }

    log!("=== WMF Control starting ===");
    log!("Args: {:?}", args);

    // A running instance is asked to shut down gracefully first, so that it can
    // hand the fans back to the SMC and reset the CPU frequency limit.
    #[cfg(windows)]
    {
        let others = other_instance_pids();
        if !others.is_empty() {
            log!("Found running instance(s): {others:?}");
            if handover::request_quit() {
                for _ in 0..100 {
                    if other_instance_pids().is_empty() { break; }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
            let leftovers = other_instance_pids();
            if !leftovers.is_empty() {
                log!("Force terminating {leftovers:?}");
                terminate_instances(&leftovers);
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
        }
    }

    // This instance listens for the shutdown request of a successor.
    #[cfg(windows)]
    let quit_event = handover::create().map(|handle| {
        QUIT_EVENT.store(handle, std::sync::atomic::Ordering::Relaxed);
        handle
    });

    let cfg = config::Config::load();
    let start_minimized = start_minimized_arg || cfg.start_minimized;
    log!("Config loaded, demo={}, no_mmio={}, start_minimized={}", demo, no_mmio, start_minimized);

    if args.iter().any(|a| a == "--register-autostart") {
        log!("Registering autostart...");
        let _ = app::set_autostart(true);
        return Ok(());
    }
    if args.iter().any(|a| a == "--selftest") {
        log!("Running selftest...");
        selftest(demo, no_mmio);
        return Ok(());
    }
    if args.iter().any(|a| a == "--dump") {
        log!("Running dump...");
        dump(demo, no_mmio);
        return Ok(());
    }

    log!("Creating eframe options...");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("{APP_NAME} ({APP_FULL_NAME})"))
            .with_inner_size([900.0, 600.0])
            .with_min_inner_size([640.0, 400.0])
            .with_visible(!start_minimized)
            .with_active(!start_minimized)
            .with_icon(std::sync::Arc::new(egui::IconData { rgba: tray::icon_rgba(32), width: 32, height: 32 })),
        ..Default::default()
    };
    log!("Running eframe...");

    #[cfg(windows)]
    {
        // Ctrl+C (or closing the console) must not leave a CPU limit behind.
        install_console_handler();
    }

    let result = eframe::run_native(
        "WMF Control",
        options,
        Box::new(move |cc| {
            log!("Creating App...");
            #[cfg(windows)]
            if let Some(event) = quit_event {
                let ctx = cc.egui_ctx.clone();
                std::thread::Builder::new()
                    .name("quit-watch".into())
                    .spawn(move || {
                        handover::wait_forever(event);
                        log!("Shutdown requested, closing the window...");
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    })
                    .ok();
            }
            Ok(Box::new(app::App::new(cc, demo, no_mmio, start_minimized)))
        }),
    );
    log!("eframe returned: {:?}", result);
    result
}

pub fn open_smc(demo: bool, no_mmio: bool) -> anyhow::Result<smc::Smc> {
    if demo {
        return Ok(smc::Smc::simulated());
    }
    let io = io::open_any()?;
    smc::Smc::open(io, !no_mmio)
}

/// `wmf-control.exe --selftest` – raise fan 0 minimum by 300 RPM, read back, restore.
fn selftest(demo: bool, no_mmio: bool) {
    let out = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("selftest.txt")))
        .unwrap_or_else(|| "selftest.txt".into());
    let mut log = String::new();
    match open_smc(demo, no_mmio) {
        Err(e) => log += &format!("open error: {e:#}\n"),
        Ok(mut s) => {
            let k = smc::key("F0Mn");
            let orig = s.read_f64(&k).unwrap_or(0.0);
            log += &format!("F0Mn original = {orig}\n");
            let want = orig + 300.0;
            log += &format!("write {want}: {:?}\n", s.write_f64(&k, want).err().map(|e| e.to_string()));
            std::thread::sleep(std::time::Duration::from_millis(300));
            log += &format!("read back = {:?}\n", s.read_f64(&k));
            log += &format!("restore {orig}: {:?}\n", s.write_f64(&k, orig).err().map(|e| e.to_string()));
            log += &format!("final = {:?}\n", s.read_f64(&k));

            // forced mode: target = max (no loss of cooling), then back to auto
            let (md, tg, mx) = (smc::key("F0Md"), smc::key("F0Tg"), smc::key("F0Mx"));
            let max = s.read_f64(&mx).unwrap_or(0.0);
            log += &format!("Md before = {:?}, Tg before = {:?}, max = {max}\n", s.read_f64(&md), s.read_f64(&tg));
            log += &format!("write Md=1: {:?}\n", s.write_f64(&md, 1.0).err().map(|e| e.to_string()));
            log += &format!("write Tg={max}: {:?}\n", s.write_f64(&tg, max).err().map(|e| e.to_string()));
            std::thread::sleep(std::time::Duration::from_millis(500));
            log += &format!("Md = {:?}, Tg = {:?}, Ac = {:?}\n", s.read_f64(&md), s.read_f64(&tg), s.read_f64(&smc::key("F0Ac")));
            log += &format!("write Md=0: {:?}\n", s.write_f64(&md, 0.0).err().map(|e| e.to_string()));
            std::thread::sleep(std::time::Duration::from_millis(500));
            log += &format!("Md after = {:?}, Tg after = {:?}\n", s.read_f64(&md), s.read_f64(&tg));
        }
    }
    let _ = std::fs::write(out, log);
}

/// `wmf-control.exe --dump` – print every SMC key to a text file next to the exe (diagnostics).
fn dump(demo: bool, no_mmio: bool) {
    let out = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("smc-dump.txt")))
        .unwrap_or_else(|| "smc-dump.txt".into());
    let text = match open_smc(demo, no_mmio) {
        Err(e) => format!("error: {e:#}\n"),
        Ok(mut s) => {
            let mut t = format!("transport: {}\n", s.transport_name());
            for k in s.all_keys() {
                let ks = smc::key_str(&k);
                match s.read_raw(&k) {
                    Ok((info, data)) => {
                        let hex: Vec<String> = data.iter().map(|b| format!("{b:02x}")).collect();
                        let v = smc::decode(&info, &data).map(|v| format!("{v:.3}")).unwrap_or_default();
                        t += &format!("{ks}  [{}] len={} {:<24} {v}\n", info.type_str(), info.len, hex.join(" "));
                    }
                    Err(e) => t += &format!("{ks}  <{e}>\n"),
                }
            }
            t
        }
    };
    let _ = std::fs::write(&out, text);
}
