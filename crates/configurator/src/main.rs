//! Single-window configurator (Slint, Winit backend, software renderer).
//!
//! Card 01/02 scope: list the discovered physical devices with their matched
//! collections and read-only transport diagnostics. Nothing in this binary
//! writes to a device yet; controls are added as capabilities are verified.

slint::include_modules!();

use std::cell::RefCell;
use std::rc::Rc;

use peripheral_core::ids::CollectionRole;
use peripheral_host::discover::{AccessState, CollectionView, DeviceRow, DeviceState, Inventory};
use peripheral_host::{classify, collect};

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

    let inventory: Rc<RefCell<Inventory>> = Rc::new(RefCell::new(Inventory::default()));

    let refresh_ui = ui.as_weak();
    let refresh_inventory = Rc::clone(&inventory);
    ui.on_refresh(move || {
        let Some(ui) = refresh_ui.upgrade() else {
            return;
        };
        refresh(&ui, &refresh_inventory);
    });

    let select_ui = ui.as_weak();
    let select_inventory = Rc::clone(&inventory);
    ui.on_select(move |index| {
        let Some(ui) = select_ui.upgrade() else {
            return;
        };
        let inventory = select_inventory.borrow();
        let index = usize::try_from(index).ok();
        let details = match index.and_then(|i| inventory.devices.get(i)) {
            Some(device) => describe_device(device),
            None => "Select a device to see its matched collections.".to_string(),
        };
        ui.set_selected_index(index.map(|i| i as i32).unwrap_or(-1));
        ui.set_details(details.into());
    });

    refresh(&ui, &inventory);
    ui.run()
}

fn refresh(ui: &AppWindow, inventory: &Rc<RefCell<Inventory>>) {
    match collect() {
        Ok(raw) => {
            let classified = classify(&raw);
            let entries: Vec<DeviceEntry> = classified
                .devices
                .iter()
                .map(|device| DeviceEntry {
                    title: device.name.clone().into(),
                    subtitle: format!(
                        "{} · {} · {} collection(s)",
                        device.usb_id,
                        state_label(device),
                        device.collections.len()
                    )
                    .into(),
                    ready: device.state == DeviceState::Ready,
                })
                .collect();
            let count = entries.len();
            let unknown = classified.unknown.len();
            ui.set_devices(slint::ModelRc::from(Rc::new(slint::VecModel::from(
                entries,
            ))));
            ui.set_selected_index(-1);
            ui.set_details(
                if count == 0 {
                    "No supported device is attached. Ordinary input is unaffected.".to_string()
                } else {
                    "Select a device to see its matched collections.".to_string()
                }
                .into(),
            );
            ui.set_status(
                format!(
                    "Read-only inventory: {count} supported device(s), {unknown} unknown HID device(s). \
                     No device was opened and no report was sent."
                )
                .into(),
            );
            *inventory.borrow_mut() = classified;
        }
        Err(error) => {
            ui.set_devices(slint::ModelRc::from(Rc::new(
                slint::VecModel::<DeviceEntry>::default(),
            )));
            ui.set_status(format!("Inventory failed: {error}").into());
        }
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
        text.push_str("\nNo single control collection was selected, so this row is read-only.");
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

#[allow(dead_code)]
fn _keep_imports(_: CollectionRole, _: &CollectionView) {}
