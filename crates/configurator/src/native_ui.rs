//! Core Animation layer-tree F01 app: one page group at a time.
#![allow(dead_code)]

use crate::{native_atlas, worker};

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LightTarget {
    #[default]
    Logo,
    Wheel,
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug)]
struct LightState {
    logo: [u8; 3],
    wheel: [u8; 3],
    target: LightTarget,
    enabled: bool,
}

#[cfg(target_os = "macos")]
static LIGHT: std::sync::Mutex<LightState> = std::sync::Mutex::new(LightState {
    logo: [0xF0, 0xEE, 0xFF],
    wheel: [0xB6, 0xA5, 0xFF],
    target: LightTarget::Logo,
    enabled: true,
});

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug)]
struct DpiState {
    value: u16,
    values: [u16; 4],
    count: usize,
    selected: usize,
}

#[cfg(target_os = "macos")]
static DPI: std::sync::Mutex<DpiState> = std::sync::Mutex::new(DpiState {
    value: 2500,
    values: [900, 1700, 2500, 3200],
    count: 3,
    selected: 2,
});

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug)]
struct ButtonState {
    selected: usize,
    map: peripheral_core::sensei::ButtonMap,
}

#[cfg(target_os = "macos")]
static BUTTONS: std::sync::Mutex<ButtonState> = std::sync::Mutex::new(ButtonState {
    selected: 0,
    map: peripheral_core::sensei::ButtonMap::default_map(),
});

#[cfg(target_os = "macos")]
fn button_name(index: usize) -> &'static str {
    [
        "Left click",
        "Right click",
        "Middle click",
        "Left front",
        "Left rear",
        "Right front",
        "Right rear",
        "DPI",
    ]
    .get(index)
    .copied()
    .unwrap_or("Button")
}

#[cfg(target_os = "macos")]
fn action_name(action: peripheral_core::sensei::ButtonAction) -> String {
    use peripheral_core::sensei::ButtonAction;
    match action {
        ButtonAction::Disabled => "Disabled".into(),
        ButtonAction::MouseButton(1) => "Left click".into(),
        ButtonAction::MouseButton(2) => "Right click".into(),
        ButtonAction::MouseButton(3) => "Middle click".into(),
        ButtonAction::MouseButton(4) => "Back".into(),
        ButtonAction::MouseButton(5) => "Forward".into(),
        ButtonAction::MouseButton(n) => format!("Mouse {n}"),
        ButtonAction::Keyboard { usage: 0x4e } => "Page down".into(),
        ButtonAction::Keyboard { usage: 0x4b } => "Page up".into(),
        ButtonAction::Keyboard { usage } => format!("Key {usage:#04x}"),
        ButtonAction::Multimedia { usage } => format!("Media {usage:#04x}"),
        ButtonAction::DpiSwitch => "DPI switch".into(),
        ButtonAction::ScrollUp => "Scroll up".into(),
        ButtonAction::ScrollDown => "Scroll down".into(),
    }
}

#[cfg(target_os = "macos")]
fn next_action(
    action: peripheral_core::sensei::ButtonAction,
) -> peripheral_core::sensei::ButtonAction {
    use peripheral_core::sensei::ButtonAction as A;
    match action {
        A::MouseButton(4) => A::MouseButton(5),
        A::MouseButton(5) => A::DpiSwitch,
        A::DpiSwitch => A::Disabled,
        A::Disabled => A::Keyboard { usage: 0x4e },
        A::Keyboard { usage: 0x4e } => A::Keyboard { usage: 0x4b },
        A::Keyboard { usage: 0x4b } => A::MouseButton(1),
        _ => A::MouseButton(4),
    }
}

#[cfg(target_os = "macos")]
fn field_color(x: f32, y: f32) -> [u8; 3] {
    const STOPS: [(f32, f32, f32); 7] = [
        (248.0, 42.0, 42.0),
        (248.0, 248.0, 42.0),
        (42.0, 248.0, 42.0),
        (42.0, 248.0, 248.0),
        (42.0, 42.0, 248.0),
        (248.0, 42.0, 248.0),
        (248.0, 42.0, 42.0),
    ];
    let x = x.clamp(0.0, 1.0);
    let pos = x * 6.0;
    let index = (pos.floor() as usize).min(5);
    let frac = pos - index as f32;
    let a = STOPS[index];
    let b = STOPS[index + 1];
    let base = [
        a.0 + (b.0 - a.0) * frac,
        a.1 + (b.1 - a.1) * frac,
        a.2 + (b.2 - a.2) * frac,
    ];
    let t = y.clamp(0.0, 1.0);
    let (from, to, mix) = if t < 0.52 {
        ([255.0f32, 255.0, 255.0], base, t / 0.52)
    } else if t > 0.53 {
        (base, [0.0f32, 0.0, 0.0], (t - 0.53) / 0.47)
    } else {
        (base, base, 0.0)
    };
    [
        (from[0] + (to[0] - from[0]) * mix)
            .round()
            .clamp(0.0, 255.0) as u8,
        (from[1] + (to[1] - from[1]) * mix)
            .round()
            .clamp(0.0, 255.0) as u8,
        (from[2] + (to[2] - from[2]) * mix)
            .round()
            .clamp(0.0, 255.0) as u8,
    ]
}

#[cfg(target_os = "macos")]
fn field_position_for(color: peripheral_core::Rgb) -> (f64, f64) {
    let mut best = (0.5, 0.5);
    let mut best_distance = u32::MAX;
    for ix in 0..=48 {
        for iy in 0..=12 {
            let fx = ix as f32 / 48.0;
            let fy = iy as f32 / 12.0;
            let sample = field_color(fx, fy);
            let dr = i32::from(sample[0]) - i32::from(color.r);
            let dg = i32::from(sample[1]) - i32::from(color.g);
            let db = i32::from(sample[2]) - i32::from(color.b);
            let distance = (dr * dr + dg * dg + db * db) as u32;
            if distance < best_distance {
                best_distance = distance;
                best = (f64::from(fx), f64::from(fy));
            }
        }
    }
    best
}

#[cfg(target_os = "macos")]
fn add_field_marker(layer: &objc2_quartz_core::CALayer, color: peripheral_core::Rgb) {
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    let (fx, fy) = field_position_for(color);
    let cx = (784.0 + fx * 376.0).clamp(791.0, 1153.0);
    let cy = (281.0 + fy * 80.0).clamp(288.0, 354.0);
    let outer = CALayer::new();
    outer.setFrame(NSRect::new(
        NSPoint::new(cx - 9.0, cy - 9.0),
        NSSize::new(18.0, 18.0),
    ));
    outer.setBackgroundColor(Some(&objc2_core_graphics::CGColor::new_srgb(
        0.0, 0.0, 0.0, 0.45,
    )));
    outer.setCornerRadius(9.0);
    layer.addSublayer(&outer);
    let ring = CALayer::new();
    ring.setFrame(NSRect::new(
        NSPoint::new(cx - 7.0, cy - 7.0),
        NSSize::new(14.0, 14.0),
    ));
    ring.setBorderWidth(2.0);
    ring.setBorderColor(Some(&objc2_core_graphics::CGColor::new_srgb(
        1.0, 1.0, 1.0, 0.95,
    )));
    ring.setCornerRadius(7.0);
    layer.addSublayer(&ring);
}

#[cfg(target_os = "macos")]
fn atlas14() -> &'static native_atlas::Atlas {
    static ATLAS: std::sync::OnceLock<native_atlas::Atlas> = std::sync::OnceLock::new();
    ATLAS.get_or_init(|| {
        native_atlas::Atlas::new(
            include_bytes!("../ui/native/atlas-14.png"),
            include_bytes!("../ui/native/atlas-14.json"),
        )
        .expect("atlas 14")
    })
}

#[cfg(target_os = "macos")]
fn atlas15() -> &'static native_atlas::Atlas {
    static ATLAS: std::sync::OnceLock<native_atlas::Atlas> = std::sync::OnceLock::new();
    ATLAS.get_or_init(|| {
        native_atlas::Atlas::new(
            include_bytes!("../ui/native/atlas-15.png"),
            include_bytes!("../ui/native/atlas-15.json"),
        )
        .expect("atlas 15")
    })
}

#[cfg(target_os = "macos")]
fn atlas30() -> &'static native_atlas::Atlas {
    static ATLAS: std::sync::OnceLock<native_atlas::Atlas> = std::sync::OnceLock::new();
    ATLAS.get_or_init(|| {
        native_atlas::Atlas::new(
            include_bytes!("../ui/native/atlas-30.png"),
            include_bytes!("../ui/native/atlas-30.json"),
        )
        .expect("atlas 30")
    })
}

#[cfg(target_os = "macos")]
fn atlas52() -> &'static native_atlas::Atlas {
    static ATLAS: std::sync::OnceLock<native_atlas::Atlas> = std::sync::OnceLock::new();
    ATLAS.get_or_init(|| {
        native_atlas::Atlas::new(
            include_bytes!("../ui/native/atlas-52.png"),
            include_bytes!("../ui/native/atlas-52.json"),
        )
        .expect("atlas 52")
    })
}

#[cfg(target_os = "macos")]
fn atlas13() -> &'static native_atlas::Atlas {
    static ATLAS: std::sync::OnceLock<native_atlas::Atlas> = std::sync::OnceLock::new();
    ATLAS.get_or_init(|| {
        native_atlas::Atlas::new(
            include_bytes!("../ui/native/atlas-13.png"),
            include_bytes!("../ui/native/atlas-13.json"),
        )
        .expect("atlas 13")
    })
}

#[cfg(target_os = "macos")]
static COMMANDS: std::sync::OnceLock<std::sync::mpsc::SyncSender<worker::Command>> =
    std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
static REFRESH_TX: std::sync::OnceLock<
    std::sync::mpsc::Sender<peripheral_host::discover::Inventory>,
> = std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
static REFRESH_RX: std::sync::OnceLock<
    std::sync::Mutex<std::sync::mpsc::Receiver<peripheral_host::discover::Inventory>>,
> = std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
static REFRESH_IN_FLIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "macos")]
thread_local! {
    static WATCHER: std::cell::RefCell<Option<peripheral_host::notify::DeviceWatcher>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(target_os = "macos")]
#[cfg(target_os = "macos")]
thread_local! {
    static LAST_REFRESH_REQUEST: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(target_os = "macos")]
fn refresh_event_due(
    event: peripheral_host::notify::DeviceEvent,
    last: Option<std::time::Duration>,
) -> bool {
    match event {
        peripheral_host::notify::DeviceEvent::Changed => true,
        peripheral_host::notify::DeviceEvent::Poll => {
            last.is_none_or(|elapsed| elapsed > crate::POLL_BACKSTOP)
        }
    }
}

#[cfg(target_os = "macos")]
static K95LIGHT: std::sync::Mutex<[u8; 3]> = std::sync::Mutex::new([0x65, 0xCF, 0xFF]);

#[cfg(target_os = "macos")]
static GKEY_SELECTED: std::sync::Mutex<usize> = std::sync::Mutex::new(0);
#[cfg(target_os = "macos")]
static K95_KEY_SELECTION: std::sync::Mutex<Option<(u16, u8)>> = std::sync::Mutex::new(None);
#[cfg(target_os = "macos")]
static K95_KEY_LABEL: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

#[cfg(target_os = "macos")]
static PROFILE_NAME: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

#[cfg(target_os = "macos")]
static STATUS_DEADLINE: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

#[cfg(target_os = "macos")]
thread_local! {
    static STATUS_PANEL: std::cell::RefCell<Option<objc2::rc::Retained<objc2_quartz_core::CALayer>>> =
        const { std::cell::RefCell::new(None) };
    static STATUS_TEXT: std::cell::RefCell<Option<objc2::rc::Retained<objc2_quartz_core::CALayer>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(target_os = "macos")]
fn show_status(message: &str) {
    if message.is_empty() {
        return;
    }
    eprintln!("native ui: {message}");
    *STATUS_DEADLINE.lock().unwrap() =
        Some(std::time::Instant::now() + std::time::Duration::from_millis(2600));
    STATUS_PANEL.with(|slot| {
        if let Some(panel) = slot.borrow().as_ref() {
            panel.setHidden(false);
        }
    });
    STATUS_TEXT.with(|slot| {
        if let Some(text) = slot.borrow().as_ref() {
            set_text_layer(text, message, 13, [235, 235, 238], [25, 26, 30]);
        }
    });
}

#[cfg(target_os = "macos")]
fn expire_status() {
    let expired = {
        let mut deadline = STATUS_DEADLINE.lock().unwrap();
        match *deadline {
            Some(at) if std::time::Instant::now() >= at => {
                *deadline = None;
                true
            }
            _ => false,
        }
    };
    if expired {
        STATUS_PANEL.with(|slot| {
            if let Some(panel) = slot.borrow().as_ref() {
                panel.setHidden(true);
            }
        });
    }
}

#[cfg(target_os = "macos")]
static APP: std::sync::OnceLock<std::sync::Arc<std::sync::Mutex<crate::AppState>>> =
    std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
static EVENTS: std::sync::OnceLock<
    std::sync::Mutex<Option<std::sync::mpsc::Receiver<worker::Event>>>,
> = std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
static HOST_REPLIES: std::sync::OnceLock<
    std::sync::Mutex<Option<std::sync::mpsc::Receiver<worker::HostReply>>>,
> = std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
static PROFILE_PRESSES: std::sync::OnceLock<worker::ProfilePresses> = std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
static LAST_QUERY_IDENTITY: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[cfg(target_os = "macos")]
static DPI_CYCLE_SNAPSHOT: std::sync::OnceLock<
    std::sync::Arc<std::sync::Mutex<Option<worker::DpiCycleSnapshot>>>,
> = std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
static DPI_CYCLE_PENDING: std::sync::OnceLock<std::sync::Arc<std::sync::atomic::AtomicBool>> =
    std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
static LAST_REMAP_CODE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

#[cfg(target_os = "macos")]
fn dpi_cycle_snapshot()
-> &'static std::sync::Arc<std::sync::Mutex<Option<worker::DpiCycleSnapshot>>> {
    DPI_CYCLE_SNAPSHOT.get_or_init(|| std::sync::Arc::new(std::sync::Mutex::new(None)))
}

#[cfg(target_os = "macos")]
fn dpi_cycle_pending() -> &'static std::sync::Arc<std::sync::atomic::AtomicBool> {
    DPI_CYCLE_PENDING.get_or_init(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)))
}

#[cfg(target_os = "macos")]
static LAST_AUTOSAVE_REV: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(u64::MAX);

#[cfg(target_os = "macos")]
fn apply_worker_event(app: &mut crate::AppState, event: &worker::Event) {
    app.busy = false;
    crate::note_listener_reading(&mut app.input_monitoring_needed, event);
    if let Some(readback) = event.readback
        && !app.dirty
    {
        app.dpi1 = readback.dpi[0];
        app.dpi2 = readback.dpi[1];
        app.current_dpi = readback.dpi[usize::from(readback.active_preset)];
        app.active_preset = Some(readback.active_preset + 1);
    }
    let button_event = app.pending_button && event.model == peripheral_core::Model::Sensei310;
    if button_event {
        app.pending_button = false;
    }
    if !event.ok && event.gkey.is_none() && event.readback.is_none() {
        app.pending_apply
            .take_if(|pending| pending.model == event.model);
    }
    if event.ok {
        if button_event {
            app.record_button_map_sent();
        }
        if crate::event_confirms_apply(event) {
            let _ = app.complete_apply(
                event.model,
                event.applied.as_ref(),
                event.k95_active,
                event.k95_color,
            );
            app.mark_launch_applied(event.model);
        }
    }
    crate::record_k95_active(&mut app.k95_active, event);
    if let Some(gkey) = event.gkey {
        app.remap.observe(gkey, &event.message);
        if matches!(
            gkey,
            worker::GkeyState::ScanStarted | worker::GkeyState::RemapStarted
        ) {
            app.input_monitoring_needed = false;
        }
        if matches!(gkey, worker::GkeyState::InputMonitoringRequired) {
            app.input_monitoring_needed = true;
        }
    }
}

#[cfg(target_os = "macos")]
fn live_behavior_enabled() -> bool {
    std::env::var_os("PERIFERAL_CONFIG_DIR").is_none()
}

fn request_inventory_refresh() {
    if REFRESH_IN_FLIGHT.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let Some(tx) = REFRESH_TX.get().cloned() else {
        REFRESH_IN_FLIGHT.store(false, std::sync::atomic::Ordering::Release);
        return;
    };
    std::thread::spawn(move || {
        let inventory = peripheral_host::discover::collect()
            .map(|raw| peripheral_host::discover::classify(&raw))
            .unwrap_or_else(|_| peripheral_host::discover::classify(&[]));
        let _ = tx.send(inventory);
        REFRESH_IN_FLIGHT.store(false, std::sync::atomic::Ordering::Release);
    });
}

fn dispatch_k95_remap_start(app: &mut crate::AppState) -> bool {
    if app.busy {
        return false;
    }
    let Some(control_path) = app.k95_control_path() else {
        return false;
    };
    let candidates = app.k95_scan_candidates();
    let actions = app.gkey_actions.clone();
    let heartbeat = app.remap_heartbeat.clone();
    if let Some(commands) = COMMANDS.get()
        && commands
            .try_send(worker::Command::K95RemapStart {
                control_path,
                candidates,
                actions,
                heartbeat,
            })
            .is_ok()
    {
        app.busy = true;
        true
    } else {
        false
    }
}

fn launch_apply_command(
    request: &crate::LaunchApplyRequest,
    path: String,
    candidates: worker::ScanCandidates,
) -> Option<worker::Command> {
    use peripheral_core::profile::Settings;
    match request.model {
        peripheral_core::Model::Sensei310 => {
            let Settings::Sensei310(profile) = &request.settings else {
                return None;
            };
            let settings = peripheral_core::sensei::Settings {
                logo: if profile.lighting_enabled {
                    profile.logo
                } else {
                    peripheral_core::Rgb::BLACK
                },
                wheel: if profile.lighting_enabled {
                    profile.wheel
                } else {
                    peripheral_core::Rgb::BLACK
                },
                dpi_preset_1: profile.dpi_preset_1,
                dpi_preset_2: profile.dpi_preset_2,
                buttons: None,
            };
            Some(worker::Command::SenseiApply { path, settings })
        }
        peripheral_core::Model::K95Platinum => {
            let Settings::K95Platinum(profile) = &request.settings else {
                return None;
            };
            Some(worker::Command::K95Color {
                path,
                color: profile.static_color,
                candidates,
            })
        }
    }
}

fn parse_hex_colour(raw: &str) -> Option<peripheral_core::Rgb> {
    let value = raw.trim().trim_start_matches('#');
    if value.len() != 6 || !value.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(value, 16)
        .ok()
        .map(peripheral_core::Rgb::from_hex_u32)
}

fn dispatch_launch_apply(app: &mut crate::AppState, request: crate::LaunchApplyRequest) {
    let Some(commands) = COMMANDS.get() else {
        return;
    };
    let (path, candidates) = match request.model {
        peripheral_core::Model::Sensei310 => (
            app.control_path_for(peripheral_core::Model::Sensei310),
            Vec::new(),
        ),
        peripheral_core::Model::K95Platinum => (app.k95_control_path(), app.k95_scan_candidates()),
    };
    let Some(path) = path else { return };
    let Some(command) = launch_apply_command(&request, path, candidates) else {
        return;
    };
    if commands.try_send(command).is_ok() {
        app.note_apply_queued(
            request.model,
            request.settings.clone(),
            Some(request.profile_name.clone()),
        );
        app.adopt_launch_profile(request.model, &request.profile_name);
    }
}

fn relieve_memory() {
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    unsafe {
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

fn app_state() -> &'static std::sync::Arc<std::sync::Mutex<crate::AppState>> {
    APP.get().expect("native app state initialized")
}

#[cfg(target_os = "macos")]
fn seed_from_app(state: &crate::AppState) {
    {
        let mut light = LIGHT.lock().unwrap();
        light.logo = [state.logo.r, state.logo.g, state.logo.b];
        light.wheel = [state.wheel.r, state.wheel.g, state.wheel.b];
        light.target = match state.mouse_light {
            crate::MouseLight::Logo => LightTarget::Logo,
            crate::MouseLight::Wheel => LightTarget::Wheel,
        };
        light.enabled = state.sensei_lighting_enabled;
    }
    {
        let mut dpi = DPI.lock().unwrap();
        let third = state.dpi3.unwrap_or(state.dpi2);
        let fourth = state.dpi4.unwrap_or(third);
        dpi.values = [state.dpi1, state.dpi2, third, fourth];
        dpi.count = 2 + usize::from(state.dpi3.is_some()) + usize::from(state.dpi4.is_some());
        dpi.value = state.current_dpi.max(100);
        dpi.selected = dpi.values[..dpi.count]
            .iter()
            .position(|value| *value == dpi.value)
            .unwrap_or(usize::MAX);
    }
    {
        let mut buttons = BUTTONS.lock().unwrap();
        buttons.map = state
            .buttons
            .unwrap_or_else(peripheral_core::sensei::ButtonMap::default_map);
    }
    *K95LIGHT.lock().unwrap() = [state.keyboard.r, state.keyboard.g, state.keyboard.b];
    if K95_KEY_LABEL.lock().unwrap().is_empty() && K95_KEY_SELECTION.lock().unwrap().is_some() {
        *K95_KEY_LABEL.lock().unwrap() = "G1".to_string();
    }
    update_profile_label(&state.profile_name);
    let model = state
        .selected_model()
        .unwrap_or(peripheral_core::Model::Sensei310);
    update_device_label(model);
}

#[cfg(target_os = "macos")]
fn make_capture_panel(message: &str) -> Option<objc2::rc::Retained<objc2_quartz_core::CALayer>> {
    use objc2_core_graphics::CGColor;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    let panel = CALayer::new();
    panel.setFrame(NSRect::new(
        NSPoint::new(370.0, 700.0),
        NSSize::new(460.0, 34.0),
    ));
    panel.setGeometryFlipped(true);
    panel.setCornerRadius(8.0);
    panel.setBackgroundColor(Some(&CGColor::new_srgb(0.10, 0.105, 0.12, 0.97)));
    add_text_label(
        &panel,
        message,
        13,
        [240, 240, 242],
        [25, 26, 30],
        NSRect::new(NSPoint::new(14.0, 6.0), NSSize::new(430.0, 22.0)),
    );
    Some(panel)
}

#[cfg(target_os = "macos")]
fn make_status_panel() -> Option<objc2::rc::Retained<objc2_quartz_core::CALayer>> {
    use objc2_core_graphics::CGColor;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    let panel = CALayer::new();
    let height = 30.0;
    panel.setFrame(NSRect::new(
        NSPoint::new(410.0, 760.0 - 40.0 - height),
        NSSize::new(370.0, height),
    ));
    panel.setGeometryFlipped(true);
    panel.setCornerRadius(8.0);
    panel.setBackgroundColor(Some(&CGColor::new_srgb(0.098, 0.102, 0.118, 0.96)));
    panel.setHidden(true);
    let text = make_text_layer(
        "",
        13,
        [235, 235, 238],
        [25, 26, 30],
        NSRect::new(NSPoint::new(10.0, 4.0), NSSize::new(350.0, 22.0)),
    )?;
    panel.addSublayer(&text);
    STATUS_PANEL.with(|slot| *slot.borrow_mut() = Some(panel.clone()));
    STATUS_TEXT.with(|slot| *slot.borrow_mut() = Some(text));
    Some(panel)
}

#[cfg(target_os = "macos")]
fn make_confirm_dialog(
    title: &str,
    line1: &str,
    line2: &str,
    action: &str,
) -> Option<objc2::rc::Retained<objc2_quartz_core::CALayer>> {
    use objc2_core_graphics::CGColor;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    let dialog = CALayer::new();
    dialog.setFrame(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(1200.0, 760.0),
    ));
    dialog.setGeometryFlipped(true);
    let scrim = CGColor::new_srgb(0.0, 0.0, 0.0, 0.55);
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1200.0, 760.0)),
        &scrim,
        0.0,
    );
    let card = CGColor::new_srgb(0.07, 0.072, 0.082, 1.0);
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(390.0, 270.0), NSSize::new(420.0, 180.0)),
        &card,
        12.0,
    );
    add_text_label(
        &dialog,
        title,
        15,
        [240, 240, 242],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 286.0), NSSize::new(360.0, 24.0)),
    );
    add_text_label(
        &dialog,
        line1,
        13,
        [180, 180, 186],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 316.0), NSSize::new(370.0, 20.0)),
    );
    add_text_label(
        &dialog,
        line2,
        13,
        [180, 180, 186],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 336.0), NSSize::new(370.0, 20.0)),
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(410.0, 378.0), NSSize::new(100.0, 34.0)),
        &CGColor::new_srgb(0.16, 0.16, 0.18, 1.0),
        8.0,
    );
    add_text_label(
        &dialog,
        "Cancel",
        14,
        [230, 230, 234],
        [41, 41, 46],
        NSRect::new(NSPoint::new(430.0, 385.0), NSSize::new(60.0, 20.0)),
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(522.0, 378.0), NSSize::new(150.0, 34.0)),
        &CGColor::new_srgb(0.94, 0.94, 0.95, 1.0),
        8.0,
    );
    add_text_label(
        &dialog,
        action,
        14,
        [10, 10, 12],
        [240, 240, 242],
        NSRect::new(NSPoint::new(540.0, 385.0), NSSize::new(120.0, 20.0)),
    );
    Some(dialog)
}

