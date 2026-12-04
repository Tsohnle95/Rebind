//! Device worker: owns all HID writes, off the UI thread.
//!
//! One worker serialises every command, so two handles are never open for
//! writing at the same time. Sensei commands open the
//! vendor collection, run one ordered transaction and close it. The K95 keeps
//! its handle while software lighting is active (the mode is host-owned RAM
//! state) and always sends the exit sequence on stop or shutdown.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::gkey::GAction;
use peripheral_core::k95;
use peripheral_core::sensei::{self, ButtonMap, Settings};
use peripheral_core::session::{Purpose, Session};
use peripheral_core::transport::{Report, Transport};
use peripheral_core::{Model, Rgb};
use peripheral_host::HidapiTransport;

pub enum Command {
    SenseiApply {
        path: String,
        settings: Settings,
    },
    SenseiPreview {
        path: String,
        settings: Settings,
    },
    SenseiSave {
        path: String,
    },
    SenseiSetActiveDpi {
        path: String,
        dpi: u16,
    },
    SenseiQuery {
        path: String,
    },
    SenseiButton {
        path: String,
        map: ButtonMap,
    },
    SenseiButtonReset {
        path: String,
    },
    K95Map {
        src: u32,
        dst: u32,
    },
    K95MapReset,
    K95Unmap {
        src: u32,
    },
    K95ScanStart {
        control_path: String,
        keyboard_path: String,
    },
    K95ScanStop,
    K95RemapStart {
        control_path: String,
        keyboard_path: String,
        actions: [GAction; 6],
    },
    K95RemapStop,
    K95Color {
        path: String,
        color: Rgb,
    },
    K95Stop,
    Shutdown,
}

#[derive(Clone, Debug)]
pub struct Event {
    pub model: Model,
    pub ok: bool,
    pub message: String,
    pub applied: Option<Settings>,
    pub k95_active: Option<bool>,
    pub k95_color: Option<Rgb>,
    pub readback: Option<Readback>,
}

/// What the Sensei's `0x92` readback reports after a query or write.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Readback {
    pub active_preset: u8,
    pub dpi: [u16; 2],
}

/// Opens a transport for a host-local device path. Production uses HIDAPI;
/// tests inject a recorder so the exact packet sequence can be asserted
/// without hardware.
pub type TransportFactory = Box<dyn Fn(&str) -> Result<Box<dyn Transport>, String> + Send + Sync>;

fn default_factory() -> TransportFactory {
    Box::new(|path| {
        HidapiTransport::open(path)
            .map(|transport| Box::new(transport) as Box<dyn Transport>)
            .map_err(|error| error.to_string())
    })
}

pub struct WorkerHandle {
    tx: SyncSender<Command>,
    join: Option<JoinHandle<()>>,
}

/// Start the worker and return the command sender plus the event receiver.
pub fn spawn_worker() -> Result<(WorkerHandle, Receiver<Event>), String> {
    spawn_worker_with(default_factory())
}

/// Start the worker with an injected transport factory (tests).
pub fn spawn_worker_with(
    factory: TransportFactory,
) -> Result<(WorkerHandle, Receiver<Event>), String> {
    let (tx, rx) = sync_channel(8);
    let (event_tx, event_rx) = std::sync::mpsc::channel();
    let join = std::thread::Builder::new()
        .name("device-worker".into())
        .spawn(move || run(rx, event_tx, factory))
        .map_err(|error| format!("could not start the device worker: {error}"))?;
    Ok((
        WorkerHandle {
            tx,
            join: Some(join),
        },
        event_rx,
    ))
}

impl WorkerHandle {
    pub fn sender(&self) -> SyncSender<Command> {
        self.tx.clone()
    }

