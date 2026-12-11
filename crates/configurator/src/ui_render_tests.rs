//! Offscreen render smoke for the layout-5 Sensei focus shell.
//!
//! This module is deliberately ignored: it never opens a window, a HID device
//! or an `AppState`. It installs a `MinimalSoftwareWindow` as the Slint
//! platform, builds the real `AppWindow`, fills it with representative Sensei
//! state and paints pages 0, 1 and 2 at 1180x912 into `target/ui-render/`.
//!
//! Run it explicitly (the `set_platform` call is process-global, so the test
//! binary must not run it beside another Slint test):
//!
//! ```sh
//! cargo test -p configurator --locked render_sensei_pages -- --ignored --nocapture --test-threads=1
//! ```
//!
//! The PPMs are build artifacts and are not committed.

use crate::{AppWindow, DeviceEntry};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ComponentHandle, ModelRc, PhysicalSize, Rgb8Pixel, VecModel};
use std::path::PathBuf;
use std::rc::Rc;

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
}
