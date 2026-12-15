//! Native pre-rendered UI probe.
//!
//! This is the first shipping-language step of the 20 MB architecture: no
//! Slint, no winit, a borderless AppKit window displaying an F01 page image.
//! It is intentionally a probe until the dynamic overlay layer is built.
#![allow(dead_code)]

#[path = "gkey.rs"]
mod gkey;
#[path = "native_atlas.rs"]
mod native_atlas;
#[cfg(target_os = "macos")]
#[path = "native_page.rs"]
mod native_page;
#[path = "worker.rs"]
mod worker;

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use objc2::{AnyThread, MainThreadOnly};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSImage,
        NSImageScaling, NSImageView, NSScreen, NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{MainThreadMarker, NSData, NSPoint, NSRect, NSSize, NSString};

    let path = std::env::args().nth(1).unwrap_or_else(|| {
        "/Users/tdawg/code-repositories/Rebind/evidence/f01/rebind-mouse-0.png".to_string()
    });
    let mtm = MainThreadMarker::new().ok_or("must run on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);

    // Optional real core: HIDAPI init, one inventory classification, and the
    // single device worker thread. This measures the budget with the actual
    // worker rather than extrapolating from the UI shell.
    let mut core_worker = None;
    let mut core_events = None;
    if std::env::var_os("REBIND_CORE").is_some() {
        peripheral_host::hid::initialize().map_err(|error| format!("HIDAPI init: {error}"))?;
        let raw =
            peripheral_host::discover::collect().map_err(|error| format!("inventory: {error}"))?;
        let inventory = peripheral_host::discover::classify(&raw);
        eprintln!(
            "native core: {} supported, {} other",
            inventory.devices.len(),
            inventory.others.len()
        );
        let (worker, events) =
            worker::spawn_worker().map_err(|error| format!("worker: {error}"))?;
        core_worker = Some(worker);
        core_events = Some(events);
    }

    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1200.0, 760.0));
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setOpaque(true);
    window.setBackgroundColor(Some(&NSColor::blackColor()));
    window.setMovableByWindowBackground(true);
    window.setHasShadow(true);
    window.setTitle(&NSString::from_str("Rebind"));

    // Page list for the native navigation layer. No Slint, no second window.
    let pages: Vec<String> = if std::env::var_os("REBIND_PAGES").is_some() {
        let root = std::env::var("REBIND_F01_ROOT")
            .unwrap_or_else(|_| "/Users/tdawg/code-repositories/Rebind/evidence/f01".into());
        [
            "rebind-mouse-0.png",
            "rebind-mouse-1.png",
            "rebind-mouse-2.png",
            "rebind-k95-0.png",
            "rebind-k95-1.png",
            "rebind-none.png",
        ]
        .iter()
        .map(|name| format!("{root}/{name}"))
        .collect()
    } else {
        Vec::new()
    };
    let initial_path = pages.first().cloned().unwrap_or_else(|| path.clone());
    let image =
        NSImage::initWithContentsOfFile(NSImage::alloc(), &NSString::from_str(&initial_path))
            .ok_or_else(|| format!("could not load {initial_path}"))?;
    image.setCacheMode(objc2_app_kit::NSImageCacheMode::Never);

    // Optional dynamic-value overlays: six tiny image views over the page
    // skin. This is the memory-critical experiment: the same values in native
    // NSTextFields measured 20.5 MB; small image views were 16.5 MB.
    let mut overlay_views: Vec<(usize, objc2::rc::Retained<NSImageView>)> = Vec::new();
    if std::env::var_os("REBIND_ATLAS").is_some() {
        use native_atlas::Atlas;
        let a52 = Atlas::new(
            include_bytes!("../ui/native/atlas-52.png"),
            include_bytes!("../ui/native/atlas-52.json"),
        )?;
        let a15 = Atlas::new(
            include_bytes!("../ui/native/atlas-15.png"),
            include_bytes!("../ui/native/atlas-15.json"),
        )?;
        let a14 = Atlas::new(
            include_bytes!("../ui/native/atlas-14.png"),
            include_bytes!("../ui/native/atlas-14.json"),
        )?;
        let a13 = Atlas::new(
            include_bytes!("../ui/native/atlas-13.png"),
            include_bytes!("../ui/native/atlas-13.json"),
        )?;
        let mut overlay = |page: usize,
                           atlas: &Atlas,
                           text: &str,
                           x: f64,
                           top: f64,
                           w: u32,
                           h: u32,
                           text_top: i32,
                           size: f64|
         -> Result<(), Box<dyn std::error::Error>> {
            let image = atlas.draw(text, [240, 240, 242], [11, 12, 14], text_top, w, h);
            let png = Atlas::to_png(&image)?;
            let data = NSData::with_bytes(&png);
            let Some(img) = NSImage::initWithData(NSImage::alloc(), &data) else {
                return Err("could not make atlas overlay NSImage".into());
            };
            let frame = NSRect::new(
                NSPoint::new(x, 760.0 - top - f64::from(h)),
                NSSize::new(f64::from(w), f64::from(h)),
            );
            let overlay = NSImageView::initWithFrame(NSImageView::alloc(mtm), frame);
            overlay.setImage(Some(&img));
            overlay.setImageScaling(NSImageScaling::ScaleNone);
            let _ = size;
            overlay_views.push((page, overlay));
            Ok(())
        };
        overlay(1, &a52, "2500", 784.0, 301.0, 250, 62, -4, 52.0)?;
        overlay(0, &a14, "#F0EEFF", 1052.0, 376.0, 100, 22, 1, 14.0)?;
        overlay(0, &a13, "240", 1125.0, 418.0, 35, 18, 1, 13.0)?;
        overlay(0, &a13, "238", 1125.0, 448.0, 35, 18, 1, 13.0)?;
        overlay(0, &a13, "255", 1125.0, 478.0, 35, 18, 1, 13.0)?;
        let profile_width = a15.width("Daily").max(60);
        overlay(0, &a15, "Daily", 1100.0, 32.0, profile_width, 20, 0, 15.0)?;
    } else if std::env::var_os("REBIND_OVERLAYS").is_some() {
        let dir = std::env::var("REBIND_OVERLAY_DIR")
            .unwrap_or_else(|_| "/Users/tdawg/code-repositories/Rebind/.tmp/overlay".into());
        let overlay = |name: &str,
                       x: f64,
                       top: f64,
                       w: f64,
                       h: f64|
         -> Result<(), Box<dyn std::error::Error>> {
            let path = format!("{dir}/{name}.png");
            let bytes = std::fs::read(&path)?;
            let data = NSData::with_bytes(&bytes);
            let Some(img) = NSImage::initWithData(NSImage::alloc(), &data) else {
                return Err(format!("could not decode {path}").into());
            };
            let frame = NSRect::new(NSPoint::new(x, 760.0 - top - h), NSSize::new(w, h));
            let overlay = NSImageView::initWithFrame(NSImageView::alloc(mtm), frame);
            overlay.setImage(Some(&img));
            overlay.setImageScaling(NSImageScaling::ScaleNone);
            Ok(())
        };
        overlay("dpi", 784.0, 301.0, 250.0, 62.0)?;
        overlay("hex", 1052.0, 376.0, 100.0, 22.0)?;
        overlay("r", 1125.0, 418.0, 35.0, 18.0)?;
        overlay("g", 1125.0, 448.0, 35.0, 18.0)?;
        overlay("b", 1125.0, 478.0, 35.0, 18.0)?;
        overlay("profile", 1100.0, 32.0, 60.0, 20.0)?;
    }
    let view = native_page::PageView::new(mtm, frame, pages, overlay_views.clone());
    view.setImage(Some(&image));
    view.setImageScaling(NSImageScaling::ScaleNone);
    // The view retains the page; drop the extra local reference so switching
    // pages does not keep the previous 3.6 MB CGImage alive.
    drop(image);
    for (_, overlay) in &overlay_views {
        view.addSubview(overlay);
    }
    for (page, overlay) in &overlay_views {
        overlay.setHidden(*page != 0);
    }
    window.setContentView(Some(native_page::ns_view(&view)));
    let _cycle_timer = if std::env::var_os("REBIND_CYCLE").is_some() {
        Some(view.start_cycle())
    } else {
        None
    };

    // Keep probes and the native app off the owner's main BenQ: place on the
    // AOC when it exists, otherwise center.
    if let Some(aoc) = NSScreen::screens(mtm)
        .iter()
        .find(|screen| screen.localizedName().to_string().contains("24G1"))
    {
        let f = aoc.frame();
        window.setFrame_display(
            NSRect::new(
                NSPoint::new(f.origin.x + 80.0, f.origin.y + f.size.height - 840.0),
                NSSize::new(1200.0, 760.0),
            ),
            true,
        );
    } else {
        window.center();
    }
    window.orderFront(None);
    app.run();
    drop(core_worker);
    drop(core_events);
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("rebind-native is macOS-only");
}