#[cfg(target_os = "macos")]
fn make_save_dialog() -> Option<objc2::rc::Retained<objc2_quartz_core::CALayer>> {
    make_confirm_dialog(
        "Save to mouse flash?",
        "This writes the currently applied settings to the",
        "mouse flash. Unapplied changes cannot be saved.",
        "Save to mouse",
    )
}

#[cfg(target_os = "macos")]
fn make_delete_dialog(name: &str) -> Option<objc2::rc::Retained<objc2_quartz_core::CALayer>> {
    make_confirm_dialog(
        "Delete profile?",
        &format!("Delete \"{name}\" for the selected device."),
        "This cannot be undone.",
        "Delete",
    )
}

#[cfg(target_os = "macos")]
fn make_k95_key_dialog(
    label: &str,
    usage: u16,
) -> Option<objc2::rc::Retained<objc2_quartz_core::CALayer>> {
    use objc2_core_graphics::CGColor;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    let mapping = peripheral_host::hostkeymap::read_for(&peripheral_host::hostkeymap::K95_TARGET)
        .ok()
        .and_then(|mappings| {
            mappings
                .into_iter()
                .find(|mapping| mapping.src_usage() == u32::from(usage))
                .map(|mapping| mapping.dst_usage())
        });
    let dialog = CALayer::new();
    dialog.setFrame(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(1200.0, 760.0),
    ));
    dialog.setGeometryFlipped(true);
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1200.0, 760.0)),
        &CGColor::new_srgb(0.0, 0.0, 0.0, 0.55),
        0.0,
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(390.0, 270.0), NSSize::new(420.0, 180.0)),
        &CGColor::new_srgb(0.07, 0.072, 0.082, 1.0),
        12.0,
    );
    add_text_label(
        &dialog,
        label,
        15,
        [240, 240, 242],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 286.0), NSSize::new(360.0, 24.0)),
    );
    add_text_label(
        &dialog,
        &format!("Source usage {usage:#04x}"),
        13,
        [150, 150, 156],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 316.0), NSSize::new(370.0, 20.0)),
    );
    let body = match mapping {
        Some(dst) => format!("Mapped to usage {dst:#04x}"),
        None => "Not mapped by this app".to_string(),
    };
    add_text_label(
        &dialog,
        &body,
        13,
        [200, 200, 206],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 338.0), NSSize::new(370.0, 20.0)),
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(410.0, 378.0), NSSize::new(100.0, 34.0)),
        &CGColor::new_srgb(0.94, 0.94, 0.95, 1.0),
        8.0,
    );
    add_text_label(
        &dialog,
        "Bind key",
        13,
        [10, 10, 12],
        [240, 240, 242],
        NSRect::new(NSPoint::new(424.0, 385.0), NSSize::new(72.0, 20.0)),
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(522.0, 378.0), NSSize::new(100.0, 34.0)),
        &CGColor::new_srgb(0.18, 0.09, 0.09, 1.0),
        8.0,
    );
    add_text_label(
        &dialog,
        "Clear",
        13,
        [240, 150, 140],
        [46, 23, 23],
        NSRect::new(NSPoint::new(540.0, 385.0), NSSize::new(60.0, 20.0)),
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(634.0, 378.0), NSSize::new(80.0, 34.0)),
        &CGColor::new_srgb(0.16, 0.16, 0.18, 1.0),
        8.0,
    );
    add_text_label(
        &dialog,
        "Close",
        13,
        [230, 230, 234],
        [41, 41, 46],
        NSRect::new(NSPoint::new(650.0, 385.0), NSSize::new(50.0, 20.0)),
    );
    Some(dialog)
}

#[cfg(target_os = "macos")]
fn make_k95_mappings_dialog() -> Option<objc2::rc::Retained<objc2_quartz_core::CALayer>> {
    use objc2_core_graphics::CGColor;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    let mappings = peripheral_host::hostkeymap::read_for(&peripheral_host::hostkeymap::K95_TARGET)
        .unwrap_or_default();
    let rows = mappings.len().max(1);
    let card_height = 100.0 + rows as f64 * 24.0;
    let card_y = 200.0;
    let dialog = CALayer::new();
    dialog.setFrame(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(1200.0, 760.0),
    ));
    dialog.setGeometryFlipped(true);
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1200.0, 760.0)),
        &CGColor::new_srgb(0.0, 0.0, 0.0, 0.55),
        0.0,
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(330.0, card_y), NSSize::new(540.0, card_height)),
        &CGColor::new_srgb(0.07, 0.072, 0.082, 1.0),
        12.0,
    );
    add_text_label(
        &dialog,
        "Key mappings",
        15,
        [240, 240, 242],
        [18, 18, 21],
        NSRect::new(NSPoint::new(354.0, card_y + 16.0), NSSize::new(400.0, 24.0)),
    );
    if mappings.is_empty() {
        add_text_label(
            &dialog,
            "No K95 keys remapped at the macOS level.",
            13,
            [150, 150, 156],
            [18, 18, 21],
            NSRect::new(NSPoint::new(354.0, card_y + 50.0), NSSize::new(480.0, 20.0)),
        );
    } else {
        for (index, mapping) in mappings.iter().enumerate() {
            let line = format!(
                "usage {:#04x}  →  {:#04x}",
                mapping.src_usage(),
                mapping.dst_usage()
            );
            add_text_label(
                &dialog,
                &line,
                13,
                [210, 210, 215],
                [18, 18, 21],
                NSRect::new(
                    NSPoint::new(354.0, card_y + 50.0 + index as f64 * 24.0),
                    NSSize::new(480.0, 20.0),
                ),
            );
        }
    }
    let button_y = card_y + card_height - 44.0;
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(354.0, button_y), NSSize::new(100.0, 32.0)),
        &CGColor::new_srgb(0.94, 0.94, 0.95, 1.0),
        8.0,
    );
    add_text_label(
        &dialog,
        "Bind key",
        13,
        [10, 10, 12],
        [240, 240, 242],
        NSRect::new(NSPoint::new(368.0, button_y + 6.0), NSSize::new(72.0, 20.0)),
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(464.0, button_y), NSSize::new(110.0, 32.0)),
        &CGColor::new_srgb(0.18, 0.09, 0.09, 1.0),
        8.0,
    );
    add_text_label(
        &dialog,
        "Reset mappings",
        13,
        [240, 150, 140],
        [46, 23, 23],
        NSRect::new(NSPoint::new(476.0, button_y + 6.0), NSSize::new(90.0, 20.0)),
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(584.0, button_y), NSSize::new(80.0, 32.0)),
        &CGColor::new_srgb(0.16, 0.16, 0.18, 1.0),
        8.0,
    );
    add_text_label(
        &dialog,
        "Close",
        13,
        [230, 230, 234],
        [41, 41, 46],
        NSRect::new(NSPoint::new(600.0, button_y + 6.0), NSSize::new(50.0, 20.0)),
    );
    Some(dialog)
}

#[cfg(target_os = "macos")]
fn make_other_dialog(
    label: &str,
    mapping_summary: &str,
) -> Option<objc2::rc::Retained<objc2_quartz_core::CALayer>> {
    use objc2_core_graphics::CGColor;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    let dialog = CALayer::new();
    dialog.setFrame(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(1200.0, 760.0),
    ));
    dialog.setGeometryFlipped(true);
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1200.0, 760.0)),
        &CGColor::new_srgb(0.0, 0.0, 0.0, 0.55),
        0.0,
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(390.0, 270.0), NSSize::new(420.0, 190.0)),
        &CGColor::new_srgb(0.07, 0.072, 0.082, 1.0),
        12.0,
    );
    add_text_label(
        &dialog,
        "Other keyboard",
        15,
        [240, 240, 242],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 286.0), NSSize::new(360.0, 24.0)),
    );
    add_text_label(
        &dialog,
        label,
        13,
        [190, 190, 196],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 316.0), NSSize::new(370.0, 20.0)),
    );
    add_text_label(
        &dialog,
        "Remap a key, or restore only mappings this app owns.",
        13,
        [140, 140, 146],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 338.0), NSSize::new(380.0, 20.0)),
    );
    add_text_label(
        &dialog,
        mapping_summary,
        12,
        [170, 170, 176],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 358.0), NSSize::new(380.0, 16.0)),
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(410.0, 378.0), NSSize::new(100.0, 34.0)),
        &CGColor::new_srgb(0.94, 0.94, 0.95, 1.0),
        8.0,
    );
    add_text_label(
        &dialog,
        "Remap a key",
        13,
        [10, 10, 12],
        [240, 240, 242],
        NSRect::new(NSPoint::new(422.0, 385.0), NSSize::new(80.0, 20.0)),
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(522.0, 378.0), NSSize::new(100.0, 34.0)),
        &CGColor::new_srgb(0.16, 0.16, 0.18, 1.0),
        8.0,
    );
    add_text_label(
        &dialog,
        "Restore",
        13,
        [230, 230, 234],
        [41, 41, 46],
        NSRect::new(NSPoint::new(540.0, 385.0), NSSize::new(70.0, 20.0)),
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(634.0, 378.0), NSSize::new(80.0, 34.0)),
        &CGColor::new_srgb(0.16, 0.16, 0.18, 1.0),
        8.0,
    );
    add_text_label(
        &dialog,
        "Close",
        13,
        [230, 230, 234],
        [41, 41, 46],
        NSRect::new(NSPoint::new(650.0, 385.0), NSSize::new(50.0, 20.0)),
    );
    Some(dialog)
}

#[cfg(target_os = "macos")]
fn make_button_map_dialog() -> Option<objc2::rc::Retained<objc2_quartz_core::CALayer>> {
    use objc2_core_graphics::CGColor;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    let buttons = *BUTTONS.lock().unwrap();
    let dialog = CALayer::new();
    dialog.setFrame(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(1200.0, 760.0),
    ));
    dialog.setGeometryFlipped(true);
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1200.0, 760.0)),
        &CGColor::new_srgb(0.0, 0.0, 0.0, 0.55),
        0.0,
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(390.0, 170.0), NSSize::new(420.0, 420.0)),
        &CGColor::new_srgb(0.07, 0.072, 0.082, 1.0),
        14.0,
    );
    add_text_label(
        &dialog,
        "Bindings",
        15,
        [240, 240, 242],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 190.0), NSSize::new(200.0, 24.0)),
    );
    for i in 0..7 {
        let y = 242.0 + i as f64 * 36.0;
        add_shape(
            &dialog,
            NSRect::new(NSPoint::new(414.0, y), NSSize::new(372.0, 34.0)),
            &*if i == buttons.selected {
                CGColor::new_srgb(0.14, 0.14, 0.15, 1.0)
            } else {
                CGColor::new_srgb(0.055, 0.058, 0.066, 1.0)
            },
            9.0,
        );
        add_text_label(
            &dialog,
            button_name(i),
            14,
            [235, 235, 238],
            if i == buttons.selected {
                [36, 36, 38]
            } else {
                [14, 15, 17]
            },
            NSRect::new(NSPoint::new(426.0, y + 7.0), NSSize::new(160.0, 20.0)),
        );
        add_text_label(
            &dialog,
            &action_name(buttons.map.buttons[i]),
            14,
            [150, 150, 156],
            if i == buttons.selected {
                [36, 36, 38]
            } else {
                [14, 15, 17]
            },
            NSRect::new(NSPoint::new(600.0, y + 7.0), NSSize::new(170.0, 20.0)),
        );
    }
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(700.0, 526.0), NSSize::new(86.0, 34.0)),
        &CGColor::new_srgb(0.16, 0.16, 0.18, 1.0),
        8.0,
    );
    add_text_label(
        &dialog,
        "Close",
        13,
        [230, 230, 234],
        [41, 41, 46],
        NSRect::new(NSPoint::new(720.0, 533.0), NSSize::new(50.0, 20.0)),
    );
    Some(dialog)
}

#[cfg(target_os = "macos")]
fn make_permissions_dialog() -> Option<objc2::rc::Retained<objc2_quartz_core::CALayer>> {
    use objc2_core_graphics::CGColor;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    let dialog = CALayer::new();
    dialog.setFrame(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(1200.0, 760.0),
    ));
    dialog.setGeometryFlipped(true);
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1200.0, 760.0)),
        &CGColor::new_srgb(0.0, 0.0, 0.0, 0.55),
        0.0,
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(390.0, 250.0), NSSize::new(420.0, 240.0)),
        &CGColor::new_srgb(0.07, 0.072, 0.082, 1.0),
        14.0,
    );
    add_text_label(
        &dialog,
        "Permissions",
        15,
        [240, 240, 242],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 266.0), NSSize::new(300.0, 24.0)),
    );
    add_text_label(
        &dialog,
        "Input Monitoring reads G-key reports.",
        12,
        [150, 150, 156],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 292.0), NSSize::new(372.0, 18.0)),
    );
    add_text_label(
        &dialog,
        "Accessibility posts G-key output.",
        12,
        [150, 150, 156],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 310.0), NSSize::new(372.0, 18.0)),
    );
    for (x, label) in [(414.0, "Input Monitoring"), (596.0, "Accessibility")] {
        add_shape(
            &dialog,
            NSRect::new(NSPoint::new(x, 352.0), NSSize::new(170.0, 38.0)),
            &CGColor::new_srgb(0.12, 0.12, 0.13, 1.0),
            9.0,
        );
        add_centered_text_label(
            &dialog,
            label,
            13,
            [230, 230, 234],
            [30, 30, 33],
            NSRect::new(NSPoint::new(x, 361.0), NSSize::new(170.0, 20.0)),
        );
    }
    add_text_label(
        &dialog,
        "If a toggle is missing, add Rebind manually in System Settings.",
        12,
        [120, 120, 126],
        [18, 18, 21],
        NSRect::new(NSPoint::new(414.0, 404.0), NSSize::new(372.0, 18.0)),
    );
    add_shape(
        &dialog,
        NSRect::new(NSPoint::new(700.0, 440.0), NSSize::new(86.0, 34.0)),
        &CGColor::new_srgb(0.16, 0.16, 0.18, 1.0),
        8.0,
    );
    add_text_label(
        &dialog,
        "Close",
        13,
        [230, 230, 234],
        [41, 41, 46],
        NSRect::new(NSPoint::new(720.0, 447.0), NSSize::new(50.0, 20.0)),
    );
    Some(dialog)
}

#[cfg(target_os = "macos")]
fn build_device_menu() -> Option<objc2::rc::Retained<objc2_quartz_core::CALayer>> {
    use objc2_core_graphics::CGColor;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    let app = app_state().lock().unwrap();
    let devices: Vec<(usize, peripheral_host::discover::DeviceRow)> = app
        .inventory
        .devices
        .iter()
        .enumerate()
        .filter(|(_, device)| device.is_ready())
        .map(|(index, device)| (index, device.clone()))
        .collect();
    let others: Vec<_> = app
        .inventory
        .others
        .iter()
        .filter(|device| device.can_bind_keys)
        .cloned()
        .collect();
    let rows = devices.len() + others.len();
    let height = 50.0 + rows as f64 * 30.0 + 54.0;
    let panel = CALayer::new();
    panel.setFrame(NSRect::new(
        NSPoint::new(390.0, 760.0 - 56.0 - height),
        NSSize::new(420.0, height),
    ));
    panel.setGeometryFlipped(true);
    let color = |r: f64, g: f64, b: f64, a: f64| CGColor::new_srgb(r, g, b, a);
    add_shape(
        &panel,
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(420.0, height)),
        &color(0.07, 0.072, 0.08, 1.0),
        10.0,
    );
    add_text_label(
        &panel,
        "Devices",
        15,
        [240, 240, 242],
        [18, 18, 20],
        NSRect::new(NSPoint::new(16.0, 12.0), NSSize::new(120.0, 22.0)),
    );
    for (row, (inventory_index, device)) in devices.iter().enumerate() {
        let y = 50.0 + row as f64 * 30.0;
        let selected = app.selected == Some(*inventory_index);
        if selected {
            add_shape(
                &panel,
                NSRect::new(NSPoint::new(10.0, y - 3.0), NSSize::new(400.0, 26.0)),
                &color(0.13, 0.13, 0.14, 1.0),
                6.0,
            );
        }
        add_text_label(
            &panel,
            &device.name,
            14,
            if selected {
                [240, 240, 242]
            } else {
                [190, 190, 195]
            },
            if selected { [33, 33, 36] } else { [18, 18, 20] },
            NSRect::new(NSPoint::new(18.0, y), NSSize::new(300.0, 20.0)),
        );
    }
    for (offset, other) in others.iter().enumerate() {
        let y = 50.0 + (devices.len() + offset) as f64 * 30.0;
        let label = other.label();
        add_text_label(
            &panel,
            &label,
            13,
            [130, 130, 136],
            [11, 12, 14],
            NSRect::new(NSPoint::new(18.0, y), NSSize::new(380.0, 20.0)),
        );
    }
    if rows == 0 {
        add_text_label(
            &panel,
            "No input devices found",
            13,
            [130, 130, 136],
            [18, 18, 20],
            NSRect::new(NSPoint::new(18.0, 70.0), NSSize::new(380.0, 20.0)),
        );
    }
    let refresh_y = 50.0 + rows as f64 * 30.0 + 18.0;
    add_text_label(
        &panel,
        "Refresh devices",
        13,
        [170, 200, 240],
        [18, 18, 20],
        NSRect::new(NSPoint::new(18.0, refresh_y), NSSize::new(140.0, 20.0)),
    );
    Some(panel)
}

#[cfg(target_os = "macos")]
fn build_profile_menu() -> Option<objc2::rc::Retained<objc2_quartz_core::CALayer>> {
    use objc2_core_graphics::CGColor;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    let app = app_state().lock().unwrap();
    let model = app.selected_model()?;
    let names = app.profiles.names_for(model);
    let rows = names.len().min(8);
    let flash = model == peripheral_core::Model::Sensei310;
    let height = 50.0 + rows as f64 * 26.0 + 192.0 + if flash { 28.0 } else { 0.0 };
    let panel = CALayer::new();
    panel.setFrame(NSRect::new(
        NSPoint::new(900.0, 760.0 - 56.0 - height),
        NSSize::new(280.0, height),
    ));
    panel.setGeometryFlipped(true);
    let color = |r: f64, g: f64, b: f64, a: f64| CGColor::new_srgb(r, g, b, a);
    add_shape(
        &panel,
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(280.0, height)),
        &color(0.07, 0.072, 0.08, 1.0),
        10.0,
    );
    add_text_label(
        &panel,
        "Profiles",
        15,
        [240, 240, 242],
        [18, 18, 20],
        NSRect::new(NSPoint::new(16.0, 12.0), NSSize::new(120.0, 22.0)),
    );
    for (index, name) in names.iter().take(rows).enumerate() {
        let y = 50.0 + index as f64 * 26.0;
        let selected = *PROFILE_NAME.lock().unwrap() == *name;
        if selected {
            add_shape(
                &panel,
                NSRect::new(NSPoint::new(10.0, y - 3.0), NSSize::new(260.0, 24.0)),
                &color(0.13, 0.13, 0.14, 1.0),
                6.0,
            );
        }
        add_text_label(
            &panel,
            name,
            14,
            if selected {
                [240, 240, 242]
            } else {
                [190, 190, 195]
            },
            if selected { [33, 33, 36] } else { [18, 18, 20] },
            NSRect::new(NSPoint::new(18.0, y), NSSize::new(240.0, 20.0)),
        );
    }
    let save_y = 50.0 + rows as f64 * 26.0 + 18.0;
    for (label, offset, color, background) in [
        ("Save profile", 0.0, [240, 240, 242], [18, 18, 20]),
        ("New profile", 28.0, [200, 200, 206], [18, 18, 20]),
        ("Rename profile", 56.0, [200, 200, 206], [18, 18, 20]),
        ("Delete profile", 84.0, [240, 150, 140], [18, 18, 20]),
    ] {
        add_text_label(
            &panel,
            label,
            14,
            color,
            background,
            NSRect::new(
                NSPoint::new(18.0, save_y + offset),
                NSSize::new(220.0, 20.0),
            ),
        );
    }
    if flash {
        add_text_label(
            &panel,
            "Save to mouse flash…",
            14,
            [190, 190, 195],
            [18, 18, 20],
            NSRect::new(NSPoint::new(18.0, save_y + 112.0), NSSize::new(230.0, 20.0)),
        );
    }
    add_text_label(
        &panel,
        "Permissions",
        14,
        [200, 200, 206],
        [18, 18, 20],
        NSRect::new(
            NSPoint::new(18.0, save_y + if flash { 140.0 } else { 112.0 }),
            NSSize::new(220.0, 20.0),
        ),
    );
    add_text_label(
        &panel,
        "Close",
        14,
        [150, 150, 155],
        [18, 18, 20],
        NSRect::new(
            NSPoint::new(18.0, save_y + if flash { 168.0 } else { 140.0 }),
            NSSize::new(80.0, 20.0),
        ),
    );
    Some(panel)
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DialogAction {
    SaveMouse,
    DeleteProfile,
    NewProfile,
    RenameProfile,
    TextMacro,
    HexColor,
}

#[cfg(target_os = "macos")]
mod rebind_panel {
    use objc2::{MainThreadOnly, define_class};
    use objc2_app_kit::NSPanel;

    define_class!(
        #[unsafe(super(NSPanel))]
        #[thread_kind = MainThreadOnly]
        pub struct RebindPanel;

        impl RebindPanel {
            #[unsafe(method(canBecomeKeyWindow))]
            fn can_become_key_window(&self) -> bool {
                true
            }

            #[unsafe(method(canBecomeMainWindow))]
            fn can_become_main_window(&self) -> bool {
                true
            }
        }
    );

