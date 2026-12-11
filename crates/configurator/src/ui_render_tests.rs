//! Offscreen render smoke for the layout-5 page shells.
//!
//! This module is deliberately ignored: it never opens a window, a HID device
//! or an `AppState`. It installs a `MinimalSoftwareWindow` as the Slint
//! platform, builds the real `AppWindow`, fills it with representative state
//! and paints the three Sensei pages and both K95 tabs at 1180x912 into
//! `target/ui-render/`. The K95 captures prove the keyboard sits outside the
//! settings card on both tabs, that LIGHTING draws the same keyboard, and that
//! only KEY BINDINGS opens a card (with a selected key). Two extra KEY BINDINGS
//! captures show the ADD MACRO modal and the in-card WAITING FOR KEY row.
//!
//! Run it explicitly (the `set_platform` call is process-global, so the test
//! binary must not run it beside another Slint test):
//!
//! ```sh
//! cargo test -p configurator --locked render_sensei_pages -- --ignored --nocapture --test-threads=1
//! ```
//!
//! The PPMs/PNGs are build artifacts and are not committed; each PNG is
//! converted from its PPM with `sips` and its dimensions are printed.

use crate::{AppWindow, DeviceEntry};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ComponentHandle, ModelRc, PhysicalSize, Rgb8Pixel, VecModel};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

const W: usize = 1180;
const H: usize = 912;

struct RenderPlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for RenderPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }
}

/// Representative mouse state: a connected Sensei, staged logo/wheel colours,
/// four DPI presets with the second active, lighting on, a saved palette, a
/// profile name and the seventh mouse button selected in the binding card.
///
/// The shell only shows one button binding at a time (`button-binding` is the
/// selected button's label), so the seventh button is the one the render
/// exercises.
fn fill_sensei_state(ui: &AppWindow) {
    ui.set_is_sensei(true);
    ui.set_has_selection(true);
    ui.set_device_title("Sensei 310".into());
    ui.set_status("Mouse ready.".into());

    ui.set_logo_red(64);
    ui.set_logo_green(196);
    ui.set_logo_blue(255);
    ui.set_wheel_red(255);
    ui.set_wheel_green(138);
    ui.set_wheel_blue(61);
    ui.set_logo_hex("#40c4ff".into());
    ui.set_wheel_hex("#ff8a3d".into());
    ui.set_sensei_lighting_enabled(true);
    ui.set_sensei_lighting_toggle_enabled(true);
    ui.set_palette_target(2);

    ui.set_dpi1(400);
    ui.set_dpi2(1600);
    ui.set_dpi3(2400);
    ui.set_dpi4(3200);
    ui.set_preset_count(4);
    ui.set_current_dpi(1600);
    ui.set_active_preset(2);

    // The seventh mouse button, as the binding card would show it. The list
    // model carries all seven bindable rows; slot 8 (CPI) is not present.
    ui.set_button_index(7);
    ui.set_mouse_zone(6);
    ui.set_button_binding("MOUSE 4 · BACK".into());
    ui.set_button_card_open(true);
    let bindings = [
        "MOUSE BUTTON 1",
        "MOUSE BUTTON 2",
        "MOUSE BUTTON 3",
        "MOUSE BUTTON 4",
        "MOUSE BUTTON 5",
        "PAGE DOWN",
        "MOUSE 4 · BACK",
    ];
    let bindings: Vec<slint::SharedString> = bindings.into_iter().map(Into::into).collect();
    ui.set_button_bindings(ModelRc::from(Rc::new(VecModel::from(bindings))));

    ui.set_profile_name("Focus Shell".into());
    ui.set_last_applied("Staged colours applied to the mouse.".into());
    ui.set_colour_claim(3);

    let saved: Vec<slint::Color> = [
        slint::Color::from_rgb_u8(0x40, 0xc4, 0xff),
        slint::Color::from_rgb_u8(0xff, 0x8a, 0x3d),
        slint::Color::from_rgb_u8(0xa7, 0x8b, 0xfa),
        slint::Color::from_rgb_u8(0x9c, 0xff, 0x6e),
        slint::Color::from_rgb_u8(0xff, 0x4d, 0x6d),
        slint::Color::from_rgb_u8(0x2a, 0x33, 0x40),
        slint::Color::from_rgb_u8(0xff, 0xff, 0xff),
    ]
    .to_vec();
    ui.set_saved_colors(ModelRc::from(Rc::new(VecModel::from(saved))));

    // One selected device so the rail is populated and the empty state is not
    // mistaken for a layout failure.
    let devices = vec![DeviceEntry {
        name: "Sensei 310".into(),
        detail: "USB 0x04 · connected".into(),
        ready: true,
        mouse: true,
    }];
    ui.set_devices(ModelRc::from(Rc::new(VecModel::from(devices))));
    ui.set_selected_index(0);
}

