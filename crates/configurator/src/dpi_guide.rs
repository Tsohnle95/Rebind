//! Guided DPI measurement page (macOS).
//!
//! Fixed on-screen START/END markers define the travel in *cursor pixels*.
//! Pointer acceleration is disabled for the duration, so raw HID counts across
//! that fixed span are inversely proportional to the active DPI preset. The
//! page records several passes per preset, checks per-pass consistency, and
//! prompts the operator to press the mouse's hardware DPI button before the
//! second window. No ruler, no guessed distance, no timed audio cues.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::ComponentHandle;

use peripheral_core::ids::CollectionRole;
use peripheral_core::motion::{DpiVerdict, dpi_ratio_verdict, stats_of};
use peripheral_core::transport::{ReportKind, Transport};
use peripheral_host::HidapiTransport;
use peripheral_host::discover::{classify, collect};

const MATCHING: &str = r#"{"VendorID":0x1038,"ProductID":0x1722}"#;
const PASSES_PER_WINDOW: usize = 5;

#[derive(Default)]
struct GuideState {
    acceleration: Option<Acceleration>,
    window1: Option<Vec<i64>>,
    window2: Option<Vec<i64>>,
    output: Option<PathBuf>,
}

struct Acceleration {
    original: String,
}

fn backup_path() -> PathBuf {
    peripheral_host::store::config_root().join("dpi-accel-backup.txt")
}

/// Restore a value left behind if a previous measurement process was killed
/// while pointer acceleration was disabled.
pub fn recover_acceleration() {
    let path = backup_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let value = text.trim();
    if !value.is_empty() && value.chars().all(|c| c.is_ascii_digit()) && Acceleration::set(value) {
        eprintln!("restored pointer acceleration from a previous interrupted measurement: {value}");
    }
    let _ = std::fs::remove_file(path);
}