    impl RebindPanel {
        pub fn create(
            mtm: objc2::MainThreadMarker,
            frame: objc2_foundation::NSRect,
            style: objc2_app_kit::NSWindowStyleMask,
        ) -> objc2::rc::Retained<Self> {
            let alloc = Self::alloc(mtm);
            unsafe {
                objc2::msg_send![
                    alloc,
                    initWithContentRect: frame,
                    styleMask: style,
                    backing: objc2_app_kit::NSBackingStoreType::Buffered,
                    defer: false
                ]
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod layer_view {
    use super::*;
    use std::cell::{Cell, RefCell};

    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{NSApplicationDelegate, NSEvent, NSEventModifierFlags, NSView, NSWindow};
    use objc2_foundation::{MainThreadMarker, NSRect, NSTimer};
    use objc2_quartz_core::{CALayer, CATransaction};

    thread_local! {
        static MAIN_WINDOW: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
    }

    #[derive(Debug)]
    pub struct LayerIvars {
        root: Retained<CALayer>,
        current: Cell<usize>,
        swatch: Cell<usize>,
        page: RefCell<Option<Retained<CALayer>>>,
        menu: RefCell<Option<Retained<CALayer>>>,
        dialog: RefCell<Option<Retained<CALayer>>>,
        dialog_action: Cell<DialogAction>,
        device_menu: RefCell<Option<Retained<CALayer>>>,
        name_text: RefCell<String>,
        name_label: RefCell<Option<Retained<CALayer>>>,
        hex_target: Cell<Option<crate::ColorTarget>>,
        button_capture: Cell<bool>,
        capture_panel: RefCell<Option<Retained<CALayer>>>,
        other_target: RefCell<Option<peripheral_host::HostTarget>>,
        other_label: RefCell<String>,
        other_stage: Cell<u8>,
        other_source: Cell<u16>,
        other_dialog: RefCell<Option<Retained<CALayer>>>,
        k95_mappings_dialog: RefCell<Option<Retained<CALayer>>>,
        k95_stage: Cell<u8>,
        k95_source: Cell<u16>,
        k95_key_dialog: RefCell<Option<Retained<CALayer>>>,
        button_map_dialog: RefCell<Option<Retained<CALayer>>>,
        permissions_dialog: RefCell<Option<Retained<CALayer>>>,
        drag_field: Cell<bool>,
        last_drag: Cell<Option<std::time::Instant>>,
        borderless: Cell<bool>,
        window_drag: Cell<bool>,
        drag_anchor: Cell<Option<(f64, f64, f64, f64)>>,
        minimize_started: Cell<Option<std::time::Instant>>,
        minimize_seen: Cell<bool>,
        k95_selected_label: RefCell<String>,
        k95_selected_usage: Cell<u16>,
    }

    define_class!(
        #[unsafe(super(NSView))]
        #[thread_kind = MainThreadOnly]
        #[ivars = LayerIvars]
        pub struct LayerView;

        impl LayerView {
            #[unsafe(method(mouseDown:))]
            fn mouse_down(&self, event: &NSEvent) {
                let p = event.locationInWindow();
                let y = 760.0 - p.y;
                let current = self.ivars().current.get();
                self.ivars().drag_field.set(false);
                if self.ivars().permissions_dialog.borrow().is_some() {
                    let in_card = (390.0..=810.0).contains(&p.x) && (250.0..=490.0).contains(&y);
                    if !in_card {
                        self.close_permissions();
                        return;
                    }
                    if (352.0..=390.0).contains(&y) && (414.0..=584.0).contains(&p.x) {
                        let _ = std::process::Command::new("/usr/bin/open")
                            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent")
                            .spawn();
                        return;
                    }
                    if (352.0..=390.0).contains(&y) && (596.0..=766.0).contains(&p.x) {
                        let _ = peripheral_host::input::request_trust();
                        let _ = std::process::Command::new("/usr/bin/open")
                            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
                            .spawn();
                        return;
                    }
                    if (440.0..=474.0).contains(&y) && (700.0..=786.0).contains(&p.x) {
                        self.close_permissions();
                        return;
                    }
                    return;
                }
                if self.ivars().k95_stage.get() > 0 {
                    return;
                }
                if self.ivars().button_map_dialog.borrow().is_some() {
                    let in_card = (390.0..=810.0).contains(&p.x) && (170.0..=590.0).contains(&y);
                    if !in_card {
                        self.close_button_map();
                        return;
                    }
                    for i in 0..7 {
                        let row_y = 242.0 + i as f64 * 36.0;
                        if (row_y..=row_y + 34.0).contains(&y) && (414.0..=786.0).contains(&p.x) {
                            BUTTONS.lock().unwrap().selected = i;
                            self.close_button_map();
                            self.show_page(2);
                            return;
                        }
                    }
                    if (700.0..=786.0).contains(&p.x) && (526.0..=560.0).contains(&y) {
                        self.close_button_map();
                        return;
                    }
                    return;
                }
                if self.ivars().k95_key_dialog.borrow().is_some() {
                    let in_card = (390.0..=810.0).contains(&p.x) && (270.0..=450.0).contains(&y);
                    if !in_card {
                        self.close_k95_key_dialog();
                        return;
                    }
                    if (410.0..=510.0).contains(&p.x) && (378.0..=412.0).contains(&y) {
                        let label = self.ivars().k95_selected_label.borrow().clone();
                        let usage = self.ivars().k95_selected_usage.get();
                        self.close_k95_key_dialog();
                        self.start_k95_destination_capture(&label, usage);
                        return;
                    }
                    if (522.0..=622.0).contains(&p.x) && (378.0..=412.0).contains(&y) {
                        let usage = self.ivars().k95_selected_usage.get();
                        if let Some(commands) = COMMANDS.get()
                            && commands
                                .try_send(worker::Command::K95Unmap {
                                    src: u32::from(usage),
                                })
                                .is_ok()
                        {
                            app_state().lock().unwrap().busy = true;
                            show_status("Unmapping K95 key…");
                        }
                        self.close_k95_key_dialog();
                        return;
                    }
                    if (634.0..=714.0).contains(&p.x) && (378.0..=412.0).contains(&y) {
                        self.close_k95_key_dialog();
                        return;
                    }
                    return;
                }
                if self.ivars().k95_mappings_dialog.borrow().is_some() {
                    let mappings = peripheral_host::hostkeymap::read_for(
                        &peripheral_host::hostkeymap::K95_TARGET,
                    )
                    .unwrap_or_default();
                    let rows = mappings.len().max(1);
                    let card_height = 100.0 + rows as f64 * 24.0;
                    let button_y = 200.0 + card_height - 44.0;
                    let in_card = (330.0..=870.0).contains(&p.x) && (200.0..=200.0 + card_height).contains(&y);
                    if !in_card {
                        self.close_k95_mappings();
                        return;
                    }
                    if (354.0..=454.0).contains(&p.x) && (button_y..=button_y + 32.0).contains(&y) {
                        self.close_k95_mappings();
                        self.start_k95_bind_capture();
                        return;
                    }
                    if (464.0..=574.0).contains(&p.x) && (button_y..=button_y + 32.0).contains(&y) {
                        if let Some(tx) = COMMANDS.get() {
                            let mut app = app_state().lock().unwrap();
                            match tx.try_send(worker::Command::K95MapReset) {
                                Ok(()) => {
                                    app.busy = true;
                                    show_status("Removing host mappings…");
                                }
                                Err(error) => show_status(&error.to_string()),
                            }
                        }
                        self.close_k95_mappings();
                        return;
                    }
                    if (584.0..=664.0).contains(&p.x) && (button_y..=button_y + 32.0).contains(&y) {
                        self.close_k95_mappings();
                        return;
                    }
                    return;
                }
                if self.ivars().other_stage.get() > 0 {
                    return;
                }
                if self.ivars().other_dialog.borrow().is_some() {
                    let in_card = (390.0..=810.0).contains(&p.x) && (270.0..=460.0).contains(&y);
                    if !in_card {
                        self.close_other_dialog();
                        return;
                    }
                    if (410.0..=510.0).contains(&p.x) && (378.0..=412.0).contains(&y) {
                        self.close_other_dialog();
                        self.start_other_capture();
                        return;
                    }
                    if (522.0..=622.0).contains(&p.x) && (378.0..=412.0).contains(&y) {
                        self.close_other_dialog();
                        self.dispatch_host_clear();
                        return;
                    }
                    if (634.0..=714.0).contains(&p.x) && (378.0..=412.0).contains(&y) {
                        self.close_other_dialog();
                        return;
                    }
                    return;
                }
                if self.ivars().button_capture.get() {
                    if self.ivars().current.get() == 3 {
                        // G-key captures are keyboard-only. A click cancels the
                        // capture and is then delivered to the page, so Clear
                        // and the rest of the UI can never be mouse-locked.
                        self.stop_button_capture();
                    } else {
                        let button = event.buttonNumber() + 1;
                        if (1..=8).contains(&button) {
                            self.finish_button_capture(
                                peripheral_core::sensei::ButtonAction::MouseButton(button as u8),
                            );
                        }
                        return;
                    }
                }
                if self.ivars().dialog.borrow().is_some() {
                    let in_card = (390.0..=810.0).contains(&p.x) && (270.0..=450.0).contains(&y);
                    if !in_card {
                        self.close_save_dialog();
                        return;
                    }
                    if (410.0..=510.0).contains(&p.x) && (378.0..=412.0).contains(&y) {
                        self.close_save_dialog();
                        return;
                    }
                    if (522.0..=672.0).contains(&p.x) && (378.0..=412.0).contains(&y) {
                        match self.ivars().dialog_action.get() {
                            DialogAction::SaveMouse => {
                                let mut app = app_state().lock().unwrap();
                                if let Some(reason) = app.save_block_reason(true) {
                                    show_status(reason);
                                } else if let Some(path) = app.control_path_for(peripheral_core::Model::Sensei310)
                                    && let Some(tx) = COMMANDS.get()
                                {
                                    match tx.try_send(worker::Command::SenseiSave { path }) {
                                        Ok(()) => {
                                            app.busy = true;
                                            show_status("Saving to mouse flash…");
                                        }
                                        Err(error) => show_status(&error.to_string()),
                                    }
                                }
                            }
                            DialogAction::NewProfile => {
                                self.create_profile_action();
                            }
                            DialogAction::RenameProfile => {
                                self.save_rename_action();
                            }
                            DialogAction::TextMacro => {
                                self.save_macro_action();
                            }
                            DialogAction::HexColor => {
                                self.save_hex_action();
                            }
                            DialogAction::DeleteProfile => {
                                let mut app = app_state().lock().unwrap();
                                let name = app.profile_name.clone();
                                match app.delete_profile_named(&name) {
                                    Ok(message) => {
                                        seed_from_app(&app);
                                        update_profile_label(&app.profile_name);
                                        show_status(&message);
                                    }
                                    Err(error) => show_status(&error),
                                }
                            }
                        }
                        self.close_save_dialog();
                        return;
                    }
                    return;
                }
                if self.ivars().device_menu.borrow().is_some() {
                    let mut app = app_state().lock().unwrap();
                    let devices: Vec<(usize, peripheral_host::discover::DeviceRow)> = app
                        .inventory
                        .devices
                        .iter()
                        .enumerate()
                        .filter(|(_, device)| device.is_ready())
                        .map(|(index, device)| (index, device.clone()))
                        .collect();
                    let others: Vec<_> = app
                        .inventory
                        .others
                        .iter()
                        .filter(|device| device.can_bind_keys)
                        .cloned()
                        .collect();
                    let rows = devices.len() + others.len();
                    let height = 50.0 + rows as f64 * 30.0 + 54.0;
                    let inside = (390.0..=810.0).contains(&p.x) && (56.0..=56.0 + height).contains(&y);
                    if !inside {
                        drop(app);
                        self.close_device_menu();
                        return;
                    }
                    for (row, (inventory_index, _device)) in devices.iter().enumerate() {
                        let row_y = 106.0 + row as f64 * 30.0;
                        if (row_y..=row_y + 26.0).contains(&y) && (402.0..=798.0).contains(&p.x) {
                            // `select_device_index` returns whether unsaved edits
                            // were kept, not whether the switch succeeded. The
                            // switch always applies; a busy worker cancels the
                            // pending command rather than blocking selection.
                            let _ = app.select_device_index(Some(*inventory_index));
                            seed_from_app(&app);
                            update_profile_label(&app.profile_name);
                            let page = match app.selected_model() {
                                Some(peripheral_core::Model::Sensei310) => 0,
                                Some(peripheral_core::Model::K95Platinum) => 3,
                                None => 5,
                            };
                            drop(app);
                            self.close_device_menu();
                            self.show_page(page);
                            return;
                        }
                    }
                    let refresh_y = 106.0 + rows as f64 * 30.0 + 18.0;
                    if (refresh_y..=refresh_y + 24.0).contains(&y) && (402.0..=798.0).contains(&p.x)
                    {
                        drop(app);
                        request_inventory_refresh();
                        show_status("Refreshing devices…");
                        self.close_device_menu();
                        return;
                    }
                    for (offset, other) in others.iter().enumerate() {
                        let row_y = 106.0 + (devices.len() + offset) as f64 * 30.0;
                        if (row_y..=row_y + 26.0).contains(&y) && (402.0..=798.0).contains(&p.x) {
                            let label = other.label();
                            let identity = other.identity.clone();
                            if other.can_bind_keys
                                && let Some(target) = crate::host_target_for(&app.inventory, &identity)
                            {
                                *self.ivars().other_target.borrow_mut() = Some(target);
                                *self.ivars().other_label.borrow_mut() = label;
                                drop(app);
                                self.close_device_menu();
                                self.show_other_dialog();
                            } else {
                                drop(app);
                                show_status(&format!("{label}: key remapping is not available"));
                                self.close_device_menu();
                            }
                            return;
                        }
                    }
                    drop(app);
                    self.close_device_menu();
                    return;
                }
                if self.ivars().borderless.get() && y <= 32.0 && p.x >= 8.0 {
                    if (8.0..=28.0).contains(&p.x) {
                        self.close_now();
                    } else if (30.0..=50.0).contains(&p.x) {
                        self.minimize_now();
                    } else if (52.0..=72.0).contains(&p.x) {
                        self.zoom_now();
                    } else if let Some(window) = self.window() {
                        let app = objc2_app_kit::NSApplication::sharedApplication(self.mtm());
                        app.activate();
                        window.makeKeyAndOrderFront(None);
                        let mouse = objc2_app_kit::NSEvent::mouseLocation();
                        let frame = window.frame();
                        self.ivars().drag_anchor.set(Some((
                            mouse.x,
                            mouse.y,
                            frame.origin.x,
                            frame.origin.y,
                        )));
                        self.ivars().window_drag.set(true);
                    }
                    return;
                }
                if y <= 60.0 && (420.0..=650.0).contains(&p.x) {
                    self.toggle_device_menu();
                    return;
                }
                if self.ivars().menu.borrow().is_some() {
                    let app = app_state().lock().unwrap();
                    let model = app.selected_model();
                    let names = model
                        .map(|model| app.profiles.names_for(model))
                        .unwrap_or_default();
                    let rows = names.len().min(8);
                    let flash = model == Some(peripheral_core::Model::Sensei310);
                    let height = 50.0 + rows as f64 * 26.0 + 192.0 + if flash { 28.0 } else { 0.0 };
                    let inside = (900.0..=1180.0).contains(&p.x) && (56.0..=56.0 + height).contains(&y);
                    if !inside {
                        drop(app);
                        self.close_profile_menu();
                        return;
                    }
                    for (index, name) in names.iter().take(rows).enumerate() {
                        let row_y = 106.0 + index as f64 * 26.0;
                        if (row_y..=row_y + 24.0).contains(&y) && (912.0..=1168.0).contains(&p.x) {
                            let name = name.clone();
                            drop(app);
                            let mut app = app_state().lock().unwrap();
                            match app.load_profile_named(&name) {
                                Ok(()) => {
                                    seed_from_app(&app);
                                    show_status(&format!("Loaded profile {name}"));
                                }
                                Err(error) => show_status(&error),
                            }
                            drop(app);
                            self.close_profile_menu();
                            self.show_page(current);
                            return;
                        }
                    }
                    let save_y = 106.0 + rows as f64 * 26.0 + 18.0;
                    if (save_y..=save_y + 24.0).contains(&y) && (912.0..=1168.0).contains(&p.x) {
                        drop(app);
                        let mut app = app_state().lock().unwrap();
                        match app.save_profile() {
                            Ok(name) => {
                                update_profile_label(&name);
                                seed_from_app(&app);
                                show_status(&format!("Saved profile {name}"));
                            }
                            Err(error) => show_status(&error),
                        }
                        drop(app);
                        self.close_profile_menu();
                        self.show_page(current);
                        return;
                    }
                    if (save_y + 28.0..=save_y + 52.0).contains(&y)
                        && (912.0..=1168.0).contains(&p.x)
                    {
                        drop(app);
                        self.show_new_profile_dialog();
                        return;
                    }
                    if (save_y + 56.0..=save_y + 80.0).contains(&y)
                        && (912.0..=1168.0).contains(&p.x)
                    {
                        drop(app);
                        self.show_rename_dialog();
                        return;
                    }
                    if (save_y + 84.0..=save_y + 108.0).contains(&y)
                        && (912.0..=1168.0).contains(&p.x)
                    {
                        drop(app);
                        self.show_delete_dialog();
                        return;
                    }
                    if flash
                        && (save_y + 112.0..=save_y + 136.0).contains(&y)
                        && (912.0..=1168.0).contains(&p.x)
                    {
                        drop(app);
                        self.show_save_dialog();
                        return;
                    }
                    let permissions_y = save_y + if flash { 140.0 } else { 112.0 };
                    if (permissions_y..=permissions_y + 24.0).contains(&y)
                        && (912.0..=1168.0).contains(&p.x)
                    {
                        drop(app);
                        self.close_profile_menu();
                        self.open_permissions();
                        return;
                    }
                    let close_y = save_y + if flash { 168.0 } else { 140.0 };
                    if (close_y..=close_y + 24.0).contains(&y) && (912.0..=1168.0).contains(&p.x) {
                        drop(app);
                        self.close_profile_menu();
                        return;
                    }
                    self.close_profile_menu();
                    return;
                }
                if y <= 60.0 && p.x >= 1080.0 {
                    self.toggle_profile_menu();
                    return;
                }
                if current == 0 {
                    if (396.0..=438.0).contains(&y) && (1040.0..=1160.0).contains(&p.x) {
                        self.show_hex_dialog();
                        return;
                    }
                    let mut changed = false;
                    {
                        let mut app = app_state().lock().unwrap();
                        if (205.0..=235.0).contains(&y) && (784.0..=960.0).contains(&p.x) {
                            app.select_mouse_light(if p.x < 875.0 {
                                crate::MouseLight::Logo
                            } else {
                                crate::MouseLight::Wheel
                            });
                            changed = true;
                        } else if (205.0..=235.0).contains(&y) && (1126.0..=1160.0).contains(&p.x) {
                            let next = !app.sensei_lighting_enabled;
                            if app.set_lighting_enabled(next).is_ok() {
                                if let (Some(commands), Some(path)) =
                                    (COMMANDS.get(), app.control_path())
                                {
                                    let _ = commands.try_send(worker::Command::SenseiPreview {
                                        path,
                                        settings: app.sensei_send_settings(),
                                    });
                                }
                                changed = true;
                            }
                        } else {
                            let target = match app.mouse_light {
                                crate::MouseLight::Logo => crate::ColorTarget::Logo,
                                crate::MouseLight::Wheel => crate::ColorTarget::Wheel,
                            };
                            let mut color = app.color(target);
                            if (281.0..=361.0).contains(&y) && (784.0..=1160.0).contains(&p.x) {
                                let c = field_color(((p.x - 784.0) / 376.0) as f32, ((y - 281.0) / 80.0) as f32);
                                color = peripheral_core::Rgb::new(c[0], c[1], c[2]);
                                self.ivars().drag_field.set(true);
                                changed = true;
                            } else if (620.0..=652.0).contains(&y) && (784.0..=1160.0).contains(&p.x) {
                                let palette = app.profiles.palette(peripheral_core::Model::Sensei310).to_vec();
                                let index = (((p.x - 784.0) / 37.0).floor() as usize).min(10);
                                if index < palette.len() {
                                    color = palette[index];
                                    changed = true;
                                } else if index == palette.len() && palette.len() < 10 {
                                    let saved = app.color(target);
                                    if let Err(error) = app.save_palette_color(peripheral_core::Model::Sensei310, saved) {
                                        eprintln!("native ui: palette save failed: {error}");
                                        show_status(&error);
                                    } else {
                                        show_status("Colour saved");
                                    }
                                    changed = true;
                                }
                            } else if (465.0..=475.0).contains(&y) && (808.0..=1104.0).contains(&p.x) {
                                color.r = (((p.x - 808.0) / 296.0).clamp(0.0, 1.0) * 255.0).round() as u8;
                                changed = true;
                            } else if (499.0..=509.0).contains(&y) && (808.0..=1104.0).contains(&p.x) {
                                color.g = (((p.x - 808.0) / 296.0).clamp(0.0, 1.0) * 255.0).round() as u8;
                                changed = true;
                            } else if (533.0..=543.0).contains(&y) && (808.0..=1104.0).contains(&p.x) {
                                color.b = (((p.x - 808.0) / 296.0).clamp(0.0, 1.0) * 255.0).round() as u8;
                                changed = true;
                            }
                            if changed {
                                app.set_color(target, color);
                            }
                        }
                        if changed {
                            app.dirty = true;
                            app.edit_revision = app.edit_revision.wrapping_add(1);
                            seed_from_app(&app);
                        }
                    }
                    if changed {
                        self.show_page(0);
                        return;
                    }
                }
                if current == 1 {
                    let mut changed = false;
                    let mut edit_slot = false;
                    {
                        let mut app = app_state().lock().unwrap();
                        let count = 2
                            + usize::from(app.dpi3.is_some())
                            + usize::from(app.dpi4.is_some());
                        let values = [
                            app.dpi1,
                            app.dpi2,
                            app.dpi3.unwrap_or(app.dpi2),
                            app.dpi4.unwrap_or(app.dpi3.unwrap_or(app.dpi2)),
                        ];
                        let mut value = app.current_dpi;
                        if (198.0..=238.0).contains(&y)
                            && (1032.0..=1032.0 + count as f64 * 43.0).contains(&p.x)
                        {
                            let selected = (((p.x - 1032.0) / 43.0).floor() as usize)
                                .min(count - 1);
                            value = values[selected];
                            changed = true;
                        } else if (376.0..=388.0).contains(&y) && (784.0..=1160.0).contains(&p.x) {
                            let norm = ((p.x - 784.0) / 376.0).clamp(0.0, 1.0);
                            value = (100.0 + norm * 11900.0).round().clamp(100.0, 12000.0) as u16;
                            edit_slot = true;
                            changed = true;
                        } else if (462.0..=526.0).contains(&y) && (784.0..=1160.0).contains(&p.x) {
                            let gap = 8.0;
                            let width = (376.0 - (count.saturating_sub(1)) as f64 * gap)
                                / count as f64;
                            for (i, preset) in values.iter().enumerate().take(count) {
                                let left = 784.0 + i as f64 * (width + gap);
                                if p.x >= left && p.x <= left + width {
                                    value = *preset;
                                    changed = true;
                                    break;
                                }
                            }
                        } else if (602.0..=642.0).contains(&y) && (1008.0..=1058.0).contains(&p.x) {
                            if count < 4 {
                                let next = (values[count - 1] + 800).min(12000);
                                if count == 2 {
                                    app.dpi3 = Some(next);
                                } else {
                                    app.dpi4 = Some(next);
                                }
                                value = next;
                                app.dirty = true;
                                app.edit_revision = app.edit_revision.wrapping_add(1);
                                changed = true;
                            }
                        } else if (602.0..=642.0).contains(&y)
                            && (1084.0..=1160.0).contains(&p.x)
                            && count > 2
                        {
                            if app.dpi4.is_some() {
                                app.dpi4 = None;
                            } else {
                                app.dpi3 = None;
                            }
                            value = values[count - 2];
                            app.dirty = true;
                            app.edit_revision = app.edit_revision.wrapping_add(1);
                            changed = true;
                        }
                        if changed {
                            app.current_dpi = value;
                            if edit_slot {
                                let selected = DPI.lock().unwrap().selected;
                                let slot = if selected == usize::MAX { 0 } else { selected };
                                match slot {
                                    0 => app.dpi1 = value,
                                    1 => app.dpi2 = value,
                                    2 => app.dpi3 = Some(value),
                                    _ => app.dpi4 = Some(value),
                                }
                                app.dirty = true;
                                app.edit_revision = app.edit_revision.wrapping_add(1);
                            }
                            seed_from_app(&app);
                        }
                    }
                    if changed {
                        self.show_page(1);
                        return;
                    }
                }
                if current == 2 {
                    let mut changed = false;
                    let mut select_only = false;
                    let mut begin_capture = false;
                    let mut open_map = false;
                    {
                        let mut app = app_state().lock().unwrap();
                        let mut selected = BUTTONS.lock().unwrap().selected;
                        let hotspots = [
                            (327.0, 264.0),
                            (408.0, 264.0),
                            (370.0, 284.0),
                            (273.0, 356.0),
                            (273.0, 412.0),
                            (462.0, 356.0),
                            (462.0, 412.0),
                        ];
                        if let Some(index) = hotspots.iter().position(|(x, y0)| {
                            (p.x - x).abs() <= 15.0 && (y - y0).abs() <= 15.0
                        }) {
                            selected = index;
                            select_only = true;
                            changed = true;
                        } else if (198.0..=238.0).contains(&y) && (922.0..=1160.0).contains(&p.x) {
                            selected = (selected + 1) % 7;
                            select_only = true;
                            changed = true;
                        } else if (440.0..=480.0).contains(&y) && (784.0..=904.0).contains(&p.x) {
                            begin_capture = true;
                        } else if (440.0..=480.0).contains(&y) && (912.0..=992.0).contains(&p.x) {
                            let _ = app.set_button_action(
                                selected,
                                peripheral_core::sensei::ButtonAction::Disabled,
                            );
                            changed = true;
                        } else if (602.0..=642.0).contains(&y) && (984.0..=1084.0).contains(&p.x) {
                            open_map = true;
                        } else if (602.0..=642.0).contains(&y) && (1092.0..=1160.0).contains(&p.x) {
                            app.buttons = Some(peripheral_core::sensei::ButtonMap::default_map());
                            app.buttons_dirty = true;
                            changed = true;
                        }
                        BUTTONS.lock().unwrap().selected = selected;
                        if changed && !select_only {
                            app.dirty = true;
                            app.edit_revision = app.edit_revision.wrapping_add(1);
                        }
                        if changed {
                            seed_from_app(&app);
                        }
                    }
                    if begin_capture {
                        self.start_button_capture();
                        return;
                    }
                    if open_map {
                        self.open_button_map();
                        return;
                    }
                    if changed {
                        self.show_page(2);
                        return;
                    }
                }
                if current == 3 {
                    if K95_KEY_SELECTION.lock().unwrap().is_none()
                        && (464.0..=504.0).contains(&y)
                        && ((784.0..=884.0).contains(&p.x)
                            || (892.0..=954.0).contains(&p.x)
                            || (1062.0..=1160.0).contains(&p.x))
                    {
                        return;
                    }
                    if (160.0..=432.0).contains(&y) && (37.0..=707.0).contains(&p.x)
                        && let Some(key) = crate::native_keys::key_at(p.x, y)
                    {
                        *K95_KEY_SELECTION.lock().unwrap() = Some((key.usage, key.g));
                        *K95_KEY_LABEL.lock().unwrap() = key.label.to_string();
                        if key.g > 0 {
                            *GKEY_SELECTED.lock().unwrap() = usize::from(key.g - 1);
                            self.show_page(3);
                        } else {
                            self.show_page(3);
                            self.open_k95_key_dialog(key.label, key.usage);
                        }
                        return;
                    }
                    if (198.0..=238.0).contains(&y) && (922.0..=1160.0).contains(&p.x) {
                        let mut selected = *GKEY_SELECTED.lock().unwrap();
                        selected = (selected + 1) % 6;
                        *GKEY_SELECTED.lock().unwrap() = selected;
                        *K95_KEY_SELECTION.lock().unwrap() = Some((0, selected as u8 + 1));
                        *K95_KEY_LABEL.lock().unwrap() = format!("G{}", selected + 1);
                        self.show_page(3);
                        return;
                    }
                    if (324.0..=358.0).contains(&y) && (784.0..=1168.0).contains(&p.x) {
                        let index = (((p.x - 784.0) / 63.8).floor() as usize).min(5);
                        *GKEY_SELECTED.lock().unwrap() = index;
                        *K95_KEY_SELECTION.lock().unwrap() = Some((0, index as u8 + 1));
                        *K95_KEY_LABEL.lock().unwrap() = format!("G{}", index + 1);
                        self.show_page(3);
                        return;
                    }
                    if (464.0..=504.0).contains(&y) && (784.0..=884.0).contains(&p.x) {
                        self.start_button_capture();
                        return;
                    }
                    if (464.0..=504.0).contains(&y) && (892.0..=962.0).contains(&p.x) {
                        let selected = *GKEY_SELECTED.lock().unwrap();
                        let mut app = app_state().lock().unwrap();
                        match app.set_gkey_action(selected, crate::gkey::GAction::default()) {
                            Ok(()) => {
                                app.request_remap_after_binding_edit();
                                show_status(&format!("G{} cleared", selected + 1));
                            }
                            Err(error) => show_status(&error),
                        }
                        drop(app);
                        self.show_page(3);
                        return;
                    }
                    if (464.0..=504.0).contains(&y) && (1062.0..=1160.0).contains(&p.x) {
                        self.show_text_macro_dialog();
                        return;
                    }
                    if (602.0..=642.0).contains(&y) && (1062.0..=1160.0).contains(&p.x) {
                        self.show_k95_mappings();
                        return;
                    }
                    if (692.0..=732.0).contains(&y) && (1068.0..=1160.0).contains(&p.x) {
                        self.open_permissions();
                        return;
                    }
                }
                if current == 5
                    && (451.0..=493.0).contains(&y)
                    && (520.0..=681.0).contains(&p.x)
                {
                    request_inventory_refresh();
                    show_status("Scanning for devices…");
                    return;
                }
                if current == 4 {
                    if (396.0..=438.0).contains(&y) && (1040.0..=1160.0).contains(&p.x) {
                        self.show_hex_dialog();
                        return;
                    }
                    let mut changed = false;
                    {
                        let mut app = app_state().lock().unwrap();
                        let mut color = app.keyboard;
                        if (281.0..=361.0).contains(&y) && (784.0..=1160.0).contains(&p.x) {
                            let c = field_color(((p.x - 784.0) / 376.0) as f32, ((y - 281.0) / 80.0) as f32);
                            color = peripheral_core::Rgb::new(c[0], c[1], c[2]);
                            self.ivars().drag_field.set(true);
                            changed = true;
                        } else if (620.0..=652.0).contains(&y) && (784.0..=1160.0).contains(&p.x) {
                            let palette = app.profiles.palette(peripheral_core::Model::K95Platinum).to_vec();
                            let index = (((p.x - 784.0) / 37.0).floor() as usize).min(10);
                            if index < palette.len() {
                                color = palette[index];
                                changed = true;
                            } else if index == palette.len() && palette.len() < 10 {
                                let saved = app.color(crate::ColorTarget::Keyboard);
                                if let Err(error) = app.save_palette_color(peripheral_core::Model::K95Platinum, saved) {
                                    eprintln!("native ui: palette save failed: {error}");
                                    show_status(&error);
                                } else {
                                    show_status("Colour saved");
                                }
                                changed = true;
                            }
                        } else if (465.0..=537.0).contains(&y) && (808.0..=1104.0).contains(&p.x) {
                            let channel = if y < 499.0 { 0 } else if y < 533.0 { 1 } else { 2 };
                            let v = (((p.x - 808.0) / 296.0).clamp(0.0, 1.0) * 255.0).round() as u8;
                            match channel {
                                0 => color.r = v,
                                1 => color.g = v,
                                _ => color.b = v,
                            }
                            changed = true;
                        }
                        if changed {
                            app.set_color(crate::ColorTarget::Keyboard, color);
                            app.dirty = true;
                            app.edit_revision = app.edit_revision.wrapping_add(1);
                            seed_from_app(&app);
                        }
                    }
                    if changed {
                        self.show_page(4);
                        return;
                    }
                }
                if current == 4
                    && (700.0..=744.0).contains(&y)
                    && (890.0..=960.0).contains(&p.x)
                {
                    if let Some(tx) = COMMANDS.get() {
                        let mut app = app_state().lock().unwrap();
                        match tx.try_send(worker::Command::K95Stop) {
                            Ok(()) => {
                                app.busy = true;
                                show_status("Stopping K95 lighting…");
                            }
                            Err(error) => show_status(&error.to_string()),
                        }
                    }
                    return;
                }
                if current == 4
                    && (700.0..=744.0).contains(&y)
                    && (1050.0..=1160.0).contains(&p.x)
                {
                    if let Some(tx) = COMMANDS.get() {
                        let mut app = app_state().lock().unwrap();
                        if let Some(path) = app.k95_control_path() {
                            let color = app.keyboard;
                            let candidates = app.k95_scan_candidates();
                            if tx
                                .try_send(worker::Command::K95Color {
                                    path,
                                    color,
                                    candidates,
                                })
                                .is_ok()
                            {
                                let staged = app.staged_settings(peripheral_core::Model::K95Platinum);
                                app.note_apply_queued(
                                    peripheral_core::Model::K95Platinum,
                                    staged,
                                    None,
                                );
                            }
                        }
                    }
                    return;
                }
                if (700.0..=744.0).contains(&y) && (970.0..=1020.0).contains(&p.x) {
                    let mut app = app_state().lock().unwrap();
                    app.undo();
                    seed_from_app(&app);
                    drop(app);
                    self.show_page(current);
                    return;
                }
                if (700.0..=744.0).contains(&y) && (1050.0..=1160.0).contains(&p.x) {
                    if let Some(tx) = COMMANDS.get() {
                        let mut app = app_state().lock().unwrap();
                        if let Some(path) = app.control_path_for(peripheral_core::Model::Sensei310) {
                            let settings = app.sensei_send_settings();
                            if tx
                                .try_send(worker::Command::SenseiApply {
                                    path,
                                    settings,
                                })
                                .is_ok()
                            {
                                let staged = app.staged_settings(peripheral_core::Model::Sensei310);
                                app.note_apply_queued(
                                    peripheral_core::Model::Sensei310,
                                    staged,
                                    None,
                                );
                            }
                        }
                    }
                    return;
                }
                if !(700.0..=750.0).contains(&y) {
                    return;
                }
                let page = if current <= 2 {
                    if (40.0..=125.0).contains(&p.x) { 0 }
                    else if (140.0..=245.0).contains(&p.x) { 1 }
                    else if (250.0..=340.0).contains(&p.x) { 2 }
                    else { return }
                } else if current <= 4 {
                    if (40.0..=125.0).contains(&p.x) { 3 }
                    else if (130.0..=210.0).contains(&p.x) { 4 }
                    else { return }
                } else {
                    return;
                };
                self.show_page(page);
            }

            #[unsafe(method(mouseDragged:))]
            fn mouse_dragged(&self, event: &NSEvent) {
                if self.ivars().window_drag.get() {
                    if let (Some((sx, sy, fx, fy)), Some(window)) =
                        (self.ivars().drag_anchor.get(), self.window())
                    {
                        let mouse = objc2_app_kit::NSEvent::mouseLocation();
                        window.setFrameOrigin(objc2_foundation::NSPoint::new(
                            fx + mouse.x - sx,
                            fy + mouse.y - sy,
                        ));
                    }
                    return;
                }
                if !self.ivars().drag_field.get() {
                    return;
                }
                let now = std::time::Instant::now();
                if let Some(last) = self.ivars().last_drag.get()
                    && now.duration_since(last) < std::time::Duration::from_millis(100)
                {
                    return;
                }
                self.ivars().last_drag.set(Some(now));
                let current = self.ivars().current.get();
                if current != 0 && current != 4 {
                    return;
                }
                let p = event.locationInWindow();
                let y = 760.0 - p.y;
                let fx = ((p.x - 784.0) / 376.0).clamp(0.0, 1.0) as f32;
                let fy = ((y - 281.0) / 80.0).clamp(0.0, 1.0) as f32;
                let c = field_color(fx, fy);
                let colour = peripheral_core::Rgb::new(c[0], c[1], c[2]);
                let mut app = app_state().lock().unwrap();
                let target = if current == 4 {
                    crate::ColorTarget::Keyboard
                } else {
                    match app.mouse_light {
                        crate::MouseLight::Logo => crate::ColorTarget::Logo,
                        crate::MouseLight::Wheel => crate::ColorTarget::Wheel,
                    }
                };
                if app.color(target) == colour {
                    return;
                }
                app.set_color(target, colour);
                app.dirty = true;
                app.edit_revision = app.edit_revision.wrapping_add(1);
                seed_from_app(&app);
                drop(app);
                self.show_page(current);
            }

            #[unsafe(method(mouseUp:))]
            fn mouse_up(&self, _event: &NSEvent) {
                let dragged = self.ivars().drag_field.replace(false);
                self.ivars().window_drag.set(false);
                self.ivars().drag_anchor.set(None);
                if dragged {
                    self.show_page(self.ivars().current.get());
                }
            }

            #[unsafe(method(acceptsFirstMouse:))]
            fn accepts_first_mouse(&self, _event: &NSEvent) -> bool {
                true
            }

            #[unsafe(method(dpi:))]
            fn dpi_tick(&self, _timer: Option<&NSTimer>) {
                {
                    let mut app = app_state().lock().unwrap();
                    let presets = [app.dpi1, app.dpi2, app.dpi3.unwrap_or(app.dpi2)];
                    let current = presets
                        .iter()
                        .position(|value| *value == app.current_dpi)
                        .unwrap_or(0);
                    let next = (current + 1) % presets.len();
                    app.current_dpi = presets[next];
                    app.dpi1 = presets[next];
                    app.dirty = true;
                    app.edit_revision = app.edit_revision.wrapping_add(1);
                    seed_from_app(&app);
                }
                self.show_page(1);
            }

            #[unsafe(method(buttons:))]
            fn buttons_tick(&self, _timer: Option<&NSTimer>) {
                {
                    let selected = {
                        let mut guard = BUTTONS.lock().unwrap();
                        guard.selected = (guard.selected + 1) % 7;
                        guard.selected
                    };
                    let mut app = app_state().lock().unwrap();
                    let map = app
                        .buttons
                        .unwrap_or_else(peripheral_core::sensei::ButtonMap::default_map);
                    let _ = app.set_button_action(selected, next_action(map.buttons[selected]));
                    app.dirty = true;
                    app.edit_revision = app.edit_revision.wrapping_add(1);
                    seed_from_app(&app);
                }
                self.show_page(2);
            }

            #[unsafe(method(k95:))]
            fn k95_tick(&self, _timer: Option<&NSTimer>) {
                let colors = [[255u8,97,87],[255,171,82],[247,219,105],[120,232,171],[74,199,250],[102,122,255]];
                {
                    let mut app = app_state().lock().unwrap();
                    let current = colors
                        .iter()
                        .position(|color| {
                            color[0] == app.keyboard.r
                                && color[1] == app.keyboard.g
                                && color[2] == app.keyboard.b
                        })
                        .unwrap_or(0);
                    let next = colors[(current + 1) % colors.len()];
                    app.set_color(
                        crate::ColorTarget::Keyboard,
                        peripheral_core::Rgb::new(next[0], next[1], next[2]),
                    );
                    app.dirty = true;
                    app.edit_revision = app.edit_revision.wrapping_add(1);
                    seed_from_app(&app);
                }
                self.show_page(4);
            }

            #[unsafe(method(acceptsFirstResponder))]
            fn accepts_first_responder(&self) -> bool {
                true
            }

            #[unsafe(method(minimizeWindow:))]
            fn minimize_window(&self, _sender: *mut objc2::runtime::AnyObject) {
                self.minimize_now();
            }

            #[unsafe(method(zoomWindow:))]
            fn zoom_window(&self, _sender: *mut objc2::runtime::AnyObject) {
                self.zoom_now();
            }

            #[unsafe(method(showWindow:))]
            fn show_window(&self, _sender: *mut objc2::runtime::AnyObject) {
                self.show_now();
            }

            #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
            fn reopen(&self, _app: &objc2_app_kit::NSApplication, _has_visible: bool) -> bool {
                self.show_now();
                true
            }

            #[unsafe(method(quitRebind:))]
            fn quit_rebind(&self, _sender: *mut objc2::runtime::AnyObject) {
                objc2_app_kit::NSApplication::sharedApplication(self.mtm()).terminate(None);
            }

            #[unsafe(method(closeWindow:))]
            fn close_window(&self, _sender: *mut objc2::runtime::AnyObject) {
                self.close_now();
            }

            #[unsafe(method(keyDown:))]
            fn key_down(&self, event: &NSEvent) {
                if self.ivars().permissions_dialog.borrow().is_some() && event.keyCode() == 53 {
                    self.close_permissions();
                    return;
                }
                if self.ivars().button_map_dialog.borrow().is_some() && event.keyCode() == 53 {
                    self.close_button_map();
                    return;
                }
                if self.ivars().k95_stage.get() > 0 {
                    if event.keyCode() == 53 {
                        self.ivars().k95_stage.set(0);
                        self.stop_button_capture();
                        show_status("Key binding cancelled");
                        return;
                    }
                    let Some(usage) = peripheral_host::input::usage_for_keycode(event.keyCode()) else {
                        self.ivars().k95_stage.set(0);
                        self.stop_button_capture();
                        show_status("That key has no HID mapping");
                        return;
                    };
                    match self.ivars().k95_stage.get() {
                        1 => {
                            self.ivars().k95_source.set(usage);
                            self.ivars().k95_stage.set(2);
                            self.stop_button_capture();
                            self.start_button_capture_with_message(
                                "Press the destination key — Esc to cancel",
                            );
                            show_status("Press the destination key");
                        }
                        _ => self.dispatch_k95_map(usage),
                    }
                    return;
                }
                if self.ivars().other_stage.get() > 0 {
                    if event.keyCode() == 53 {
                        self.ivars().other_stage.set(0);
                        self.stop_button_capture();
                        show_status("Key remap cancelled");
                        return;
                    }
                    let Some(usage) = peripheral_host::input::usage_for_keycode(event.keyCode()) else {
                        self.ivars().other_stage.set(0);
                        self.stop_button_capture();
                        show_status("That key has no HID mapping");
                        return;
                    };
                    match self.ivars().other_stage.get() {
                        1 => {
                            self.ivars().other_source.set(usage);
                            self.ivars().other_stage.set(2);
                            self.stop_button_capture();
                            self.start_button_capture_with_message(
                                "Press the destination key — Esc to cancel",
                            );
                            show_status("Press the destination key");
                        }
                        _ => self.dispatch_host_map(usage),
                    }
                    return;
                }
                if self.ivars().button_capture.get() {
                    let current = self.ivars().current.get();
                    let code = event.keyCode();
                    if code == 53 {
                        self.stop_button_capture();
                        show_status("Binding capture cancelled");
                        return;
                    }
                    let Some(usage) = peripheral_host::input::usage_for_keycode(code) else {
                        self.stop_button_capture();
                        show_status("That key has no HID mapping");
                        return;
                    };
                    if current == 3 {
                        let flags = event.modifierFlags();
                        let mut modifiers = 0u8;
                        if flags.contains(NSEventModifierFlags::Command) {
                            modifiers |= crate::gkey::MOD_CMD;
                        }
                        if flags.contains(NSEventModifierFlags::Control) {
                            modifiers |= crate::gkey::MOD_CTRL;
                        }
                        if flags.contains(NSEventModifierFlags::Option) {
                            modifiers |= crate::gkey::MOD_OPT;
                        }
                        if flags.contains(NSEventModifierFlags::Shift) {
                            modifiers |= crate::gkey::MOD_SHIFT;
                        }
                        self.finish_gkey_capture(modifiers, usage);
                    } else if let Ok(usage) = u8::try_from(usage) {
                        self.finish_button_capture(
                            peripheral_core::sensei::ButtonAction::Keyboard { usage },
                        );
                    } else {
                        self.stop_button_capture();
                        show_status("That key has no 8-bit HID usage");
                    }
                    return;
                }
                if !matches!(
                    self.ivars().dialog_action.get(),
                    DialogAction::NewProfile
                        | DialogAction::RenameProfile
                        | DialogAction::TextMacro
                        | DialogAction::HexColor
                ) || self.ivars().dialog.borrow().is_none()
                {
                    return;
                }
                match event.keyCode() {
                    53 => {
                        self.close_save_dialog();
                        return;
                    }
                    36 | 76 => {
                        match self.ivars().dialog_action.get() {
                            DialogAction::NewProfile => self.create_profile_action(),
                            DialogAction::RenameProfile => self.save_rename_action(),
                            DialogAction::TextMacro => self.save_macro_action(),
                            DialogAction::HexColor => self.save_hex_action(),
                            _ => {}
                        }
                        return;
                    }
                    51 => {
                        self.ivars().name_text.borrow_mut().pop();
                        self.update_name_label();
                        return;
                    }
                    _ => {}
                }
                if let Some(chars) = event.characters() {
                    for ch in chars.to_string().chars() {
                        if !ch.is_control() && self.ivars().name_text.borrow().chars().count() < 40 {
                            self.ivars().name_text.borrow_mut().push(ch);
                        }
                    }
                    self.update_name_label();
                }
            }

            #[unsafe(method(rightMouseDown:))]
            fn right_mouse_down(&self, event: &NSEvent) {
                if self.ivars().button_capture.get() {
                    let button = event.buttonNumber() + 1;
                    if (1..=8).contains(&button) {
                        self.finish_button_capture(
                            peripheral_core::sensei::ButtonAction::MouseButton(button as u8),
                        );
                    }
                    return;
                }
                let p = event.locationInWindow();
                let y = 760.0 - p.y;
                let current = self.ivars().current.get();
                let model = match current {
                    0 => peripheral_core::Model::Sensei310,
                    4 => peripheral_core::Model::K95Platinum,
                    _ => return,
                };
                if !(562.0..=594.0).contains(&y) || !(784.0..=1160.0).contains(&p.x) {
                    return;
                }
                let mut app = app_state().lock().unwrap();
                let palette = app.profiles.palette(model).to_vec();
                let index = (((p.x - 784.0) / 37.0).floor() as usize).min(10);
                if let Some(color) = palette.get(index).copied() {
                    if let Err(error) = app.forget_palette_color(model, color) {
                        eprintln!("native ui: palette remove failed: {error}");
                        show_status(&error);
                    } else {
                        show_status("Colour removed");
                    }
                    drop(app);
                    self.show_page(current);
                }
            }

            #[unsafe(method(tick:))]
            fn tick(&self, _timer: Option<&NSTimer>) {
                expire_status();
                if LAST_RELIEF.with(|last| {
                    let now = std::time::Instant::now();
                    last.borrow()
                        .is_none_or(|at| now.duration_since(at) >= std::time::Duration::from_secs(30))
                }) {
                    LAST_RELIEF.with(|last| *last.borrow_mut() = Some(std::time::Instant::now()));
                    relieve_memory();
                }
                if std::env::var_os("REBIND_REGULAR").is_none()
                    && let Some(window) = self.window()
                    && let Some(started) = self.ivars().minimize_started.get()
                {
                    if !window.isVisible() {
                        return;
                    }
                    if window.isMiniaturized() {
                        self.ivars().minimize_seen.set(true);
                    } else if self.ivars().minimize_seen.get()
                        || started.elapsed() > std::time::Duration::from_secs(2)
                    {
                        let app = objc2_app_kit::NSApplication::sharedApplication(self.mtm());
                        app.setActivationPolicy(
                            objc2_app_kit::NSApplicationActivationPolicy::Accessory,
                        );
                        self.ivars().minimize_started.set(None);
                        self.ivars().minimize_seen.set(false);
                    }
                }
                if let Some(replies) = HOST_REPLIES.get()
                    && let Ok(guard) = replies.lock()
                    && let Some(receiver) = guard.as_ref()
                {
                    while let Ok(reply) = receiver.try_recv() {
                        show_status(&reply.message);
                    }
                }
                let mut changed = false;
                {
                    let mut app = app_state().lock().unwrap();
                    let identity = app
                        .selected_row()
                        .map(|row| row.identity.clone());
                    let should_query = app.selected_model() == Some(peripheral_core::Model::Sensei310)
                        && !app.busy
                        && !app.dirty
                        && app.active_preset.is_none()
                        && identity.is_some()
                        && *LAST_QUERY_IDENTITY.lock().unwrap() != identity;
                    if should_query {
                        let path = app.control_path();
                        if let (Some(path), Some(commands)) = (path, COMMANDS.get())
                            && commands.try_send(worker::Command::SenseiQuery { path }).is_ok()
                        {
                            app.busy = true;
                            *LAST_QUERY_IDENTITY.lock().unwrap() = identity;
                        }
                    }
                }
                if live_behavior_enabled() {
                    let decision = {
                        let mut app = app_state().lock().unwrap();
                        app.evaluate_launch_apply()
                    };
                    if let crate::LaunchApplyDecision::Apply(request) = decision {
                        let mut app = app_state().lock().unwrap();
                        dispatch_launch_apply(&mut app, request);
                        seed_from_app(&app);
                        update_profile_label(&app.profile_name);
                        show_status("Restoring saved profile…");
                        changed = true;
                    }
                }
                if live_behavior_enabled() {
                    let (path, presets) = {
                        let app = app_state().lock().unwrap();
                        if app.selected_model() != Some(peripheral_core::Model::Sensei310)
                            || app.busy
                            || app.dirty
                        {
                            (None, Vec::new())
                        } else {
                            (app.control_path(), app.dpi_cycle_presets())
                        }
                    };
                    if let Some(path) = path
                        && presets.len() > 2
                        && let Some(commands) = COMMANDS.get()
                        && !dpi_cycle_pending().swap(true, std::sync::atomic::Ordering::AcqRel)
                    {
                        let sent = commands.try_send(worker::Command::SenseiDpiCycle {
                            path,
                            presets,
                            snapshot: std::sync::Arc::clone(dpi_cycle_snapshot()),
                            pending: std::sync::Arc::clone(dpi_cycle_pending()),
                        });
                        if sent.is_err() {
                            dpi_cycle_pending().store(false, std::sync::atomic::Ordering::Release);
                        }
                    }
                    if let Some(snapshot) = dpi_cycle_snapshot().lock().unwrap().take() {
                        let active = usize::from(snapshot.active_preset);
                        let active_preset = snapshot.active_preset + 1;
                        let current_dpi = snapshot.values[active];
                        let mut app = app_state().lock().unwrap();
                        if app.active_preset != Some(active_preset)
                            || app.current_dpi != current_dpi
                        {
                            app.active_preset = Some(active_preset);
                            app.current_dpi = current_dpi;
                            seed_from_app(&app);
                            changed = true;
                        }
                    }
                }
                if live_behavior_enabled() {
                    let actions = {
                        let mut app = app_state().lock().unwrap();
                        if app.remap_dispatch_pending && !app.busy {
                            app.remap_dispatch_pending = false;
                            if !dispatch_k95_remap_start(&mut app) {
                                app.remap_dispatch_pending = true;
                            }
                        }
                        if app.selected_model().is_none() && app.inventory.devices.is_empty() {
                            Vec::new()
                        } else {
                            let reconnect = std::mem::take(&mut app.remap_reconnect);
                            let view = app.remap_view(std::time::Instant::now(), None, reconnect);
                            app.remap.tick(&view)
                        }
                    };
                    for action in actions {
                        match action {
                            crate::RemapAction::Start | crate::RemapAction::Restart(_) => {
                                let mut app = app_state().lock().unwrap();
                                if !dispatch_k95_remap_start(&mut app) {
                                    app.remap_dispatch_pending = true;
                                }
                            }
                            crate::RemapAction::Stop => {
                                app_state().lock().unwrap().remap_dispatch_pending = false;
                                if let Some(commands) = COMMANDS.get() {
                                    let _ = commands.try_send(worker::Command::K95RemapStop);
                                }
                            }
                            crate::RemapAction::MarkStalled { age, restarting } => {
                                show_status(&format!(
                                    "G-key remap stalled ({}s){}",
                                    age.as_secs(),
                                    if restarting { "; restarting" } else { "" }
                                ));
                            }
                            crate::RemapAction::GiveUp { restarts } => {
                                show_status(&format!("G-key remap stopped after {restarts} restarts"));
                            }
                            crate::RemapAction::AnnouncePermission => {
                                show_status("Accessibility permission is required for G-key remap");
                            }
                            crate::RemapAction::None => {}
                        }
                    }
                }
                {
                    let app = app_state().lock().unwrap();
                    let code = app.remap_projection().status.code();
                    drop(app);
                    if code != LAST_REMAP_CODE.swap(code, std::sync::atomic::Ordering::AcqRel)
                        && self.ivars().current.get() == 3
                    {
                        self.show_page(3);
                        changed = true;
                    }
                }
                if let Some(handle) = PROFILE_PRESSES.get() {
                    let presses = handle.take();
                    if presses > 0 {
                        let mut app = app_state().lock().unwrap();
                        let cycle = app.cycle_k95_profile();
                        seed_from_app(&app);
                        update_profile_label(&app.profile_name);
                        let color = app.keyboard;
                        let path = app.k95_control_path();
                        let candidates = app.k95_scan_candidates();
                        drop(app);
                        if cycle.switched {
                            if let Some(path) = path
                                && let Some(tx) = COMMANDS.get()
                            {
                                let _ = tx.try_send(worker::Command::K95Color {
                                    path,
                                    color,
                                    candidates,
                                });
                            }
                            show_status(&format!("K95 profile: {}", cycle.name));
                        } else {
                            show_status(&format!("K95 profile: {}", cycle.name));
                        }
                        changed = true;
                    }
                }
                let watcher_changed = WATCHER.with(|slot| {
                    let Some(event) = slot
                        .borrow()
                        .as_ref()
                        .and_then(|watcher| watcher.drain())
                    else {
                        return false;
                    };
                    let last = LAST_REFRESH_REQUEST.with(|last| last.get().map(|at| at.elapsed()));
                    let due = refresh_event_due(event, last);
                    if due {
                        LAST_REFRESH_REQUEST.with(|last| {
                            last.set(Some(std::time::Instant::now()));
                        });
                    }
                    due
                });
                if watcher_changed
                    && !REFRESH_IN_FLIGHT.swap(true, std::sync::atomic::Ordering::AcqRel)
                {
                    let Some(tx) = REFRESH_TX.get().cloned() else { return };
                    std::thread::spawn(move || {
                        let inventory = peripheral_host::discover::collect()
                            .map(|raw| peripheral_host::discover::classify(&raw))
                            .unwrap_or_else(|_| peripheral_host::discover::classify(&[]));
                        let _ = tx.send(inventory);
                        REFRESH_IN_FLIGHT.store(false, std::sync::atomic::Ordering::Release);
                    });
                }
                if let Some(receiver) = REFRESH_RX.get()
                    && let Ok(guard) = receiver.lock()
                    && let Ok(inventory) = guard.try_recv()
                {
                    let mut app = app_state().lock().unwrap();
                    let before = app.selected_model();
                    let previous_identity = app.selected.and_then(|index| {
                        app.inventory.devices.get(index).map(|row| row.identity.clone())
                    });
                    let plan = crate::plan_selection(
                        previous_identity.as_deref(),
                        app.remembered_selection.as_deref(),
                        &inventory,
                    );
                    app.apply_inventory_refresh(plan, inventory);
                    seed_from_app(&app);
                    let after = app.selected_model();
                    drop(app);
                    let target = match after {
                        Some(peripheral_core::Model::Sensei310) => 0,
                        Some(peripheral_core::Model::K95Platinum) => 3,
                        None => 5,
                    };
                    if before != after {
                        self.show_page(target);
                    }
                    changed = true;
                }
                if let Some(events) = EVENTS.get()
                    && let Ok(guard) = events.lock()
                    && let Some(receiver) = guard.as_ref()
                {
                    while let Ok(event) = receiver.try_recv() {
                        let mut app = app_state().lock().unwrap();
                        apply_worker_event(&mut app, &event);
                        show_status(&event.message);
                        changed = true;
                    }
                }
                {
                    let mut app = app_state().lock().unwrap();
                    let revision = app.edit_revision;
                    if app.dirty
                        && revision
                            != LAST_AUTOSAVE_REV.load(std::sync::atomic::Ordering::Relaxed)
                    {
                        if let Err(error) = app.autosave_profile() {
                            eprintln!("native ui: autosave failed: {error}");
                            show_status(&error);
                        }
                        LAST_AUTOSAVE_REV.store(revision, std::sync::atomic::Ordering::Relaxed);
                        changed = true;
                    }
                }
                if changed {
                    let app = app_state().lock().unwrap();
                    seed_from_app(&app);
                    drop(app);
                    self.show_page(self.ivars().current.get());
                }
            }

            #[unsafe(method(cycle:))]
            fn cycle(&self, _timer: Option<&NSTimer>) {
                let next = (self.ivars().current.get() + 1) % 6;
                self.show_page(next);
            }
            #[unsafe(method(swatch:))]
            fn swatch_tick(&self, _timer: Option<&NSTimer>) {
                let colors = [[255u8,97,87],[255,171,82],[247,219,105],[120,232,171],[74,199,250],[102,122,255]];
                let next = (self.ivars().swatch.get() + 1) % colors.len();
                self.ivars().swatch.set(next);
                {
                    let mut app = app_state().lock().unwrap();
                    let target = if next.is_multiple_of(2) {
                        crate::MouseLight::Logo
                    } else {
                        crate::MouseLight::Wheel
                    };
                    app.select_mouse_light(target);
                    let color = peripheral_core::Rgb::new(colors[next][0], colors[next][1], colors[next][2]);
                    app.set_color(match target {
                        crate::MouseLight::Logo => crate::ColorTarget::Logo,
                        crate::MouseLight::Wheel => crate::ColorTarget::Wheel,
                    }, color);
                    app.dirty = true;
                    app.edit_revision = app.edit_revision.wrapping_add(1);
                    seed_from_app(&app);
                }
                self.show_page(0);
            }

        }
    );

    impl LayerView {
        fn close_profile_menu(&self) {
            if let Some(menu) = self.ivars().menu.borrow_mut().take() {
                menu.removeFromSuperlayer();
            }
        }

        fn toggle_profile_menu(&self) {
            if let Some(menu) = self.ivars().menu.borrow_mut().take() {
                menu.removeFromSuperlayer();
                return;
            }
            if let Some(menu) = crate::native_ui::build_profile_menu() {
                self.ivars().root.addSublayer(&menu);
                *self.ivars().menu.borrow_mut() = Some(menu);
            }
        }

        pub fn show_profile_menu(&self) {
            self.toggle_profile_menu();
        }

        fn close_save_dialog(&self) {
            *self.ivars().name_label.borrow_mut() = None;
            if let Some(dialog) = self.ivars().dialog.borrow_mut().take() {
                dialog.removeFromSuperlayer();
            }
        }

        fn update_name_label(&self) {
            let text = self.ivars().name_text.borrow().clone();
            if let Some(layer) = self.ivars().name_label.borrow().as_ref() {
                if text.is_empty() {
                    set_text_layer(layer, "Type text…", 15, [130, 130, 136], [31, 31, 35]);
                } else {
                    set_text_layer(layer, &text, 15, [240, 240, 242], [31, 31, 35]);
                }
            }
        }

        fn create_profile_action(&self) {
            let name = self.ivars().name_text.borrow().clone();
            let mut app = app_state().lock().unwrap();
            match app.create_profile_named(&name) {
                Ok(message) => {
                    seed_from_app(&app);
                    update_profile_label(&app.profile_name);
                    show_status(&message);
                }
                Err(error) => show_status(&error),
            }
            drop(app);
            self.close_save_dialog();
            self.show_page(self.ivars().current.get());
        }

        fn show_text_dialog(
            &self,
            title: &str,
            line: &str,
            action_label: &str,
            kind: DialogAction,
            initial: &str,
        ) {
            self.close_profile_menu();
            if self.ivars().dialog.borrow().is_some() {
                return;
            }
            if let Some(dialog) = make_confirm_dialog(title, line, "", action_label) {
                self.ivars().dialog_action.set(kind);
                *self.ivars().name_text.borrow_mut() = initial.to_string();
                let input = objc2_foundation::NSRect::new(
                    objc2_foundation::NSPoint::new(414.0, 344.0),
                    objc2_foundation::NSSize::new(360.0, 26.0),
                );
                add_shape(
                    &dialog,
                    input,
                    &objc2_core_graphics::CGColor::new_srgb(0.12, 0.12, 0.135, 1.0),
                    7.0,
                );
                let display = if initial.is_empty() {
                    "Type text…"
                } else {
                    initial
                };
                let display_color = if initial.is_empty() {
                    [130, 130, 136]
                } else {
                    [240, 240, 242]
                };
                if let Some(label) = make_text_layer(
                    display,
                    15,
                    display_color,
                    [31, 31, 35],
                    objc2_foundation::NSRect::new(
                        objc2_foundation::NSPoint::new(424.0, 347.0),
                        objc2_foundation::NSSize::new(340.0, 20.0),
                    ),
                ) {
                    dialog.addSublayer(&label);
                    *self.ivars().name_label.borrow_mut() = Some(label);
                }
                self.ivars().root.addSublayer(&dialog);
                *self.ivars().dialog.borrow_mut() = Some(dialog);
                if let Some(window) = self.window() {
                    unsafe {
                        let _: bool = objc2::msg_send![&window, makeFirstResponder: self];
                    }
                }
            }
        }

        fn close_device_menu(&self) {
            if let Some(menu) = self.ivars().device_menu.borrow_mut().take() {
                menu.removeFromSuperlayer();
            }
        }

        fn toggle_device_menu(&self) {
            if let Some(menu) = self.ivars().device_menu.borrow_mut().take() {
                menu.removeFromSuperlayer();
                return;
            }
            self.close_profile_menu();
            if let Some(menu) = build_device_menu() {
                self.ivars().root.addSublayer(&menu);
                *self.ivars().device_menu.borrow_mut() = Some(menu);
            }
        }

        pub fn show_device_menu_for_test(&self) {
            self.toggle_device_menu();
        }

        fn show_hex_dialog(&self) {
            let current = self.ivars().current.get();
            let target = {
                let app = app_state().lock().unwrap();
                match current {
                    0 => Some(match app.mouse_light {
                        crate::MouseLight::Logo => crate::ColorTarget::Logo,
                        crate::MouseLight::Wheel => crate::ColorTarget::Wheel,
                    }),
                    4 => Some(crate::ColorTarget::Keyboard),
                    _ => None,
                }
            };
            let Some(target) = target else { return };
            self.ivars().hex_target.set(Some(target));
            let initial = app_state().lock().unwrap().color(target).to_hex();
            self.show_text_dialog(
                "Hex colour",
                "Enter a #RRGGBB value.",
                "Set",
                DialogAction::HexColor,
                &initial,
            );
        }

        fn save_hex_action(&self) {
            let raw = self.ivars().name_text.borrow().clone();
            let Some(colour) = parse_hex_colour(&raw) else {
                show_status("Enter a six-digit hex colour");
                return;
            };
            let Some(target) = self.ivars().hex_target.get() else {
                return;
            };
            let mut app = app_state().lock().unwrap();
            app.set_color(target, colour);
            app.dirty = true;
            app.edit_revision = app.edit_revision.wrapping_add(1);
            seed_from_app(&app);
            show_status(&format!("Colour set to {}", colour.to_hex()));
            drop(app);
            self.close_save_dialog();
            self.show_page(self.ivars().current.get());
        }

        fn show_new_profile_dialog(&self) {
            self.show_text_dialog(
                "New profile",
                "Name this profile for the selected device.",
                "Create",
                DialogAction::NewProfile,
                "New profile",
            );
        }

        fn show_text_macro_dialog(&self) {
            let selected = *GKEY_SELECTED.lock().unwrap();
            let initial = {
                let app = app_state().lock().unwrap();
                match app.gkey_actions.get(selected) {
                    Some(crate::gkey::GAction::Text { text }) => text.clone(),
                    _ => String::new(),
                }
            };
            self.show_text_dialog(
                "Text macro",
                "Text this G-key should send.",
                "Save",
                DialogAction::TextMacro,
                &initial,
            );
        }

        fn show_rename_dialog(&self) {
            let name = app_state().lock().unwrap().profile_name.clone();
            self.show_text_dialog(
                "Rename profile",
                "Enter the new name for this profile.",
                "Rename",
                DialogAction::RenameProfile,
                &name,
            );
        }

        fn save_rename_action(&self) {
            let name = self.ivars().name_text.borrow().clone();
            if name.trim().is_empty() {
                show_status("Enter a profile name");
                return;
            }
            let mut app = app_state().lock().unwrap();
            app.profile_name = name;
            match app.save_profile() {
                Ok(saved) => {
                    update_profile_label(&saved);
                    seed_from_app(&app);
                    show_status(&format!("Renamed profile to {saved}"));
                }
                Err(error) => show_status(&error),
            }
            drop(app);
            self.close_save_dialog();
            self.show_page(self.ivars().current.get());
        }

        fn save_macro_action(&self) {
            let text = self.ivars().name_text.borrow().clone();
            if text.trim().is_empty() {
                show_status("Enter text for the macro");
                return;
            }
            let selected = *GKEY_SELECTED.lock().unwrap();
            let mut app = app_state().lock().unwrap();
            match app.set_gkey_action(selected, crate::gkey::GAction::Text { text: text.clone() }) {
                Ok(()) => {
                    app.request_remap_after_binding_edit();
                    show_status(&format!("G{} text macro saved", selected + 1));
                }
                Err(error) => show_status(&error),
            }
            drop(app);
            self.close_save_dialog();
            self.show_page(3);
        }

        pub fn show_new_profile_confirmation(&self) {
            self.show_new_profile_dialog();
        }

        fn show_save_dialog(&self) {
            self.close_profile_menu();
            if self.ivars().dialog.borrow().is_some() {
                return;
            }
            if let Some(dialog) = make_save_dialog() {
                self.ivars().dialog_action.set(DialogAction::SaveMouse);
                self.ivars().root.addSublayer(&dialog);
                *self.ivars().dialog.borrow_mut() = Some(dialog);
            }
        }

        fn show_delete_dialog(&self) {
            self.close_profile_menu();
            if self.ivars().dialog.borrow().is_some() {
                return;
            }
            let name = app_state().lock().unwrap().profile_name.clone();
            if let Some(dialog) = make_delete_dialog(&name) {
                self.ivars().dialog_action.set(DialogAction::DeleteProfile);
                self.ivars().root.addSublayer(&dialog);
                *self.ivars().dialog.borrow_mut() = Some(dialog);
            }
        }

        pub fn show_save_confirmation(&self) {
            self.show_save_dialog();
        }

        pub fn show_delete_confirmation(&self) {
            self.show_delete_dialog();
        }

        fn show_now(&self) {
            let app = objc2_app_kit::NSApplication::sharedApplication(self.mtm());
            app.unhide(None);
            app.activate();
            if let Some(window) = self.window() {
                if window.isMiniaturized() {
                    window.deminiaturize(None);
                }
                window.makeKeyAndOrderFront(None);
            }
        }

        fn close_now(&self) {
            objc2_app_kit::NSApplication::sharedApplication(self.mtm()).terminate(None);
        }

        fn minimize_now(&self) {
            let app = objc2_app_kit::NSApplication::sharedApplication(self.mtm());
            app.setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Regular);
            self.ivars()
                .minimize_started
                .set(Some(std::time::Instant::now()));
            self.ivars().minimize_seen.set(false);
            if self.ivars().borderless.get() {
                if let Some(window) = self.window() {
                    window.orderOut(None);
                }
            } else if let Some(window) = self.window() {
                window.miniaturize(None);
            }
        }

        fn zoom_now(&self) {
            if let Some(window) = self.window() {
                window.zoom(None);
            }
        }

        fn focus_for_keyboard(&self) {
            let app = objc2_app_kit::NSApplication::sharedApplication(self.mtm());
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
            if let Some(window) = self.window() {
                window.makeKeyAndOrderFront(None);
                window.makeKeyWindow();
                let ok: bool = unsafe { objc2::msg_send![&window, makeFirstResponder: self] };
                if std::env::var_os("REBIND_BUTTON_CAPTURE").is_some() {
                    eprintln!(
                        "native ui: capture key={} responder={ok}",
                        window.isKeyWindow()
                    );
                } else if !ok {
                    eprintln!("native ui: keyboard capture could not become first responder");
                }
            }
        }

        fn stop_button_capture(&self) {
            self.ivars().button_capture.set(false);
            if let Some(panel) = self.ivars().capture_panel.borrow_mut().take() {
                panel.removeFromSuperlayer();
            }
        }

        fn finish_gkey_capture(&self, modifiers: u8, usage: u16) {
            let action = if modifiers == 0 {
                crate::gkey::GAction::Key { usage }
            } else {
                crate::gkey::GAction::Chord { modifiers, usage }
            };
            let selected = *GKEY_SELECTED.lock().unwrap();
            let mut app = app_state().lock().unwrap();
            match app.set_gkey_action(selected, action.clone()) {
                Ok(()) => {
                    app.request_remap_after_binding_edit();
                    show_status(&format!("G{} bound to {}", selected + 1, action.label()));
                }
                Err(error) => show_status(&error),
            }
            drop(app);
            self.stop_button_capture();
            self.show_page(3);
        }

        fn start_button_capture(&self) {
            self.start_button_capture_with_message("Press a key or mouse button — Esc to cancel");
        }

        fn start_button_capture_with_message(&self, message: &str) {
            if self.ivars().button_capture.get() {
                return;
            }
            self.ivars().button_capture.set(true);
            if let Some(panel) = make_capture_panel(message) {
                self.ivars().root.addSublayer(&panel);
                *self.ivars().capture_panel.borrow_mut() = Some(panel);
            }
            self.focus_for_keyboard();
        }

        fn finish_button_capture(&self, action: peripheral_core::sensei::ButtonAction) {
            let selected = BUTTONS.lock().unwrap().selected;
            {
                let mut app = app_state().lock().unwrap();
                let _ = app.set_button_action(selected, action);
                app.dirty = true;
                app.edit_revision = app.edit_revision.wrapping_add(1);
                seed_from_app(&app);
            }
            self.stop_button_capture();
            show_status(&format!("Bound to {}", action_name(action)));
            self.show_page(2);
        }

        pub fn start_button_capture_for_test(&self) {
            self.start_button_capture();
        }

        pub fn set_borderless(&self, borderless: bool) {
            self.ivars().borderless.set(borderless);
        }

        pub fn show_text_macro_confirmation(&self) {
            self.show_text_macro_dialog();
        }

        pub fn show_rename_confirmation(&self) {
            self.show_rename_dialog();
        }

        pub fn show_hex_confirmation(&self) {
            self.show_hex_dialog();
        }

        fn close_permissions(&self) {
            if let Some(dialog) = self.ivars().permissions_dialog.borrow_mut().take() {
                dialog.removeFromSuperlayer();
            }
        }

        fn open_permissions(&self) {
            self.close_permissions();
            if let Some(dialog) = make_permissions_dialog() {
                self.ivars().root.addSublayer(&dialog);
                *self.ivars().permissions_dialog.borrow_mut() = Some(dialog);
            }
        }

        fn close_button_map(&self) {
            if let Some(dialog) = self.ivars().button_map_dialog.borrow_mut().take() {
                dialog.removeFromSuperlayer();
            }
        }

        fn open_button_map(&self) {
            self.close_button_map();
            if let Some(dialog) = make_button_map_dialog() {
                self.ivars().root.addSublayer(&dialog);
                *self.ivars().button_map_dialog.borrow_mut() = Some(dialog);
            }
        }

        fn close_k95_key_dialog(&self) {
            if let Some(dialog) = self.ivars().k95_key_dialog.borrow_mut().take() {
                dialog.removeFromSuperlayer();
            }
        }

        fn open_k95_key_dialog(&self, label: &str, usage: u16) {
            self.close_k95_key_dialog();
            *self.ivars().k95_selected_label.borrow_mut() = label.to_string();
            self.ivars().k95_selected_usage.set(usage);
            if let Some(dialog) = make_k95_key_dialog(label, usage) {
                self.ivars().root.addSublayer(&dialog);
                *self.ivars().k95_key_dialog.borrow_mut() = Some(dialog);
            }
        }

        pub fn show_k95_key_dialog_for_test(&self) {
            self.open_k95_key_dialog("A", 4);
        }

        fn close_k95_mappings(&self) {
            if let Some(dialog) = self.ivars().k95_mappings_dialog.borrow_mut().take() {
                dialog.removeFromSuperlayer();
            }
        }

        fn show_k95_mappings(&self) {
            self.close_k95_mappings();
            if let Some(dialog) = make_k95_mappings_dialog() {
                self.ivars().root.addSublayer(&dialog);
                *self.ivars().k95_mappings_dialog.borrow_mut() = Some(dialog);
            }
        }

        pub fn show_k95_mappings_for_test(&self) {
            self.show_k95_mappings();
        }

        fn start_k95_bind_capture(&self) {
            self.ivars().k95_stage.set(1);
            self.ivars().k95_source.set(0);
            self.start_button_capture_with_message("Press the source key — Esc to cancel");
            show_status("Press the source key to bind on the K95");
        }

        fn dispatch_k95_map(&self, dst: u16) {
            let Some(commands) = COMMANDS.get() else {
                return;
            };
            let src = u32::from(self.ivars().k95_source.get());
            let dst = u32::from(dst);
            let mut app = app_state().lock().unwrap();
            match commands.try_send(worker::Command::K95Map { src, dst }) {
                Ok(()) => {
                    app.busy = true;
                    show_status("Binding K95 key on the host…");
                }
                Err(error) => show_status(&error.to_string()),
            }
            drop(app);
            self.ivars().k95_stage.set(0);
            self.stop_button_capture();
        }

        fn start_k95_destination_capture(&self, label: &str, usage: u16) {
            self.ivars().k95_stage.set(2);
            self.ivars().k95_source.set(usage);
            self.start_button_capture_with_message(&format!(
                "Press the destination key for {label} — Esc to cancel"
            ));
            show_status(&format!("Press the destination key for {label}"));
        }

        fn close_other_dialog(&self) {
            if let Some(dialog) = self.ivars().other_dialog.borrow_mut().take() {
                dialog.removeFromSuperlayer();
            }
        }

        fn show_other_dialog(&self) {
            self.close_other_dialog();
            let label = self.ivars().other_label.borrow().clone();
            let summary = self
                .ivars()
                .other_target
                .borrow()
                .as_ref()
                .and_then(|target| peripheral_host::hostkeymap::read_for(target).ok())
                .map(|mappings| {
                    if mappings.is_empty() {
                        "No mappings owned by this app.".to_string()
                    } else {
                        format!("{} mapping(s) owned by this app.", mappings.len())
                    }
                })
                .unwrap_or_else(|| "No mappings owned by this app.".to_string());
            if let Some(dialog) = make_other_dialog(&label, &summary) {
                self.ivars().root.addSublayer(&dialog);
                *self.ivars().other_dialog.borrow_mut() = Some(dialog);
            }
        }

        pub fn show_other_dialog_for_test(&self) {
            self.ivars()
                .other_target
                .borrow_mut()
                .replace(peripheral_host::HostTarget::new(0x1234, 0x5678));
            *self.ivars().other_label.borrow_mut() = "Test keyboard".to_string();
            self.show_other_dialog();
        }

        fn start_other_capture(&self) {
            self.ivars().other_stage.set(1);
            self.ivars().other_source.set(0);
            self.start_button_capture_with_message("Press the source key — Esc to cancel");
            show_status("Press the source key to remap");
        }

        fn dispatch_host_map(&self, dst: u16) {
            let target = self.ivars().other_target.borrow().clone();
            let Some(target) = target else { return };
            let Some(commands) = COMMANDS.get() else {
                return;
            };
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            if let Some(slot) = HOST_REPLIES.get() {
                *slot.lock().unwrap() = Some(reply_rx);
            } else {
                let _ = HOST_REPLIES.set(std::sync::Mutex::new(Some(reply_rx)));
            }
            match commands.try_send(worker::Command::HostMap {
                target,
                src: u32::from(self.ivars().other_source.get()),
                dst: u32::from(dst),
                reply: reply_tx,
            }) {
                Ok(()) => show_status("Queued host key remap…"),
                Err(error) => show_status(&error.to_string()),
            }
            self.ivars().other_stage.set(0);
            self.stop_button_capture();
        }

        fn dispatch_host_clear(&self) {
            let target = self.ivars().other_target.borrow().clone();
            let Some(target) = target else { return };
            let Some(commands) = COMMANDS.get() else {
                return;
            };
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            if let Some(slot) = HOST_REPLIES.get() {
                *slot.lock().unwrap() = Some(reply_rx);
            } else {
                let _ = HOST_REPLIES.set(std::sync::Mutex::new(Some(reply_rx)));
            }
            match commands.try_send(worker::Command::HostClear {
                target,
                src: None,
                reply: reply_tx,
            }) {
                Ok(()) => show_status("Restoring host mappings…"),
                Err(error) => show_status(&error.to_string()),
            }
        }

        pub fn install_status(&self) {
            if let Some(panel) = make_status_panel() {
                self.ivars().root.addSublayer(&panel);
            }
        }

        fn bring_overlays_forward(&self) {
            if let Some(panel) = STATUS_PANEL.with(|slot| slot.borrow().clone()) {
                self.ivars().root.addSublayer(&panel);
            }
            if let Some(menu) = self.ivars().device_menu.borrow().as_ref() {
                self.ivars().root.addSublayer(menu);
            }
            if let Some(menu) = self.ivars().menu.borrow().as_ref() {
                self.ivars().root.addSublayer(menu);
            }
            if let Some(dialog) = self.ivars().dialog.borrow().as_ref() {
                self.ivars().root.addSublayer(dialog);
            }
            if let Some(dialog) = self.ivars().permissions_dialog.borrow().as_ref() {
                self.ivars().root.addSublayer(dialog);
            }
            if let Some(dialog) = self.ivars().button_map_dialog.borrow().as_ref() {
                self.ivars().root.addSublayer(dialog);
            }
            if let Some(dialog) = self.ivars().k95_key_dialog.borrow().as_ref() {
                self.ivars().root.addSublayer(dialog);
            }
            if let Some(dialog) = self.ivars().k95_mappings_dialog.borrow().as_ref() {
                self.ivars().root.addSublayer(dialog);
            }
            if let Some(dialog) = self.ivars().other_dialog.borrow().as_ref() {
                self.ivars().root.addSublayer(dialog);
            }
            if let Some(panel) = self.ivars().capture_panel.borrow().as_ref() {
                self.ivars().root.addSublayer(panel);
            }
        }

        pub fn new(
            mtm: MainThreadMarker,
            frame: NSRect,
            root: Retained<CALayer>,
            initial_page: usize,
        ) -> Retained<Self> {
            let view = Self::alloc(mtm).set_ivars(LayerIvars {
                root,
                current: Cell::new(0),
                swatch: Cell::new(0),
                page: RefCell::new(None),
                menu: RefCell::new(None),
                dialog: RefCell::new(None),
                dialog_action: Cell::new(DialogAction::SaveMouse),
                device_menu: RefCell::new(None),
                name_text: RefCell::new(String::new()),
                name_label: RefCell::new(None),
                hex_target: Cell::new(None),
                button_capture: Cell::new(false),
                capture_panel: RefCell::new(None),
                other_target: RefCell::new(None),
                other_label: RefCell::new(String::new()),
                other_stage: Cell::new(0),
                other_source: Cell::new(0),
                other_dialog: RefCell::new(None),
                k95_mappings_dialog: RefCell::new(None),
                k95_stage: Cell::new(0),
                k95_source: Cell::new(0),
                k95_key_dialog: RefCell::new(None),
                button_map_dialog: RefCell::new(None),
                permissions_dialog: RefCell::new(None),
                drag_field: Cell::new(false),
                last_drag: Cell::new(None),
                borderless: Cell::new(false),
                window_drag: Cell::new(false),
                drag_anchor: Cell::new(None),
                minimize_started: Cell::new(None),
                minimize_seen: Cell::new(false),
                k95_selected_label: RefCell::new(String::new()),
                k95_selected_usage: Cell::new(0),
            });
            let view: Retained<Self> = unsafe { msg_send![super(view), initWithFrame: frame] };
            view.setWantsLayer(true);
            view.setLayer(Some(&view.ivars().root));
            view.show_page(initial_page);
            view
        }

        pub fn show_page(&self, page: usize) {
            if page > 5 {
                return;
            }
            objc2::rc::autoreleasepool(|_| {
                CATransaction::begin();
                CATransaction::setDisableActions(true);
                if let Some(old) = self.ivars().page.borrow_mut().take() {
                    old.removeFromSuperlayer();
                }
                if let Some(layer) = build_page(page) {
                    self.ivars().root.insertSublayer_atIndex(&layer, 0);
                    *self.ivars().page.borrow_mut() = Some(layer);
                    self.ivars().current.set(page);
                    self.bring_overlays_forward();
                }
                CATransaction::commit();
            });
            if !self.ivars().drag_field.get() {
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    relieve_memory();
                });
            }
        }

        pub fn start_cycle(&self) -> Retained<NSTimer> {
            let interval = std::env::var("REBIND_CYCLE_INTERVAL")
                .ok()
                .and_then(|value| value.parse::<f64>().ok())
                .unwrap_or(2.0);
            unsafe {
                msg_send![
                    objc2::class!(NSTimer),
                    scheduledTimerWithTimeInterval: interval,
                    target: self,
                    selector: objc2::sel!(cycle:),
                    userInfo: None::<&objc2::runtime::AnyObject>,
                    repeats: true
                ]
            }
        }

        pub fn start_k95_cycle(&self) -> Retained<NSTimer> {
            unsafe {
                msg_send![
                    objc2::class!(NSTimer),
                    scheduledTimerWithTimeInterval: 0.5,
                    target: self,
                    selector: objc2::sel!(k95:),
                    userInfo: None::<&objc2::runtime::AnyObject>,
                    repeats: true
                ]
            }
        }

        pub fn start_buttons_cycle(&self) -> Retained<NSTimer> {
            unsafe {
                msg_send![
                    objc2::class!(NSTimer),
                    scheduledTimerWithTimeInterval: 0.5,
                    target: self,
                    selector: objc2::sel!(buttons:),
                    userInfo: None::<&objc2::runtime::AnyObject>,
                    repeats: true
                ]
            }
        }

        pub fn start_dpi_cycle(&self) -> Retained<NSTimer> {
            unsafe {
                msg_send![
                    objc2::class!(NSTimer),
                    scheduledTimerWithTimeInterval: 0.5,
                    target: self,
                    selector: objc2::sel!(dpi:),
                    userInfo: None::<&objc2::runtime::AnyObject>,
                    repeats: true
                ]
            }
        }

        pub fn start_tick(&self) -> Retained<NSTimer> {
            let interval = std::env::var("REBIND_TICK_INTERVAL")
                .ok()
                .and_then(|value| value.parse::<f64>().ok())
                .filter(|value| *value >= 0.001)
                .unwrap_or(0.2);
            unsafe {
                msg_send![
                    objc2::class!(NSTimer),
                    scheduledTimerWithTimeInterval: interval,
                    target: self,
                    selector: objc2::sel!(tick:),
                    userInfo: None::<&objc2::runtime::AnyObject>,
                    repeats: true
                ]
            }
        }

        pub fn start_swatch_cycle(&self) -> Retained<NSTimer> {
            unsafe {
                msg_send![
                    objc2::class!(NSTimer),
                    scheduledTimerWithTimeInterval: 0.5,
                    target: self,
                    selector: objc2::sel!(swatch:),
                    userInfo: None::<&objc2::runtime::AnyObject>,
                    repeats: true
                ]
            }
        }
    }

