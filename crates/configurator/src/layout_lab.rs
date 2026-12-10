//! `--layout-lab <layout>-<page>`: a standalone, HID-free layout-study window.
//!
//! This module must never open a HID device or construct the configurator's
//! state. It compiles `ui/layout_lab.slint` through the `slint!` macro into its
//! own generated module and runs that one fixed-size window. The lab is a
//! static study: it has no callbacks, no worker and no `AppState`.

slint::slint! {
    #[edition = "1.19"]
    import { LayoutLabWindow } from "../ui/layout_lab.slint";
    export { LayoutLabWindow }
}

/// Pages accepted after the layout number.
pub const PAGES: [&str; 6] = ["lit", "dpi", "btn", "bind", "kbl", "none"];

/// The one-line description rendered in each proposal's corner tag.
fn layout_description(layout: u8) -> &'static str {
    match layout {
        1 => "hero top, cards below",
        2 => "balanced split",
        3 => "canvas + right dock",
        4 => "dashboard grid",
        5 => "focus card",
        6 => "two-column form",
        7 => "preview rail",
        8 => "stacked sections",
        9 => "tabs + content grid",
        10 => "dense pro",
        _ => "unknown layout",
    }
}

/// Parse a `<layout>-<page>` id such as `7-bind` or `10-none`.
fn parse_spec(spec: &str) -> Option<(u8, &'static str)> {
    let (layout, page) = spec.split_once('-')?;
    let layout = layout.parse::<u8>().ok()?;
    if !(1..=10).contains(&layout) {
        return None;
    }
    let page = PAGES.iter().copied().find(|candidate| *candidate == page)?;
    Some((layout, page))
}

fn tag_for(spec: &str) -> Option<String> {
    let (layout, _page) = parse_spec(spec)?;
    Some(format!("{spec} — {}", layout_description(layout)))
}

fn usage() -> String {
    let mut text = String::from(
        "usage: periferal-ui --layout-lab <layout>-<page> [--place-on-aoc]\n\
         layouts: 1..10   pages: lit dpi btn bind kbl none\n\
         examples: 1-lit, 7-bind, 10-none\n\n",
    );
    for layout in 1..=10 {
        text.push_str(&format!("  {layout:>2}  {}\n", layout_description(layout)));
    }
    text
}

/// Run one proposal. An unknown or missing id prints the map and returns
/// without opening a window; the normal app path is never reached from here.
pub fn run(args: &[String]) -> Result<(), slint::PlatformError> {
    let mut spec: Option<String> = None;
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix("--layout-lab=") {
            spec = Some(value.to_string());
        } else if arg == "--layout-lab" {
            spec = iter.next().cloned();
        }
    }

    let Some(spec) = spec else {
        eprint!("{}", usage());
        return Ok(());
    };
    let Some((layout, page)) = parse_spec(&spec) else {
        eprintln!("layout-lab: unknown id {spec:?}\n");
        eprint!("{}", usage());
        return Ok(());
    };
    let Some(tag) = tag_for(&spec) else {
        return Ok(());
    };

    let ui = LayoutLabWindow::new()?;
    ui.set_layout(layout as i32);
    ui.set_page(page.into());
    ui.set_tag(tag.into());

    // Same placement contract as the design lab: only an explicit request may
    // move the window, and the normal launch path is untouched.
    if args.iter().any(|arg| arg == "--place-on-aoc")
        && let Some((x, y, _width, _height, _name)) = crate::automated_display_origin()
    {
        ui.window().set_position(slint::WindowPosition::Physical(
            slint::PhysicalPosition::new(x + 80, y + 80),
        ));
    }
    ui.run()
}