impl Acceleration {
    fn get() -> Option<String> {
        let output = Command::new("/usr/bin/hidutil")
            .args([
                "property",
                "--matching",
                MATCHING,
                "--get",
                "HIDPointerAcceleration",
            ])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            if let Some((key, value)) = line.split_once("HIDPointerAcceleration") {
                let _ = key;
                let value = value.trim();
                if value.chars().all(|c| c.is_ascii_digit()) && !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
        None
    }

    fn set(value: &str) -> bool {
        Command::new("/usr/bin/hidutil")
            .args([
                "property",
                "--matching",
                MATCHING,
                "--set",
                &format!(r#"{{"HIDPointerAcceleration":{value}}}"#),
            ])
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    fn disable() -> Option<Self> {
        let original = Self::get()?;
        if Self::set("0") {
            // Crash recovery: if this process dies before restore(), the next
            // launch reads this file and puts the original value back.
            let _ = std::fs::write(backup_path(), &original);
            Some(Self { original })
        } else {
            None
        }
    }

    fn restore(&self) {
        let _ = Self::set(&self.original);
        let _ = std::fs::remove_file(backup_path());
    }
}

impl Drop for Acceleration {
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(target_os = "macos")]
mod cg {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Copy, Clone, Default)]
    pub struct CGPoint {
        pub x: f64,
        pub y: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreate(source: *const c_void) -> *mut c_void;
        fn CGEventGetLocation(event: *mut c_void) -> CGPoint;
        fn CFRelease(value: *const c_void);
        fn CGWarpMouseCursorPosition(new_position: CGPoint) -> i32;
        fn CGAssociateMouseAndMouseCursorPosition(connected: i32) -> i32;
    }

    pub fn cursor() -> CGPoint {
        unsafe {
            let event = CGEventCreate(std::ptr::null());
            if event.is_null() {
                return CGPoint::default();
            }
            let point = CGEventGetLocation(event);
            CFRelease(event as *const c_void);
            point
        }
    }

    pub fn warp(point: CGPoint) {
        unsafe {
            CGWarpMouseCursorPosition(point);
            CGAssociateMouseAndMouseCursorPosition(1);
        }
    }
}

#[derive(Copy, Clone, Default)]
struct WindowRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

fn window_rect(ui: &crate::DpiGuideWindow) -> WindowRect {
    let scale = f64::from(ui.window().scale_factor()).max(0.5);
    let position = ui.window().position();
    let size = ui.window().size();
    WindowRect {
        x: position.x as f64 / scale,
        y: position.y as f64 / scale,
        width: size.width as f64 / scale,
        height: size.height as f64 / scale,
    }
}

fn marker_points(rect: WindowRect) -> Option<(f64, f64, f64)> {
    if rect.width < 200.0 || rect.height < 200.0 {
        return None;
    }
    let left = rect.x + rect.width * 0.15;
    let right = rect.x + rect.width * 0.85;
    let y = rect.y + rect.height * 0.5;
    Some((left, right, y))
}

fn open_pointer() -> Result<HidapiTransport, String> {
    let raw = collect().map_err(|error| error.to_string())?;
    let inventory = classify(&raw);
    let row = inventory
        .devices
        .iter()
        .find(|row| row.model == peripheral_core::Model::Sensei310)
        .ok_or("SteelSeries Sensei 310 is not attached")?;
    let collection = row
        .collections_for(CollectionRole::Pointer)
        .next()
        .ok_or("pointer collection is missing")?;
    HidapiTransport::open(&collection.raw.path)
        .map_err(|error| format!("opening pointer collection: {error}"))
}

fn measure_window(
    ui: slint::Weak<crate::DpiGuideWindow>,
    state: Arc<Mutex<GuideState>>,
    window_index: usize,
    passes: usize,
) {
    let Some(window) = ui.upgrade() else {
        return;
    };
    let Some((left, right, y)) = marker_points(window_rect(&window)) else {
        window.set_status("Window is too small for the markers; enlarge it and retry.".into());
        return;
    };
    drop(window);

    std::thread::spawn(move || {
        let mut pointer = match open_pointer() {
            Ok(pointer) => pointer,
            Err(error) => {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui.upgrade() {
                        ui.set_status(error.into());
                    }
                });
                return;
            }
        };

        let mut counts = Vec::with_capacity(passes);
        for pass in 0..passes {
            cg::warp(cg::CGPoint { x: left, y });
            std::thread::sleep(Duration::from_millis(120));
            let deadline = Instant::now() + Duration::from_secs(45);
            let mut total = 0i64;
            loop {
                if cg::cursor().x >= right {
                    break;
                }
                if Instant::now() > deadline {
                    if let Some(acceleration) = state.lock().unwrap().acceleration.take() {
                        acceleration.restore();
                    }
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui.upgrade() {
                            ui.set_status(
                                "Pass timed out: guide the pointer all the way to END. Pointer \
                                 acceleration was restored; click Measure again."
                                    .into(),
                            );
                            ui.set_can_start_1(false);
                            ui.set_can_start_2(false);
                            ui.set_done(true);
                        }
                    });
                    return;
                }
                let mut buffer = [0u8; 64];
                // Non-blocking read: a 15 ms blocking read let the pointer
                // overshoot END by a speed-dependent distance, which inflated
                // per-pass variance. Poll the cursor every millisecond instead.
                match pointer.read(ReportKind::Input, &mut buffer, Duration::ZERO) {
                    Ok(count) if count >= 3 => {
                        let dx = buffer[1] as i8 as i32;
                        total += i64::from(dx.abs());
                    }
                    Ok(_) => {}
                    Err(peripheral_core::TransportError::Timeout(_)) => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => {
                        if let Some(acceleration) = state.lock().unwrap().acceleration.take() {
                            acceleration.restore();
                        }
                        let message = format!("pointer read failed: {error}");
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui.upgrade() {
                                ui.set_status(
                                    format!("{message}. Pointer acceleration was restored.").into(),
                                );
                            }
                        });
                        return;
                    }
                }
            }
            counts.push(total);
            let done = pass + 1;
            let progress_ui = ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = progress_ui.upgrade() {
                    ui.set_pass_label(format!("Pass {done} of {passes} recorded").into());
                }
            });
            std::thread::sleep(Duration::from_millis(150));
        }

        let stats = stats_of(&counts);
        {
            let mut state = state.lock().unwrap();
            if window_index == 0 {
                state.window1 = Some(counts);
                // Do not leave acceleration disabled while the operator reads
                // the prompt and presses the hardware DPI button.
                if let Some(acceleration) = state.acceleration.take() {
                    acceleration.restore();
                }
            } else {
                state.window2 = Some(counts);
            }
        }
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui.upgrade() else {
                return;
            };
            if let Some(stats) = stats {
                ui.set_detail(
                    format!(
                        "Mean {:.1} counts, CV {:.2}% over {} passes.",
                        stats.mean, stats.cv_percent, stats.count
                    )
                    .into(),
                );
            }
            if window_index == 0 {
                ui.set_status(
                    "Press the mouse's DPI button once, then click Start window 2.".into(),
                );
                ui.set_can_start_2(true);
                ui.set_can_start_1(false);
            } else {
                ui.set_status("Measurement complete.".into());
                ui.set_can_start_2(false);
                finish(&ui, &state);
            }
        });
    });
}