    pub fn ns_view(view: &LayerView) -> &NSView {
        view
    }

    pub fn remember_window(window: Retained<NSWindow>) {
        MAIN_WINDOW.with(|slot| *slot.borrow_mut() = Some(window));
    }

    pub fn install_delegate(view: &LayerView) {
        let app = objc2_app_kit::NSApplication::sharedApplication(view.mtm());
        let delegate: &ProtocolObject<dyn NSApplicationDelegate> = ProtocolObject::from_ref(view);
        app.setDelegate(Some(delegate));
    }

    unsafe impl objc2::runtime::NSObjectProtocol for LayerView {}
    unsafe impl NSApplicationDelegate for LayerView {}
}

#[cfg(target_os = "macos")]
static ASSET_ROOT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
static ART_ROOT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
fn asset_root() -> &'static std::path::Path {
    ASSET_ROOT
        .get()
        .expect("native UI asset root initialized")
        .as_path()
}

#[cfg(target_os = "macos")]
fn image_path(name: &str) -> String {
    asset_root()
        .join("dlist")
        .join(format!("{name}.png"))
        .display()
        .to_string()
}
#[cfg(target_os = "macos")]
fn art_root() -> &'static std::path::Path {
    ART_ROOT
        .get()
        .expect("native UI art root initialized")
        .as_path()
}

