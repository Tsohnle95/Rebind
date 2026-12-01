//! Device worker: owns all HID writes, off the UI thread.
//!
//! One worker serialises every command, so two handles are never open for
//! writing at the same time. Sensei commands open the
//! vendor collection, run one ordered transaction and close it. The K95 keeps
//! its handle while software lighting is active (the mode is host-owned RAM
//! state) and always sends the exit sequence on stop or shutdown.

use std::sync::mpsc::{Receiver, Sender, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use peripheral_core::k95;
use peripheral_core::sensei::{self, Settings};
use peripheral_core::session::{Purpose, Session};
use peripheral_core::transport::{Report, Transport};
use peripheral_core::{Model, Rgb};
use peripheral_host::HidapiTransport;

pub enum Command {
    SenseiApply { path: String, settings: Settings },
    SenseiPreview { path: String, settings: Settings },
    SenseiSave { path: String },
    K95Color { path: String, color: Rgb },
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
}

pub struct WorkerHandle {
    tx: SyncSender<Command>,
    join: Option<JoinHandle<()>>,
}

/// Start the worker and return the command sender plus the event receiver.
pub fn spawn_worker() -> Result<(WorkerHandle, Receiver<Event>), String> {
    let (tx, rx) = sync_channel(8);
    let (event_tx, event_rx) = std::sync::mpsc::channel();
    let join = std::thread::Builder::new()
        .name("device-worker".into())
        .spawn(move || run(rx, event_tx))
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

fn run(rx: Receiver<Command>, tx: Sender<Event>) {
    let mut k95_transport: Option<HidapiTransport> = None;

    while let Ok(command) = rx.recv() {
        match command {
            Command::SenseiApply { path, settings } => {
                let event = sensei_apply(&path, settings);
                let _ = tx.send(event);
            }
            Command::SenseiPreview { path, settings } => {
                let event = sensei_preview(&path, settings);
                let _ = tx.send(event);
            }
            Command::SenseiSave { path } => {
                let event = sensei_save(&path);
                let _ = tx.send(event);
            }
            Command::K95Color { path, color } => {
                if k95_transport.is_none() {
                    match HidapiTransport::open(&path) {
                        Ok(transport) => k95_transport = Some(transport),
                        Err(error) => {
                            let _ = tx.send(Event {
                                model: Model::K95Platinum,
                                ok: false,
                                message: format!("could not open the keyboard: {error}"),
                                applied: None,
                                k95_active: Some(false),
                            });
                            continue;
                        }
                    }
                }
                let transport = k95_transport.as_mut().expect("transport just ensured");
                let event = match apply_k95(transport, color) {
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
                    },
                    Err(error) => {
                        k95_transport = None;
                        Event {
                            model: Model::K95Platinum,
                            ok: false,
                            message: format!("keyboard write failed: {error}"),
                            applied: None,
                            k95_active: Some(false),
                        }
                    }
                };
                let _ = tx.send(event);
            }
            Command::K95Stop => {
                let mut message = "No software lighting session was active.".to_string();
                let mut ok = true;
                if let Some(mut transport) = k95_transport.take() {
                    match leave_k95(&mut transport) {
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
                });
            }
            Command::Shutdown => {
                if let Some(mut transport) = k95_transport.take() {
                    let _ = leave_k95(&mut transport);
                }
                break;
            }
        }
    }

    if let Some(mut transport) = k95_transport.take() {
        let _ = leave_k95(&mut transport);
    }
}

fn sensei_apply(path: &str, settings: Settings) -> Event {
    let reports = match settings.encode_apply() {
        Ok(reports) => reports,
        Err(error) => {
            return Event {
                model: Model::Sensei310,
                ok: false,
                message: format!("settings rejected before sending: {error}"),
                applied: None,
                k95_active: None,
            };
        }
    };
    let transport = match HidapiTransport::open(path) {
        Ok(transport) => transport,
        Err(error) => {
            return Event {
                model: Model::Sensei310,
                ok: false,
                message: format!("could not open the mouse: {error}"),
                applied: None,
                k95_active: None,
            };
        }
    };

    let mut session = Session::new(Box::new(transport), reports.len() + 2, sensei::COMMAND_GAP);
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
        Event {
            model: Model::Sensei310,
            ok: true,
            message: format!(
                "Applied {completed} step(s) with no transport error. This is a submission, \
                 not a hardware readback; the mouse does not acknowledge these commands."
            ),
            applied: Some(settings),
            k95_active: None,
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

fn sensei_preview(path: &str, settings: Settings) -> Event {
    let reports = settings.encode_preview();
    let mut transport = match HidapiTransport::open(path) {
        Ok(transport) => transport,
        Err(error) => {
            return Event {
                model: Model::Sensei310,
                ok: false,
                message: format!("could not open the mouse: {error}"),
                applied: None,
                k95_active: None,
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
    }
}

fn sensei_save(path: &str) -> Event {
    let mut transport = match HidapiTransport::open(path) {
        Ok(transport) => transport,
        Err(error) => {
            return Event {
                model: Model::Sensei310,
                ok: false,
                message: format!("could not open the mouse: {error}"),
                applied: None,
                k95_active: None,
            };
        }
    };
    let report = sensei::encode_save();
    match transport.write(&report) {
        Ok(()) => Event {
            model: Model::Sensei310,
            ok: true,
            message: "Save command sent: the staged lighting/DPI/buttons write to the mouse's \
                      flash. The previous onboard values cannot be read back."
                .into(),
            applied: None,
            k95_active: None,
        },
        Err(error) => Event {
            model: Model::Sensei310,
            ok: false,
            message: format!("save failed: {error}"),
            applied: None,
            k95_active: None,
        },
    }
}

fn apply_k95(transport: &mut HidapiTransport, color: Rgb) -> Result<(), String> {
    let mut packets = k95::encode_enter_software_mode();
    packets.extend(k95::encode_static_color(color));
    write_packets(transport, &packets, k95::COMMAND_GAP)
}

fn leave_k95(transport: &mut HidapiTransport) -> Result<(), String> {
    write_packets(transport, &k95::encode_leave_software_mode(), k95::MODE_GAP)
}

fn write_packets(
    transport: &mut HidapiTransport,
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
