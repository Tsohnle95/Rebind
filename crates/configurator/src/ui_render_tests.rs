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
use slint::platform::{
    Key, Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent,
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, Rgb8Pixel, VecModel};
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
    write_ppm_at(path, buffer, W, H);
}

/// Write one P6 PPM with explicit dimensions.
fn write_ppm_at(path: &PathBuf, buffer: &[Rgb8Pixel], width: usize, height: usize) {
    let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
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

    // ── no-device empty state: one centered illustration and scan action ──
    ui.set_has_selection(false);
    ui.set_is_sensei(false);
    ui.set_is_k95(false);
    ui.set_selected_index(-1);
    ui.set_devices(ModelRc::from(Rc::new(VecModel::from(
        Vec::<DeviceEntry>::new(),
    ))));
    ui.set_profile_name("Default".into());
    ui.set_saved_profiles(ModelRc::from(Rc::new(VecModel::from(Vec::<
        slint::SharedString,
    >::new()))));
    render_frame_at(&window, &dir, "no-device", W, H);
    render_frame_at(&window, &dir, "no-device-980x620", 980, 620);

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

    // A duplicate name keeps the modal open and shows the reason inline.
    ui.set_new_profile_error(
        "A profile named \"Tournament\" already exists for Corsair K95 RGB Platinum.".into(),
    );
    render_k95_frame(&window, &dir, "profile-panel-new-profile-duplicate");
    ui.set_new_profile_error("".into());
    ui.set_new_profile_open(false);
    ui.set_new_profile_name("".into());
    ui.set_saved_toast_visible(true);
    // The card has a 180 ms fade-in. Give the software clock that time so the
    // capture is the fully visible pill, not its first animation frame.
    std::thread::sleep(Duration::from_millis(220));
    slint::platform::update_timers_and_animations();
    let toast_shown = render_frame_at(&window, &dir, "profile-panel-saved-toast", W, H);
    // Clearing the property runs the 180 ms opacity animation down to zero and
    // then the `visible` fallback retires the card. The whole toast region must
    // change once the fade completes, i.e. the card really goes away.
    ui.set_saved_toast_visible(false);
    std::thread::sleep(Duration::from_millis(250));
    slint::platform::update_timers_and_animations();
    let toast_faded = render_frame_at(&window, &dir, "profile-panel-saved-toast-faded", W, H);
    let faded_pixels = (18..48)
        .flat_map(|y| (1014..1162).map(move |x| (x, y)))
        .filter(|&(x, y)| toast_shown[y * W + x] != toast_faded[y * W + x])
        .count();
    assert!(
        faded_pixels > 100,
        "the saved toast must fade out and leave the page visible again"
    );

    // ── NEW PROFILE modal interaction ────────────────────────────────────
    // The offscreen platform dispatches real window events, so this proves the
    // modal's text input takes focus on open and that Esc closes it. No OS
    // window, device or AppState is involved.
    ui.set_new_profile_open(true);
    for ch in ["D", "a", "i", "l", "y"] {
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: ch.into() });
    }
    assert_eq!(
        ui.get_new_profile_name().as_str(),
        "Daily",
        "the modal's name field must take focus when the modal opens"
    );
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    assert!(
        !ui.get_new_profile_open(),
        "Esc in the focused name field must cancel the modal"
    );
    ui.set_new_profile_name("".into());

    // The min-width / min-height floor, with the profile panel and the saved
    // toast still on screen. The panel is in the fixed sidebar, so this is the
    // narrowest the owner can make the window.
    window.set_size(PhysicalSize::new(980, 620));
    ui.set_saved_profiles(ModelRc::from(Rc::new(VecModel::from(
        ["Focus Shell", "Tournament"]
            .into_iter()
            .map(slint::SharedString::from)
            .collect::<Vec<_>>(),
    ))));
    ui.set_profile_name("Focus Shell".into());
    render_frame_at(&window, &dir, "profile-panel-980x620", 980, 620);

    // ── saved-profile dropdown, 2 / 3 / 10 entries ───────────────────────
    // A real click on the readout opens the popup; on the offscreen backend it
    // is painted as an embedded child window, so the captures show the exact
    // row geometry the owner sees. The list opens upward from the bottom
    // panel, so its bottom edge sits 6px above the field (y=792 here): the last
    // row ends at y=782 and is probed at y=776.
    window.set_size(PhysicalSize::new(W as u32, H as u32));
    let names = |count: usize| -> Vec<slint::SharedString> {
        (1..=count)
            .map(|i| format!("Tournament profile {i}").into())
            .collect()
    };
    ui.set_profile_name("Tournament profile 1".into());
    let field_center = LogicalPosition::new(150.0, 817.0);
    let click = |position: LogicalPosition| {
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
    };
    // Zero or one saved profile: the readout is inert and opens no list.
    for count in [0usize, 1] {
        ui.set_saved_profiles(ModelRc::from(Rc::new(VecModel::from(names(count)))));
        let closed = render_frame_at(
            &window,
            &dir,
            &format!("profile-panel-dropdown-inert-{count}"),
            W,
            H,
        );
        click(field_center);
        let after = render_frame_at(
            &window,
            &dir,
            &format!("profile-panel-dropdown-inert-{count}-clicked"),
            W,
            H,
        );
        // A popup would paint at x=150 either as a single row above the field
        // or as the multi-row overlay this section opens for 2+ profiles.
        let probe = 776 * W + 150;
        assert_eq!(
            after[probe], closed[probe],
            "{count} profiles: the readout must not open a list"
        );
    }
    let closed = render_frame_at(&window, &dir, "profile-panel-dropdown-closed", W, H);
    // For every count the popup opens upward from the bottom panel, so its
    // bottom edge is fixed and the full declared height (n * 28 + 8) must be
    // painted between the top of the first row and the bottom of the last.
    // Reopen it per count because its window geometry is fixed while shown.
    for count in [2usize, 3, 10] {
        ui.set_saved_profiles(ModelRc::from(Rc::new(VecModel::from(names(count)))));
        click(field_center);
        let opened = render_frame_at(
            &window,
            &dir,
            &format!("profile-panel-dropdown-{count}"),
            W,
            H,
        );
        let changed: Vec<usize> = (0..H)
            .filter(|&y| opened[y * W + 150] != closed[y * W + 150])
            .collect();
        let (first, last) = (
            *changed.first().expect("the popup must paint"),
            *changed.last().expect("the popup must paint"),
        );
        assert_eq!(
            last - first + 1,
            count * 28 + 8,
            "{count} profiles: the whole popup must be on screen (no clipped rows)"
        );
        // Click outside the popup to dismiss it before the next count is
        // drawn. The row callbacks are not installable in this HID-free
        // harness; the one-click adoption is pinned by the Slint wiring tests.
        click(LogicalPosition::new(600.0, 400.0));
    }

    // The same 10-entry list at the 980x620 floor: the panel readout has moved
    // up with the shorter window, so the popup must still fit above it.
    window.set_size(PhysicalSize::new(980, 620));
    let closed_980 = render_frame_at(
        &window,
        &dir,
        "profile-panel-dropdown-closed-980x620",
        980,
        620,
    );
    click(LogicalPosition::new(150.0, 522.0));
    let opened_980 = render_frame_at(&window, &dir, "profile-panel-dropdown-10-980x620", 980, 620);
    let changed_980: Vec<usize> = (0..620)
        .filter(|&y| opened_980[y * 980 + 150] != closed_980[y * 980 + 150])
        .collect();
    let (first_980, last_980) = (
        *changed_980
            .first()
            .expect("the popup must paint at 980x620"),
        *changed_980.last().expect("the popup must paint at 980x620"),
    );
    assert_eq!(
        last_980 - first_980 + 1,
        288,
        "10 profiles at 980x620: the whole popup must stay on screen"
    );
}

/// Paint the current K95 state into `target/ui-render/{stem}.ppm` and, on
/// macOS, convert it to PNG. The page is already on `k95-page == 0`.
fn render_k95_frame(window: &MinimalSoftwareWindow, dir: &Path, stem: &str) {
    render_frame_at(window, dir, stem, W, H);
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