#[cfg(target_os = "macos")]
fn art_path(name: &str) -> String {
    art_root()
        .join("mouse")
        .join(format!("{name}.png"))
        .display()
        .to_string()
}
#[cfg(target_os = "macos")]
fn keyboard_path(name: &str) -> String {
    art_root()
        .join("keyboard")
        .join(format!("{name}.png"))
        .display()
        .to_string()
}

#[cfg(target_os = "macos")]
fn initialize_assets() {
    use std::path::PathBuf;

    if let Some(dir) = std::env::var_os("REBIND_ASSET_DIR") {
        let path = PathBuf::from(dir);
        eprintln!("native ui assets: {}", path.display());
        let _ = ART_ROOT.set(path.clone());
        let _ = ASSET_ROOT.set(path);
        return;
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(macos) = exe.parent()
    {
        let candidate = macos.join("..").join("Resources").join("native");
        if candidate.is_dir() {
            eprintln!("native ui assets: {}", candidate.display());
            let _ = ART_ROOT.set(candidate.clone());
            let _ = ASSET_ROOT.set(candidate);
            return;
        }
    }
    let source = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/native"));
    let source_art = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/ui"));
    eprintln!("native ui assets: {}", source.display());
    let _ = ART_ROOT.set(source_art);
    let _ = ASSET_ROOT.set(source);
}

#[cfg(target_os = "macos")]
fn load_image(
    path: &str,
) -> Option<objc2_core_foundation::CFRetained<objc2_core_graphics::CGImage>> {
    let bytes = std::fs::read(path).ok()?;
    cg_from_bytes(&bytes)
}

#[cfg(target_os = "macos")]
fn cg_from_rgba(
    image: &image::RgbaImage,
) -> Option<objc2_core_foundation::CFRetained<objc2_core_graphics::CGImage>> {
    use objc2_core_foundation::CFData;
    use objc2_core_graphics::kCGColorSpaceSRGB;
    use objc2_core_graphics::{
        CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
        CGImageAlphaInfo,
    };

    let (width, height) = image.dimensions();
    let data = CFData::from_bytes(image.as_raw());
    let provider = CGDataProvider::with_cf_data(Some(&data))?;
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    unsafe {
        CGImage::new(
            width as usize,
            height as usize,
            8,
            32,
            width as usize * 4,
            Some(&space),
            CGBitmapInfo(CGImageAlphaInfo::PremultipliedLast.0),
            Some(&provider),
            std::ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
}

#[cfg(target_os = "macos")]
fn cg_from_bytes(
    bytes: &[u8],
) -> Option<objc2_core_foundation::CFRetained<objc2_core_graphics::CGImage>> {
    use objc2::AnyThread;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSImage, NSImageCacheMode};
    use objc2_foundation::{NSData, NSPoint, NSRect};

    let data = NSData::with_bytes(bytes);
    let image = NSImage::initWithData(NSImage::alloc(), &data)?;
    image.setCacheMode(NSImageCacheMode::Never);
    let mut rect = NSRect::new(NSPoint::new(0.0, 0.0), image.size());
    let image = unsafe { image.CGImageForProposedRect_context_hints(&mut rect, None, None) }?;
    let raw = Retained::into_raw(image);
    Some(unsafe {
        objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new_unchecked(raw))
    })
}

#[cfg(target_os = "macos")]
fn text_width(text: &str, size: u32) -> u32 {
    let atlas = match size {
        0..=13 => atlas13(),
        14 => atlas14(),
        15..=16 => atlas15(),
        22..=40 => atlas30(),
        _ => atlas52(),
    };
    atlas.width(text)
}

#[cfg(target_os = "macos")]
fn add_centered_text_label(
    parent: &objc2_quartz_core::CALayer,
    text: &str,
    size: u32,
    color: [u8; 3],
    background: [u8; 3],
    rect: objc2_foundation::NSRect,
) -> bool {
    let width = f64::from(text_width(text, size));
    let x = rect.origin.x + (rect.size.width - width).max(0.0) / 2.0;
    add_text_label(
        parent,
        text,
        size,
        color,
        background,
        objc2_foundation::NSRect::new(
            objc2_foundation::NSPoint::new(x, rect.origin.y),
            objc2_foundation::NSSize::new(rect.size.width, rect.size.height),
        ),
    )
}

#[cfg(target_os = "macos")]
fn text_image(
    text: &str,
    size: u32,
    color: [u8; 3],
    background: [u8; 3],
    width: u32,
    height: u32,
) -> Option<objc2_core_foundation::CFRetained<objc2_core_graphics::CGImage>> {
    let atlas = match size {
        0..=13 => atlas13(),
        14 => atlas14(),
        15..=16 => atlas15(),
        22..=40 => atlas30(),
        _ => atlas52(),
    };
    let top = ((height as i32 - atlas.height() as i32) / 2).max(0);
    let _ = background;
    let image = atlas.draw_transparent(text, color, top, width.max(1), height.max(1));
    cg_from_rgba(&image)
}

#[cfg(target_os = "macos")]
fn make_text_layer(
    text: &str,
    size: u32,
    color: [u8; 3],
    background: [u8; 3],
    rect: objc2_foundation::NSRect,
) -> Option<objc2::rc::Retained<objc2_quartz_core::CALayer>> {
    let image_width = (rect.size.width as u32)
        .min(text_width(text, size).saturating_add(4))
        .max(1);
    let cg = text_image(
        text,
        size,
        color,
        background,
        image_width,
        rect.size.height as u32,
    )?;
    let layer = objc2_quartz_core::CALayer::new();
    let mut frame = rect;
    frame.size.width = f64::from(image_width);
    layer.setFrame(frame);
    layer.setContentsGravity(unsafe { objc2_quartz_core::kCAGravityResize });
    unsafe {
        let _: () = objc2::msg_send![&layer, setContents: &*cg];
    };
    Some(layer)
}

#[cfg(target_os = "macos")]
fn set_text_layer(
    layer: &objc2_quartz_core::CALayer,
    text: &str,
    size: u32,
    color: [u8; 3],
    background: [u8; 3],
) -> bool {
    let frame = layer.frame();
    let Some(cg) = text_image(
        text,
        size,
        color,
        background,
        frame.size.width as u32,
        frame.size.height as u32,
    ) else {
        return false;
    };
    unsafe {
        let _: () = objc2::msg_send![layer, setContents: &*cg];
    };
    true
}

#[cfg(target_os = "macos")]
fn add_text_label(
    parent: &objc2_quartz_core::CALayer,
    text: &str,
    size: u32,
    color: [u8; 3],
    background: [u8; 3],
    rect: objc2_foundation::NSRect,
) -> bool {
    let Some(layer) = make_text_layer(text, size, color, background, rect) else {
        return false;
    };
    parent.addSublayer(&layer);
    true
}

#[cfg(target_os = "macos")]
thread_local! {
    static LAST_RELIEF: std::cell::RefCell<Option<std::time::Instant>> =
        const { std::cell::RefCell::new(None) };
}

thread_local! {
    static PROFILE_LAYER: std::cell::RefCell<Option<objc2::rc::Retained<objc2_quartz_core::CALayer>>> =
        const { std::cell::RefCell::new(None) };
    static PROFILE_ICON: std::cell::RefCell<Option<objc2::rc::Retained<objc2_quartz_core::CALayer>>> =
        const { std::cell::RefCell::new(None) };
    static DEVICE_LABEL: std::cell::RefCell<Option<objc2::rc::Retained<objc2_quartz_core::CALayer>>> =
        const { std::cell::RefCell::new(None) };
    static DEVICE_CHEVRON: std::cell::RefCell<Option<objc2::rc::Retained<objc2_quartz_core::CALayer>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(target_os = "macos")]
fn update_device_label(model: peripheral_core::Model) {
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    let name = model.display_name();
    let width = f64::from(text_width(name, 15));
    DEVICE_LABEL.with(|slot| {
        if let Some(layer) = slot.borrow().as_ref() {
            layer.setFrame(NSRect::new(
                NSPoint::new(434.0, 43.0),
                NSSize::new(width + 2.0, 22.0),
            ));
            set_text_layer(layer, name, 15, [220, 220, 225], [11, 12, 14]);
        }
    });
    DEVICE_CHEVRON.with(|slot| {
        if let Some(layer) = slot.borrow().as_ref() {
            layer.setFrame(NSRect::new(
                NSPoint::new(434.0 + width + 20.0, 51.0),
                NSSize::new(14.0, 9.0),
            ));
        }
    });
}

#[cfg(target_os = "macos")]
fn position_profile_group() {
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    let name = PROFILE_NAME.lock().unwrap().clone();
    let width = f64::from(text_width(&name, 15));
    let name_x = 1158.0 - width;
    let icon_x = name_x - 26.0;
    PROFILE_ICON.with(|slot| {
        if let Some(icon) = slot.borrow().as_ref() {
            icon.setFrame(NSRect::new(
                NSPoint::new(icon_x, 45.0),
                NSSize::new(18.0, 18.0),
            ));
        }
    });
    PROFILE_LAYER.with(|slot| {
        if let Some(layer) = slot.borrow().as_ref() {
            layer.setFrame(NSRect::new(
                NSPoint::new(name_x, 43.0),
                NSSize::new(width + 2.0, 22.0),
            ));
            set_text_layer(layer, &name, 15, [240, 240, 242], [11, 12, 14]);
        }
    });
}

#[cfg(target_os = "macos")]
fn update_profile_label(name: &str) {
    *PROFILE_NAME.lock().unwrap() = name.to_string();
    position_profile_group();
}

#[cfg(target_os = "macos")]
fn add_palette(layer: &objc2_quartz_core::CALayer, model: peripheral_core::Model) {
    use objc2_core_graphics::CGColor;
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    let colors = app_state().lock().unwrap().profiles.palette(model).to_vec();
    for (index, color) in colors.iter().take(10).enumerate() {
        let x = 784.0 + index as f64 * 37.0;
        let c = CGColor::new_srgb(
            f64::from(color.r) / 255.0,
            f64::from(color.g) / 255.0,
            f64::from(color.b) / 255.0,
            1.0,
        );
        add_shape(
            layer,
            NSRect::new(NSPoint::new(x, 620.0), NSSize::new(30.0, 30.0)),
            &c,
            15.0,
        );
    }
    if colors.len() < 10 {
        let x = 784.0 + colors.len() as f64 * 37.0;
        let c = CGColor::new_srgb(0.08, 0.08, 0.09, 1.0);
        add_shape(
            layer,
            NSRect::new(NSPoint::new(x, 620.0), NSSize::new(30.0, 30.0)),
            &c,
            15.0,
        );
        let ink = CGColor::new_srgb(0.65, 0.65, 0.68, 1.0);
        add_shape(
            layer,
            NSRect::new(NSPoint::new(x + 9.0, 634.0), NSSize::new(12.0, 2.0)),
            &ink,
            1.0,
        );
        add_shape(
            layer,
            NSRect::new(NSPoint::new(x + 14.0, 629.0), NSSize::new(2.0, 12.0)),
            &ink,
            1.0,
        );
    }
}

#[cfg(target_os = "macos")]
fn add_shape(
    parent: &objc2_quartz_core::CALayer,
    rect: objc2_foundation::NSRect,
    color: &objc2_core_graphics::CGColor,
    radius: f64,
) {
    let layer = objc2_quartz_core::CALayer::new();
    layer.setFrame(rect);
    layer.setBackgroundColor(Some(color));
    layer.setCornerRadius(radius);
    parent.addSublayer(&layer);
}

#[cfg(target_os = "macos")]
fn add_image(
    parent: &objc2_quartz_core::CALayer,
    path: &str,
    rect: objc2_foundation::NSRect,
) -> bool {
    let Some(cg) = load_image(path) else {
        return false;
    };
    let layer = objc2_quartz_core::CALayer::new();
    layer.setFrame(rect);
    layer.setContentsGravity(unsafe { objc2_quartz_core::kCAGravityResize });
    unsafe {
        let _: () = objc2::msg_send![&layer, setContents: &*cg];
    };
    parent.addSublayer(&layer);
    true
}

#[cfg(target_os = "macos")]
fn shared_root() -> objc2::rc::Retained<objc2_quartz_core::CALayer> {
    use objc2_core_graphics::CGColor;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    let color = |r: f64, g: f64, b: f64, a: f64| CGColor::new_srgb(r, g, b, a);
    let root = CALayer::new();
    root.setFrame(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(1200.0, 760.0),
    ));
    let chrome = CALayer::new();
    chrome.setFrame(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(1200.0, 760.0),
    ));
    chrome.setGeometryFlipped(true);
    root.addSublayer(&chrome);
    add_image(
        &chrome,
        &image_path("brand-logo"),
        NSRect::new(NSPoint::new(38.0, 38.0), NSSize::new(24.0, 24.0)),
    );
    add_image(
        &chrome,
        &image_path("brand"),
        NSRect::new(NSPoint::new(66.0, 38.0), NSSize::new(120.0, 32.0)),
    );
    let initial_model = app_state()
        .lock()
        .unwrap()
        .selected_model()
        .unwrap_or(peripheral_core::Model::Sensei310);
    let device_name = initial_model.display_name();
    let device_width = f64::from(text_width(device_name, 15));
    if let Some(layer) = make_text_layer(
        device_name,
        15,
        [220, 220, 225],
        [11, 12, 14],
        NSRect::new(
            NSPoint::new(434.0, 43.0),
            NSSize::new(device_width + 2.0, 22.0),
        ),
    ) {
        DEVICE_LABEL.with(|slot| *slot.borrow_mut() = Some(layer.clone()));
        chrome.addSublayer(&layer);
    }
    if let Some(image) = load_image(&image_path("chevron-down")) {
        let chevron = CALayer::new();
        chevron.setFrame(NSRect::new(
            NSPoint::new(434.0 + device_width + 20.0, 51.0),
            NSSize::new(14.0, 9.0),
        ));
        unsafe {
            let _: () = objc2::msg_send![&chevron, setContents: &*image];
        }
        chrome.addSublayer(&chevron);
        DEVICE_CHEVRON.with(|slot| *slot.borrow_mut() = Some(chevron));
    }
    let profile = PROFILE_NAME.lock().unwrap().clone();
    let profile_width = f64::from(text_width(&profile, 15));
    let name_x = 1158.0 - profile_width;
    if let Some(image) = load_image(&image_path("profile-icon")) {
        let icon = CALayer::new();
        icon.setFrame(NSRect::new(
            NSPoint::new(name_x - 26.0, 45.0),
            NSSize::new(18.0, 18.0),
        ));
        unsafe {
            let _: () = objc2::msg_send![&icon, setContents: &*image];
        }
        chrome.addSublayer(&icon);
        PROFILE_ICON.with(|slot| *slot.borrow_mut() = Some(icon));
    }
    if let Some(layer) = make_text_layer(
        &profile,
        15,
        [240, 240, 242],
        [11, 12, 14],
        NSRect::new(
            NSPoint::new(name_x, 43.0),
            NSSize::new(profile_width + 2.0, 22.0),
        ),
    ) {
        PROFILE_LAYER.with(|slot| *slot.borrow_mut() = Some(layer.clone()));
        chrome.addSublayer(&layer);
    }
    add_image(
        &chrome,
        &image_path("chevron-down"),
        NSRect::new(NSPoint::new(1166.0, 50.0), NSSize::new(14.0, 9.0)),
    );
    add_shape(
        &chrome,
        NSRect::new(NSPoint::new(1050.0, 700.0), NSSize::new(110.0, 44.0)),
        &color(0.94, 0.94, 0.95, 1.0),
        22.0,
    );
    add_centered_text_label(
        &chrome,
        "Undo",
        14,
        [150, 150, 156],
        [11, 12, 14],
        NSRect::new(NSPoint::new(970.0, 700.0), NSSize::new(50.0, 44.0)),
    );
    add_centered_text_label(
        &chrome,
        "Apply",
        14,
        [10, 10, 12],
        [240, 240, 242],
        NSRect::new(NSPoint::new(1050.0, 700.0), NSSize::new(110.0, 44.0)),
    );
    add_shape(
        &chrome,
        NSRect::new(NSPoint::new(0.0, 676.0), NSSize::new(1200.0, 1.0)),
        &color(1.0, 1.0, 1.0, 0.08),
        0.0,
    );
    if std::env::var_os("REBIND_TITLED").is_none() {
        for (x, red, green, blue) in [
            (14.0, 1.0, 0.37, 0.34),
            (34.0, 1.0, 0.74, 0.18),
            (54.0, 0.16, 0.78, 0.25),
        ] {
            add_shape(
                &chrome,
                NSRect::new(NSPoint::new(x, 10.0), NSSize::new(12.0, 12.0)),
                &color(red, green, blue, 1.0),
                6.0,
            );
        }
    }
    root
}