fn finish(ui: &crate::DpiGuideWindow, state: &Arc<Mutex<GuideState>>) {
    let mut state = state.lock().unwrap();
    let (Some(first), Some(second)) = (state.window1.take(), state.window2.take()) else {
        return;
    };
    if let Some(acceleration) = state.acceleration.take() {
        acceleration.restore();
    }
    let (Some(a), Some(b)) = (stats_of(&first), stats_of(&second)) else {
        ui.set_result("No passes recorded.".into());
        return;
    };
    let ratio = if a.mean > 0.0 { b.mean / a.mean } else { 0.0 };
    let verdict_enum = dpi_ratio_verdict(ratio, a.cv_percent, b.cv_percent);
    let verdict = match verdict_enum {
        DpiVerdict::Pass { noisy: false } if ratio < 1.0 => {
            "PASS: about half the counts per fixed cursor span (double the DPI)."
        }
        DpiVerdict::Pass { noisy: false } => {
            "PASS: about twice the counts per fixed cursor span (half the DPI)."
        }
        DpiVerdict::Pass { noisy: true } => {
            "PASS (noisy): about a 2x difference, well outside the per-pass variation; CV is context."
        }
        DpiVerdict::NoDoubling => {
            "NO DOUBLING: the hardware preset change did not alter raw counts by about 2x."
        }
        DpiVerdict::Inconclusive => {
            "INCONCLUSIVE: the ratio is neither ~2 nor ~1; check that five full passes crossed both markers."
        }
    };

    // Persist the run next to the profiles so the evidence survives the window.
    let verdict_tag = match verdict_enum {
        DpiVerdict::Pass { noisy: false } => "pass",
        DpiVerdict::Pass { noisy: true } => "pass-noisy",
        DpiVerdict::NoDoubling => "no-doubling",
        DpiVerdict::Inconclusive => "inconclusive",
    };
    let payload = serde_json::json!({
        "schema": 1,
        "kind": "dpi-guide",
        "timestamp_unix": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        "passes_per_window": PASSES_PER_WINDOW,
        "window1": {"per_pass": first, "mean": a.mean, "cv_percent": a.cv_percent},
        "window2": {"per_pass": second, "mean": b.mean, "cv_percent": b.cv_percent},
        "ratio": ratio,
        "verdict": verdict_tag,
        "note": "Fixed on-screen cursor span with pointer acceleration disabled during each window;                  the hardware DPI button was pressed between windows. Raw counts include the                  traversal only.",
    });
    let saved = match serde_json::to_string_pretty(&payload) {
        Ok(text) => {
            let path = state.output.clone().unwrap_or_else(|| {
                peripheral_host::store::config_root().join("dpi-guide-last.json")
            });
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match std::fs::write(&path, format!("{text}\n")) {
                Ok(()) => Some(path.display().to_string()),
                Err(_) => None,
            }
        }
        Err(_) => None,
    };

    let mut result = format!(
        "Window 1: mean {:.1} (CV {:.2}%) | Window 2: mean {:.1} (CV {:.2}%) | ratio {:.3}\n{}",
        a.mean, a.cv_percent, b.mean, b.cv_percent, ratio, verdict
    );
    if let Some(path) = saved {
        result.push_str(&format!("\nResult saved to {path}"));
    }
    ui.set_result(result.into());
    ui.set_done(true);
}

