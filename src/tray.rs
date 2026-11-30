// WMF Control (Windows Mac Fan Control) - MIT License
//! System tray icon + window hide/show (minimize to tray).
//!
//! While the window is hidden eframe stops painting frames, so everything the
//! tray menu does is handled directly in the event handlers (they run on the UI
//! thread's message loop) instead of waiting for the next egui frame.

use crate::config::{Config, Profile};
use crate::control::{Command, Worker};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// Generates an RGBA icon with temperature text for the system tray using Windows GDI.
/// Returns a 32x32 RGBA buffer suitable for Icon::from_rgba.
/// Background is fully transparent; only text pixels have alpha=255.
fn generate_temp_icon_rgba(temp: i32, size: u32) -> Option<Vec<u8>> {
    #[cfg(windows)]
    {
        use std::ptr::null_mut;
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::Graphics::Gdi::{
            CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject,
            DrawTextW, GetDC, ReleaseDC, SelectObject, SetBkMode, SetTextColor, BI_RGB,
            DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER, FW_BOLD, HGDIOBJ,
        };

        // Keep the buffer dimensions identical to the dimensions passed to Icon::from_rgba.
        // In particular, do not clamp this to the system icon size: that produces an invalid
        // RGBA buffer when the caller requests a different size.
        if size == 0 || size > 1024 { return None; }
        let side = size;
        let w = side as i32;
        let h = side as i32;
        let transparent = || vec![0u8; (side as usize).saturating_mul(side as usize).saturating_mul(4)];

        // Prepare temperature string
        let temp_str = format!("{temp}");
        let temp_wide: Vec<u16> = temp_str.encode_utf16().chain(Some(0)).collect();

        // Color based on temperature
        let (r, g, b) = if temp >= 85 {
            (255, 60, 40) // Bright red - critical
        } else if temp >= 75 {
            (255, 180, 30) // Bright orange - warning
        } else if temp >= 65 {
            (255, 220, 50) // Yellow - warm
        } else {
            (80, 220, 120) // Bright green - normal/cool
        };
        let text_color = ((b as u32) << 16) | ((g as u32) << 8) | (r as u32);

        unsafe {
            let hdc_screen = GetDC(null_mut());
            if hdc_screen.is_null() {
                return Some(transparent());
            }
            let hdc = CreateCompatibleDC(hdc_screen);
            if hdc.is_null() {
                ReleaseDC(null_mut(), hdc_screen);
                return Some(transparent());
            }

            // Create 32-bit DIB section for ARGB output
            let mut dib_section: windows_sys::Win32::Graphics::Gdi::DIBSECTION = std::mem::zeroed();
            dib_section.dsBm.bmWidth = w;
            dib_section.dsBm.bmHeight = h;
            dib_section.dsBm.bmPlanes = 1;
            dib_section.dsBm.bmBitsPixel = 32;
            dib_section.dsBm.bmWidthBytes = w * 4;
            dib_section.dsBmih.biSize = std::mem::size_of::<windows_sys::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
            dib_section.dsBmih.biWidth = w;
            dib_section.dsBmih.biHeight = -h; // Top-down DIB
            dib_section.dsBmih.biPlanes = 1;
            dib_section.dsBmih.biBitCount = 32;
            dib_section.dsBmih.biCompression = BI_RGB;

            let mut bits_ptr: *mut u8 = std::ptr::null_mut();
            let hbmp = CreateDIBSection(
                hdc_screen,
                &dib_section.dsBmih as *const _ as *const _,
                DIB_RGB_COLORS,
                &mut bits_ptr as *mut *mut u8 as *mut *mut std::ffi::c_void,
                null_mut(),
                0,
            );

            if hbmp.is_null() || bits_ptr.is_null() {
                if !hbmp.is_null() { DeleteObject(hbmp as _); }
                DeleteDC(hdc);
                ReleaseDC(null_mut(), hdc_screen);
                return Some(transparent());
            }

            let hbmp_old = SelectObject(hdc, hbmp as HGDIOBJ);
            if hbmp_old.is_null() || hbmp_old as isize == -1 {
                DeleteObject(hbmp as _);
                DeleteDC(hdc);
                ReleaseDC(null_mut(), hdc_screen);
                return Some(transparent());
            }

            // Create bold Segoe UI font
            let font_height = -((h as f32 * 0.8) as i32); // 80% of icon height
            let font_name = "Segoe UI\0";
            let hfont = CreateFontW(
                font_height,
                0,
                0,
                0,
                FW_BOLD as i32,
                0,
                0,
                0,
                1, // DEFAULT_CHARSET
                0, // OUT_DEFAULT_PRECIS
                0, // CLIP_DEFAULT_PRECIS
                5, // CLEARTYPE_QUALITY
                0, // DEFAULT_PITCH
                font_name.encode_utf16().collect::<Vec<u16>>().as_ptr(),
            );

            if hfont.is_null() {
                SelectObject(hdc, hbmp_old);
                DeleteObject(hbmp as _);
                DeleteDC(hdc);
                ReleaseDC(null_mut(), hdc_screen);
                return Some(transparent());
            }
            let hfont_old = SelectObject(hdc, hfont as HGDIOBJ);
            if hfont_old.is_null() || hfont_old as isize == -1 {
                DeleteObject(hfont as _);
                SelectObject(hdc, hbmp_old);
                DeleteObject(hbmp as _);
                DeleteDC(hdc);
                ReleaseDC(null_mut(), hdc_screen);
                return Some(transparent());
            }

            // Clear to transparent (alpha=0)
            let total_pixels = (w * h) as usize;
            let bits_slice = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, total_pixels * 4);
            bits_slice.fill(0); // All transparent

            // Set text color and transparent background
            SetTextColor(hdc, text_color);
            SetBkMode(hdc, 1); // TRANSPARENT = 1

            // Draw text centered
            let rect = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            DrawTextW(
                hdc,
                temp_wide.as_ptr(),
                temp_wide.len() as i32 - 1,
                &rect as *const _ as *mut _,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );

            // Read back ARGB pixels and fix alpha: only text pixels get alpha=255
            let mut rgba = vec![0u8; (w * h * 4) as usize];
            for y in 0..h {
                for x in 0..w {
                    let src_idx = ((y * w + x) * 4) as usize;
                    let dst_idx = ((y * w + x) * 4) as usize;
                    let b_val = *bits_ptr.add(src_idx) as u8;
                    let g_val = *bits_ptr.add(src_idx + 1) as u8;
                    let r_val = *bits_ptr.add(src_idx + 2) as u8;

                    // GDI writes BGR; the alpha byte stays 0 for a 32-bit DIB.
                    // Only pixels that carry colour belong to the text.
                    let is_text = r_val != 0 || g_val != 0 || b_val != 0;

                    rgba[dst_idx] = r_val;
                    rgba[dst_idx + 1] = g_val;
                    rgba[dst_idx + 2] = b_val;
                    rgba[dst_idx + 3] = if is_text { 255 } else { 0 };
                }
            }

            // Cleanup: every GDI object is released again.
            SelectObject(hdc, hfont_old);
            DeleteObject(hfont as _);
            SelectObject(hdc, hbmp_old);
            DeleteObject(hbmp as _);
            DeleteDC(hdc);
            ReleaseDC(null_mut(), hdc_screen);

            Some(rgba)
        }
    }

    #[cfg(not(windows))]
    {
        Some(vec![0u8; (size as usize).saturating_mul(size as usize).saturating_mul(4)])
    }
}

