//! Offscreen render evidence for the F01 "Still" window.
//!
//! These tests are ignored: they never open a window, a HID device or an
//! `AppState`. They install a `MinimalSoftwareWindow` as the Slint platform,
//! build the real `AppWindow` at 1200 x 760, fill the reference study's demo
//! state and paint the six screens plus the dialog/applied/stop/toast states
//! into `target/ui-render-still/`. The captures are compared with the Chrome
//! reference in `evidence/ui-f01-still.md`.
//!
//! Run them explicitly (the `set_platform` call is process-global, so run one
//! test at a time):
//!
//! ```sh
//! cargo test -p configurator --locked render_still_pages -- --ignored --nocapture --test-threads=1
//! cargo test -p configurator --locked render_still_overlays -- --ignored --nocapture --test-threads=1
//! ```
//!
//! The PPMs/PNGs are build artifacts and are not committed; each PNG is
//! converted from its PPM with `sips` and its dimensions are printed.

use crate::{AppWindow, DeviceEntry, OtherDeviceEntry};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, Rgb8Pixel, VecModel};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

struct RenderPlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for RenderPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }
}

/// Ask `sips` for the converted PNG's pixel dimensions.
fn png_dimensions(path: &Path) -> Option<(u32, u32)> {
    let output = Command::new("sips")
        .args(["-g", "pixelWidth", "-g", "pixelHeight"])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut width = None;
    let mut height = None;
    for line in text.lines() {
        if let Some(value) = line.trim().strip_prefix("pixelWidth:") {
            width = value.trim().parse().ok();
        }
        if let Some(value) = line.trim().strip_prefix("pixelHeight:") {
            height = value.trim().parse().ok();
        }
    }
    Some((width?, height?))
}