#[cfg(target_os = "macos")]
fn tinted_mask(
    path: &str,
    color: [u8; 3],
) -> Option<objc2_core_foundation::CFRetained<objc2_core_graphics::CGImage>> {
    let mask = image::open(path).ok()?.to_rgba8();
    let (width, height) = mask.dimensions();
    let mut tinted = image::RgbaImage::new(width, height);
    for (px, py, pixel) in mask.enumerate_pixels() {
        let alpha = u16::from(pixel[3]);
        tinted.put_pixel(
            px,
            py,
            image::Rgba([
                (u16::from(color[0]) * alpha / 255) as u8,
                (u16::from(color[1]) * alpha / 255) as u8,
                (u16::from(color[2]) * alpha / 255) as u8,
                pixel[3],
            ]),
        );
    }
    cg_from_rgba(&tinted)
}

#[cfg(target_os = "macos")]
fn add_mouse_art(layer: &objc2_quartz_core::CALayer) {
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    add_image(
        layer,
        &art_path("body-140"),
        NSRect::new(NSPoint::new(199.5, 152.0), NSSize::new(345.0, 456.0)),
    );
    let light = *LIGHT.lock().unwrap();
    let dim = |colour: [u8; 3]| {
        if light.enabled {
            colour
        } else {
            [colour[0] / 8 + 16, colour[1] / 8 + 16, colour[2] / 8 + 16]
        }
    };
    let wheel = dim(light.wheel);
    let logo = dim(light.logo);
    for (mask, frame) in [
        (
            "rgb-wheel-crop",
            NSRect::new(NSPoint::new(356.5, 245.0), NSSize::new(31.0, 53.0)),
        ),
        (
            "rgb-logo-crop",
            NSRect::new(NSPoint::new(353.5, 500.0), NSSize::new(35.0, 16.0)),
        ),
    ] {
        let colour = if mask.contains("wheel") { wheel } else { logo };
        if let Some(cg) = tinted_mask(&art_path(mask), colour) {
            let art = CALayer::new();
            art.setFrame(frame);
            unsafe {
                let _: () = objc2::msg_send![&art, setContents: &*cg];
            }
            layer.addSublayer(&art);
        }
    }
}

#[cfg(target_os = "macos")]
fn add_footer_nav(layer: &objc2_quartz_core::CALayer, page: usize) {
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    let items: [(&str, f64, f64, bool); 3] = if page <= 2 {
        [
            ("Lighting", 40.0, 80.0, page == 0),
            ("Sensitivity", 143.0, 100.0, page == 1),
            ("Buttons", 257.0, 80.0, page == 2),
        ]
    } else {
        [
            ("Bindings", 40.0, 80.0, page == 3),
            ("Lighting", 136.0, 80.0, page == 4),
            ("", 0.0, 0.0, false),
        ]
    };
    for (label, x, width, selected) in items {
        if label.is_empty() {
            continue;
        }
        add_text_label(
            layer,
            label,
            14,
            if selected {
                [235, 235, 238]
            } else {
                [125, 125, 131]
            },
            [11, 12, 14],
            NSRect::new(NSPoint::new(x, 714.0), NSSize::new(width, 22.0)),
        );
    }
}

