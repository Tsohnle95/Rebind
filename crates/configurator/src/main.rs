//! Single-window configurator (Slint, Winit backend, software renderer).
//!
//! Card 02 scope: enumerate in the background, refresh on IOKit device
//! notifications, and probe report descriptors lazily on a worker thread.
//! Nothing in this binary writes to a device yet; controls are added as each
//! capability passes physical acceptance.

slint::include_modules!();

use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use peripheral_core::hid_report::ReportDescriptor;
use peripheral_host::HidapiTransport;
use peripheral_host::discover::{AccessState, DeviceRow, DeviceState, Inventory};
use peripheral_host::notify::{DeviceEvent, DeviceWatcher};
use peripheral_host::{classify, collect};

const REFRESH_DEBOUNCE: Duration = Duration::from_millis(300);
const POLL_BACKSTOP: Duration = Duration::from_secs(10);

struct ProbeResult {
    key: String,
    access: AccessState,
    reports: Option<ReportDescriptor>,
    raw: Option<Vec<u8>>,
    error: Option<String>,
}

#[derive(Default)]
struct AppState {
    inventory: Inventory,
    selected: Option<usize>,
    busy: bool,
    last_refresh: Option<Instant>,
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    ui.set_platform_label(
        format!(
            "v{} · {}-{}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        )
        .into(),
    );

    let state: Arc<Mutex<AppState>> = Arc::new(Mutex::new(AppState::default()));

    let refresh_ui = ui.as_weak();
    let refresh_state = Arc::clone(&state);
    ui.on_refresh(move || {
        if let Some(ui) = refresh_ui.upgrade() {
            start_refresh(&ui, &refresh_state);
        }
    });

    let probe_ui = ui.as_weak();
    let probe_state = Arc::clone(&state);
    ui.on_probe(move || {
        if let Some(ui) = probe_ui.upgrade() {
            start_probe(&ui, &probe_state);
        }
    });

    let select_ui = ui.as_weak();
    let select_state = Arc::clone(&state);
    ui.on_select(move |index| {
        if let Some(ui) = select_ui.upgrade() {
            let mut state = select_state.lock().unwrap();
            state.selected = usize::try_from(index).ok();
            let details = state
                .selected
                .and_then(|i| state.inventory.devices.get(i))
                .map(describe_device)
                .unwrap_or_else(|| "Select a device to see its matched collections.".to_string());
            let selected = state.selected.map(|i| i as i32).unwrap_or(-1);
            drop(state);
            ui.set_selected_index(selected);
            ui.set_details(details.into());
        }
    });

    start_refresh(&ui, &state);

    // Native attach/detach notifications. A timer drains them because Slint's
    // event loop owns the main thread.
    let watcher = DeviceWatcher::spawn();
    let timer_ui = ui.as_weak();
    let timer_state = Arc::clone(&state);
    let mut changed_at: Option<Instant> = None;
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(250),
        move || {
            let Some(ui) = timer_ui.upgrade() else {
                return;
            };
            match watcher.drain() {
                Some(DeviceEvent::Changed) => changed_at = Some(Instant::now()),
                Some(DeviceEvent::Poll) => {
                    let stale = timer_state
                        .lock()
                        .unwrap()
                        .last_refresh
                        .is_none_or(|last| last.elapsed() > POLL_BACKSTOP);
                    if stale {
                        changed_at = Some(Instant::now());
                    }
                }
                None => {}
            }
            let due = changed_at.is_some_and(|at| at.elapsed() >= REFRESH_DEBOUNCE);
            if due && !timer_state.lock().unwrap().busy {
                changed_at = None;
                start_refresh(&ui, &timer_state);
            }
        },
    );

    let result = ui.run();
    drop(timer);
    result
}

fn start_refresh(ui: &AppWindow, state: &Arc<Mutex<AppState>>) {
    if state.lock().unwrap().busy {
        return;
    }
    state.lock().unwrap().busy = true;
    ui.set_status("Enumerating HID collections…".into());

    let weak = ui.as_weak();
    let state = Arc::clone(state);
    std::thread::spawn(move || {
        let result = collect().map(|raw| classify(&raw));
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let mut state = state.lock().unwrap();
            state.busy = false;
            state.last_refresh = Some(Instant::now());
            match result {
                Ok(inventory) => {
                    let count = inventory.devices.len();
                    let unknown = inventory.unknown.len();
                    let ready = inventory
                        .devices
                        .iter()
                        .filter(|device| device.state == DeviceState::Ready)
                        .count();
                    state.selected = state
                        .selected
                        .filter(|index| *index < inventory.devices.len());
                    let selected = state.selected;
                    let details = selected
                        .and_then(|index| inventory.devices.get(index))
                        .map(describe_device)
                        .unwrap_or_else(|| {
                            if count == 0 {
                                "No supported device is attached. Ordinary input is unaffected."
                                    .to_string()
                            } else {
                                "Select a device to see its matched collections.".to_string()
                            }
                        });
                    let entries: Vec<DeviceEntry> =
                        inventory.devices.iter().map(device_entry).collect();
                    state.inventory = inventory;
                    drop(state);

                    ui.set_devices(slint::ModelRc::from(Rc::new(slint::VecModel::from(
                        entries,
                    ))));
                    ui.set_selected_index(selected.map(|i| i as i32).unwrap_or(-1));
                    ui.set_details(details.into());
                    ui.set_status(
                        format!(
                            "Read-only inventory: {count} supported ({ready} ready), {unknown} unknown HID \
                             device(s). Descriptors are read only when you probe."
                        )
                        .into(),
                    );
                }
                Err(error) => {
                    ui.set_devices(slint::ModelRc::from(Rc::new(
                        slint::VecModel::<DeviceEntry>::default(),
                    )));
                    ui.set_selected_index(-1);
                    ui.set_status(format!("Inventory failed: {error}").into());
                }
            }
        });
    });
}