/// Simple 32×32 fan icon drawn in code (no image files needed).
pub fn icon_rgba(size: u32) -> Vec<u8> {
    let mut px = vec![0u8; (size * size * 4) as usize];
    let c = (size as f32 - 1.0) / 2.0;
    let r_out = size as f32 / 2.0 - 0.5;
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 - c, y as f32 - c);
            let r = (dx * dx + dy * dy).sqrt();
            let i = ((y * size + x) * 4) as usize;
            if r > r_out {
                continue;
            }
            // dark disc with a blue rim
            let (mut cr, mut cg, mut cb) = (30u8, 34u8, 42u8);
            if r > r_out - 2.2 {
                (cr, cg, cb) = (80, 160, 255);
            } else if r < r_out * 0.18 {
                (cr, cg, cb) = (200, 220, 255);
            } else {
                // three curved blades
                let a = dy.atan2(dx) + r / r_out * 1.2;
                let blade = (a * 3.0).rem_euclid(std::f32::consts::TAU);
                if blade < 2.2 {
                    (cr, cg, cb) = (110, 185, 255);
                }
            }
            px[i..i + 4].copy_from_slice(&[cr, cg, cb, 255]);
        }
    }
    px
}

pub struct Tray {
    pub icon: TrayIcon,
    pub mode_auto: CheckMenuItem,
    pub mode_custom: CheckMenuItem,
    pub mode_silent: CheckMenuItem,
    pub mode_blast: CheckMenuItem,
    /// Show temperature in tray icon
    show_temp: bool,
    /// Sensor key for tray temp (empty = highest)
    temp_sensor_key: String,
    last_tooltip: String,
    last_temp: i32,
}

