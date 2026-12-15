//! Display-list F01 probe: no page bitmap, one native window backing.
#![allow(dead_code)]

#[path = "gkey.rs"]
mod gkey;
#[path = "native_display.rs"]
mod native_display;
#[path = "worker.rs"]
mod worker;

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use native_display::DisplayView;
    use objc2::{AnyThread, MainThreadOnly};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSImage,
        NSScreen, NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{MainThreadMarker, NSData, NSPoint, NSRect, NSSize, NSString};

    let mtm = MainThreadMarker::new().ok_or("must run on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    let policy = if std::env::var_os("REBIND_PROHIBITED").is_some() {
        NSApplicationActivationPolicy::Prohibited
    } else if std::env::var_os("REBIND_ACCESSORY").is_some() {
        NSApplicationActivationPolicy::Accessory
    } else {
        NSApplicationActivationPolicy::Regular
    };
    app.setActivationPolicy(policy);

    let mut core_worker = None;
    let mut core_events = None;
    if std::env::var_os("REBIND_CORE").is_some() {
        peripheral_host::hid::initialize().map_err(|error| format!("HIDAPI init: {error}"))?;
        let raw =
            peripheral_host::discover::collect().map_err(|error| format!("inventory: {error}"))?;
        let inventory = peripheral_host::discover::classify(&raw);
        eprintln!(
            "display core: {} supported, {} other",
            inventory.devices.len(),
            inventory.others.len()
        );
        let (worker, events) =
            worker::spawn_worker().map_err(|error| format!("worker: {error}"))?;
        core_worker = Some(worker);
        core_events = Some(events);
    }

    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/ui/native/dlist");
    let art = concat!(env!("CARGO_MANIFEST_DIR"), "/ui/mouse");
    let load = |path: &str| -> Result<objc2::rc::Retained<NSImage>, Box<dyn std::error::Error>> {
        let bytes = std::fs::read(path)?;
        let data = NSData::with_bytes(&bytes);
        let image = NSImage::initWithData(NSImage::alloc(), &data)
            .ok_or_else(|| format!("could not decode {path}"))?;
        image.setCacheMode(objc2_app_kit::NSImageCacheMode::Never);
        Ok(image)
    };
    let labels = vec![
        (
            NSRect::new(NSPoint::new(38.0, 28.0), NSSize::new(120.0, 32.0)),
            load(&format!("{dir}/brand.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(434.0, 33.0), NSSize::new(110.0, 22.0)),
            load(&format!("{dir}/device.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(1105.0, 33.0), NSSize::new(50.0, 22.0)),
            load(&format!("{dir}/profile.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(784.0, 96.0), NSSize::new(300.0, 60.0)),
            load(&format!("{dir}/title.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(805.0, 193.0), NSSize::new(50.0, 22.0)),
            load(&format!("{dir}/logo.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(900.0, 193.0), NSSize::new(60.0, 22.0)),
            load(&format!("{dir}/wheel.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(784.0, 533.0), NSSize::new(110.0, 20.0)),
            load(&format!("{dir}/saved.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(40.0, 714.0), NSSize::new(70.0, 22.0)),
            load(&format!("{dir}/nav_l.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(143.0, 714.0), NSSize::new(90.0, 22.0)),
            load(&format!("{dir}/nav_s.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(257.0, 714.0), NSSize::new(70.0, 22.0)),
            load(&format!("{dir}/nav_b.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(970.0, 714.0), NSSize::new(50.0, 22.0)),
            load(&format!("{dir}/undo.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(1076.0, 711.0), NSSize::new(60.0, 24.0)),
            load(&format!("{dir}/apply.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(1058.0, 377.0), NSSize::new(100.0, 20.0)),
            load(&format!("{dir}/hex.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(1132.0, 419.0), NSSize::new(30.0, 18.0)),
            load(&format!("{dir}/r.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(1132.0, 449.0), NSSize::new(30.0, 18.0)),
            load(&format!("{dir}/g.png"))?,
        ),
        (
            NSRect::new(NSPoint::new(1132.0, 479.0), NSSize::new(30.0, 18.0)),
            load(&format!("{dir}/b.png"))?,
        ),
    ];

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
    window.setHasShadow(std::env::var_os("REBIND_NOWINSHADOW").is_none());
    window.setTitle(&NSString::from_str("Rebind Display"));
    let view = DisplayView::new(
        mtm,
        frame,
        labels,
        load(&format!("{art}/body.png"))?,
        if std::env::var_os("REBIND_NOSHADOW").is_some() {
            None
        } else {
            Some(load(&format!("{art}/body-shadow-345.png"))?)
        },
        load(&format!("{dir}/field.png"))?,
    );
    window.setContentView(Some(native_display::ns_view(&view)));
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
    eprintln!("rebind-display is macOS-only");
}