#[cfg(target_os = "macos")]
fn build_page(page: usize) -> Option<objc2::rc::Retained<objc2_quartz_core::CALayer>> {
    use objc2_core_graphics::CGColor;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    let color = |r: f64, g: f64, b: f64, a: f64| CGColor::new_srgb(r, g, b, a);
    let layer = CALayer::new();
    layer.setFrame(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(1200.0, 760.0),
    ));
    layer.setGeometryFlipped(true);
    if page == 0 {
        add_mouse_art(&layer);
        let state = *LIGHT.lock().unwrap();
        add_image(
            &layer,
            &image_path("title-small"),
            NSRect::new(NSPoint::new(784.0, 102.0), NSSize::new(300.0, 60.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(784.0, 186.0), NSSize::new(376.0, 1.0)),
            &color(1.0, 1.0, 1.0, 0.08),
            0.0,
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(784.0, 213.0), NSSize::new(14.0, 14.0)),
            &*if state.target == LightTarget::Logo {
                color(0.94, 0.94, 0.95, 1.0)
            } else {
                color(0.35, 0.35, 0.37, 1.0)
            },
            7.0,
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(879.0, 213.0), NSSize::new(14.0, 14.0)),
            &*if state.target == LightTarget::Wheel {
                color(0.94, 0.94, 0.95, 1.0)
            } else {
                color(0.35, 0.35, 0.37, 1.0)
            },
            7.0,
        );
        add_image(
            &layer,
            &image_path("logo"),
            NSRect::new(NSPoint::new(805.0, 209.0), NSSize::new(50.0, 22.0)),
        );
        add_image(
            &layer,
            &image_path("wheel"),
            NSRect::new(NSPoint::new(900.0, 209.0), NSSize::new(60.0, 22.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(1126.0, 208.0), NSSize::new(34.0, 22.0)),
            &*if state.enabled {
                color(0.94, 0.94, 0.95, 1.0)
            } else {
                color(0.25, 0.25, 0.27, 1.0)
            },
            11.0,
        );
        let knob_x = if state.enabled { 1141.0 } else { 1129.0 };
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(knob_x, 211.0), NSSize::new(16.0, 16.0)),
            &*if state.enabled {
                color(0.42, 0.42, 0.45, 1.0)
            } else {
                color(0.62, 0.62, 0.65, 1.0)
            },
            8.0,
        );
        let rim = objc2_quartz_core::CALayer::new();
        rim.setFrame(NSRect::new(
            NSPoint::new(knob_x, 211.0),
            NSSize::new(16.0, 16.0),
        ));
        rim.setBorderWidth(1.0);
        rim.setBorderColor(Some(&objc2_core_graphics::CGColor::new_srgb(
            0.28, 0.28, 0.31, 0.9,
        )));
        rim.setCornerRadius(8.0);
        layer.addSublayer(&rim);
        add_image(
            &layer,
            &image_path("field-tiny"),
            NSRect::new(NSPoint::new(784.0, 281.0), NSSize::new(376.0, 80.0)),
        );
        let active = if state.target == LightTarget::Logo {
            state.logo
        } else {
            state.wheel
        };
        add_field_marker(
            &layer,
            peripheral_core::Rgb::new(active[0], active[1], active[2]),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(784.0, 396.0), NSSize::new(240.0, 42.0)),
            &color(
                f64::from(active[0]) / 255.0,
                f64::from(active[1]) / 255.0,
                f64::from(active[2]) / 255.0,
                1.0,
            ),
            9.0,
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(1040.0, 396.0), NSSize::new(120.0, 42.0)),
            &color(0.1, 0.1, 0.11, 1.0),
            9.0,
        );
        add_text_label(
            &layer,
            &format!("#{:02X}{:02X}{:02X}", active[0], active[1], active[2]),
            14,
            [240, 240, 242],
            [13, 14, 16],
            NSRect::new(NSPoint::new(1058.0, 406.0), NSSize::new(100.0, 20.0)),
        );
        add_text_label(
            &layer,
            &active[0].to_string(),
            13,
            [240, 240, 242],
            [11, 12, 14],
            NSRect::new(NSPoint::new(1132.0, 466.0), NSSize::new(30.0, 18.0)),
        );
        add_text_label(
            &layer,
            &active[1].to_string(),
            13,
            [240, 240, 242],
            [11, 12, 14],
            NSRect::new(NSPoint::new(1132.0, 500.0), NSSize::new(30.0, 18.0)),
        );
        add_text_label(
            &layer,
            &active[2].to_string(),
            13,
            [240, 240, 242],
            [11, 12, 14],
            NSRect::new(NSPoint::new(1132.0, 534.0), NSSize::new(30.0, 18.0)),
        );
        for (i, (label, channel)) in [("R", 0usize), ("G", 1), ("B", 2)].iter().enumerate() {
            add_text_label(
                &layer,
                label,
                13,
                [150, 150, 156],
                [11, 12, 14],
                NSRect::new(
                    NSPoint::new(784.0, 466.0 + i as f64 * 34.0),
                    NSSize::new(16.0, 18.0),
                ),
            );
            let y = 463.0 + i as f64 * 34.0;
            let value = f64::from(active[*channel]) / 255.0;
            add_shape(
                &layer,
                NSRect::new(NSPoint::new(808.0, y + 6.0), NSSize::new(296.0, 3.0)),
                &color(1.0, 1.0, 1.0, 0.14),
                1.5,
            );
            let c = match *channel {
                0 => color(0.95, 0.4, 0.4, 1.0),
                1 => color(0.4, 0.85, 0.5, 1.0),
                _ => color(0.35, 0.6, 0.95, 1.0),
            };
            add_shape(
                &layer,
                NSRect::new(
                    NSPoint::new(808.0, y + 6.0),
                    NSSize::new((296.0 * value).max(3.0), 3.0),
                ),
                &c,
                1.5,
            );
            add_shape(
                &layer,
                NSRect::new(
                    NSPoint::new(808.0 + 296.0 * value - 6.0, y + 1.0),
                    NSSize::new(12.0, 12.0),
                ),
                &color(0.94, 0.94, 0.95, 1.0),
                6.0,
            );
        }
        add_image(
            &layer,
            &image_path("saved"),
            NSRect::new(NSPoint::new(784.0, 596.0), NSSize::new(110.0, 20.0)),
        );
        add_palette(&layer, peripheral_core::Model::Sensei310);

        add_footer_nav(&layer, page);
    } else if page == 1 {
        add_mouse_art(&layer);
        let dpi = *DPI.lock().unwrap();
        add_image(
            &layer,
            &image_path("p1_title"),
            NSRect::new(NSPoint::new(784.0, 102.0), NSSize::new(320.0, 60.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(784.0, 186.0), NSSize::new(376.0, 1.0)),
            &color(1.0, 1.0, 1.0, 0.08),
            0.0,
        );
        add_image(
            &layer,
            &image_path("p1_preset"),
            NSRect::new(NSPoint::new(784.0, 204.0), NSSize::new(60.0, 20.0)),
        );
        for i in 0..dpi.count {
            let x = 1032.0 + i as f64 * 43.0;
            let selected = i == dpi.selected;
            add_shape(
                &layer,
                NSRect::new(NSPoint::new(x, 198.0), NSSize::new(39.0, 40.0)),
                &*if selected {
                    color(0.098, 0.098, 0.102, 1.0)
                } else {
                    color(0.063, 0.063, 0.067, 1.0)
                },
                9.0,
            );
            add_text_label(
                &layer,
                &(i + 1).to_string(),
                15,
                [240, 240, 242],
                if selected { [25, 25, 26] } else { [16, 16, 17] },
                NSRect::new(NSPoint::new(x + 18.0, 214.0), NSSize::new(20.0, 22.0)),
            );
        }
        add_text_label(
            &layer,
            &dpi.value.to_string(),
            52,
            [240, 240, 242],
            [11, 12, 14],
            NSRect::new(NSPoint::new(784.0, 296.0), NSSize::new(220.0, 64.0)),
        );
        let digits = if dpi.value >= 10_000 {
            5
        } else if dpi.value >= 1_000 {
            4
        } else {
            3
        };
        add_text_label(
            &layer,
            "DPI",
            15,
            [160, 160, 166],
            [11, 12, 14],
            NSRect::new(
                NSPoint::new(784.0 + digits as f64 * 31.96 + 12.0, 338.0),
                NSSize::new(40.0, 22.0),
            ),
        );
        let norm = ((f64::from(dpi.value) - 100.0) / 11900.0).clamp(0.0, 1.0);
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(784.0, 379.0), NSSize::new(376.0, 3.0)),
            &color(1.0, 1.0, 1.0, 0.14),
            1.5,
        );
        add_shape(
            &layer,
            NSRect::new(
                NSPoint::new(784.0, 379.0),
                NSSize::new((376.0 * norm).max(3.0), 3.0),
            ),
            &color(0.94, 0.94, 0.95, 1.0),
            1.5,
        );
        add_shape(
            &layer,
            NSRect::new(
                NSPoint::new(784.0 + 376.0 * norm - 6.0, 373.0),
                NSSize::new(12.0, 12.0),
            ),
            &color(0.94, 0.94, 0.95, 1.0),
            6.0,
        );
        add_image(
            &layer,
            &image_path("p1_min"),
            NSRect::new(NSPoint::new(784.0, 390.0), NSSize::new(40.0, 18.0)),
        );
        add_image(
            &layer,
            &image_path("p1_max"),
            NSRect::new(NSPoint::new(1119.0, 390.0), NSSize::new(50.0, 18.0)),
        );
        let hint = if dpi.count > 2 {
            format!("The mouse CPI button cycles all {} presets.", dpi.count)
        } else {
            "The mouse CPI button cycles presets 1 and 2.".to_string()
        };
        add_text_label(
            &layer,
            &hint,
            13,
            [160, 160, 166],
            [11, 12, 14],
            NSRect::new(NSPoint::new(784.0, 424.0), NSSize::new(370.0, 20.0)),
        );
        let card_gap = 8.0;
        let card_width =
            (376.0 - (dpi.count.saturating_sub(1)) as f64 * card_gap) / dpi.count as f64;
        for i in 0..dpi.count {
            let x = 784.0 + i as f64 * (card_width + card_gap);
            let selected = i == dpi.selected;
            add_shape(
                &layer,
                NSRect::new(NSPoint::new(x, 462.0), NSSize::new(card_width, 62.0)),
                &*if selected {
                    color(0.16, 0.16, 0.165, 1.0)
                } else {
                    color(0.082, 0.082, 0.086, 1.0)
                },
                9.0,
            );
            add_text_label(
                &layer,
                &dpi.values[i].to_string(),
                15,
                [240, 240, 242],
                if selected { [41, 41, 42] } else { [21, 21, 22] },
                NSRect::new(
                    NSPoint::new(x + 12.0, 480.0),
                    NSSize::new((card_width - 24.0).max(20.0), 20.0),
                ),
            );
            add_shape(
                &layer,
                NSRect::new(
                    NSPoint::new(x + 12.0, 505.0),
                    NSSize::new((card_width - 24.0).clamp(20.0, 50.0), 4.0),
                ),
                &color(0.8, 0.8, 0.82, 1.0),
                2.0,
            );
        }
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(784.0, 572.0), NSSize::new(376.0, 1.0)),
            &color(1.0, 1.0, 1.0, 0.08),
            0.0,
        );
        add_text_label(
            &layer,
            "Presets",
            14,
            [160, 160, 166],
            [11, 12, 14],
            NSRect::new(NSPoint::new(784.0, 612.0), NSSize::new(80.0, 22.0)),
        );
        for (x, width, label, text_x, text_width) in [
            (1008.0, 50.0, "Add", 1022.0, 30.0),
            (1084.0, 76.0, "Remove last", 1088.0, 68.0),
        ] {
            add_shape(
                &layer,
                NSRect::new(NSPoint::new(x, 602.0), NSSize::new(width, 40.0)),
                &color(0.08, 0.08, 0.09, 1.0),
                9.0,
            );
            add_text_label(
                &layer,
                label,
                13,
                [230, 230, 234],
                [20, 20, 23],
                NSRect::new(NSPoint::new(text_x, 612.0), NSSize::new(text_width, 22.0)),
            );
        }
        add_footer_nav(&layer, page);
    } else if page == 2 {
        add_mouse_art(&layer);
        let buttons = *BUTTONS.lock().unwrap();
        for (i, (x, y)) in [
            (327.0, 264.0),
            (408.0, 264.0),
            (370.0, 284.0),
            (273.0, 356.0),
            (273.0, 412.0),
            (462.0, 356.0),
            (462.0, 412.0),
        ]
        .iter()
        .enumerate()
        {
            let selected = i == buttons.selected;
            add_shape(
                &layer,
                NSRect::new(NSPoint::new(x - 11.0, y - 11.0), NSSize::new(22.0, 22.0)),
                &*if selected {
                    color(0.94, 0.94, 0.95, 1.0)
                } else {
                    color(0.06, 0.065, 0.075, 0.9)
                },
                11.0,
            );
            if !selected {
                let ring = objc2_quartz_core::CALayer::new();
                ring.setFrame(NSRect::new(
                    NSPoint::new(x - 11.0, y - 11.0),
                    NSSize::new(22.0, 22.0),
                ));
                ring.setBorderWidth(1.0);
                ring.setBorderColor(Some(&objc2_core_graphics::CGColor::new_srgb(
                    1.0, 1.0, 1.0, 0.45,
                )));
                ring.setCornerRadius(11.0);
                layer.addSublayer(&ring);
            }
            add_text_label(
                &layer,
                &(i + 1).to_string(),
                11,
                if selected {
                    [15, 15, 17]
                } else {
                    [235, 235, 238]
                },
                if selected {
                    [240, 240, 242]
                } else {
                    [16, 17, 19]
                },
                NSRect::new(NSPoint::new(x - 6.0, y - 7.0), NSSize::new(12.0, 14.0)),
            );
        }
        add_image(
            &layer,
            &image_path("p2_title"),
            NSRect::new(NSPoint::new(784.0, 96.0), NSSize::new(340.0, 60.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(784.0, 173.0), NSSize::new(376.0, 1.0)),
            &color(1.0, 1.0, 1.0, 0.08),
            0.0,
        );
        add_image(
            &layer,
            &image_path("p2_button"),
            NSRect::new(NSPoint::new(784.0, 198.0), NSSize::new(60.0, 20.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(922.0, 198.0), NSSize::new(238.0, 40.0)),
            &color(0.08, 0.08, 0.09, 1.0),
            9.0,
        );
        add_text_label(
            &layer,
            button_name(buttons.selected),
            15,
            [240, 240, 242],
            [20, 20, 23],
            NSRect::new(NSPoint::new(936.0, 207.0), NSSize::new(190.0, 22.0)),
        );
        add_image(
            &layer,
            &image_path("p2_next"),
            NSRect::new(NSPoint::new(1138.0, 207.0), NSSize::new(18.0, 22.0)),
        );
        add_image(
            &layer,
            &image_path("p2_mousebutton"),
            NSRect::new(NSPoint::new(784.0, 350.0), NSSize::new(90.0, 20.0)),
        );
        add_text_label(
            &layer,
            &action_name(buttons.map.buttons[buttons.selected]),
            30,
            [240, 240, 242],
            [11, 12, 14],
            NSRect::new(NSPoint::new(784.0, 374.0), NSSize::new(330.0, 40.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(784.0, 440.0), NSSize::new(120.0, 40.0)),
            &color(0.94, 0.94, 0.95, 1.0),
            9.0,
        );
        add_image(
            &layer,
            &image_path("p2_set"),
            NSRect::new(NSPoint::new(800.0, 449.0), NSSize::new(90.0, 22.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(912.0, 440.0), NSSize::new(80.0, 40.0)),
            &color(0.08, 0.08, 0.09, 1.0),
            9.0,
        );
        add_image(
            &layer,
            &image_path("p2_clear"),
            NSRect::new(NSPoint::new(926.0, 449.0), NSSize::new(50.0, 22.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(784.0, 572.0), NSSize::new(376.0, 1.0)),
            &color(1.0, 1.0, 1.0, 0.08),
            0.0,
        );
        add_image(
            &layer,
            &image_path("p2_map"),
            NSRect::new(NSPoint::new(784.0, 612.0), NSSize::new(80.0, 20.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(984.0, 602.0), NSSize::new(100.0, 40.0)),
            &color(0.08, 0.08, 0.09, 1.0),
            9.0,
        );
        add_text_label(
            &layer,
            "View all 7",
            13,
            [230, 230, 234],
            [20, 21, 24],
            NSRect::new(NSPoint::new(998.0, 611.0), NSSize::new(80.0, 20.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(1092.0, 602.0), NSSize::new(68.0, 40.0)),
            &color(0.08, 0.08, 0.09, 1.0),
            9.0,
        );
        add_text_label(
            &layer,
            "Defaults",
            12,
            [230, 230, 234],
            [20, 21, 24],
            NSRect::new(NSPoint::new(1102.0, 612.0), NSSize::new(58.0, 18.0)),
        );
        add_footer_nav(&layer, page);
    } else if page == 3 {
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(0.0, 84.0), NSSize::new(744.0, 592.0)),
            &color(0.043, 0.047, 0.055, 1.0),
            0.0,
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(0.0, 676.0), NSSize::new(1200.0, 84.0)),
            &color(0.043, 0.047, 0.055, 1.0),
            0.0,
        );
        add_image(
            &layer,
            &keyboard_path("corsair-k95-top-670-small"),
            NSRect::new(NSPoint::new(37.0, 160.0), NSSize::new(670.0, 272.0)),
        );
        if let Some((usage, g)) = *K95_KEY_SELECTION.lock().unwrap()
            && let Some(key) = crate::native_keys::KEYS
                .iter()
                .find(|key| key.usage == usage && key.g == g)
        {
            let x = 37.0 + key.x * 670.0 / 740.0;
            let y = 160.0 + key.y * 272.0 / 300.0;
            let w = key.w * 670.0 / 740.0;
            let h = key.h * 272.0 / 300.0;
            add_shape(
                &layer,
                NSRect::new(
                    NSPoint::new(x - 2.0, y - 2.0),
                    NSSize::new(w + 4.0, h + 4.0),
                ),
                &color(0.65, 0.9, 1.0, 0.16),
                5.0,
            );
            let glow = objc2_quartz_core::CALayer::new();
            glow.setFrame(NSRect::new(
                NSPoint::new(x - 2.0, y - 2.0),
                NSSize::new(w + 4.0, h + 4.0),
            ));
            glow.setBorderWidth(1.5);
            glow.setBorderColor(Some(&objc2_core_graphics::CGColor::new_srgb(
                0.65, 0.9, 1.0, 0.9,
            )));
            glow.setCornerRadius(5.0);
            layer.addSublayer(&glow);
        }
        let selected = *GKEY_SELECTED.lock().unwrap();
        let picked = K95_KEY_SELECTION.lock().unwrap().is_some();
        add_image(
            &layer,
            &image_path("p3_title"),
            NSRect::new(NSPoint::new(784.0, 102.0), NSSize::new(340.0, 60.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(784.0, 186.0), NSSize::new(376.0, 1.0)),
            &color(1.0, 1.0, 1.0, 0.08),
            0.0,
        );
        add_text_label(
            &layer,
            "Source key",
            13,
            [160, 160, 166],
            [11, 12, 14],
            NSRect::new(NSPoint::new(784.0, 209.0), NSSize::new(90.0, 20.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(922.0, 198.0), NSSize::new(238.0, 40.0)),
            &color(0.08, 0.08, 0.09, 1.0),
            9.0,
        );
        add_text_label(
            &layer,
            &if picked {
                K95_KEY_LABEL.lock().unwrap().clone()
            } else {
                "Pick a key".to_string()
            },
            15,
            if picked {
                [240, 240, 242]
            } else {
                [150, 150, 156]
            },
            [20, 20, 23],
            NSRect::new(NSPoint::new(936.0, 207.0), NSSize::new(190.0, 22.0)),
        );
        add_image(
            &layer,
            &image_path("p2_next"),
            NSRect::new(NSPoint::new(1138.0, 207.0), NSSize::new(18.0, 22.0)),
        );
        for i in 0..6 {
            let x = 784.0 + i as f64 * 63.8;
            let is_selected = picked && i == selected;
            add_shape(
                &layer,
                NSRect::new(NSPoint::new(x, 324.0), NSSize::new(56.8, 34.0)),
                &*if is_selected {
                    color(0.13, 0.13, 0.14, 1.0)
                } else {
                    color(0.07, 0.072, 0.08, 1.0)
                },
                9.0,
            );
            add_text_label(
                &layer,
                &format!("G{}", i + 1),
                13,
                if is_selected {
                    [240, 240, 242]
                } else {
                    [190, 190, 195]
                },
                if is_selected {
                    [33, 33, 36]
                } else {
                    [18, 18, 20]
                },
                NSRect::new(NSPoint::new(x + 20.0, 333.0), NSSize::new(20.0, 20.0)),
            );
        }
        add_image(
            &layer,
            &image_path("p3_action"),
            NSRect::new(NSPoint::new(784.0, 382.0), NSSize::new(100.0, 20.0)),
        );
        if picked {
            {
                let app = app_state().lock().unwrap();
                let label = app
                    .gkey_actions
                    .get(selected)
                    .map(|action| {
                        if matches!(action, crate::gkey::GAction::Text { text } if text.is_empty())
                        {
                            "Unassigned".to_string()
                        } else {
                            action.label()
                        }
                    })
                    .unwrap_or_else(|| "Unassigned".to_string());
                add_text_label(
                    &layer,
                    &label,
                    30,
                    [240, 240, 242],
                    [11, 12, 14],
                    NSRect::new(NSPoint::new(784.0, 414.0), NSSize::new(376.0, 35.0)),
                );
            }
            add_shape(
                &layer,
                NSRect::new(NSPoint::new(784.0, 464.0), NSSize::new(100.0, 40.0)),
                &color(0.94, 0.94, 0.95, 1.0),
                9.0,
            );
            add_centered_text_label(
                &layer,
                "Set binding",
                14,
                [10, 10, 12],
                [240, 240, 242],
                NSRect::new(NSPoint::new(784.0, 474.0), NSSize::new(100.0, 20.0)),
            );
            add_shape(
                &layer,
                NSRect::new(NSPoint::new(892.0, 464.0), NSSize::new(62.0, 40.0)),
                &color(0.08, 0.08, 0.09, 1.0),
                9.0,
            );
            add_centered_text_label(
                &layer,
                "Clear",
                14,
                [230, 230, 234],
                [20, 20, 23],
                NSRect::new(NSPoint::new(892.0, 474.0), NSSize::new(62.0, 20.0)),
            );
            add_shape(
                &layer,
                NSRect::new(NSPoint::new(1062.0, 464.0), NSSize::new(98.0, 40.0)),
                &color(0.08, 0.08, 0.09, 1.0),
                9.0,
            );
            add_centered_text_label(
                &layer,
                "Text macro",
                14,
                [230, 230, 234],
                [20, 20, 23],
                NSRect::new(NSPoint::new(1062.0, 474.0), NSSize::new(98.0, 20.0)),
            );
        } else {
            add_text_label(
                &layer,
                "Pick a key on the keyboard or choose G1 to G6.",
                15,
                [150, 150, 156],
                [11, 12, 14],
                NSRect::new(NSPoint::new(784.0, 414.0), NSSize::new(376.0, 35.0)),
            );
        }
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(784.0, 572.0), NSSize::new(376.0, 1.0)),
            &color(1.0, 1.0, 1.0, 0.08),
            0.0,
        );
        add_text_label(
            &layer,
            "G-key output",
            13,
            [160, 160, 166],
            [11, 12, 14],
            NSRect::new(NSPoint::new(784.0, 620.0), NSSize::new(120.0, 20.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(1062.0, 602.0), NSSize::new(98.0, 40.0)),
            &color(0.08, 0.08, 0.09, 1.0),
            9.0,
        );
        add_centered_text_label(
            &layer,
            "Key mappings",
            12,
            [230, 230, 234],
            [20, 20, 23],
            NSRect::new(NSPoint::new(1062.0, 612.0), NSSize::new(98.0, 18.0)),
        );
        add_text_label(
            &layer,
            "Local to this Mac",
            13,
            [150, 150, 156],
            [11, 12, 14],
            NSRect::new(NSPoint::new(784.0, 714.0), NSSize::new(180.0, 20.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(1068.0, 692.0), NSSize::new(92.0, 40.0)),
            &color(0.08, 0.08, 0.09, 1.0),
            9.0,
        );
        add_text_label(
            &layer,
            "Permissions",
            12,
            [230, 230, 234],
            [20, 21, 24],
            NSRect::new(NSPoint::new(1078.0, 702.0), NSSize::new(78.0, 18.0)),
        );
        add_footer_nav(&layer, page);
    } else if page == 4 {
        let k95 = *K95LIGHT.lock().unwrap();
        let k95_active = app_state().lock().unwrap().k95_active;
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(0.0, 84.0), NSSize::new(744.0, 592.0)),
            &color(0.043, 0.047, 0.055, 1.0),
            0.0,
        );
        add_image(
            &layer,
            &keyboard_path("corsair-k95-top-670-small"),
            NSRect::new(NSPoint::new(37.0, 160.0), NSSize::new(670.0, 272.0)),
        );
        add_image(
            &layer,
            &image_path("p4_title"),
            NSRect::new(NSPoint::new(784.0, 102.0), NSSize::new(300.0, 60.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(784.0, 186.0), NSSize::new(376.0, 1.0)),
            &color(1.0, 1.0, 1.0, 0.08),
            0.0,
        );
        add_image(
            &layer,
            &image_path("p4_all"),
            NSRect::new(NSPoint::new(784.0, 204.0), NSSize::new(60.0, 20.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(1146.0, 214.0), NSSize::new(10.0, 10.0)),
            &color(
                f64::from(k95[0]) / 255.0,
                f64::from(k95[1]) / 255.0,
                f64::from(k95[2]) / 255.0,
                1.0,
            ),
            5.0,
        );
        add_image(
            &layer,
            &image_path("field-tiny"),
            NSRect::new(NSPoint::new(784.0, 281.0), NSSize::new(376.0, 80.0)),
        );
        add_field_marker(&layer, peripheral_core::Rgb::new(k95[0], k95[1], k95[2]));
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(784.0, 396.0), NSSize::new(240.0, 42.0)),
            &color(
                f64::from(k95[0]) / 255.0,
                f64::from(k95[1]) / 255.0,
                f64::from(k95[2]) / 255.0,
                1.0,
            ),
            9.0,
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(1040.0, 396.0), NSSize::new(120.0, 42.0)),
            &color(0.1, 0.1, 0.11, 1.0),
            9.0,
        );
        add_text_label(
            &layer,
            &format!("#{:02X}{:02X}{:02X}", k95[0], k95[1], k95[2]),
            14,
            [240, 240, 242],
            [13, 14, 16],
            NSRect::new(NSPoint::new(1058.0, 406.0), NSSize::new(100.0, 20.0)),
        );
        for (i, (label, channel)) in [("R", k95[0]), ("G", k95[1]), ("B", k95[2])]
            .iter()
            .enumerate()
        {
            add_text_label(
                &layer,
                label,
                13,
                [150, 150, 156],
                [11, 12, 14],
                NSRect::new(
                    NSPoint::new(784.0, 466.0 + i as f64 * 34.0),
                    NSSize::new(16.0, 18.0),
                ),
            );
            add_text_label(
                &layer,
                &channel.to_string(),
                13,
                [240, 240, 242],
                [11, 12, 14],
                NSRect::new(
                    NSPoint::new(1132.0, 466.0 + i as f64 * 34.0),
                    NSSize::new(30.0, 18.0),
                ),
            );
            let y = 463.0 + i as f64 * 34.0;
            let value = f64::from(*channel) / 255.0;
            add_shape(
                &layer,
                NSRect::new(NSPoint::new(808.0, y + 6.0), NSSize::new(296.0, 3.0)),
                &color(1.0, 1.0, 1.0, 0.14),
                1.5,
            );
            let c = match i {
                0 => color(0.95, 0.4, 0.4, 1.0),
                1 => color(0.4, 0.85, 0.5, 1.0),
                _ => color(0.35, 0.6, 0.95, 1.0),
            };
            add_shape(
                &layer,
                NSRect::new(
                    NSPoint::new(808.0, y + 6.0),
                    NSSize::new((296.0 * value).max(3.0), 3.0),
                ),
                &c,
                1.5,
            );
            add_shape(
                &layer,
                NSRect::new(
                    NSPoint::new(808.0 + 296.0 * value - 6.0, y + 1.0),
                    NSSize::new(12.0, 12.0),
                ),
                &color(0.94, 0.94, 0.95, 1.0),
                6.0,
            );
        }
        add_image(
            &layer,
            &image_path("saved"),
            NSRect::new(NSPoint::new(784.0, 596.0), NSSize::new(110.0, 20.0)),
        );
        add_palette(&layer, peripheral_core::Model::K95Platinum);
        if k95_active {
            add_centered_text_label(
                &layer,
                "Stop",
                14,
                [150, 150, 156],
                [11, 12, 14],
                NSRect::new(NSPoint::new(890.0, 700.0), NSSize::new(70.0, 44.0)),
            );
        }
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(1050.0, 700.0), NSSize::new(110.0, 44.0)),
            &color(0.94, 0.94, 0.95, 1.0),
            22.0,
        );
        add_centered_text_label(
            &layer,
            "Apply lighting",
            14,
            [10, 10, 12],
            [240, 240, 242],
            NSRect::new(NSPoint::new(1050.0, 700.0), NSSize::new(110.0, 44.0)),
        );
        add_footer_nav(&layer, page);
    } else if page == 5 {
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(0.0, 84.0), NSSize::new(744.0, 592.0)),
            &color(0.043, 0.047, 0.055, 1.0),
            0.0,
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1200.0, 84.0)),
            &color(0.043, 0.047, 0.055, 1.0),
            0.0,
        );
        add_image(
            &layer,
            &image_path("brand-logo"),
            NSRect::new(NSPoint::new(38.0, 38.0), NSSize::new(24.0, 24.0)),
        );
        add_image(
            &layer,
            &image_path("brand"),
            NSRect::new(NSPoint::new(66.0, 38.0), NSSize::new(120.0, 32.0)),
        );
        add_shape(
            &layer,
            NSRect::new(NSPoint::new(0.0, 676.0), NSSize::new(1200.0, 84.0)),
            &color(0.043, 0.047, 0.055, 1.0),
            0.0,
        );
        add_image(
            &layer,
            &image_path("p5_center"),
            NSRect::new(NSPoint::new(300.0, 220.0), NSSize::new(600.0, 340.0)),
        );
    }
    Some(layer)
}