pub struct WindowCtl {
    pub hwnd: AtomicIsize,
    pub hidden: Arc<AtomicBool>,
    /// "Minimize to system tray" preference.
    pub minimize_to_tray: AtomicBool,
}

impl WindowCtl {
    pub fn new(minimize_to_tray: bool, start_hidden: bool) -> Arc<Self> {
        let w = Arc::new(WindowCtl {
            hwnd: AtomicIsize::new(0),
            hidden: Arc::new(AtomicBool::new(start_hidden)),
            minimize_to_tray: AtomicBool::new(minimize_to_tray),
        });
        // A minimized window gets no egui frames, so watch the native state instead.
        let watch = w.clone();
        std::thread::Builder::new()
            .name("tray-watch".into())
            .spawn(move || {
                use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(150));
                    let h = watch.hwnd.load(Ordering::Relaxed);
                    if h == 0 || !watch.minimize_to_tray.load(Ordering::Relaxed) {
                        continue;
                    }
                    let minimized = unsafe { IsIconic(h as _) != 0 && IsWindowVisible(h as _) != 0 };
                    if minimized {
                        watch.hide();
                    }
                }
            })
            .ok();
        w
    }

    pub fn hide(&self) {
        let h = self.hwnd.load(Ordering::Relaxed);
        if h != 0 {
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(h as _, windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE) };
        }
        self.hidden.store(true, Ordering::Relaxed);
    }

    pub fn show(&self, ctx: &eframe::egui::Context) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow};
        let h = self.hwnd.load(Ordering::Relaxed);
        if h != 0 {
            unsafe {
                ShowWindow(h as _, SW_SHOW);
                ShowWindow(h as _, SW_RESTORE);
                SetForegroundWindow(h as _);
            }
        }
        self.hidden.store(false, Ordering::Relaxed);
        ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Visible(true));
        ctx.request_repaint();
    }
}

impl Tray {
    pub fn new(worker: Arc<Mutex<Worker>>, win: Arc<WindowCtl>, ctx: eframe::egui::Context) -> anyhow::Result<Self> {
        Self::new_with_config(worker, win, ctx, &Config::load())
    }