/// `--layout-render <layout>-<page> <out.ppm>`: the capture path.
///
/// This installs a `MinimalSoftwareWindow` as the Slint platform before the
/// component is created, renders one 1180x912 frame into a `SharedPixelBuffer`
/// and writes a binary P6 PPM. There is no winit backend, no window adapter
/// that talks to the OS, and no event loop: the process writes the file and
/// exits. `--layout-lab` remains the only windowed path.
pub fn render(args: &[String]) -> Result<(), slint::PlatformError> {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, PlatformError, WindowAdapter};
    use slint::{PhysicalSize, Rgb8Pixel, SharedPixelBuffer};
    use std::io::Write;
    use std::rc::Rc;

    struct RenderPlatform {
        window: Rc<MinimalSoftwareWindow>,
    }

    impl Platform for RenderPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(self.window.clone())
        }
    }

    let mut spec: Option<String> = None;
    let mut out: Option<String> = None;
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        if arg == "--layout-render" {
            spec = iter.next().cloned();
            out = iter.next().cloned();
        } else if let Some(value) = arg.strip_prefix("--layout-render=") {
            spec = Some(value.to_string());
            out = iter.next().cloned();
        }
    }
    let (Some(spec), Some(out)) = (spec, out) else {
        eprint!("{}", usage());
        return Ok(());
    };
    let Some((layout, page)) = parse_spec(&spec) else {
        eprintln!("layout-render: unknown id {spec:?}\n");
        eprint!("{}", usage());
        return Ok(());
    };
    let Some(tag) = tag_for(&spec) else {
        return Ok(());
    };

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(RenderPlatform {
        window: window.clone(),
    }))
    .map_err(|error| {
        slint::PlatformError::Other(format!("layout-render: platform setup failed: {error}"))
    })?;

    let ui = LayoutLabWindow::new()?;
    ui.set_layout(layout as i32);
    ui.set_page(page.into());
    ui.set_tag(tag.into());

    // `show` marks the in-process MinimalSoftwareWindow visible. It does not
    // create an OS window or talk to a window server.
    ui.show()?;

    const W: usize = 1180;
    const H: usize = 912;
    window.set_size(PhysicalSize::new(W as u32, H as u32));
    window.request_redraw();
    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(W as u32, H as u32);
    let painted = window.draw_if_needed(|renderer| {
        renderer.render(buffer.make_mut_slice(), W);
    });
    if !painted {
        return Err(slint::PlatformError::Other(format!(
            "layout-render: {spec} did not paint"
        )));
    }

    let bytes = buffer.as_bytes();
    let first = bytes.get(0..3).map(|p| [p[0], p[1], p[2]]);
    let uniform = first.is_some_and(|first| {
        bytes
            .chunks(3)
            .all(|pixel| pixel[0] == first[0] && pixel[1] == first[1] && pixel[2] == first[2])
    });

    let mut file = std::fs::File::create(&out).map_err(|error| {
        slint::PlatformError::Other(format!("layout-render: cannot create {out}: {error}"))
    })?;
    write!(file, "P6\n{W} {H}\n255\n").map_err(|error| {
        slint::PlatformError::Other(format!("layout-render: cannot write {out}: {error}"))
    })?;
    file.write_all(bytes).map_err(|error| {
        slint::PlatformError::Other(format!("layout-render: cannot write {out}: {error}"))
    })?;
    file.flush().map_err(|error| {
        slint::PlatformError::Other(format!("layout-render: cannot flush {out}: {error}"))
    })?;

    println!(
        "layout-render: {spec} -> {out} ({} bytes, {W}x{H}, uniform={uniform})",
        bytes.len() + 16
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn all_sixty_ids_parse_and_each_carries_a_distinct_tag() {
        let mut tags = BTreeSet::new();
        for layout in 1..=10u8 {
            for page in PAGES {
                let spec = format!("{layout}-{page}");
                let (parsed_layout, parsed_page) =
                    parse_spec(&spec).unwrap_or_else(|| panic!("{spec} must parse"));
                assert_eq!(parsed_layout, layout);
                assert_eq!(parsed_page, page);
                let tag = tag_for(&spec).expect("tag");
                assert!(tag.starts_with(&format!("{spec} — ")), "{tag}");
                assert!(tag.contains(layout_description(layout)), "{tag}");
                tags.insert(tag);
            }
        }
        assert_eq!(tags.len(), 60);
    }

    #[test]
    fn malformed_and_out_of_range_ids_are_rejected() {
        for spec in [
            "",
            "0-lit",
            "11-lit",
            "1",
            "lit",
            "1-",
            "-lit",
            "1-LIT",
            "1-unknown",
            "1-lit-extra",
            "abc-lit",
        ] {
            assert!(parse_spec(spec).is_none(), "{spec:?} must be rejected");
        }
    }

    #[test]
    fn every_layout_has_its_own_description() {
        let descriptions: BTreeSet<_> = (1..=10u8).map(layout_description).collect();
        assert_eq!(descriptions.len(), 10);
        assert!(!descriptions.contains("unknown layout"));
    }

    #[test]
    fn tag_is_the_id_plus_the_description() {
        assert_eq!(
            tag_for("1-lit").as_deref(),
            Some("1-lit — hero top, cards below")
        );
        assert_eq!(tag_for("10-none").as_deref(), Some("10-none — dense pro"));
    }
}

#[cfg(test)]
mod offscreen_smoke {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, PlatformError, WindowAdapter};
    use slint::{PhysicalSize, Rgb8Pixel};
    use std::rc::Rc;

    const W: usize = 1180;
    const H: usize = 912;

    struct SmokePlatform {
        window: Rc<MinimalSoftwareWindow>,
    }

    impl Platform for SmokePlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(self.window.clone())
        }
    }

    #[test]
    #[ignore = "offscreen render smoke; run explicitly while checking geometry"]
    fn render_all_sixty_offscreen() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let _ = slint::platform::set_platform(Box::new(SmokePlatform {
            window: window.clone(),
        }));
        let root = std::env::temp_dir().join("periferal-layout-lab-smoke");
        std::fs::create_dir_all(&root).unwrap();

        for layout in 1..=10u8 {
            for page in PAGES {
                let spec = format!("{layout}-{page}");
                let ui = LayoutLabWindow::new().unwrap();
                ui.set_layout(layout as i32);
                ui.set_page(page.into());
                ui.set_tag(tag_for(&spec).unwrap().into());
                ui.show().unwrap();
                window.set_size(PhysicalSize::new(W as u32, H as u32));
                window.request_redraw();
                let mut buffer = vec![Rgb8Pixel::default(); W * H];
                let drew = window.draw_if_needed(|renderer| {
                    renderer.render(buffer.as_mut_slice(), W);
                });
                assert!(drew, "{spec} did not paint");
                let mut ppm = format!("P6\n{W} {H}\n255\n").into_bytes();
                for px in &buffer {
                    ppm.extend_from_slice(&[px.r, px.g, px.b]);
                }
                std::fs::write(root.join(format!("{spec}.ppm")), ppm).unwrap();
                ui.hide().unwrap();
            }
        }
    }
}