#[cfg(target_os = "macos")]
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    use objc2::{MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSScreen,
        NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

    // The shipping native window is the default GUI path, so it must hold the
    // same App Nap opt-out as the Slint fallback: once the window is occluded
    // (for example while watching something), App Nap otherwise coalesces the
    // worker poll and the HID reader, stretching brightness steps and delaying
    // the colour re-assert.
    let _ = crate::opt_out_of_app_nap_or_warn();

    initialize_assets();
    let mtm = MainThreadMarker::new().ok_or("main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    let policy = if std::env::var_os("REBIND_REGULAR").is_some() {
        NSApplicationActivationPolicy::Regular
    } else {
        NSApplicationActivationPolicy::Accessory
    };
    app.setActivationPolicy(policy);
    let mut core_worker = None;
    let mut core_events = None;
    let hid_ready = match peripheral_host::hid::initialize() {
        Ok(()) => true,
        Err(error) => {
            eprintln!("native ui: HIDAPI init failed: {error}");
            false
        }
    };
    let mut inventory = peripheral_host::discover::classify(&[]);
    if hid_ready {
        match peripheral_host::discover::collect() {
            Ok(raw) => {
                inventory = peripheral_host::discover::classify(&raw);
            }
            Err(error) => eprintln!("native ui: inventory failed: {error}"),
        }
    }
    eprintln!(
        "native ui: {} supported, {} other",
        inventory.devices.len(),
        inventory.others.len()
    );
    let mut state = crate::AppState::new();
    state.inventory = inventory;
    let plan = crate::plan_selection(None, None, &state.inventory);
    state.integrate_refresh(plan.next_selected, true, true, false);
    if let Ok(index) = std::env::var("REBIND_SELECT_DEVICE")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .ok_or(())
    {
        let _ = state.select_device_index(Some(index));
    }
    let default_page = match state.selected_model() {
        Some(peripheral_core::Model::Sensei310) => 0,
        Some(peripheral_core::Model::K95Platinum) => 3,
        None => 5,
    };
    if hid_ready {
        match worker::spawn_worker() {
            Ok((worker, events)) => {
                let _ = COMMANDS.set(worker.sender());
                let _ = PROFILE_PRESSES.set(worker.profile_presses());
                core_worker = Some(worker);
                core_events = Some(events);
            }
            Err(error) => eprintln!("native ui: worker failed: {error}"),
        }
    }
    let (refresh_tx, refresh_rx) = std::sync::mpsc::channel();
    let _ = REFRESH_TX.set(refresh_tx);
    let _ = REFRESH_RX.set(std::sync::Mutex::new(refresh_rx));
    WATCHER.with(|slot| *slot.borrow_mut() = Some(peripheral_host::notify::DeviceWatcher::spawn()));
    if let Ok(name) = std::env::var("REBIND_LOAD_PROFILE") {
        let _ = state.load_profile_named(&name);
    }
    if let Ok(name) = std::env::var("REBIND_CREATE_PROFILE") {
        let _ = state.create_profile_named(&name);
    }
    if let Ok(name) = std::env::var("REBIND_RENAME_PROFILE") {
        state.profile_name = name;
        let _ = state.save_profile();
    }
    if let Ok(text) = std::env::var("REBIND_GKEY_TEXT") {
        let selected = *GKEY_SELECTED.lock().unwrap();
        if state
            .set_gkey_action(selected, crate::gkey::GAction::Text { text })
            .is_ok()
        {
            state.request_remap_after_binding_edit();
        }
    }
    seed_from_app(&state);
    let _ = APP.set(std::sync::Arc::new(std::sync::Mutex::new(state)));
    let root = shared_root();
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1200.0, 760.0));
    let initial_page = std::env::var("REBIND_PAGE")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(default_page)
        .min(5);
    let view = layer_view::LayerView::new(mtm, frame, root, initial_page);
    let titled = std::env::var_os("REBIND_TITLED").is_some();
    let style = if titled {
        NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
    } else {
        NSWindowStyleMask::Borderless
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
    };
    let window: objc2::rc::Retained<NSWindow> = if titled {
        unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        }
    } else {
        let panel = rebind_panel::RebindPanel::create(mtm, frame, style);
        panel.setFloatingPanel(false);
        panel.setBecomesKeyOnlyIfNeeded(false);
        panel.setHidesOnDeactivate(false);
        panel.into_super().into_super()
    };
    view.set_borderless(!titled);
    if titled {
        window.setOpaque(true);
        window.setBackgroundColor(Some(&NSColor::blackColor()));
        window.setTitlebarAppearsTransparent(true);
        window.setTitleVisibility(objc2_app_kit::NSWindowTitleVisibility::Hidden);
        window.setMovableByWindowBackground(true);
    } else if std::env::var_os("REBIND_OPAQUE").is_some() {
        window.setOpaque(true);
        window.setBackgroundColor(Some(&NSColor::blackColor()));
        window.setMovableByWindowBackground(false);
    } else {
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setMovableByWindowBackground(false);
    }
    window.setHasShadow(std::env::var_os("REBIND_NOSHADOW").is_none());
    window.setTitle(&NSString::from_str("Rebind"));
    window.setRestorable(false);
    window.setContentView(Some(layer_view::ns_view(&view)));
    layer_view::remember_window(window.clone());
    layer_view::install_delegate(&view);
    if !titled && let Some(content) = window.contentView() {
        content.setWantsLayer(true);
        if let Some(layer) = content.layer() {
            layer.setBackgroundColor(Some(&objc2_core_graphics::CGColor::new_srgb(
                0.043, 0.047, 0.055, 1.0,
            )));
            layer.setCornerRadius(12.0);
            layer.setMasksToBounds(true);
        }
    }
    if titled {
        if let Some(button) =
            window.standardWindowButton(objc2_app_kit::NSWindowButton::CloseButton)
        {
            unsafe {
                button.setTarget(Some(&view));
                button.setAction(Some(objc2::sel!(closeWindow:)));
            }
        }
        if let Some(button) =
            window.standardWindowButton(objc2_app_kit::NSWindowButton::MiniaturizeButton)
        {
            unsafe {
                button.setTarget(Some(&view));
                button.setAction(Some(objc2::sel!(minimizeWindow:)));
            }
        }
    }
    if let Some(aoc) = NSScreen::screens(mtm)
        .iter()
        .find(|s| s.localizedName().to_string().contains("24G1"))
    {
        let f = aoc.frame();
        window.setFrame_display(
            NSRect::new(
                NSPoint::new(f.origin.x + 80.0, f.origin.y + f.size.height - 840.0),
                NSSize::new(1200.0, 760.0),
            ),
            true,
        );
    }
    if let Some(events) = core_events.take() {
        let _ = EVENTS.set(std::sync::Mutex::new(Some(events)));
    }
    window.setInitialFirstResponder(Some(layer_view::ns_view(&view)));
    window.orderFront(None);
    std::thread::spawn(|| {
        for _ in 0..60 {
            std::thread::sleep(std::time::Duration::from_millis(500));
            relieve_memory();
        }
    });
    if std::env::var_os("REBIND_PROFILE_MENU").is_some() {
        view.show_profile_menu();
    }
    if let Ok(message) = std::env::var("REBIND_STATUS") {
        show_status(&message);
    }
    if std::env::var_os("REBIND_SAVE_DIALOG").is_some() {
        view.show_save_confirmation();
    }
    if std::env::var_os("REBIND_DELETE_DIALOG").is_some() {
        view.show_delete_confirmation();
    }
    if std::env::var_os("REBIND_NEW_PROFILE_DIALOG").is_some() {
        view.show_new_profile_confirmation();
    }
    if std::env::var_os("REBIND_BUTTON_CAPTURE").is_some() {
        view.start_button_capture_for_test();
    }
    if std::env::var_os("REBIND_TEXT_MACRO_DIALOG").is_some() {
        view.show_text_macro_confirmation();
    }
    if std::env::var_os("REBIND_RENAME_DIALOG").is_some() {
        view.show_rename_confirmation();
    }
    if std::env::var_os("REBIND_HEX_DIALOG").is_some() {
        view.show_hex_confirmation();
    }
    if std::env::var_os("REBIND_DEVICE_MENU").is_some() {
        view.show_device_menu_for_test();
    }
    if std::env::var_os("REBIND_OTHER_DIALOG").is_some() {
        view.show_other_dialog_for_test();
    }
    if std::env::var_os("REBIND_K95_MAPPINGS").is_some() {
        view.show_k95_mappings_for_test();
    }
    if std::env::var_os("REBIND_K95_KEY_DIALOG").is_some() {
        view.show_k95_key_dialog_for_test();
    }
    let _tick = Some(view.start_tick());
    let _cycle = if std::env::var_os("REBIND_CYCLE").is_some() {
        Some(view.start_cycle())
    } else {
        None
    };
    let _swatch = if std::env::var_os("REBIND_SWATCH_CYCLE").is_some() {
        Some(view.start_swatch_cycle())
    } else {
        None
    };
    let _dpi = if std::env::var_os("REBIND_DPI_CYCLE").is_some() {
        Some(view.start_dpi_cycle())
    } else {
        None
    };
    let _buttons = if std::env::var_os("REBIND_BUTTONS_CYCLE").is_some() {
        Some(view.start_buttons_cycle())
    } else {
        None
    };
    let _k95 = if std::env::var_os("REBIND_K95_CYCLE").is_some() {
        Some(view.start_k95_cycle())
    } else {
        None
    };
    app.run();
    drop(core_worker);
    drop(core_events);
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("rebind-layer is macOS-only");
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use peripheral_core::Model;
    use peripheral_core::Rgb;
    use peripheral_core::profile::{K95Settings, SenseiSettings, Settings};

    fn sensei_request(enabled: bool) -> crate::LaunchApplyRequest {
        crate::LaunchApplyRequest {
            model: Model::Sensei310,
            identity: "token".into(),
            profile_name: "Daily".into(),
            settings: Settings::Sensei310(SenseiSettings {
                logo: Rgb::new(1, 2, 3),
                wheel: Rgb::new(4, 5, 6),
                dpi_preset_1: 900,
                dpi_preset_2: 1700,
                dpi_preset_3: None,
                dpi_preset_4: None,
                lighting_enabled: enabled,
            }),
        }
    }

    #[test]
    fn launch_command_uses_stored_colours_when_lighting_is_enabled() {
        let request = sensei_request(true);
        let command = launch_apply_command(&request, "path".into(), Vec::new()).expect("command");
        match command {
            worker::Command::SenseiApply { path, settings } => {
                assert_eq!(path, "path");
                assert_eq!(settings.logo, Rgb::new(1, 2, 3));
                assert_eq!(settings.wheel, Rgb::new(4, 5, 6));
                assert_eq!(settings.dpi_preset_1, 900);
                assert_eq!(settings.dpi_preset_2, 1700);
            }
            _ => panic!("expected SenseiApply"),
        }
    }

    #[test]
    fn launch_command_sends_black_when_lighting_is_disabled() {
        let request = sensei_request(false);
        let command = launch_apply_command(&request, "path".into(), Vec::new()).expect("command");
        match command {
            worker::Command::SenseiApply { settings, .. } => {
                assert_eq!(settings.logo, Rgb::BLACK);
                assert_eq!(settings.wheel, Rgb::BLACK);
            }
            _ => panic!("expected SenseiApply"),
        }
    }

    #[test]
    fn launch_command_uses_the_k95_static_colour() {
        let request = crate::LaunchApplyRequest {
            model: Model::K95Platinum,
            identity: "token".into(),
            profile_name: "Daily".into(),
            settings: Settings::K95Platinum(K95Settings {
                static_color: Rgb::new(0x11, 0x22, 0x33),
            }),
        };
        let command = launch_apply_command(&request, "k95".into(), Vec::new()).expect("command");
        match command {
            worker::Command::K95Color { path, color, .. } => {
                assert_eq!(path, "k95");
                assert_eq!(color, Rgb::new(0x11, 0x22, 0x33));
            }
            _ => panic!("expected K95Color"),
        }
    }

    #[test]
    fn launch_command_refuses_a_mismatched_profile_shape() {
        let request = crate::LaunchApplyRequest {
            model: Model::Sensei310,
            identity: "token".into(),
            profile_name: "Daily".into(),
            settings: Settings::K95Platinum(K95Settings {
                static_color: Rgb::BLACK,
            }),
        };
        assert!(launch_apply_command(&request, "path".into(), Vec::new()).is_none());
    }

    #[test]
    fn hex_parser_accepts_hash_and_case_but_rejects_short_or_non_hex() {
        assert_eq!(
            parse_hex_colour("#A1b2C3"),
            Some(Rgb::new(0xA1, 0xb2, 0xC3))
        );
        assert_eq!(parse_hex_colour("00ff00"), Some(Rgb::new(0, 0xff, 0)));
        assert_eq!(parse_hex_colour("#12345"), None);
        assert_eq!(parse_hex_colour("#zzzzzz"), None);
        assert_eq!(parse_hex_colour(""), None);
    }
}

#[cfg(target_os = "macos")]
fn render_layer(
    layer: &objc2_quartz_core::CALayer,
    path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::ffi::c_void;

    use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace, CGImageAlphaInfo};

    let space = CGColorSpace::new_device_rgb().ok_or("device RGB color space")?;
    let mut data = vec![0u8; 1200 * 760 * 4];
    let context = unsafe {
        CGBitmapContextCreate(
            data.as_mut_ptr().cast::<c_void>(),
            1200,
            760,
            8,
            1200 * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }
    .ok_or("bitmap context")?;
    layer.renderInContext(&context);
    image::save_buffer(path, &data, 1200, 760, image::ColorType::Rgba8)?;
    eprintln!("rendered {}", path.display());
    Ok(())
}

#[cfg(target_os = "macos")]
fn black_canvas() -> objc2::rc::Retained<objc2_quartz_core::CALayer> {
    use objc2_core_graphics::CGColor;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CALayer;

    let canvas = CALayer::new();
    canvas.setFrame(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(1200.0, 760.0),
    ));
    add_shape(
        &canvas,
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1200.0, 760.0)),
        &CGColor::new_srgb(0.02, 0.02, 0.025, 1.0),
        0.0,
    );
    canvas
}

#[cfg(target_os = "macos")]
pub fn render_pages(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    use objc2::MainThreadMarker;
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    initialize_assets();
    let _mtm = MainThreadMarker::new().ok_or("render must run on the main thread")?;
    let mut state = crate::AppState::new();
    if std::env::var_os("REBIND_RENDER_HID").is_some()
        && peripheral_host::hid::initialize().is_ok()
        && let Ok(raw) = peripheral_host::discover::collect()
    {
        state.inventory = peripheral_host::discover::classify(&raw);
        let plan = crate::plan_selection(None, None, &state.inventory);
        state.integrate_refresh(plan.next_selected, true, true, false);
        if let Some(index) = std::env::var("REBIND_RENDER_DEVICE")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
        {
            let _ = state.select_device_index(Some(index));
        }
        if let Some(model) = state.selected_model()
            && let Some(name) = state.profiles.names_for(model).first().cloned()
        {
            let _ = state.load_profile_named(&name);
            eprintln!("render inventory: selected {model:?}, profile loaded");
        }
        match state.evaluate_launch_apply() {
            crate::LaunchApplyDecision::Apply(request) => {
                let command = launch_apply_command(&request, "render".into(), Vec::new());
                eprintln!(
                    "render launch policy: would apply {:?} ({})",
                    request.model,
                    match command {
                        Some(worker::Command::SenseiApply { .. }) => "SenseiApply",
                        Some(worker::Command::K95Color { .. }) => "K95Color",
                        _ => "none",
                    }
                );
            }
            crate::LaunchApplyDecision::Skip(reason) => {
                eprintln!("render launch policy: skip {reason:?}");
            }
        }
        let view = state.remap_view(std::time::Instant::now(), None, false);
        eprintln!(
            "render remap policy: trusted={} binding={} auto_eligible={} input_monitoring={}",
            view.trusted, view.has_binding, view.auto_start_eligible, view.input_monitoring_needed
        );
        eprintln!(
            "render dpi policy: {} logical presets",
            state.dpi_cycle_presets().len()
        );
    } else {
        let row = peripheral_host::discover::DeviceRow {
            model: peripheral_core::Model::Sensei310,
            usb_id: peripheral_core::ids::SENSEI_310,
            name: "Sensei 310".into(),
            serial_present: false,
            transport: peripheral_host::discover::Transport::Usb,
            built_in: false,
            identity: "RENDER01".into(),
            state: peripheral_host::discover::DeviceState::Ready,
            collections: Vec::new(),
            control: None,
        };
        state.inventory.devices.push(row);
        state.selected = Some(0);
        if std::env::var_os("REBIND_RENDER_NO_KEY").is_none() {
            *K95_KEY_SELECTION.lock().unwrap() = Some((0, 1));
        }
        let _ = state.load_profile_named("Rework");
        if std::env::var_os("REBIND_RENDER_LIGHTS").is_some() {
            state.sensei_lighting_enabled = true;
        }
        if let Ok(value) = std::env::var("REBIND_RENDER_DPI")
            && let Ok(value) = value.parse::<u16>()
        {
            state.dpi1 = 900;
            state.dpi2 = 1700;
            state.dpi3 = Some(2500);
            state.current_dpi = value.max(100);
        }
        state.profile_name = "Rework".into();
    }
    seed_from_app(&state);
    let _ = APP.set(std::sync::Arc::new(std::sync::Mutex::new(state)));
    std::fs::create_dir_all(dir)?;
    for page in 0..6usize {
        let root = shared_root();
        root.setFrame(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(1200.0, 760.0),
        ));
        if let Some(content) = build_page(page) {
            root.addSublayer(&content);
        }
        render_layer(&root, &dir.join(format!("page-{page}.png")))?;
    }
    let status = make_status_panel();
    show_status("Profile saved.");
    let dialogs: Vec<(
        &str,
        Option<objc2::rc::Retained<objc2_quartz_core::CALayer>>,
    )> = vec![
        ("status-toast", status),
        ("dialog-save", make_save_dialog()),
        ("dialog-delete", make_delete_dialog("Daily")),
        (
            "dialog-other",
            make_other_dialog("Test keyboard", "No mappings owned by this app."),
        ),
        ("dialog-k95-key", make_k95_key_dialog("A", 4)),
        ("dialog-k95-mappings", make_k95_mappings_dialog()),
        ("dialog-button-map", make_button_map_dialog()),
        ("dialog-permissions", make_permissions_dialog()),
        (
            "dialog-capture",
            make_capture_panel("Press a key or mouse button — Esc to cancel"),
        ),
    ];
    for (name, dialog) in dialogs {
        if let Some(dialog) = dialog {
            let canvas = black_canvas();
            canvas.addSublayer(&dialog);
            render_layer(&canvas, &dir.join(format!("{name}.png")))?;
        }
    }
    for (name, menu) in [
        ("menu-profile", build_profile_menu()),
        ("menu-device", build_device_menu()),
    ] {
        if let Some(menu) = menu {
            let canvas = black_canvas();
            canvas.addSublayer(&menu);
            render_layer(&canvas, &dir.join(format!("{name}.png")))?;
        }
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod native_shell_tests {
    use super::*;

    #[test]
    fn poll_is_a_refresh_backstop_not_a_permanent_refresh_storm() {
        use peripheral_host::notify::DeviceEvent;
        use std::time::Duration;
        assert!(refresh_event_due(
            DeviceEvent::Changed,
            Some(Duration::from_millis(1))
        ));
        assert!(!refresh_event_due(
            DeviceEvent::Poll,
            Some(Duration::from_secs(1))
        ));
        assert!(refresh_event_due(
            DeviceEvent::Poll,
            Some(Duration::from_secs(5))
        ));
        assert!(refresh_event_due(DeviceEvent::Poll, None));
    }
}