fn start_probe(ui: &AppWindow, state: &Arc<Mutex<AppState>>) {
    let targets: Vec<(String, String)> = {
        let state = state.lock().unwrap();
        state
            .inventory
            .devices
            .iter()
            .flat_map(|device| {
                device.collections.iter().map(|collection| {
                    (
                        format!(
                            "{}|{:04x}|{:04x}|{}",
                            device.identity,
                            collection.usage_page,
                            collection.usage,
                            collection.interface_number
                        ),
                        collection.raw.path.clone(),
                    )
                })
            })
            .collect()
    };
    if targets.is_empty() {
        ui.set_status("Nothing to probe: no supported device is attached.".into());
        return;
    }
    if state.lock().unwrap().busy {
        return;
    }
    state.lock().unwrap().busy = true;
    ui.set_status(
        format!(
            "Probing {} collection(s) read-only on a worker thread…",
            targets.len()
        )
        .into(),
    );

    let weak = ui.as_weak();
    let state = Arc::clone(state);
    std::thread::spawn(move || {
        let results: Vec<ProbeResult> = targets
            .into_iter()
            .map(
                |(key, path)| match HidapiTransport::probe_descriptor(&path) {
                    Ok(probe) => ProbeResult {
                        key,
                        access: AccessState::Opened,
                        reports: Some(probe.descriptor),
                        raw: Some(probe.raw),
                        error: None,
                    },
                    Err(error) => {
                        let detail = error.to_string();
                        let access = match &error {
                            peripheral_core::TransportError::AccessDenied => {
                                AccessState::Denied(detail.clone())
                            }
                            peripheral_core::TransportError::Busy => {
                                AccessState::Busy(detail.clone())
                            }
                            other => AccessState::Failed(other.to_string()),
                        };
                        ProbeResult {
                            key,
                            access,
                            reports: None,
                            raw: None,
                            error: Some(detail),
                        }
                    }
                },
            )
            .collect();

        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let mut state = state.lock().unwrap();
            state.busy = false;
            let mut opened = 0usize;
            let mut failed = 0usize;
            for ProbeResult {
                key,
                access,
                reports,
                raw,
                error,
            } in results
            {
                for device in &mut state.inventory.devices {
                    for collection in &mut device.collections {
                        let collection_key = format!(
                            "{}|{:04x}|{:04x}|{}",
                            device.identity,
                            collection.usage_page,
                            collection.usage,
                            collection.interface_number
                        );
                        if collection_key == key {
                            if access == AccessState::Opened {
                                opened += 1;
                            } else {
                                failed += 1;
                            }
                            collection.access = access.clone();
                            collection.reports = reports.clone();
                            collection.descriptor_raw = raw.clone();
                            collection.report_error = error.clone();
                        }
                    }
                }
            }
            let details = state
                .selected
                .and_then(|index| state.inventory.devices.get(index))
                .map(describe_device)
                .unwrap_or_else(|| "Select a device to see its matched collections.".to_string());
            drop(state);
            ui.set_details(details.into());
            ui.set_status(
                format!(
                    "Descriptor probe finished: {opened} opened read-only, {failed} failed. \
                     Feature/output/input sizes are shown per collection."
                )
                .into(),
            );
        });
    });
}

fn device_entry(device: &DeviceRow) -> DeviceEntry {
    DeviceEntry {
        title: device.name.clone().into(),
        subtitle: format!(
            "{} · {} · {} collection(s)",
            device.usb_id,
            state_label(device),
            device.collections.len()
        )
        .into(),
        ready: device.state == DeviceState::Ready,
    }
}

fn state_label(device: &DeviceRow) -> &'static str {
    match device.state {
        DeviceState::Ready => "ready",
        DeviceState::MissingControlCollection => "discovery only (no vendor collection)",
        DeviceState::AmbiguousControlCollection => "ambiguous collections (owner must choose)",
    }
}

fn describe_device(device: &DeviceRow) -> String {
    let mut text = String::new();
    text.push_str(&format!("{}\n", device.name));
    text.push_str(&format!(
        "USB {:04x}:{:04x}\n",
        device.usb_id.vendor, device.usb_id.product
    ));
    text.push_str(&format!("Stable identity: {}\n", device.identity));
    text.push_str(&format!("Serial exposed: {}\n", device.serial_present));
    text.push_str(&format!("State: {}\n\n", state_label(device)));

    text.push_str("Collections\n");
    for (index, collection) in device.collections.iter().enumerate() {
        let marker = if device.control == Some(index) {
            "control"
        } else {
            "       "
        };
        text.push_str(&format!(
            "  {marker}  {:<8}  usage {:04x}:{:04x}  interface {}\n",
            collection.role.label(),
            collection.usage_page,
            collection.usage,
            collection.interface_number
        ));
        text.push_str(&format!(
            "            access: {}\n            reports: {}\n",
            access_text(&collection.access),
            collection.report_summary()
        ));
    }
    if device.control.is_none() {
        text.push_str("\nNo single control collection was selected, so this row is read-only.\n");
    }
    text
}

fn access_text(access: &AccessState) -> String {
    match access {
        AccessState::Unprobed => "not probed (metadata only)".into(),
        AccessState::Opened => "opened in shared mode".into(),
        AccessState::Denied(reason) => format!("denied: {reason}"),
        AccessState::Busy(reason) => format!("busy: {reason}"),
        AccessState::Failed(reason) => format!("failed: {reason}"),
    }
}