/// Convert one PPM to PNG with the macOS `sips` tool and report the result.
fn convert_with_sips(ppm: &Path, png: &Path) {
    let output = Command::new("sips")
        .args(["-s", "format", "png"])
        .arg(ppm)
        .arg("--out")
        .arg(png)
        .output();
    match output {
        Ok(output) if output.status.success() => {
            let dimensions = png_dimensions(png)
                .map(|(w, h)| format!("{w}x{h}"))
                .unwrap_or_else(|| "unknown size".to_string());
            println!("rendered {} ({dimensions})", png.display());
        }
        Ok(output) => eprintln!(
            "sips could not convert {}: {}",
            ppm.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        Err(error) => eprintln!("sips unavailable for {}: {error}", ppm.display()),
    }
}

/// Write one P6 PPM with explicit dimensions.
fn write_ppm_at(path: &PathBuf, buffer: &[Rgb8Pixel], width: usize, height: usize) {
    let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
    for pixel in buffer {
        ppm.extend_from_slice(&[pixel.r, pixel.g, pixel.b]);
    }
    std::fs::write(path, ppm).expect("write PPM");
}

/// Paint the current window state at an explicit size. The window's `width` and
/// `height` are what the layout reads, so `set_size` is the only way to capture
/// the 980x620 floor.
fn render_frame_at(
    window: &MinimalSoftwareWindow,
    dir: &Path,
    stem: &str,
    width: usize,
    height: usize,
) -> Vec<Rgb8Pixel> {
    window.set_size(PhysicalSize::new(width as u32, height as u32));
    window.request_redraw();

    let mut buffer = vec![Rgb8Pixel::default(); width * height];
    let painted = window.draw_if_needed(|renderer| {
        renderer.render(buffer.as_mut_slice(), width);
    });
    assert!(painted, "{stem} did not paint");

    let first = buffer[0];
    assert!(
        buffer
            .iter()
            .any(|pixel| pixel.r != first.r || pixel.g != first.g || pixel.b != first.b),
        "{stem} painted only one colour"
    );

    let path = dir.join(format!("{stem}.ppm"));
    write_ppm_at(&path, &buffer, width, height);
    println!("rendered {} ({width}x{height})", path.display());
    convert_with_sips(&path, &dir.join(format!("{stem}.png")));
    buffer
}

// ── F01 "Still" captures ─────────────────────────────────────────────────
// The reference study is a 1200 x 760 window. These captures fill the real
// window with the same demo values as the study (Daily / Studio, #F0EEFF,
// #B6A5FF, 800/1600/3200 DPI) and write one PPM/PNG per page so the port can
// be compared with the browser reference at 1:1.
const STILL_W: usize = 1200;
const STILL_H: usize = 760;

fn still_devices() -> Vec<DeviceEntry> {
    vec![
        DeviceEntry {
            name: "Sensei 310".into(),
            detail: "USB 0x04 · connected".into(),
            ready: true,
            mouse: true,
        },
        DeviceEntry {
            name: "K95 RGB Platinum".into(),
            detail: "USB 0x03 · connected".into(),
            ready: true,
            mouse: false,
        },
    ]
}

fn fill_still_sensei(ui: &AppWindow) {
    ui.set_is_sensei(true);
    ui.set_is_k95(false);
    ui.set_has_selection(true);
    ui.set_device_title("Sensei 310".into());
    ui.set_devices(ModelRc::from(Rc::new(VecModel::from(still_devices()))));
    ui.set_selected_index(0);
    ui.set_profile_name("Daily".into());
    ui.set_saved_profiles(ModelRc::from(Rc::new(VecModel::from(vec![
        slint::SharedString::from("Daily"),
        slint::SharedString::from("Studio"),
    ]))));
    ui.set_logo_red(0xf0);
    ui.set_logo_green(0xee);
    ui.set_logo_blue(0xff);
    ui.set_logo_hex("#F0EEFF".into());
    ui.set_wheel_red(0xb6);
    ui.set_wheel_green(0xa5);
    ui.set_wheel_blue(0xff);
    ui.set_wheel_hex("#B6A5FF".into());
    ui.set_sensei_lighting_enabled(true);
    ui.set_sensei_lighting_toggle_enabled(true);
    ui.set_palette_target(1);
    ui.set_dpi1(900);
    ui.set_dpi2(1700);
    ui.set_dpi3(2500);
    ui.set_preset_count(3);
    ui.set_active_preset(0);
    ui.set_current_dpi(900);
    ui.set_button_index(4);
    ui.set_button_binding("Back".into());
    let bindings: Vec<slint::SharedString> = [
        "Left click",
        "Right click",
        "Middle click",
        "Back",
        "Forward",
        "Disabled",
        "Disabled",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    ui.set_button_bindings(ModelRc::from(Rc::new(VecModel::from(bindings))));
    let saved: Vec<slint::Color> = [
        "#ff6256", "#ffac51", "#f9db69", "#79e8ab", "#49c8f9", "#657bff",
    ]
    .into_iter()
    .map(|hex| {
        let bytes = peripheral_core::from_hex(hex.trim_start_matches('#')).unwrap();
        slint::Color::from_rgb_u8(bytes[0], bytes[1], bytes[2])
    })
    .collect();
    ui.set_saved_colors(ModelRc::from(Rc::new(VecModel::from(saved))));
    ui.set_dirty(false);
    ui.set_save_available(false);
    ui.set_busy(false);
    ui.set_status("".into());
    ui.set_sensei_page(0);
}

fn fill_still_k95(ui: &AppWindow) {
    ui.set_is_sensei(false);
    ui.set_is_k95(true);
    ui.set_has_selection(true);
    ui.set_device_title("K95 RGB Platinum".into());
    ui.set_devices(ModelRc::from(Rc::new(VecModel::from(still_devices()))));
    ui.set_selected_index(1);
    ui.set_profile_name("Daily".into());
    ui.set_saved_profiles(ModelRc::from(Rc::new(VecModel::from(vec![
        slint::SharedString::from("Daily"),
        slint::SharedString::from("Studio"),
    ]))));
    ui.set_selected_key_label("G1".into());
    ui.set_selected_key_usage(0);
    ui.set_selected_key_g(1);
    ui.set_binding_current("⌘ + Shift + 4".into());
    ui.set_binding_function("Chord".into());
    ui.set_g_remap_active(false);
    ui.set_g_remap_text("G-key remap is not running. Press SET G-KEYS to activate.".into());
    let maps: Vec<slint::SharedString> = [
        "G1  ·  Chord  ·  cmd+shift+4",
        "G2  ·  Unbound",
        "G3  ·  Unbound",
        "G4  ·  Unbound",
        "G5  ·  Unbound",
        "G6  ·  Unbound",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    ui.set_gkey_mappings(ModelRc::from(Rc::new(VecModel::from(maps))));
    ui.set_kb_red(0x65);
    ui.set_kb_green(0xcf);
    ui.set_kb_blue(0xff);
    ui.set_keyboard_hex("#65CFFF".into());
    ui.set_palette_target(3);
    ui.set_k95_lighting_active(false);
    let saved: Vec<slint::Color> = [
        "#ffac51", "#f9db69", "#79e8ab", "#49c8f9", "#657bff", "#c597ff",
    ]
    .into_iter()
    .map(|hex| {
        let bytes = peripheral_core::from_hex(hex.trim_start_matches('#')).unwrap();
        slint::Color::from_rgb_u8(bytes[0], bytes[1], bytes[2])
    })
    .collect();
    ui.set_saved_colors(ModelRc::from(Rc::new(VecModel::from(saved))));
    ui.set_dirty(false);
    ui.set_busy(false);
    ui.set_status("".into());
    ui.set_k95_page(0);
}

#[test]
#[ignore = "offscreen render smoke; run explicitly with --ignored --test-threads=1"]
fn render_still_pages() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(RenderPlatform {
        window: window.clone(),
    }))
    .expect("install the MinimalSoftwareWindow platform");

    let ui = AppWindow::new().expect("construct the real AppWindow");
    ui.show().expect("show the offscreen window");
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    let dir = target.join("ui-render-still");
    std::fs::create_dir_all(&dir).expect("create target/ui-render-still");

    for page in 0..3 {
        fill_still_sensei(&ui);
        ui.set_sensei_page(page);
        render_frame_at(
            &window,
            &dir,
            &format!("still-mouse-{page}"),
            STILL_W,
            STILL_H,
        );
    }

    for page in 0..2 {
        fill_still_k95(&ui);
        ui.set_k95_page(page);
        render_frame_at(
            &window,
            &dir,
            &format!("still-k95-{page}"),
            STILL_W,
            STILL_H,
        );
    }

    ui.set_has_selection(false);
    ui.set_is_sensei(false);
    ui.set_is_k95(false);
    ui.set_selected_index(-1);
    ui.set_devices(ModelRc::from(Rc::new(VecModel::from(
        Vec::<DeviceEntry>::new(),
    ))));
    ui.set_saved_profiles(ModelRc::from(Rc::new(VecModel::from(Vec::<
        slint::SharedString,
    >::new()))));
    ui.set_profile_name("Default".into());
    render_frame_at(&window, &dir, "still-none", STILL_W, STILL_H);
}

/// Dispatch a left click at a logical point into the offscreen window.
fn click_still(ui: &AppWindow, x: f32, y: f32) {
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: LogicalPosition::new(x, y),
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: LogicalPosition::new(x, y),
        button: PointerEventButton::Left,
    });
    slint::platform::update_timers_and_animations();
}