/// Representative keyboard state for the K95 layout-5 shell: the keyboard is
/// the selected device, the second rail row is active, G1 is selected with the
/// binding card open (the state a click leaves behind), and the lighting tab
/// has a staged colour with software lighting active.
fn fill_k95_state(ui: &AppWindow) {
    ui.set_is_sensei(false);
    ui.set_is_k95(true);
    ui.set_has_selection(true);
    ui.set_device_title("Corsair K95 RGB Platinum".into());
    ui.set_status("Keyboard ready.".into());

    // KEY BINDINGS: G1 from the G-key column is the representative selection,
    // so the screenshot exercises the highlighted hit box and the inspector.
    ui.set_selected_key_label("G1".into());
    ui.set_selected_key_usage(0);
    ui.set_selected_key_g(1);
    ui.set_binding_current("Numpad *".into());
    ui.set_binding_function("Key press".into());
    ui.set_bind_result("Bound G1 to Numpad *.".into());
    ui.set_inspector_open(true);
    ui.set_capture_active(false);
    // The live remap is running, so the inspector's G-key slot is not the
    // ENABLE G-KEY OUTPUT button in this capture.
    ui.set_g_remap_active(true);
    ui.set_g_remap_state(1);

    // LIGHTING: a staged colour, software lighting active, keyboard target.
    ui.set_kb_red(64);
    ui.set_kb_green(196);
    ui.set_kb_blue(255);
    ui.set_k95_lighting_active(true);
    ui.set_palette_target(3);

    ui.set_profile_name("K95 Shell".into());
    ui.set_last_applied("Staged keyboard colour applied.".into());
    ui.set_colour_claim(3);

    // Two devices so the rail shows a real selection; the second row is the
    // keyboard being rendered.
    let devices = vec![
        DeviceEntry {
            name: "Sensei 310".into(),
            detail: "USB 0x04 · connected".into(),
            ready: true,
            mouse: true,
        },
        DeviceEntry {
            name: "Corsair K95 RGB Platinum".into(),
            detail: "USB 0x03 · connected".into(),
            ready: true,
            mouse: false,
        },
    ];
    ui.set_devices(ModelRc::from(Rc::new(VecModel::from(devices))));
    ui.set_selected_index(1);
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
                .unwrap_or_else(|| format!("{W}x{H}"));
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

/// Write one binary P6 PPM, the same capture format the layout lab uses.
fn write_ppm(path: &PathBuf, buffer: &[Rgb8Pixel]) {
    let mut ppm = format!("P6\n{W} {H}\n255\n").into_bytes();
    for pixel in buffer {
        ppm.extend_from_slice(&[pixel.r, pixel.g, pixel.b]);
    }
    std::fs::write(path, ppm).expect("write PPM");
}

#[test]
#[ignore = "offscreen render smoke; run explicitly with --ignored --test-threads=1"]
fn render_sensei_pages() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(RenderPlatform {
        window: window.clone(),
    }))
    .expect("install the MinimalSoftwareWindow platform");

    let ui = AppWindow::new().expect("construct the real AppWindow");
    fill_sensei_state(&ui);
    // `show` only marks the in-process software window visible; it creates no
    // OS window and talks to no window server.
    ui.show().expect("show the offscreen window");

    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    let dir = target.join("ui-render");
    std::fs::create_dir_all(&dir).expect("create target/ui-render");

    for page in 0..3 {
        ui.set_sensei_page(page);
        window.set_size(PhysicalSize::new(W as u32, H as u32));
        window.request_redraw();

        let mut buffer = vec![Rgb8Pixel::default(); W * H];
        let painted = window.draw_if_needed(|renderer| {
            renderer.render(buffer.as_mut_slice(), W);
        });
        assert!(painted, "Sensei page {page} did not paint");

        // A painted page must contain more than the flat window background.
        let first = buffer[0];
        assert!(
            buffer
                .iter()
                .any(|pixel| pixel.r != first.r || pixel.g != first.g || pixel.b != first.b),
            "Sensei page {page} painted only one colour"
        );

        let path = dir.join(format!("sensei-page-{page}.ppm"));
        write_ppm(&path, &buffer);
        println!("rendered {} ({W}x{H})", path.display());
    }

    // ── K95 layout-5 pages: keyboard on the page, one settings card ──────
    fill_k95_state(&ui);
    for page in 0..2 {
        ui.set_k95_page(page);
        window.set_size(PhysicalSize::new(W as u32, H as u32));
        window.request_redraw();

        let mut buffer = vec![Rgb8Pixel::default(); W * H];
        let painted = window.draw_if_needed(|renderer| {
            renderer.render(buffer.as_mut_slice(), W);
        });
        assert!(painted, "K95 page {page} did not paint");

        // A painted page must contain more than the flat window background.
        let first = buffer[0];
        assert!(
            buffer
                .iter()
                .any(|pixel| pixel.r != first.r || pixel.g != first.g || pixel.b != first.b),
            "K95 page {page} painted only one colour"
        );

        let path = dir.join(format!("kbd-page-{page}.ppm"));
        write_ppm(&path, &buffer);
        println!("rendered {} ({W}x{H})", path.display());
        convert_with_sips(&path, &dir.join(format!("kbd-page-{page}.png")));
    }

    // The two inspector states the page-0 capture cannot show at once: the
    // ADD MACRO modal and the in-card WAITING FOR KEY replacement row.
    ui.set_k95_page(0);
    ui.set_macro_target_label("G1".into());
    ui.set_macro_text("Ship it".into());
    ui.set_macro_open(true);
    render_k95_frame(&window, &dir, "kbd-page-0-macro");
    ui.set_macro_open(false);
    ui.set_capture_active(true);
    render_k95_frame(&window, &dir, "kbd-page-0-capture");

    // Profile-panel evidence: the read-only loaded name with its dropdown
    // chevron, the NEW PROFILE modal, and the top-right settings-saved toast.
    ui.set_capture_active(false);
    ui.set_profile_name("Focus Shell".into());
    ui.set_can_delete_profile(true);
    let saved_profiles: Vec<slint::SharedString> = ["Focus Shell", "Tournament", "Daily"]
        .into_iter()
        .map(Into::into)
        .collect();
    ui.set_saved_profiles(ModelRc::from(Rc::new(VecModel::from(saved_profiles))));

    ui.set_new_profile_name("Tournament".into());
    ui.set_new_profile_open(true);
    render_k95_frame(&window, &dir, "profile-panel-new-profile");

    ui.set_new_profile_open(false);
    ui.set_new_profile_name("".into());
    ui.set_saved_toast_visible(true);
    // The card has a 180 ms fade-in. Give the software clock that time so the
    // capture is the fully visible pill, not its first animation frame.
    std::thread::sleep(Duration::from_millis(220));
    slint::platform::update_timers_and_animations();
    render_k95_frame(&window, &dir, "profile-panel-saved-toast");
    ui.set_saved_toast_visible(false);
}

/// Paint the current K95 state into `target/ui-render/{stem}.ppm` and, on
/// macOS, convert it to PNG. The page is already on `k95-page == 0`.
fn render_k95_frame(window: &MinimalSoftwareWindow, dir: &Path, stem: &str) {
    window.set_size(PhysicalSize::new(W as u32, H as u32));
    window.request_redraw();

    let mut buffer = vec![Rgb8Pixel::default(); W * H];
    let painted = window.draw_if_needed(|renderer| {
        renderer.render(buffer.as_mut_slice(), W);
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
    write_ppm(&path, &buffer);
    println!("rendered {} ({W}x{H})", path.display());
    convert_with_sips(&path, &dir.join(format!("{stem}.png")));
}