    pub fn shutdown(&mut self) {
        let _ = self.tx.send(Command::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run(rx: Receiver<Command>, tx: Sender<Event>, factory: TransportFactory) {
    let mut k95_transport: Option<Box<dyn Transport>> = None;
    let mut scan_stop: Option<Arc<AtomicBool>> = None;
    let mut scan_join: Option<std::thread::JoinHandle<()>> = None;

    while let Ok(command) = rx.recv() {
        match command {
            Command::SenseiApply { path, settings } => {
                let event = sensei_apply(&path, settings, &factory);
                let _ = tx.send(event);
            }
            Command::SenseiPreview { path, settings } => {
                let event = sensei_preview(&path, settings, &factory);
                let _ = tx.send(event);
            }
            Command::SenseiSave { path } => {
                let event = sensei_save(&path, &factory);
                let _ = tx.send(event);
            }
            Command::SenseiSetActiveDpi { path, dpi } => {
                let event = sensei_set_active_dpi(&path, dpi, &factory);
                let _ = tx.send(event);
            }
            Command::SenseiQuery { path } => {
                let event = sensei_query(&path, &factory);
                let _ = tx.send(event);
            }
            Command::SenseiButton { path, map } => {
                let event = sensei_button(&path, map, &factory);
                let _ = tx.send(event);
            }
            Command::SenseiButtonReset { path } => {
                let event = sensei_button_reset(&path, &factory);
                let _ = tx.send(event);
            }
            Command::K95Map { src, dst } => {
                let event = k95_map(src, dst);
                let _ = tx.send(event);
            }
            Command::K95MapReset => {
                let event = k95_map_reset();
                let _ = tx.send(event);
            }
            Command::K95Unmap { src } => {
                let event = k95_unmap(src);
                let _ = tx.send(event);
            }
            Command::K95ScanStart {
                control_path,
                keyboard_path,
            } => {
                if scan_stop.is_some() {
                    let _ = tx.send(Event {
                        model: Model::K95Platinum,
                        ok: false,
                        message: "G-key scan is already running.".into(),
                        applied: None,
                        k95_active: None,
                        k95_color: None,
                        readback: None,
                    });
                    continue;
                }
                let stop = Arc::new(AtomicBool::new(false));
                scan_stop = Some(Arc::clone(&stop));
                scan_join = Some(spawn_scan(
                    control_path,
                    keyboard_path,
                    tx.clone(),
                    stop,
                    None,
                ));
            }
            Command::K95ScanStop => {
                if let Some(stop) = scan_stop.take() {
                    stop.store(true, Ordering::SeqCst);
                }
                if let Some(join) = scan_join.take() {
                    let _ = join.join();
                }
            }
            Command::K95RemapStart {
                control_path,
                keyboard_path,
                actions,
            } => {
                // A new map replaces whatever is running. Rebinding a key while
                // the remap is active used to be refused here, which left the
                // previous map injecting until the user stopped it by hand.
                if let Some(stop) = scan_stop.take() {
                    stop.store(true, Ordering::SeqCst);
                }
                if let Some(join) = scan_join.take() {
                    let _ = join.join();
                }
                if !peripheral_host::input::is_trusted() {
                    let _ = tx.send(Event {
                        model: Model::K95Platinum,
                        ok: false,
                        message: "G-key remap needs Accessibility permission for this app \
                                  (System Settings > Privacy & Security > Accessibility)."
                            .into(),
                        applied: None,
                        k95_active: None,
                        k95_color: None,
                        readback: None,
                    });
                    continue;
                }
                let usages = actions.iter().flat_map(|action| match action {
                    GAction::Key { usage } | GAction::Chord { usage, .. } => vec![*usage],
                    GAction::Sequence { steps } => steps.iter().map(|step| step.usage).collect(),
                    GAction::Text { .. } => Vec::new(),
                });
                for usage in usages {
                    if peripheral_host::input::keycode_for_usage(usage).is_none() {
                        let _ = tx.send(Event {
                            model: Model::K95Platinum,
                            ok: false,
                            message: format!(
                                "G-key action uses usage {usage:#04x}, which has no macOS keycode mapping."
                            ),
                            applied: None,
                            k95_active: None,
                            k95_color: None,
                            readback: None,
                        });
                        continue;
                    }
                }
                let stop = Arc::new(AtomicBool::new(false));
                scan_stop = Some(Arc::clone(&stop));
                scan_join = Some(spawn_scan(
                    control_path,
                    keyboard_path,
                    tx.clone(),
                    stop,
                    Some(actions),
                ));
            }
            Command::K95RemapStop => {
                if let Some(stop) = scan_stop.take() {
                    stop.store(true, Ordering::SeqCst);
                }
                if let Some(join) = scan_join.take() {
                    let _ = join.join();
                }
            }
            Command::K95Color { path, color } => {
                if k95_transport.is_none() {
                    match factory(&path) {
                        Ok(transport) => k95_transport = Some(transport),
                        Err(error) => {
                            let _ = tx.send(Event {
                                model: Model::K95Platinum,
                                ok: false,
                                message: format!("could not open the keyboard: {error}"),
                                applied: None,
                                k95_active: Some(false),
                                k95_color: None,
                                readback: None,
                            });
                            continue;
                        }
                    }
                }
                let transport = k95_transport.as_mut().expect("transport just ensured");
                let event = match apply_k95(transport.as_mut(), color) {
                    Ok(()) => Event {
                        model: Model::K95Platinum,
                        ok: true,
                        message: format!(
                            "Static colour {} is active. It stays only while this app runs; \
                             onboard save is not offered.",
                            color.to_hex()
                        ),
                        applied: None,
                        k95_active: Some(true),
                        k95_color: Some(color),
                        readback: None,
                    },
                    Err(error) => {
                        k95_transport = None;
                        Event {
                            model: Model::K95Platinum,
                            ok: false,
                            message: format!("keyboard write failed: {error}"),
                            applied: None,
                            k95_active: Some(false),
                            k95_color: None,
                            readback: None,
                        }
                    }
                };
                let _ = tx.send(event);
            }
            Command::K95Stop => {
                let mut message = "No software lighting session was active.".to_string();
                let mut ok = true;
                if let Some(mut transport) = k95_transport.take() {
                    match leave_k95(transport.as_mut()) {
                        Ok(()) => {
                            message =
                                "Sent the exit sequence; onboard lighting should be back.".into()
                        }
                        Err(error) => {
                            ok = false;
                            message = format!("exit sequence failed: {error}");
                        }
                    }
                }
                let _ = tx.send(Event {
                    model: Model::K95Platinum,
                    ok,
                    message,
                    applied: None,
                    k95_active: Some(false),
                    k95_color: None,
                    readback: None,
                });
            }
            Command::Shutdown => {
                if let Some(mut transport) = k95_transport.take() {
                    let _ = leave_k95(transport.as_mut());
                }
                break;
            }
        }
    }

    if let Some(mut transport) = k95_transport.take() {
        let _ = leave_k95(transport.as_mut());
    }
}

fn sensei_apply(path: &str, settings: Settings, factory: &TransportFactory) -> Event {
    let reports = match settings.encode_apply() {
        Ok(reports) => reports,
        Err(error) => {
            return Event {
                model: Model::Sensei310,
                ok: false,
                message: format!("settings rejected before sending: {error}"),
                applied: None,
                k95_active: None,
                k95_color: None,
                readback: None,
            };
        }
    };
    let transport = match factory(path) {
        Ok(transport) => transport,
        Err(error) => {
            return Event {
                model: Model::Sensei310,
                ok: false,
                message: format!("could not open the mouse: {error}"),
                applied: None,
                k95_active: None,
                k95_color: None,
                readback: None,
            };
        }
    };

    let mut session = Session::new(transport, reports.len() + 2, sensei::COMMAND_GAP);
    let generation = session.generation();
    for (index, report) in reports.iter().enumerate() {
        if let Err(error) = session.queue(
            generation,
            Purpose::Apply,
            report.clone(),
            STEP_LABELS.get(index).copied().unwrap_or("apply"),
        ) {
            return Event {
                model: Model::Sensei310,
                ok: false,
                message: format!("queue rejected: {error}"),
                applied: None,
                k95_active: None,
                k95_color: None,
                readback: None,
            };
        }
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut completed = 0usize;
    let mut failures: Vec<String> = Vec::new();
    while session.pending() > 0 && Instant::now() < deadline {
        let outcomes = session.run_pending(Instant::now());
        if outcomes.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        for outcome in outcomes {
            match outcome.result {
                Ok(()) => completed += 1,
                Err(error) => failures.push(format!("{}: {error}", outcome.label)),
            }
        }
    }

    if failures.is_empty() && completed == reports.len() {
        let readback = read_settings(path, factory);
        let readback_values = readback.as_ref().map(|settings| Readback {
            active_preset: settings.active_preset,
            dpi: settings.dpi_presets,
        });
        let message = match readback {
            Some(readback) => format!(
                "Applied {completed} step(s). Device readback: active preset {} at {} DPI; \
                 preset 1 {} DPI, preset 2 {} DPI.",
                readback.active_preset + 1,
                readback.dpi_presets[usize::from(readback.active_preset)],
                readback.dpi_presets[0],
                readback.dpi_presets[1]
            ),
            None => format!(
                "Applied {completed} step(s), but the DPI readback did not parse; values are \
                 a submission, not a confirmed state."
            ),
        };
        Event {
            model: Model::Sensei310,
            ok: true,
            message,
            applied: Some(settings),
            k95_active: None,
            k95_color: None,
            readback: readback_values,
        }
    } else {
        Event {
            model: Model::Sensei310,
            ok: false,
            message: format!(
                "{completed} of {} step(s) completed. Failures: {}",
                reports.len(),
                if failures.is_empty() {
                    "timed out waiting for the write gap".to_string()
                } else {
                    failures.join("; ")
                }
            ),
            applied: None,
            k95_active: None,
            k95_color: None,
            readback: None,
        }
    }
}

const STEP_LABELS: [&str; 5] = [
    "dpi preset 1",
    "dpi preset 2",
    "logo colour",
    "wheel colour",
    "buttons",
];

fn write_button_map(
    path: &str,
    map: &ButtonMap,
    factory: &TransportFactory,
    message: String,
) -> Event {
    let fail = |message: String| Event {
        model: Model::Sensei310,
        ok: false,
        message,
        applied: None,
        k95_active: None,
        k95_color: None,
        readback: None,
    };
    let report = match map.encode() {
        Ok(report) => report,
        Err(error) => return fail(format!("button map rejected: {error}")),
    };
    let mut transport = match factory(path) {
        Ok(transport) => transport,
        Err(error) => return fail(format!("could not open the mouse: {error}")),
    };
    if let Err(error) = transport.write(&report) {
        return fail(format!("writing the button map: {error}"));
    }
    Event {
        model: Model::Sensei310,
        ok: true,
        message,
        applied: None,
        k95_active: None,
        k95_color: None,
        readback: None,
    }
}

fn sensei_button(path: &str, map: ButtonMap, factory: &TransportFactory) -> Event {
    write_button_map(
        path,
        &map,
        factory,
        "Sent the full 8-button map; nothing saved.".to_string(),
    )
}

fn sensei_button_reset(path: &str, factory: &TransportFactory) -> Event {
    write_button_map(
        path,
        &ButtonMap::default_map(),
        factory,
        "Sent the documented default 8-button map; nothing saved.".to_string(),
    )
}

#[cfg(target_os = "macos")]
fn k95_map(src: u32, dst: u32) -> Event {
    use peripheral_host::hostkeymap::{self, KeyMapping};
    let mapping = KeyMapping::new(src, dst);
    match hostkeymap::apply(&[mapping]) {
        Ok(active) => Event {
            model: Model::K95Platinum,
            ok: true,
            message: format!(
                "Host mapping applied: usage {src:#04x} -> {dst:#04x}. {} mapping(s) active; \
                 host-only and ends on reconnect.",
                active.len()
            ),
            applied: None,
            k95_active: None,
            k95_color: None,
            readback: None,
        },
        Err(error) => Event {
            model: Model::K95Platinum,
            ok: false,
            message: format!("host mapping failed: {error}"),
            applied: None,
            k95_active: None,
            k95_color: None,
            readback: None,
        },
    }
}

#[cfg(not(target_os = "macos"))]
fn k95_map(_src: u32, _dst: u32) -> Event {
    Event {
        model: Model::K95Platinum,
        ok: false,
        message: "host key mapping is macOS-only".into(),
        applied: None,
        k95_active: None,
        k95_color: None,
        readback: None,
    }
}

#[cfg(target_os = "macos")]
fn k95_map_reset() -> Event {
    use peripheral_host::hostkeymap;
    match hostkeymap::restore() {
        Ok(removed) => Event {
            model: Model::K95Platinum,
            ok: true,
            message: format!("Removed {removed} host mapping(s) owned by this app."),
            applied: None,
            k95_active: None,
            k95_color: None,
            readback: None,
        },
        Err(error) => Event {
            model: Model::K95Platinum,
            ok: false,
            message: format!("restoring host mappings failed: {error}"),
            applied: None,
            k95_active: None,
            k95_color: None,
            readback: None,
        },
    }
}

#[cfg(not(target_os = "macos"))]
fn k95_map_reset() -> Event {
    Event {
        model: Model::K95Platinum,
        ok: false,
        message: "host key mapping is macOS-only".into(),
        applied: None,
        k95_active: None,
        k95_color: None,
        readback: None,
    }
}

fn log_scan(message: &str) {
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/tmp/periferal-gkey-scan.log")
    {
        let _ = writeln!(file, "{message}");
    }
    eprintln!("{message}");
}

fn spawn_scan(
    control_path: String,
    keyboard_path: String,
    tx: Sender<Event>,
    stop: Arc<AtomicBool>,
    actions: Option<[GAction; 6]>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("k95-gkey-scan".into())
        .spawn(move || scan_gkeys(&control_path, &keyboard_path, &tx, &stop, actions))
        .expect("spawn G-key scan thread")
}

fn scan_gkeys(
    control_path: &str,
    keyboard_path: &str,
    tx: &Sender<Event>,
    stop: &AtomicBool,
    actions: Option<[GAction; 6]>,
) {
    let remap = actions.is_some();
    use peripheral_core::k95;
    use peripheral_core::transport::ReportKind;

    let event = |message: String| Event {
        model: Model::K95Platinum,
        ok: true,
        message,
        applied: None,
        k95_active: None,
        k95_color: None,
        readback: None,
    };
    let fail = |message: String| Event {
        model: Model::K95Platinum,
        ok: false,
        message,
        applied: None,
        k95_active: None,
        k95_color: None,
        readback: None,
    };

    let mut control = match HidapiTransport::open(control_path) {
        Ok(control) => control,
        Err(error) => {
            let _ = tx.send(fail(format!("G-key scan: could not open control: {error}")));
            return;
        }
    };
    for report in k95::encode_enter_software_mode() {
        if let Err(error) = control.write(&report) {
            let _ = tx.send(fail(format!("G-key scan: mode write failed: {error}")));
            return;
        }
        std::thread::sleep(k95::COMMAND_GAP);
    }
    std::thread::sleep(k95::MODE_GAP);
    log_scan(if remap {
        "G-key remap started in software input mode"
    } else {
        "G-key scan started in software input mode"
    });
    if let Some(map) = &actions {
        // Record exactly which map this scan is injecting; the old failure mode
        // was a running scan with a previous map and no way to see it.
        let labels: Vec<String> = map
            .iter()
            .enumerate()
            .map(|(index, action)| format!("G{}={}", index + 1, action.label()))
            .collect();
        log_scan(&format!("G-key remap map: {}", labels.join(" ")));
    }
    let _ = tx.send(event(if remap {
        "G-key remap active: G1-G6 now inject their chosen keys. Press Stop when done.".into()
    } else {
        "G-key scan started in software input mode. Press G1-G6; press Stop when done.".into()
    }));

    let mut keyboard = match HidapiTransport::open(keyboard_path) {
        Ok(keyboard) => keyboard,
        Err(error) => {
            let _ = tx.send(fail(format!(
                "G-key scan: could not open keyboard collection: {error}"
            )));
            for report in k95::encode_leave_software_mode() {
                let _ = control.write(&report);
            }
            return;
        }
    };

    let mut previous = [false; 6];
    let mut held = [false; 6];
    while !stop.load(Ordering::SeqCst) {
        let mut buffer = [0u8; 64];
        match keyboard.read(ReportKind::Input, &mut buffer, Duration::from_millis(100)) {
            Ok(count) if count >= 2 && buffer[0] == 0x03 => {
                let mut current = [false; 6];
                for (index, slot) in current.iter_mut().enumerate() {
                    let bit = 120 + index;
                    let byte = buffer.get(1 + bit / 8).copied().unwrap_or(0);
                    *slot = byte & (1 << (bit % 8)) != 0;
                }
                if current != previous {
                    let mut labels = Vec::new();
                    if let Some(map) = &actions {
                        for index in 0..6 {
                            if current[index] == previous[index] {
                                continue;
                            }
                            let action = &map[index];
                            if current[index] {
                                match action {
                                    GAction::Key { usage } => {
                                        if let Err(error) =
                                            peripheral_host::input::key_with_flags(*usage, true, 0)
                                        {
                                            log_scan(&format!(
                                                "G{} injection failed: {error}",
                                                index + 1
                                            ));
                                        } else {
                                            held[index] = true;
                                        }
                                    }
                                    GAction::Chord { modifiers, usage } => {
                                        if let Err(error) = peripheral_host::input::key_with_flags(
                                            *usage, true, *modifiers,
                                        ) {
                                            log_scan(&format!(
                                                "G{} injection failed: {error}",
                                                index + 1
                                            ));
                                        } else {
                                            held[index] = true;
                                        }
                                    }
                                    GAction::Text { text } => {
                                        if let Err(error) = peripheral_host::input::text(text) {
                                            log_scan(&format!(
                                                "G{} text failed: {error}",
                                                index + 1
                                            ));
                                        }
                                    }
                                    GAction::Sequence { steps } => {
                                        for step in steps {
                                            let _ = peripheral_host::input::key_with_flags(
                                                step.usage,
                                                true,
                                                step.modifiers,
                                            );
                                            std::thread::sleep(Duration::from_millis(12));
                                            let _ = peripheral_host::input::key_with_flags(
                                                step.usage,
                                                false,
                                                step.modifiers,
                                            );
                                            std::thread::sleep(Duration::from_millis(12));
                                        }
                                    }
                                }
                                labels.push(format!("G{}->{}", index + 1, action.label()));
                            } else {
                                match action {
                                    GAction::Key { usage } => {
                                        let _ = peripheral_host::input::key_with_flags(
                                            *usage, false, 0,
                                        );
                                        held[index] = false;
                                    }
                                    GAction::Chord { modifiers, usage } => {
                                        let _ = peripheral_host::input::key_with_flags(
                                            *usage, false, *modifiers,
                                        );
                                        held[index] = false;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    let down: Vec<String> = current
                        .iter()
                        .enumerate()
                        .filter(|(_, pressed)| **pressed)
                        .map(|(index, _)| format!("G{}", index + 1))
                        .collect();
                    let message = if remap {
                        format!(
                            "G-key remap: {} (pressed: {})",
                            if labels.is_empty() {
                                "no mapped change".to_string()
                            } else {
                                labels.join(", ")
                            },
                            if down.is_empty() {
                                "none".to_string()
                            } else {
                                down.join(", ")
                            }
                        )
                    } else if down.is_empty() {
                        "G-key scan: released".to_string()
                    } else {
                        format!("G-key scan: {} down", down.join(", "))
                    };
                    log_scan(&message);
                    let _ = tx.send(event(message));
                    previous = current;
                }
            }
            Ok(_) => {}
            Err(peripheral_core::TransportError::Timeout(_)) => {}
            Err(error) => {
                let _ = tx.send(fail(format!("G-key scan: keyboard read failed: {error}")));
                break;
            }
        }
    }

    for report in k95::encode_leave_software_mode() {
        let _ = control.write(&report);
        std::thread::sleep(k95::MODE_GAP);
    }
    if remap {
        for (index, pressed) in held.iter().enumerate() {
            if !*pressed {
                continue;
            }
            match actions.as_ref().map(|map| &map[index]) {
                Some(GAction::Key { usage }) => {
                    let _ = peripheral_host::input::key_with_flags(*usage, false, 0);
                }
                Some(GAction::Chord { modifiers, usage }) => {
                    let _ = peripheral_host::input::key_with_flags(*usage, false, *modifiers);
                }
                _ => {}
            }
        }
    }
    log_scan("G-key scan/remap stopped; hardware input mode restored");
    let _ = tx.send(event(
        "G-key scan/remap stopped; hardware input mode restored.".into(),
    ));
}

#[cfg(target_os = "macos")]
fn k95_unmap(src: u32) -> Event {
    use peripheral_host::hostkeymap;
    match hostkeymap::remove_source(src) {
        Ok(true) => Event {
            model: Model::K95Platinum,
            ok: true,
            message: format!("Cleared the host binding for usage {src:#04x}."),
            applied: None,
            k95_active: None,
            k95_color: None,
            readback: None,
        },
        Ok(false) => Event {
            model: Model::K95Platinum,
            ok: true,
            message: format!("Usage {src:#04x} had no app-owned host binding."),
            applied: None,
            k95_active: None,
            k95_color: None,
            readback: None,
        },
        Err(error) => Event {
            model: Model::K95Platinum,
            ok: false,
            message: format!("clearing the binding failed: {error}"),
            applied: None,
            k95_active: None,
            k95_color: None,
            readback: None,
        },
    }
}

#[cfg(not(target_os = "macos"))]
fn k95_unmap(_src: u32) -> Event {
    Event {
        model: Model::K95Platinum,
        ok: false,
        message: "host key mapping is macOS-only".into(),
        applied: None,
        k95_active: None,
        k95_color: None,
        readback: None,
    }
}

fn sensei_query(path: &str, factory: &TransportFactory) -> Event {
    let fail = |message: String| Event {
        model: Model::Sensei310,
        ok: false,
        message,
        applied: None,
        k95_active: None,
        k95_color: None,
        readback: None,
    };
    let mut transport = match factory(path) {
        Ok(transport) => transport,
        Err(error) => return fail(format!("could not open the mouse: {error}")),
    };
    match read_settings_with(&mut transport) {
        Ok(settings) => Event {
            model: Model::Sensei310,
            ok: true,
            message: format!(
                "Device reports active preset {} at {} DPI; preset 1 {} DPI, preset 2 {} DPI.",
                settings.active_preset + 1,
                settings.dpi_presets[usize::from(settings.active_preset)],
                settings.dpi_presets[0],
                settings.dpi_presets[1]
            ),
            applied: None,
            k95_active: None,
            k95_color: None,
            readback: Some(Readback {
                active_preset: settings.active_preset,
                dpi: settings.dpi_presets,
            }),
        },
        Err(error) => fail(format!("settings readback failed: {error}")),
    }
}

fn sensei_set_active_dpi(path: &str, dpi: u16, factory: &TransportFactory) -> Event {
    let fail = |message: String| Event {
        model: Model::Sensei310,
        ok: false,
        message,
        applied: None,
        k95_active: None,
        k95_color: None,
        readback: None,
    };
    if let Err(error) = sensei::dpi_to_value(dpi) {
        return fail(format!("DPI value rejected: {error}"));
    }
    let mut transport = match factory(path) {
        Ok(transport) => transport,
        Err(error) => return fail(format!("could not open the mouse: {error}")),
    };
    let before = match read_settings_with(&mut transport) {
        Ok(settings) => settings,
        Err(error) => return fail(format!("could not read settings: {error}")),
    };
    let preset = match before.active_preset {
        0 => sensei::DpiPreset::One,
        1 => sensei::DpiPreset::Two,
        other => return fail(format!("unknown active preset {other}")),
    };
    let report = match sensei::encode_dpi_preset(preset, dpi) {
        Ok(report) => report,
        Err(error) => return fail(format!("DPI value rejected: {error}")),
    };
    if let Err(error) = transport.write(&report) {
        return fail(format!("writing DPI: {error}"));
    }
    std::thread::sleep(Duration::from_millis(60));
    let after = match read_settings_with(&mut transport) {
        Ok(settings) => settings,
        Err(error) => return fail(format!("could not verify settings: {error}")),
    };
    let active = usize::from(after.active_preset);
    if after.active_preset != before.active_preset {
        return fail("the active preset changed unexpectedly".into());
    }
    if after.dpi_presets[active] != dpi {
        return fail(format!(
            "readback mismatch: device reports {} DPI, requested {dpi}",
            after.dpi_presets[active]
        ));
    }
    Event {
        model: Model::Sensei310,
        ok: true,
        message: format!(
            "Active preset {} set to {dpi} DPI and verified by device readback \
             (preset 1 {}, preset 2 {}). Nothing saved.",
            after.active_preset + 1,
            after.dpi_presets[0],
            after.dpi_presets[1]
        ),
        applied: None,
        k95_active: None,
        k95_color: None,
        readback: Some(Readback {
            active_preset: after.active_preset,
            dpi: after.dpi_presets,
        }),
    }
}

fn read_settings_with(
    transport: &mut Box<dyn Transport>,
) -> Result<sensei::SettingsReadback, String> {
    transport
        .write(&sensei::encode_settings_query())
        .map_err(|error| error.to_string())?;
    let mut buffer = [0u8; 64];
    let count = transport
        .read(
            peripheral_core::transport::ReportKind::Input,
            &mut buffer,
            Duration::from_millis(300),
        )
        .map_err(|error| error.to_string())?;
    sensei::SettingsReadback::parse(&buffer[..count]).ok_or_else(|| {
        format!(
            "unexpected settings reply: {}",
            peripheral_core::to_hex(&buffer[..count])
        )
    })
}

/// Read the `0x92` settings block from a fresh handle after an apply, so the
/// UI can show what the device actually reports instead of only "sent".
fn read_settings(path: &str, factory: &TransportFactory) -> Option<sensei::SettingsReadback> {
    let mut transport = factory(path).ok()?;
    transport.write(&sensei::encode_settings_query()).ok()?;
    let mut buffer = [0u8; 64];
    let count = transport
        .read(
            peripheral_core::transport::ReportKind::Input,
            &mut buffer,
            Duration::from_millis(300),
        )
        .ok()?;
    sensei::SettingsReadback::parse(&buffer[..count])
}

fn sensei_preview(path: &str, settings: Settings, factory: &TransportFactory) -> Event {
    let reports = settings.encode_preview();
    let mut transport = match factory(path) {
        Ok(transport) => transport,
        Err(error) => {
            return Event {
                model: Model::Sensei310,
                ok: false,
                message: format!("could not open the mouse: {error}"),
                applied: None,
                k95_active: None,
                k95_color: None,
                readback: None,
            };
        }
    };
    for report in &reports {
        if let Err(error) = transport.write(report) {
            return Event {
                model: Model::Sensei310,
                ok: false,
                message: format!("preview write failed: {error}"),
                applied: None,
                k95_active: None,
                k95_color: None,
                readback: None,
            };
        }
        std::thread::sleep(sensei::COMMAND_GAP);
    }
    Event {
        model: Model::Sensei310,
        ok: true,
        message: "Preview sent (both zones, final colour only). Nothing was saved.".into(),
        applied: None,
        k95_active: None,
        k95_color: None,
        readback: None,
    }
}

fn sensei_save(path: &str, factory: &TransportFactory) -> Event {
    let mut transport = match factory(path) {
        Ok(transport) => transport,
        Err(error) => {
            return Event {
                model: Model::Sensei310,
                ok: false,
                message: format!("could not open the mouse: {error}"),
                applied: None,
                k95_active: None,
                k95_color: None,
                readback: None,
            };
        }
    };
    let report = sensei::encode_save();
    match transport.write(&report) {
        Ok(()) => Event {
            model: Model::Sensei310,
            ok: true,
            message: format!(
                "Save sent ({} bytes). The mouse does not confirm flash writes - unplug it and \
                 check that the settings survived.",
                report.payload.len()
            ),
            applied: None,
            k95_active: None,
            k95_color: None,
            readback: None,
        },
        Err(error) => Event {
            model: Model::Sensei310,
            ok: false,
            message: format!("save failed: {error}"),
            applied: None,
            k95_active: None,
            k95_color: None,
            readback: None,
        },
    }
}

fn apply_k95(transport: &mut dyn Transport, color: Rgb) -> Result<(), String> {
    let mut packets = k95::encode_enter_software_mode();
    packets.extend(k95::encode_static_color(color));
    write_packets(transport, &packets, k95::COMMAND_GAP)
}

fn leave_k95(transport: &mut dyn Transport) -> Result<(), String> {
    write_packets(transport, &k95::encode_leave_software_mode(), k95::MODE_GAP)
}

fn write_packets(
    transport: &mut dyn Transport,
    packets: &[Report],
    gap: Duration,
) -> Result<(), String> {
    for (index, packet) in packets.iter().enumerate() {
        transport
            .write(packet)
            .map_err(|error| format!("packet {index}: {error}"))?;
        if index + 1 < packets.len() {
            std::thread::sleep(gap);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use peripheral_core::sensei::ButtonAction;
    use peripheral_core::transport::{ReportKind, TransportError};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Recorder {
        writes: Arc<Mutex<Vec<Report>>>,
    }

    impl Transport for Recorder {
        fn write(&mut self, report: &Report) -> Result<(), TransportError> {
            self.writes.lock().unwrap().push(report.clone());
            Ok(())
        }

        fn read(
            &mut self,
            _kind: ReportKind,
            _buf: &mut [u8],
            timeout: Duration,
        ) -> Result<usize, TransportError> {
            Err(TransportError::Timeout(timeout))
        }
    }

    fn factory(recorder: Recorder) -> TransportFactory {
        Box::new(move |_path| Ok(Box::new(recorder.clone())))
    }

    fn next_event(events: &Receiver<Event>) -> Event {
        events
            .recv_timeout(Duration::from_secs(2))
            .expect("worker event")
    }

    fn sensei_settings() -> Settings {
        Settings {
            logo: Rgb::RED,
            wheel: Rgb::BLUE,
            dpi_preset_1: 800,
            dpi_preset_2: 1600,
            buttons: None,
        }
    }

    #[test]
    fn k95_colour_writes_the_plan_and_shutdown_sends_the_exit() {
        let recorder = Recorder::default();
        let (mut worker, events) = spawn_worker_with(factory(recorder.clone())).unwrap();
        let commands = worker.sender();
        commands
            .send(Command::K95Color {
                path: "test".into(),
                color: Rgb::BLUE,
            })
            .unwrap();
        let event = next_event(&events);
        assert!(event.ok, "{}", event.message);
        assert_eq!(event.k95_active, Some(true));
        assert_eq!(recorder.writes.lock().unwrap().len(), 20);

        worker.shutdown();
        let writes = recorder.writes.lock().unwrap();
        assert_eq!(
            writes.len(),
            22,
            "shutdown must send exactly two exit packets"
        );
        assert_eq!(writes[20].payload[..3], [0x07, 0x04, 0x01]);
        assert_eq!(writes[21].payload[..3], [0x07, 0x04, 0x01]);
        assert!(writes.iter().all(|report| report.payload.len() == 64));
    }

    #[test]
    fn k95_stop_sends_the_exit_once_and_shutdown_does_not_repeat_it() {
        let recorder = Recorder::default();
        let (mut worker, events) = spawn_worker_with(factory(recorder.clone())).unwrap();
        let commands = worker.sender();
        commands
            .send(Command::K95Color {
                path: "test".into(),
                color: Rgb::RED,
            })
            .unwrap();
        assert!(next_event(&events).ok);
        commands.send(Command::K95Stop).unwrap();
        let event = next_event(&events);
        assert!(event.ok);
        assert_eq!(event.k95_active, Some(false));
        assert_eq!(recorder.writes.lock().unwrap().len(), 22);

        worker.shutdown();
        assert_eq!(recorder.writes.lock().unwrap().len(), 22);
    }

    #[test]
    fn sensei_apply_writes_dpi_then_lighting_in_order() {
        let recorder = Recorder::default();
        let (mut worker, events) = spawn_worker_with(factory(recorder.clone())).unwrap();
        worker
            .sender()
            .send(Command::SenseiApply {
                path: "test".into(),
                settings: sensei_settings(),
            })
            .unwrap();
        let event = next_event(&events);
        assert!(event.ok, "{}", event.message);
        assert!(event.applied.is_some());

        let writes = recorder.writes.lock().unwrap();
        // Four apply reports, then the read-only 0x92 verification query.
        assert_eq!(writes.len(), 5);
        assert_eq!(writes[0].payload[..3], [0x53, 0x00, 0x01]);
        assert_eq!(writes[1].payload[..3], [0x53, 0x00, 0x02]);
        assert_eq!(writes[2].payload[..3], [0x5b, 0x00, 0x00]);
        assert_eq!(writes[3].payload[..3], [0x5b, 0x00, 0x01]);
        assert_eq!(writes[4].payload[0], 0x92);
        drop(writes);
        worker.shutdown();
    }

    #[derive(Clone)]
    struct SenseiFake {
        dpi: Arc<Mutex<[u16; 2]>>,
        active: u8,
        honor_writes: bool,
        writes: Arc<Mutex<Vec<Report>>>,
    }

    impl SenseiFake {
        fn new(honor_writes: bool) -> Self {
            Self {
                dpi: Arc::new(Mutex::new([800, 1600])),
                active: 1,
                honor_writes,
                writes: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    impl Transport for SenseiFake {
        fn write(&mut self, report: &Report) -> Result<(), TransportError> {
            self.writes.lock().unwrap().push(report.clone());
            if report.payload.first() == Some(&0x53) {
                let preset = usize::from(report.payload[2].saturating_sub(1));
                let code = report.payload[3];
                if self.honor_writes && preset < 2 {
                    self.dpi.lock().unwrap()[preset] = 100 * (1 + u16::from(code));
                }
            }
            Ok(())
        }

        fn read(
            &mut self,
            kind: ReportKind,
            buf: &mut [u8],
            timeout: Duration,
        ) -> Result<usize, TransportError> {
            if kind != ReportKind::Input {
                return Err(TransportError::Timeout(timeout));
            }
            let dpi = *self.dpi.lock().unwrap();
            let code = |value: u16| ((value / 100) - 1) as u8;
            let mut frame = [0u8; 64];
            frame[0] = 0x01;
            frame[1] = self.active + 1;
            frame[2] = code(dpi[0]);
            frame[4] = code(dpi[1]);
            let count = buf.len().min(frame.len());
            buf[..count].copy_from_slice(&frame[..count]);
            Ok(count)
        }
    }

    #[test]
    fn button_map_sends_the_full_eight_button_table() {
        let recorder = Recorder::default();
        let (mut worker, events) = spawn_worker_with(factory(recorder.clone())).unwrap();
        worker
            .sender()
            .send(Command::SenseiButton {
                path: "test".into(),
                map: ButtonMap::default_map()
                    .with(4, ButtonAction::Keyboard { usage: 0x05 })
                    .unwrap(),
            })
            .unwrap();
        let event = next_event(&events);
        assert!(event.ok, "{}", event.message);
        let writes = recorder.writes.lock().unwrap();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].payload[..2], [0x31, 0x00]);
        assert_eq!(
            writes[0].payload[2 + 4 * 5..2 + 4 * 5 + 5],
            [0x51, 0x05, 0, 0, 0]
        );
        assert_eq!(writes[0].payload.len(), 42);
        drop(writes);

        worker
            .sender()
            .send(Command::SenseiButtonReset {
                path: "test".into(),
            })
            .unwrap();
        let event = next_event(&events);
        assert!(event.ok, "{}", event.message);
        let writes = recorder.writes.lock().unwrap();
        assert_eq!(writes.len(), 2);
        assert_eq!(
            writes[1].payload[2 + 4 * 5..2 + 4 * 5 + 5],
            [0x05, 0, 0, 0, 0]
        );
        worker.shutdown();
    }

    #[test]
    fn save_reports_the_write_without_claiming_confirmation() {
        let recorder = Recorder::default();
        let (mut worker, events) = spawn_worker_with(factory(recorder.clone())).unwrap();
        worker
            .sender()
            .send(Command::SenseiSave {
                path: "test".into(),
            })
            .unwrap();
        let event = next_event(&events);
        assert!(event.ok, "{}", event.message);
        assert_eq!(
            event.message,
            "Save sent (2 bytes). The mouse does not confirm flash writes - unplug it and check \
             that the settings survived."
        );
        let writes = recorder.writes.lock().unwrap();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].payload[..2], [0x59, 0x00]);
        drop(writes);
        worker.shutdown();
    }

    #[test]
    fn querying_the_device_reports_active_preset_and_values() {
        let fake = SenseiFake::new(true);
        let factory: TransportFactory = Box::new(move |_path| Ok(Box::new(fake.clone())));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        worker
            .sender()
            .send(Command::SenseiQuery {
                path: "test".into(),
            })
            .unwrap();
        let event = next_event(&events);
        assert!(event.ok, "{}", event.message);
        assert!(
            event.message.contains("active preset 2"),
            "{}",
            event.message
        );
        assert!(event.message.contains("1600 DPI"), "{}", event.message);
        worker.shutdown();
    }

    #[test]
    fn setting_current_dpi_verifies_by_readback() {
        let fake = SenseiFake::new(true);
        let dpi = Arc::clone(&fake.dpi);
        let factory: TransportFactory = Box::new(move |_path| Ok(Box::new(fake.clone())));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        worker
            .sender()
            .send(Command::SenseiSetActiveDpi {
                path: "test".into(),
                dpi: 1200,
            })
            .unwrap();
        let event = next_event(&events);
        assert!(event.ok, "{}", event.message);
        assert!(event.message.contains("1200"), "{}", event.message);
        assert_eq!(dpi.lock().unwrap()[1], 1200);
        worker.shutdown();
    }

    #[test]
    fn a_device_that_ignores_the_write_fails_verification() {
        let fake = SenseiFake::new(false);
        let factory: TransportFactory = Box::new(move |_path| Ok(Box::new(fake.clone())));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        worker
            .sender()
            .send(Command::SenseiSetActiveDpi {
                path: "test".into(),
                dpi: 1200,
            })
            .unwrap();
        let event = next_event(&events);
        assert!(!event.ok);
        assert!(
            event.message.contains("readback mismatch"),
            "{}",
            event.message
        );
        worker.shutdown();
    }

    #[test]
    fn invalid_current_dpi_is_rejected_without_touching_the_device() {
        let recorder = Recorder::default();
        let (mut worker, events) = spawn_worker_with(factory(recorder.clone())).unwrap();
        worker
            .sender()
            .send(Command::SenseiSetActiveDpi {
                path: "test".into(),
                dpi: 850,
            })
            .unwrap();
        let event = next_event(&events);
        assert!(!event.ok);
        assert!(event.message.contains("rejected"));
        assert!(recorder.writes.lock().unwrap().is_empty());
        worker.shutdown();
    }

    #[test]
    fn transport_open_failure_is_reported_without_panicking() {
        let factory: TransportFactory = Box::new(|_path| Err("no device".into()));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        worker
            .sender()
            .send(Command::SenseiPreview {
                path: "test".into(),
                settings: sensei_settings(),
            })
            .unwrap();
        let event = next_event(&events);
        assert!(!event.ok);
        assert!(event.message.contains("no device"));
        worker.shutdown();
    }
}
