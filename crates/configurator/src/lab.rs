//! `--design-lab`: a standalone component gallery window.
//!
//! This module must never open a HID device or construct the configurator's
//! state. It compiles the second Slint file into its own generated module and
//! runs that window only.

include!(concat!(env!("OUT_DIR"), "/design_lab.rs"));

/// Run the gallery. `--place-on-aoc` uses the app's display picker so the
/// window opens on the owner's AOC panel; without the flag the OS places it.
pub fn run(args: &[String]) -> Result<(), slint::PlatformError> {
    let ui = DesignLabWindow::new()?;

    // `--lab-section <group>` renders one group only, so a reviewer can
    // capture each group without scrolling. An unknown group keeps the full
    // gallery; no flag at all behaves exactly as before.
    const GROUPS: [&str; 8] = [
        "cards", "buttons", "tabs", "headers", "rows", "inputs", "badges", "menus",
    ];
    let mut section = String::new();
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix("--lab-section=") {
            section = value.to_string();
        } else if arg == "--lab-section"
            && let Some(value) = iter.next()
        {
            section = value.clone();
        }
    }
    if GROUPS.contains(&section.as_str()) {
        ui.set_section(section.into());
    }

    if args.iter().any(|arg| arg == "--place-on-aoc")
        && let Some((x, y, _width, _height, _name)) = crate::automated_display_origin()
    {
        ui.window().set_position(slint::WindowPosition::Physical(
            slint::PhysicalPosition::new(x + 80, y + 80),
        ));
    }
    ui.run()
}
