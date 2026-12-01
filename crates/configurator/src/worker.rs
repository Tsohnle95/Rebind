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
    pub k95_color: Option<Rgb>,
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
            k95_color: None,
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
            k95_color: None,
        },
        Err(error) => Event {
            model: Model::Sensei310,
            ok: false,
            message: format!("save failed: {error}"),
            applied: None,
            k95_active: None,
            k95_color: None,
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
        assert_eq!(writes.len(), 4);
        assert_eq!(writes[0].payload[..3], [0x53, 0x00, 0x01]);
        assert_eq!(writes[1].payload[..3], [0x53, 0x00, 0x02]);
        assert_eq!(writes[2].payload[..3], [0x5b, 0x00, 0x00]);
        assert_eq!(writes[3].payload[..3], [0x5b, 0x00, 0x01]);
        drop(writes);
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