pub fn run(out: Option<PathBuf>) -> Result<(), slint::PlatformError> {
    recover_acceleration();
    let ui = crate::DpiGuideWindow::new()?;
    if let Some((x, y, name)) = crate::automated_display_origin() {
        eprintln!("DPI guide placed on display: {name}");
        ui.window().set_position(slint::WindowPosition::Physical(
            slint::PhysicalPosition::new(x + 60, y + 60),
        ));
    }
    ui.set_status(
        "Window 1 of 2. Place the mouse on the pad, click Start window 1, then guide the pointer \
         from START to END. The page repeats the pass five times."
            .into(),
    );
    ui.set_pass_label("No passes yet".into());

    let state = Arc::new(Mutex::new(GuideState {
        output: out,
        ..GuideState::default()
    }));
    let started = Arc::new(AtomicBool::new(false));

    let start1_ui = ui.as_weak();
    let start1_state = Arc::clone(&state);
    let start1_started = Arc::clone(&started);
    ui.on_start1(move || {
        let Some(ui) = start1_ui.upgrade() else {
            return;
        };
        if start1_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let mut guard = start1_state.lock().unwrap();
        guard.acceleration = Acceleration::disable();
        if guard.acceleration.is_none() {
            ui.set_status(
                "Could not disable pointer acceleration; measurement aborted (no data taken)."
                    .into(),
            );
            start1_started.store(false, Ordering::SeqCst);
            return;
        }
        drop(guard);
        ui.set_can_start_1(false);
        ui.set_status("Recording window 1: guide the pointer from START to END.".into());
        measure_window(
            ui.as_weak(),
            Arc::clone(&start1_state),
            0,
            PASSES_PER_WINDOW,
        );
    });

    let start2_ui = ui.as_weak();
    let start2_state = Arc::clone(&state);
    ui.on_start2(move || {
        let Some(ui) = start2_ui.upgrade() else {
            return;
        };
        ui.set_can_start_2(false);
        ui.set_status("Recording window 2: guide the pointer from START to END.".into());
        measure_window(
            ui.as_weak(),
            Arc::clone(&start2_state),
            1,
            PASSES_PER_WINDOW,
        );
    });

    let reset_ui = ui.as_weak();
    let reset_state = Arc::clone(&state);
    let reset_started = Arc::clone(&started);
    ui.on_reset(move || {
        {
            let mut guard = reset_state.lock().unwrap();
            guard.window1 = None;
            guard.window2 = None;
        }
        reset_started.store(false, Ordering::SeqCst);
        if let Some(ui) = reset_ui.upgrade() {
            ui.set_status(
                "Window 1 of 2. Click Start window 1, then guide the pointer from START to END."
                    .into(),
            );
            ui.set_pass_label("No passes yet".into());
            ui.set_detail("".into());
            ui.set_result("".into());
            ui.set_done(false);
            ui.set_can_start_1(true);
            ui.set_can_start_2(false);
        }
    });

    let close_ui = ui.as_weak();
    let close_state = Arc::clone(&state);
    ui.on_close_page(move || {
        if let Some(acceleration) = close_state.lock().unwrap().acceleration.take() {
            acceleration.restore();
        }
        if let Some(ui) = close_ui.upgrade() {
            let _ = ui.hide();
        }
        let _ = slint::quit_event_loop();
    });

    let result = ui.run();
    if let Some(acceleration) = state.lock().unwrap().acceleration.take() {
        acceleration.restore();
    }
    result
}