    pub fn new_with_config(worker: Arc<Mutex<Worker>>, win: Arc<WindowCtl>, ctx: eframe::egui::Context, cfg: &Config) -> anyhow::Result<Self> {
        let mode_auto = CheckMenuItem::new("Auto (Hardware)", true, false, None);
        let mode_custom = CheckMenuItem::new("Custom Curve", true, true, None);
        let mode_silent = CheckMenuItem::new("Silent", true, false, None);
        let mode_blast = CheckMenuItem::new("Full Blast", true, false, None);
        let sep1 = PredefinedMenuItem::separator();
        let show = MenuItem::new("Show WMF Control", true, None);
        let sep2 = PredefinedMenuItem::separator();
        let quit = MenuItem::new("Quit (fans back to Auto)", true, None);

        let menu = Menu::new();
        menu.append(&mode_auto)?;
        menu.append(&mode_custom)?;
        menu.append(&mode_silent)?;
        menu.append(&mode_blast)?;
        menu.append(&sep1)?;
        menu.append(&show)?;
        menu.append(&sep2)?;
        menu.append(&quit)?;

        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("WMF Control")
            .with_icon(Icon::from_rgba(icon_rgba(32), 32, 32)?)
            .build()?;

        let auto_id = mode_auto.id().clone();
        let custom_id = mode_custom.id().clone();
        let silent_id = mode_silent.id().clone();
        let blast_id = mode_blast.id().clone();
        let show_id = show.id().clone();
        let quit_id = quit.id().clone();

        {
            let (worker, win, ctx) = (worker.clone(), win.clone(), ctx.clone());
            MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
                if e.id == auto_id {
                    let w = worker.lock().unwrap().clone();
                    let _ = w.tx.send(Command::SetProfile(Profile::Auto));
                    ctx.request_repaint();
                } else if e.id == custom_id {
                    let w = worker.lock().unwrap().clone();
                    let _ = w.tx.send(Command::SetProfile(Profile::Custom));
                    ctx.request_repaint();
                } else if e.id == silent_id {
                    let w = worker.lock().unwrap().clone();
                    let _ = w.tx.send(Command::SetProfile(Profile::Silent));
                    ctx.request_repaint();
                } else if e.id == blast_id {
                    let w = worker.lock().unwrap().clone();
                    let _ = w.tx.send(Command::SetProfile(Profile::FullBlast));
                    ctx.request_repaint();
                } else if e.id == show_id {
                    win.show(&ctx);
                } else if e.id == quit_id {
                    // Fans are handed back to the SMC before the process exits.
                    let w = worker.lock().unwrap().clone();
                    w.shutdown();
                    std::process::exit(0);
                }
            }));
        }
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
            let restore = matches!(
                e,
                TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }
                    | TrayIconEvent::DoubleClick { button: MouseButton::Left, .. }
            );
            if restore {
                win.show(&ctx);
            }
        }));

        let show_temp = cfg.tray_show_temp;
        let temp_sensor_key = cfg.tray_temp_sensor.clone();

        Ok(Tray {
            icon,
            mode_auto,
            mode_custom,
            mode_silent,
            mode_blast,
            show_temp,
            temp_sensor_key,
            last_tooltip: String::new(),
            last_temp: -1,
        })
    }

    /// Update configuration for tray temperature display.
    pub fn update_config(&mut self, cfg: &Config) {
        let new_show_temp = cfg.tray_show_temp;
        let new_sensor_key = cfg.tray_temp_sensor.clone();

        if !new_show_temp && self.show_temp {
            // Stop showing temp - restore default fan icon
            let _ = self.icon.set_icon(Some(Icon::from_rgba(icon_rgba(32), 32, 32).unwrap()));
            self.last_temp = -1;
        }

        self.show_temp = new_show_temp;
        self.temp_sensor_key = new_sensor_key;
    }

    /// Update the tray icon with current temperature (call from UI thread).
    pub fn update_temp_icon(&mut self, worker: &Arc<Mutex<Worker>>) {
        if !self.show_temp {
            return;
        }
        let w = worker.lock().unwrap();
        let snap = w.shared.lock().unwrap();
        let target_key = if self.temp_sensor_key.is_empty() {
            crate::control::VIRTUAL_HIGHEST_KEY
        } else {
            &self.temp_sensor_key
        };
        let temp_c = snap.sensors.iter()
            .find(|s| s.key == target_key)
            .map(|s| s.value)
            .filter(|v| v.is_finite() && *v > 0.0 && *v <= 125.0)
            .map(|v| v as i32);
        drop(snap);
        drop(w);

        // A missing sensor keeps the last icon instead of showing a bogus "0".
        let Some(temp_c) = temp_c else { return };
        if temp_c == self.last_temp {
            return;
        }
        // The GDI objects of the renderer are released before it returns and the
        // previous HICON is destroyed by the tray-icon crate when it is replaced.
        let Some(rgba) = generate_temp_icon_rgba(temp_c, 32) else { return };
        let Ok(new_icon) = Icon::from_rgba(rgba, 32, 32) else { return };
        if self.icon.set_icon(Some(new_icon)).is_ok() {
            self.last_temp = temp_c;
        }
    }

    pub fn set_tooltip(&mut self, text: String) {
        if text != self.last_tooltip {
            let _ = self.icon.set_tooltip(Some(&text));
            self.last_tooltip = text;
        }
    }
}
