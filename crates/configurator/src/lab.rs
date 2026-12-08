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
    if args.iter().any(|arg| arg == "--place-on-aoc")
        && let Some((x, y, _width, _height, _name)) = crate::automated_display_origin()
    {
        ui.window().set_position(slint::WindowPosition::Physical(
            slint::PhysicalPosition::new(x + 80, y + 80),
        ));
    }
    ui.run()
}