#[test]
#[ignore = "offscreen render smoke; run explicitly with --ignored --test-threads=1"]
fn render_still_overlays() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(RenderPlatform {
        window: window.clone(),
    }))
    .expect("install the MinimalSoftwareWindow platform");

    let ui = AppWindow::new().expect("construct the real AppWindow");
    fill_still_sensei(&ui);
    ui.show().expect("show the offscreen window");
    window.set_size(PhysicalSize::new(STILL_W as u32, STILL_H as u32));
    window.request_redraw();
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    let dir = target.join("ui-render-still");
    std::fs::create_dir_all(&dir).expect("create target/ui-render-still");
    // First paint commits the scene/size before the first pointer event.
    render_frame_at(&window, &dir, "still-overlay-base", STILL_W, STILL_H);

    // Devices. The close hit is the header's ×, which moves with the panel
    // height: the panel now has the "Other input devices" footer row, so the
    // button sits at y = 302 rather than 330.
    click_still(&ui, 470.0, 42.0);
    render_frame_at(&window, &dir, "still-modal-devices", STILL_W, STILL_H);
    click_still(&ui, 764.0, 302.0);

    // Other input devices: the read-only list, then one keyboard's host
    // mappings. These states are driven directly because the dialog is opened
    // by a callback that would need a live inventory.
    ui.set_other_devices(ModelRc::from(Rc::new(VecModel::from(vec![
        OtherDeviceEntry {
            name: "Logitech G512 [046d:c33c]".into(),
            detail: "keyboard · USB · keys rebindable".into(),
            bindable: true,
            identity: "046d:c33c#0123456789".into(),
        },
        OtherDeviceEntry {
            name: "Razer Viper [1532:0078]".into(),
            detail: "pointer · USB · read only".into(),
            bindable: false,
            identity: "1532:0078#abcdef0123".into(),
        },
    ]))));
    ui.set_other_devices_open(true);
    render_frame_at(&window, &dir, "still-modal-other-devices", STILL_W, STILL_H);
    ui.set_other_keys_name("Logitech G512".into());
    ui.set_other_keys_rows(ModelRc::from(Rc::new(VecModel::from(vec![
        slint::SharedString::from("usage 0x04  →  0x05"),
    ]))));
    ui.set_other_keys_status(
        "Mapped usage 0x04 to 0x05; 1 mapping(s) active on this keyboard.".into(),
    );
    ui.set_other_keys_view(true);
    render_frame_at(&window, &dir, "still-modal-other-keys", STILL_W, STILL_H);
    ui.set_other_keys_view(false);
    ui.set_other_devices_open(false);

    // Profiles
    click_still(&ui, 1110.0, 42.0);
    render_frame_at(&window, &dir, "still-modal-profiles", STILL_W, STILL_H);
    click_still(&ui, 764.0, 236.0);
    click_still(&ui, 470.0, 42.0);
    render_frame_at(&window, &dir, "still-modal-devices2", STILL_W, STILL_H);
    click_still(&ui, 764.0, 302.0);

    // Permissions (page 3 action rail)
    fill_still_k95(&ui);
    ui.set_k95_page(0);
    click_still(&ui, 1110.0, 719.0);
    render_frame_at(&window, &dir, "still-modal-permissions", STILL_W, STILL_H);
    click_still(&ui, 764.0, 331.0);

    // Macro editor
    ui.set_macro_target_label("G1".into());
    ui.set_macro_text("Ship it".into());
    ui.set_macro_open(true);
    render_frame_at(&window, &dir, "still-modal-macro", STILL_W, STILL_H);
    ui.set_macro_open(false);

    // Key capture
    ui.set_capture_active(true);
    render_frame_at(&window, &dir, "still-modal-capture", STILL_W, STILL_H);
    ui.set_capture_active(false);

    // Applied mouse (save-to-flash action) and the confirmation.
    fill_still_sensei(&ui);
    ui.set_save_available(true);
    ui.set_dirty(false);
    render_frame_at(&window, &dir, "still-applied", STILL_W, STILL_H);
    click_still(&ui, 920.0, 719.0);
    render_frame_at(&window, &dir, "still-modal-flash", STILL_W, STILL_H);
    click_still(&ui, 455.0, 427.0);

    // Software lighting active on the keyboard.
    fill_still_k95(&ui);
    ui.set_k95_page(1);
    ui.set_k95_lighting_active(true);
    render_frame_at(&window, &dir, "still-stop", STILL_W, STILL_H);

    // A deliberate confirmation toast (loading a profile) paints and then
    // retires on the timer. Background `status` changes are intentionally not
    // mirrored into the toast, so the periodic inventory refresh cannot pop it.
    fill_still_sensei(&ui);
    click_still(&ui, 1110.0, 42.0);
    click_still(&ui, 450.0, 300.0);
    let shown = render_frame_at(&window, &dir, "still-toast", STILL_W, STILL_H);
    std::thread::sleep(Duration::from_millis(2600));
    slint::platform::update_timers_and_animations();
    let hidden = render_frame_at(&window, &dir, "still-toast-gone", STILL_W, STILL_H);
    let changed = (0..STILL_H)
        .flat_map(|y| (0..STILL_W).map(move |x| (x, y)))
        .filter(|&(x, y)| shown[y * STILL_W + x] != hidden[y * STILL_W + x])
        .count();
    assert!(
        changed > 1000,
        "the status toast must paint and then retire"
    );
}
