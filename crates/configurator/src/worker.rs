//! Device worker: owns all HID writes, off the UI thread.
//!
//! One worker serialises every command, so two handles are never open for
//! writing at the same time. Sensei commands open the
//! vendor collection, run one ordered transaction and close it. The K95 keeps
//! its handle while software lighting is active (the mode is host-owned RAM
//! state) and always sends the exit sequence on stop or shutdown.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::gkey::GAction;
use peripheral_core::k95;
use peripheral_core::sensei::{self, ButtonMap, Settings};
use peripheral_core::session::{Purpose, Session};
use peripheral_core::transport::{Report, Transport, TransportError};
use peripheral_core::{Model, Rgb};
use peripheral_host::HidapiTransport;

/// One transport the G-key scan may read `0x03` reports from, best guess first.
/// The UI builds this list so that a collection whose descriptor declares input
/// report `0x03` comes first — the Keyboard-role collection (`0001:0006`) is
/// one — and a collection whose descriptor proves it cannot carry `0x03` (the
/// unnumbered `ffc2:0004` vendor collection) is left out. The worker still
/// probes them in order and falls back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanCandidate {
    pub path: String,
    pub label: String,
    /// True when the recorded descriptor proves this collection declares input
    /// report `0x03` (the G-key bitmap). False when no descriptor is available
    /// yet, which makes the collection a fallback rather than a proven carrier.
    pub declares_report: bool,
}

pub type ScanCandidates = Vec<ScanCandidate>;

/// Monotonic milliseconds on one process-wide clock.
///
/// The scan thread and the window must agree on what "now" means; a fixed
/// origin makes the heartbeat a plain `AtomicU64` instead of a shared lock.
pub fn monotonic_millis() -> u64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    let origin = ORIGIN.get_or_init(Instant::now);
    u64::try_from(origin.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Liveness of the one G-key scan/remap thread, shared with the window.
///
/// The thread beats on every loop iteration, including the iterations where
/// `read` only times out. That makes a dead thread observable instead of
/// inferred: the window derives "the remap is active" from the age of this
/// clock, never from a stored belief. `record_exit` keeps the reason the thread
/// stopped so a recovery log can name the failure instead of saying "stalled".
pub struct RemapHeartbeat {
    last_beat_ms: AtomicU64,
    has_beaten: AtomicBool,
    stopped_at_ms: AtomicU64,
    has_stopped: AtomicBool,
    exit_reason: Mutex<Option<String>>,
}

impl RemapHeartbeat {
    pub fn new() -> Self {
        Self {
            last_beat_ms: AtomicU64::new(0),
            has_beaten: AtomicBool::new(false),
            stopped_at_ms: AtomicU64::new(0),
            has_stopped: AtomicBool::new(false),
            exit_reason: Mutex::new(None),
        }
    }

    /// Start a session: the first beat happens now, so the window's stall
    /// grace starts with the request rather than with the previous session.
    pub fn begin(&self) {
        self.last_beat_ms
            .store(monotonic_millis(), Ordering::SeqCst);
        self.has_beaten.store(true, Ordering::SeqCst);
        self.has_stopped.store(false, Ordering::SeqCst);
        *self.exit_reason.lock().unwrap() = None;
    }

    pub fn beat(&self) {
        self.last_beat_ms
            .store(monotonic_millis(), Ordering::SeqCst);
        self.has_beaten.store(true, Ordering::SeqCst);
    }

    /// Record both the stop time and why the thread ended. Always called on the
    /// way out, so an ended thread can never look like an idle one.
    pub fn record_exit(&self, reason: impl Into<String>) {
        self.stopped_at_ms
            .store(monotonic_millis(), Ordering::SeqCst);
        self.has_stopped.store(true, Ordering::SeqCst);
        *self.exit_reason.lock().unwrap() = Some(reason.into());
    }

    /// Age of the last beat, or `None` when no session has ever started.
    pub fn age(&self) -> Option<Duration> {
        if !self.has_beaten.load(Ordering::SeqCst) {
            return None;
        }
        let last = self.last_beat_ms.load(Ordering::SeqCst);
        Some(Duration::from_millis(
            monotonic_millis().saturating_sub(last),
        ))
    }

    /// Milliseconds of the last beat, for tests that need to observe progress.
    #[cfg(test)]
    pub fn last_beat_ms(&self) -> u64 {
        self.last_beat_ms.load(Ordering::SeqCst)
    }

    pub fn exit_reason(&self) -> Option<String> {
        self.exit_reason.lock().unwrap().clone()
    }

    pub fn stopped_age(&self) -> Option<Duration> {
        if !self.has_stopped.load(Ordering::SeqCst) {
            return None;
        }
        let stopped = self.stopped_at_ms.load(Ordering::SeqCst);
        Some(Duration::from_millis(
            monotonic_millis().saturating_sub(stopped),
        ))
    }
}

impl Default for RemapHeartbeat {
    fn default() -> Self {
        Self::new()
    }
}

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
        candidates: ScanCandidates,
        heartbeat: Arc<RemapHeartbeat>,
    },
    K95ScanStop,
    K95RemapStart {
        control_path: String,
        candidates: ScanCandidates,
        actions: [GAction; 6],
        heartbeat: Arc<RemapHeartbeat>,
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
    /// Set only by the G-key scan thread. It carries the session state
    /// explicitly so the window never has to guess "active" from message text,
    /// and a failed start or a dead scan can clear the active state.
    pub gkey: Option<GkeyState>,
}

/// Lifecycle of the one G-key scan/remap slot the worker owns.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GkeyState {
    ScanStarted,
    ScanStopped,
    ScanFailed,
    RemapStarted,
    RemapStopped,
    RemapFailed,
    /// The probe could not open a single collection that declares report
    /// `0x03` because macOS refused it with access denied. That is the Input
    /// Monitoring grant (TCC `ListenEvent`), not Accessibility, which only
    /// governs posting events.
    InputMonitoringRequired,
}

impl GkeyState {
    /// `(scan_active, remap_active)` the window should show after this event.
    pub fn activity(self) -> (bool, bool) {
        match self {
            Self::ScanStarted => (true, false),
            Self::RemapStarted => (false, true),
            Self::ScanStopped
            | Self::ScanFailed
            | Self::RemapStopped
            | Self::RemapFailed
            | Self::InputMonitoringRequired => (false, false),
        }
    }
}

/// What the Sensei's `0x92` readback reports after a query or write.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Readback {
    pub active_preset: u8,
    pub dpi: [u16; 2],
}

/// Opens a transport for a host-local device path. Production uses HIDAPI;
/// tests inject a recorder so the exact packet sequence can be asserted
/// without hardware. The scan clones the `Arc` so its thread can open
/// candidate transports while the worker keeps serving other commands.
///
/// The error stays typed so an access-denied open can be recognized as the
/// macOS Input Monitoring grant, not just rendered into a status line.
pub type TransportFactory =
    Arc<dyn Fn(&str) -> Result<Box<dyn Transport>, TransportError> + Send + Sync>;

fn default_factory() -> TransportFactory {
    Arc::new(|path| {
        HidapiTransport::open(path).map(|transport| Box::new(transport) as Box<dyn Transport>)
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
    // Set whenever a scan is joined, so the next one enters software mode only
    // after the firmware has had time to finish the previous mode switch.
    let mut scan_settle_until: Option<Instant> = None;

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
                candidates,
                heartbeat,
            } => {
                if scan_thread_running(&scan_join) {
                    let _ = tx.send(Event {
                        model: Model::K95Platinum,
                        ok: false,
                        message:
                            "G-key scan: already running; press STOP before starting a new one."
                                .into(),
                        applied: None,
                        k95_active: None,
                        k95_color: None,
                        // Nothing started or stopped here, so leave the window's
                        // active state untouched (a remap may still be running).
                        gkey: None,
                        readback: None,
                    });
                    continue;
                }
                // Reap a scan that failed and exited on its own; its handles
                // must be joined and its mode switch given the settle time
                // before this retry enters software mode.
                if stop_scan(&mut scan_stop, &mut scan_join) {
                    scan_settle_until = Some(Instant::now() + SCAN_SETTLE);
                }
                settle_before_scan(&mut scan_settle_until);
                let stop = Arc::new(AtomicBool::new(false));
                scan_stop = Some(Arc::clone(&stop));
                scan_join = Some(spawn_scan(
                    Arc::clone(&factory),
                    control_path,
                    candidates,
                    tx.clone(),
                    stop,
                    None,
                    heartbeat,
                ));
            }
            Command::K95ScanStop => {
                if stop_scan(&mut scan_stop, &mut scan_join) {
                    scan_settle_until = Some(Instant::now() + SCAN_SETTLE);
                }
            }
            Command::K95RemapStart {
                control_path,
                candidates,
                actions,
                heartbeat,
            } => {
                // A new map replaces whatever is running. Tear the old scan
                // down completely (it leaves software mode and drops its HID
                // handles inside the joined thread) before anything new can
                // open the same collections. Doing this here, on the worker
                // thread, is what keeps a rebind restart from racing the
                // keyboard collection open. The settle time then lets the
                // firmware finish the mode switch before the new scan enters
                // software mode again.
                if stop_scan(&mut scan_stop, &mut scan_join) {
                    scan_settle_until = Some(Instant::now() + SCAN_SETTLE);
                }
                if !peripheral_host::input::is_trusted() {
                    let _ = tx.send(Event {
                        model: Model::K95Platinum,
                        ok: false,
                        message: "G-key remap: needs Accessibility permission for this app \
                                  (System Settings > Privacy & Security > Accessibility)."
                            .into(),
                        applied: None,
                        k95_active: None,
                        k95_color: None,
                        gkey: Some(GkeyState::RemapFailed),
                        readback: None,
                    });
                    continue;
                }
                let mut unsupported = None;
                for usage in actions.iter().flat_map(|action| match action {
                    GAction::Key { usage } | GAction::Chord { usage, .. } => vec![*usage],
                    GAction::Sequence { steps } => steps.iter().map(|step| step.usage).collect(),
                    GAction::Text { .. } => Vec::new(),
                }) {
                    if peripheral_host::input::keycode_for_usage(usage).is_none() {
                        unsupported = Some(usage);
                        break;
                    }
                }
                if let Some(usage) = unsupported {
                    let _ = tx.send(Event {
                        model: Model::K95Platinum,
                        ok: false,
                        message: format!(
                            "G-key remap: action uses usage {usage:#04x}, which has no macOS keycode mapping."
                        ),
                        applied: None,
                        k95_active: None,
                        k95_color: None,
                        gkey: Some(GkeyState::RemapFailed),
                        readback: None,
                    });
                    continue;
                }
                settle_before_scan(&mut scan_settle_until);
                let stop = Arc::new(AtomicBool::new(false));
                scan_stop = Some(Arc::clone(&stop));
                scan_join = Some(spawn_scan(
                    Arc::clone(&factory),
                    control_path,
                    candidates,
                    tx.clone(),
                    stop,
                    Some(actions),
                    heartbeat,
                ));
            }
            Command::K95RemapStop => {
                if stop_scan(&mut scan_stop, &mut scan_join) {
                    scan_settle_until = Some(Instant::now() + SCAN_SETTLE);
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
                                gkey: None,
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
                        gkey: None,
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
                            gkey: None,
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
                    gkey: None,
                    readback: None,
                });
            }
            Command::Shutdown => {
                stop_scan(&mut scan_stop, &mut scan_join);
                if let Some(mut transport) = k95_transport.take() {
                    let _ = leave_k95(transport.as_mut());
                }
                break;
            }
        }
    }

    // The command channel closed without an explicit Shutdown: never leave the
    // scan thread (and the keyboard in software mode) behind.
    stop_scan(&mut scan_stop, &mut scan_join);
    if let Some(mut transport) = k95_transport.take() {
        let _ = leave_k95(transport.as_mut());
    }
}

/// True while the scan thread is still alive. A scan that failed on its own
/// leaves its handles behind; [`stop_scan`] reaps those before a retry.
fn scan_thread_running(scan_join: &Option<std::thread::JoinHandle<()>>) -> bool {
    scan_join.as_ref().is_some_and(|join| !join.is_finished())
}

/// Stop and join the one scan thread. Joining here is what guarantees its HID
/// handles are dropped before a replacement scan opens the same collections.
/// Returns `true` when a scan was actually running, which is the signal that
/// the mode switch needs a settle pause before the next entry.
fn stop_scan(
    scan_stop: &mut Option<Arc<AtomicBool>>,
    scan_join: &mut Option<std::thread::JoinHandle<()>>,
) -> bool {
    let mut stopped = false;
    if let Some(stop) = scan_stop.take() {
        stop.store(true, Ordering::SeqCst);
        stopped = true;
    }
    if let Some(join) = scan_join.take() {
        let _ = join.join();
        stopped = true;
    }
    stopped
}

/// Wait out the settle time left by a scan that was just joined. A no-op when
/// enough time already passed (or no scan has run yet).
fn settle_before_scan(scan_settle_until: &mut Option<Instant>) {
    if let Some(deadline) = scan_settle_until.take() {
        let now = Instant::now();
        if deadline > now {
            std::thread::sleep(deadline.duration_since(now));
        }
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
                gkey: None,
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
                gkey: None,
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
                gkey: None,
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
            gkey: None,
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
            gkey: None,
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
        gkey: None,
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
        gkey: None,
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
            gkey: None,
            readback: None,
        },
        Err(error) => Event {
            model: Model::K95Platinum,
            ok: false,
            message: format!("host mapping failed: {error}"),
            applied: None,
            k95_active: None,
            k95_color: None,
            gkey: None,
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
        gkey: None,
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
            gkey: None,
            readback: None,
        },
        Err(error) => Event {
            model: Model::K95Platinum,
            ok: false,
            message: format!("restoring host mappings failed: {error}"),
            applied: None,
            k95_active: None,
            k95_color: None,
            gkey: None,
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
        gkey: None,
        readback: None,
    }
}

/// Append one line to the G-key scan log (and stderr).
///
/// The log is the only evidence the owner can hand back from a machine this
/// project must not touch, so the whole session lifecycle is written here:
/// control writes, keyboard open attempts, the first reports, read errors and
/// the reason the loop exited. Never write serial numbers to it.
pub(crate) fn log_scan(message: &str) {
    // Unit tests must not append to the owner's diagnostic log; probe tests
    // capture their lines through an injected sink instead.
    #[cfg(test)]
    {
        let _ = message;
    }
    #[cfg(not(test))]
    {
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
}

/// How many times a candidate transport is opened before it is skipped.
/// macOS can keep a shared collection busy for a moment after the previous
/// scan dropped it, which a rebind-triggered restart hits.
const CANDIDATE_OPEN_ATTEMPTS: usize = 5;
const CANDIDATE_OPEN_RETRY_DELAY: Duration = Duration::from_millis(150);
/// Settle pause after a previous scan was joined, before the replacement
/// enters software mode. The old scan leaves software mode on its way out;
/// re-entering too fast is one way the new scan reads nothing.
const SCAN_SETTLE: Duration = Duration::from_millis(200);
/// How long a committed transport may go without a `0x03` report before the
/// scan says so. A HID keyboard only sends input reports when its keys change,
/// so an idle keyboard is legitimately silent; this is a diagnostic, never a
/// reason to give up on the transport.
const SILENCE_LOG_DELAY: Duration = Duration::from_secs(3);
/// At most one reminder this often while the committed transport stays silent.
const SILENCE_LOG_REMINDER: Duration = Duration::from_secs(30);
/// A first probe that cannot open any candidate retries the software-mode entry
/// once, because a just-closed collection may still be settling.
const ENTER_ATTEMPTS: usize = 2;

/// A panicking scan thread must still report a terminal event. `catch_unwind`
/// turns the unwind into a `RemapFailed`/`ScanFailed` carrying the payload, so
/// the window can never be left believing a dead session is active.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic payload".to_string())
}

fn spawn_scan(
    factory: TransportFactory,
    control_path: String,
    candidates: ScanCandidates,
    tx: Sender<Event>,
    stop: Arc<AtomicBool>,
    actions: Option<[GAction; 6]>,
    heartbeat: Arc<RemapHeartbeat>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("k95-gkey-scan".into())
        .spawn(move || {
            let remap = actions.is_some();
            let label = if remap { "remap" } else { "scan" };
            heartbeat.begin();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut sink = HostKeySink;
                scan_gkeys(ScanSession {
                    factory: &factory,
                    control_path: &control_path,
                    candidates: &candidates,
                    tx: &tx,
                    stop: &stop,
                    actions,
                    sink: &mut sink,
                    heartbeat: &heartbeat,
                });
            }));
            match outcome {
                Ok(()) => {
                    // `scan_gkeys` records the specific reason on every exit
                    // path; this fallback keeps the invariant even if a future
                    // early return forgets to.
                    if heartbeat.exit_reason().is_none() {
                        heartbeat.record_exit(format!("G-key {label}: thread ended"));
                    }
                }
                Err(payload) => {
                    let reason = panic_message(payload.as_ref());
                    heartbeat.record_exit(format!("G-key {label}: panicked: {reason}"));
                    log_scan(&format!("G-key {label}: scan thread panicked: {reason}"));
                    let _ = tx.send(Event {
                        model: Model::K95Platinum,
                        ok: false,
                        message: format!("G-key {label}: scan thread panicked: {reason}"),
                        applied: None,
                        k95_active: None,
                        k95_color: None,
                        gkey: Some(if remap {
                            GkeyState::RemapFailed
                        } else {
                            GkeyState::ScanFailed
                        }),
                        readback: None,
                    });
                }
            }
        })
        .expect("spawn G-key scan thread")
}

/// The packets a scan or remap session sends to enter software *input* mode.
///
/// Deliberately split out and deliberately lighting-free: the G-key session
/// only needs key routing, and claiming `FIELD_LIGHTING` here is what stopped
/// the keyboard's own brightness/lighting key from working. The colour path
/// uses `k95::encode_enter_software_mode` instead.
fn scan_entry_plan() -> Vec<Report> {
    k95::encode_enter_software_input()
}

/// Enter software input mode one write at a time and log every step: a
/// half-programmed keyboard must never look like total silence again.
fn enter_software_mode(control: &mut dyn Transport, label: &str) -> bool {
    let enter = scan_entry_plan();
    for (index, report) in enter.iter().enumerate() {
        let command = report.payload.first().copied().unwrap_or(0);
        match control.write(report) {
            Ok(()) => log_scan(&format!(
                "G-key {label}: software-mode write {}/{} ok (command {command:#04x})",
                index + 1,
                enter.len()
            )),
            Err(error) => {
                log_scan(&format!(
                    "G-key {label}: software-mode write {}/{} failed: {error}",
                    index + 1,
                    enter.len()
                ));
                return false;
            }
        }
        std::thread::sleep(k95::COMMAND_GAP);
    }
    true
}

/// Best-effort return to hardware input and lighting mode. The exit sequence
/// restores hardware lighting first, then hands key routing back. Failures are
/// logged rather than fatal: the session is already ending and the log must
/// show what happened.
fn leave_software_mode(control: &mut dyn Transport, label: &str) {
    for (index, report) in k95::encode_leave_software_mode().iter().enumerate() {
        if let Err(error) = control.write(report) {
            log_scan(&format!(
                "G-key {label}: hardware-mode write {} failed: {error}",
                index + 1
            ));
        }
        std::thread::sleep(k95::MODE_GAP);
    }
}

/// Open one candidate transport, retrying briefly so a just-closed shared
/// collection can settle before the replacement scan claims it again.
fn open_candidate(
    factory: &TransportFactory,
    path: &str,
    scan_label: &str,
    candidate_label: &str,
    log: &mut dyn FnMut(&str),
) -> Result<Box<dyn Transport>, TransportError> {
    log(&format!(
        "G-key {scan_label}: opening candidate transport {path} ({candidate_label})"
    ));
    let mut last_error = None;
    for attempt in 1..=CANDIDATE_OPEN_ATTEMPTS {
        match factory(path) {
            Ok(transport) => {
                log(&format!(
                    "G-key {scan_label}: candidate transport opened (attempt {attempt}/{CANDIDATE_OPEN_ATTEMPTS})"
                ));
                return Ok(transport);
            }
            Err(error) => {
                log(&format!(
                    "G-key {scan_label}: candidate open attempt {attempt}/{CANDIDATE_OPEN_ATTEMPTS} failed: {error}"
                ));
                last_error = Some(error);
                if attempt < CANDIDATE_OPEN_ATTEMPTS {
                    std::thread::sleep(CANDIDATE_OPEN_RETRY_DELAY);
                }
            }
        }
    }
    Err(last_error
        .unwrap_or_else(|| TransportError::Io("the candidate open never produced a result".into())))
}

/// A candidate transport the scan committed to. The commit is by successful
/// open, not by traffic: a HID keyboard only sends reports when a key changes,
/// so an idle keyboard is silent even though the collection is perfectly usable.
struct ProbedTransport {
    label: String,
    transport: Box<dyn Transport>,
}

/// Why probing failed. `Stopped` is not a device failure: a replacement scan
/// is taking over, so the window must not show the session as dead.
/// `InputMonitoringRequired` is distinct from `NoCandidate`: every collection
/// whose descriptor proves it declares report `0x03` was refused by macOS with
/// access denied, so the missing grant is the cause, not a silent device.
#[derive(Debug, PartialEq, Eq)]
enum ProbeFailure {
    Stopped,
    NoCandidate(String),
    InputMonitoringRequired(String),
}

/// Try every candidate in order and commit to the first transport that opens.
/// Only an open failure (including access denied) moves on to the next
/// candidate; silence is expected and never disqualifies an open transport,
/// because a HID keyboard only reports when a key changes.
///
/// When every candidate whose descriptor proves it carries report `0x03` was
/// refused with access denied, the failure is `InputMonitoringRequired`: macOS
/// gates *reading* that collection behind Input Monitoring, and a silent
/// fallback must not hide the missing grant behind a generic "no 0x03".
fn probe_candidates(
    factory: &TransportFactory,
    candidates: &[ScanCandidate],
    scan_label: &str,
    stop: &AtomicBool,
    log: &mut dyn FnMut(&str),
) -> Result<ProbedTransport, ProbeFailure> {
    let mut failures: Vec<String> = Vec::new();
    let mut declaring_candidates = 0usize;
    let mut denied_declaring = 0usize;
    let mut fallback: Option<ProbedTransport> = None;
    for (index, candidate) in candidates.iter().enumerate() {
        if stop.load(Ordering::SeqCst) {
            return Err(ProbeFailure::Stopped);
        }
        let ScanCandidate {
            path,
            label,
            declares_report,
        } = candidate;
        if *declares_report {
            declaring_candidates += 1;
        }
        log(&format!(
            "G-key {scan_label}: probing candidate {}/{}: {label}",
            index + 1,
            candidates.len()
        ));
        match open_candidate(factory, path, scan_label, label, log) {
            Ok(transport) => {
                if *declares_report {
                    // An open collection that its own descriptor proves carries
                    // report 0x03 is the answer; silence is expected while idle.
                    log(&format!("G-key {scan_label}: using {label}"));
                    return Ok(ProbedTransport {
                        label: label.clone(),
                        transport,
                    });
                }
                // Unproven collections are only used if nothing better opens,
                // so a silent vendor interface cannot mask a refused keyboard.
                if fallback.is_none() {
                    fallback = Some(ProbedTransport {
                        label: label.clone(),
                        transport,
                    });
                }
            }
            Err(error) => {
                if *declares_report && error == TransportError::AccessDenied {
                    denied_declaring += 1;
                }
                log(&format!(
                    "G-key {scan_label}: candidate {label} could not be opened ({error})"
                ));
                failures.push(format!("{label}: open failed: {error}"));
            }
        }
    }
    let reasons = if failures.is_empty() {
        "no candidates were supplied".to_string()
    } else {
        failures.join("; ")
    };
    if declaring_candidates > 0 && denied_declaring == declaring_candidates {
        return Err(ProbeFailure::InputMonitoringRequired(format!(
            "macOS denied access to every collection that declares report 0x03; \
             Input Monitoring is required for this build; tried {}: {reasons}",
            candidates.len()
        )));
    }
    if let Some(transport) = fallback {
        log(&format!("G-key {scan_label}: using {}", transport.label));
        log(&format!(
            "G-key {scan_label}: no candidate descriptor proved report 0x03; \
             reading {} anyway",
            transport.label
        ));
        return Ok(transport);
    }
    Err(ProbeFailure::NoCandidate(format!(
        "no candidate transport could be opened; tried {}: {reasons}",
        candidates.len()
    )))
}

/// Where a G-key translates into an injected host key.
///
/// Production posts real macOS events; tests record the calls, so the whole
/// path from a `0x03` report to the bound usage can be proven without hardware.
pub trait KeySink {
    fn key(&mut self, usage: u16, down: bool, modifiers: u8) -> Result<(), String>;
    fn text(&mut self, text: &str) -> Result<(), String>;
    /// Wait between the steps of a `Sequence` action, so tests do not sleep.
    fn pause(&mut self, duration: Duration);
}

/// The real sink: exactly the `key_with_flags`/`text` calls the scan has always
/// made, including the modifiers and the 12 ms sequence gaps.
struct HostKeySink;

impl KeySink for HostKeySink {
    fn key(&mut self, usage: u16, down: bool, modifiers: u8) -> Result<(), String> {
        peripheral_host::input::key_with_flags(usage, down, modifiers)
    }

    fn text(&mut self, text: &str) -> Result<(), String> {
        peripheral_host::input::text(text)
    }

    fn pause(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// State the scan carries from one `0x03` report to the next.
struct ScanState {
    /// G bits seen in the previous report, so only edges inject.
    previous: [bool; crate::gkey::GKEY_COUNT],
    /// Keys this session pressed and has not released yet. Stop releases these
    /// so a scan that ends mid-press cannot leave a key stuck down.
    held: [bool; crate::gkey::GKEY_COUNT],
}

impl ScanState {
    fn new() -> Self {
        Self {
            previous: [false; crate::gkey::GKEY_COUNT],
            held: [false; crate::gkey::GKEY_COUNT],
        }
    }
}

/// Apply one input report: translate every changed G bit into the bound action
/// through `sink`, and return the human-readable lines the scan loop logs and
/// shows. A report that is not the Corsair `0x03` report, or one whose G bits
/// did not change, returns no lines and injects nothing.
///
/// Injection failures go to `log` rather than the return value, because the
/// return value is surfaced as a report event and a failed injection is not a
/// G-key event.
fn handle_report(
    state: &mut ScanState,
    report: &[u8],
    actions: Option<&[GAction; 6]>,
    sink: &mut dyn KeySink,
    log: &mut dyn FnMut(&str),
) -> Vec<String> {
    let Some(current) = crate::gkey::decode_report(report) else {
        return Vec::new();
    };
    if current == state.previous {
        return Vec::new();
    }
    let remap = actions.is_some();
    let mut labels = Vec::new();
    if let Some(map) = actions {
        for index in 0..crate::gkey::GKEY_COUNT {
            if current[index] == state.previous[index] {
                continue;
            }
            let action = &map[index];
            if current[index] {
                match action {
                    GAction::Key { usage } => match sink.key(*usage, true, 0) {
                        Ok(()) => state.held[index] = true,
                        Err(error) => log(&format!("G{} injection failed: {error}", index + 1)),
                    },
                    GAction::Chord { modifiers, usage } => {
                        match sink.key(*usage, true, *modifiers) {
                            Ok(()) => state.held[index] = true,
                            Err(error) => log(&format!("G{} injection failed: {error}", index + 1)),
                        }
                    }
                    GAction::Text { text } => {
                        if let Err(error) = sink.text(text) {
                            log(&format!("G{} text failed: {error}", index + 1));
                        }
                    }
                    GAction::Sequence { steps } => {
                        for step in steps {
                            let _ = sink.key(step.usage, true, step.modifiers);
                            sink.pause(Duration::from_millis(12));
                            let _ = sink.key(step.usage, false, step.modifiers);
                            sink.pause(Duration::from_millis(12));
                        }
                    }
                }
                labels.push(format!("G{}->{}", index + 1, action.label()));
            } else {
                match action {
                    GAction::Key { usage } => {
                        let _ = sink.key(*usage, false, 0);
                        state.held[index] = false;
                    }
                    GAction::Chord { modifiers, usage } => {
                        let _ = sink.key(*usage, false, *modifiers);
                        state.held[index] = false;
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
    state.previous = current;
    vec![message]
}

/// Release every key this session still holds down. Called when a remap stops;
/// the same usages and modifiers are used for the release as for the press.
fn release_held(state: &mut ScanState, actions: Option<&[GAction; 6]>, sink: &mut dyn KeySink) {
    let Some(map) = actions else {
        return;
    };
    for (index, pressed) in state.held.iter().enumerate() {
        if !*pressed {
            continue;
        }
        match &map[index] {
            GAction::Key { usage } => {
                let _ = sink.key(*usage, false, 0);
            }
            GAction::Chord { modifiers, usage } => {
                let _ = sink.key(*usage, false, *modifiers);
            }
            _ => {}
        }
    }
}

/// Everything one scan/remap session needs, grouped so the session function
/// has a single input (and tests read like a session description).
struct ScanSession<'a> {
    factory: &'a TransportFactory,
    control_path: &'a str,
    candidates: &'a [ScanCandidate],
    tx: &'a Sender<Event>,
    stop: &'a AtomicBool,
    actions: Option<[GAction; 6]>,
    sink: &'a mut dyn KeySink,
    heartbeat: &'a RemapHeartbeat,
}

fn scan_gkeys(session: ScanSession<'_>) {
    let ScanSession {
        factory,
        control_path,
        candidates,
        tx,
        stop,
        actions,
        sink,
        heartbeat,
    } = session;
    use peripheral_core::transport::ReportKind;

    heartbeat.begin();
    let remap = actions.is_some();
    // Every line and event says "scan" or "remap" so the owner can tell which
    // session it belongs to; the window keys its active state off `gkey`.
    let label = if remap { "remap" } else { "scan" };
    let started = if remap {
        GkeyState::RemapStarted
    } else {
        GkeyState::ScanStarted
    };
    let stopped = if remap {
        GkeyState::RemapStopped
    } else {
        GkeyState::ScanStopped
    };
    let failed = if remap {
        GkeyState::RemapFailed
    } else {
        GkeyState::ScanFailed
    };
    let session = |state: GkeyState, ok: bool, message: String| Event {
        model: Model::K95Platinum,
        ok,
        message,
        applied: None,
        k95_active: None,
        k95_color: None,
        readback: None,
        gkey: Some(state),
    };
    let report_event = |message: String| Event {
        model: Model::K95Platinum,
        ok: true,
        message,
        applied: None,
        k95_active: None,
        k95_color: None,
        readback: None,
        gkey: None,
    };
    const STOPPED_MESSAGE: &str = "G-key scan/remap stopped; hardware input mode restored";

    let mut control = match factory(control_path) {
        Ok(control) => {
            log_scan(&format!("G-key {label}: control collection opened"));
            control
        }
        Err(error) => {
            let message = format!("G-key {label}: could not open the control collection: {error}");
            log_scan(&message);
            heartbeat.record_exit(format!(
                "G-key {label}: control collection open failed: {error}"
            ));
            let _ = tx.send(session(failed, false, message));
            return;
        }
    };

    // Enter software mode, then probe the candidates in ranked order and commit
    // to the first transport that opens. Traffic is never required: the keyboard
    // only reports when a key changes, so a silent open collection is valid. A
    // rebind can race the previous scan's mode exit, so a first all-unopenable
    // probe retries the entry once after a settle pause.
    let mut probed: Option<ProbedTransport> = None;
    for attempt in 1..=ENTER_ATTEMPTS {
        heartbeat.beat();
        if !enter_software_mode(control.as_mut(), label) {
            leave_software_mode(control.as_mut(), label);
            let message =
                format!("G-key {label}: could not enter software input mode; see the scan log.");
            log_scan(&message);
            heartbeat.record_exit(format!(
                "G-key {label}: could not enter software input mode"
            ));
            let _ = tx.send(session(failed, false, message));
            log_scan(STOPPED_MESSAGE);
            return;
        }
        std::thread::sleep(k95::MODE_GAP);
        log_scan(if remap {
            "G-key remap started in software input mode"
        } else {
            "G-key scan started in software input mode"
        });
        if let Some(map) = &actions {
            // Record exactly which map this scan is injecting; the old failure
            // mode was a running scan with a previous map and no way to see it.
            let labels: Vec<String> = map
                .iter()
                .enumerate()
                .map(|(index, action)| format!("G{}={}", index + 1, action.label()))
                .collect();
            log_scan(&format!("G-key remap map: {}", labels.join(" ")));
        }

        let mut log = |message: &str| log_scan(message);
        match probe_candidates(factory, candidates, label, stop, &mut log) {
            Ok(found) => {
                probed = Some(found);
                break;
            }
            Err(ProbeFailure::Stopped) => {
                // Superseded while probing: this session is being replaced, so
                // report a stop instead of a failure that would clear the new one.
                log_scan(&format!(
                    "G-key {label}: stopped while probing candidate transports"
                ));
                heartbeat.record_exit(format!("G-key {label}: stopped while probing"));
                leave_software_mode(control.as_mut(), label);
                log_scan(STOPPED_MESSAGE);
                let _ = tx.send(session(stopped, true, format!("{STOPPED_MESSAGE}.")));
                return;
            }
            Err(ProbeFailure::InputMonitoringRequired(reasons)) => {
                // Access is refused deterministically: retrying the software
                // mode entry cannot make macOS grant Input Monitoring between
                // two attempts. Report the distinct state immediately so the
                // window can name the grant and open its pane.
                leave_software_mode(control.as_mut(), label);
                let message = format!("G-key {label}: {reasons}");
                log_scan(&message);
                heartbeat.record_exit(format!("G-key {label}: Input Monitoring required"));
                let _ = tx.send(session(GkeyState::InputMonitoringRequired, false, message));
                log_scan(STOPPED_MESSAGE);
                return;
            }
            Err(ProbeFailure::NoCandidate(reasons)) => {
                if attempt < ENTER_ATTEMPTS {
                    log_scan(&format!(
                        "G-key {label}: {reasons}; retrying the software-mode enter sequence once"
                    ));
                    leave_software_mode(control.as_mut(), label);
                    std::thread::sleep(SCAN_SETTLE);
                } else {
                    leave_software_mode(control.as_mut(), label);
                    let message = format!("G-key {label}: {reasons}");
                    log_scan(&message);
                    heartbeat.record_exit(format!("G-key {label}: no candidate transport"));
                    let _ = tx.send(session(failed, false, message));
                    log_scan(STOPPED_MESSAGE);
                    return;
                }
            }
        }
    }
    let Some(probed) = probed else {
        // ENTER_ATTEMPTS is non-zero, so this is unreachable. Fail loudly
        // rather than panic if the constant ever changes.
        let message = format!("G-key {label}: no candidate transport was selected");
        log_scan(&message);
        heartbeat.record_exit(format!("G-key {label}: no candidate transport selected"));
        let _ = tx.send(session(failed, false, message));
        return;
    };
    let ProbedTransport {
        label: transport_label,
        transport,
    } = probed;
    let mut keyboard = transport;

    // Only now is the session actually live. The window flips to "active" on
    // this event, so it cannot claim to be active while nothing is reading.
    // A stop requested during the probe skips the start event.
    if !stop.load(Ordering::SeqCst) {
        let message = if remap {
            format!(
                "G-key remap active on {transport_label}: G1-G6 now inject their chosen keys. \
                 Press Stop when done."
            )
        } else {
            format!("G-key scan active on {transport_label}. Press G1-G6; press Stop when done.")
        };
        let _ = tx.send(session(started, true, message));
    }

    let mut state = ScanState::new();
    let mut handle_log = |line: &str| log_scan(line);
    let mut first_input_report = true;
    let mut first_other_report = true;
    let mut seen_gkey_report = false;
    let mut next_silence_log = Instant::now() + SILENCE_LOG_DELAY;
    let mut exit_reason = "stop requested";
    let mut failure: Option<String> = None;

    while !stop.load(Ordering::SeqCst) {
        // Every iteration, including one where `read` only timed out, proves
        // the thread is alive. The window's ACTIVE badge is derived from this.
        heartbeat.beat();
        // Silence is normal: a keyboard only reports when a key changes. Until
        // the first Corsair `0x03` arrives, say so once and keep reading; the
        // session stays active indefinitely. Reminders are rate-limited.
        if !seen_gkey_report && Instant::now() >= next_silence_log {
            log_scan(&format!(
                "G-key {label}: waiting for a 0x03 report on {transport_label}; reports only \
                 arrive when a key changes"
            ));
            next_silence_log = Instant::now() + SILENCE_LOG_REMINDER;
        }
        let mut buffer = [0u8; k95::MESSAGE_SIZE];
        match keyboard.read(ReportKind::Input, &mut buffer, Duration::from_millis(100)) {
            Ok(count) => {
                let count = count.min(buffer.len());
                let command = buffer.first().copied().unwrap_or(0);
                if first_input_report {
                    first_input_report = false;
                    log_scan(&format!(
                        "G-key {label}: first input report: command={command:#04x} length={count}"
                    ));
                }
                if command != crate::gkey::GKEY_REPORT_ID {
                    if first_other_report {
                        first_other_report = false;
                        log_scan(&format!(
                            "G-key {label}: first non-0x03 report after the probe: \
                             command={command:#04x} length={count}; still reading the selected \
                             transport"
                        ));
                    }
                    continue;
                }
                // A real `0x03` proves the transport; stop the idle diagnostic.
                seen_gkey_report = true;
                for message in handle_report(
                    &mut state,
                    &buffer[..count],
                    actions.as_ref(),
                    sink,
                    &mut handle_log,
                ) {
                    log_scan(&message);
                    let _ = tx.send(report_event(message));
                }
            }
            Err(peripheral_core::TransportError::Timeout(_)) => {}
            Err(error) => {
                let message = format!("G-key {label}: transport read failed: {error}");
                log_scan(&message);
                failure = Some(message);
                exit_reason = "transport read error";
                break;
            }
        }
    }

    leave_software_mode(control.as_mut(), label);
    if remap {
        release_held(&mut state, actions.as_ref(), sink);
    }
    log_scan(&format!("G-key {label}: input loop ended ({exit_reason})"));
    heartbeat.record_exit(format!("G-key {label}: input loop ended ({exit_reason})"));
    log_scan(STOPPED_MESSAGE);
    match failure {
        Some(message) => {
            let _ = tx.send(session(failed, false, message));
        }
        None => {
            let _ = tx.send(session(stopped, true, format!("{STOPPED_MESSAGE}.")));
        }
    }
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
            gkey: None,
            readback: None,
        },
        Ok(false) => Event {
            model: Model::K95Platinum,
            ok: true,
            message: format!("Usage {src:#04x} had no app-owned host binding."),
            applied: None,
            k95_active: None,
            k95_color: None,
            gkey: None,
            readback: None,
        },
        Err(error) => Event {
            model: Model::K95Platinum,
            ok: false,
            message: format!("clearing the binding failed: {error}"),
            applied: None,
            k95_active: None,
            k95_color: None,
            gkey: None,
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
        gkey: None,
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
        gkey: None,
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
            gkey: None,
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
        gkey: None,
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
        gkey: None,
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
                gkey: None,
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
                gkey: None,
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
        gkey: None,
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
                gkey: None,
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
            gkey: None,
            readback: None,
        },
        Err(error) => Event {
            model: Model::Sensei310,
            ok: false,
            message: format!("save failed: {error}"),
            applied: None,
            k95_active: None,
            k95_color: None,
            gkey: None,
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
    use peripheral_core::fake::FakeTransport;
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
        Arc::new(move |_path| Ok(Box::new(recorder.clone())))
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

    /// A minimal Corsair software-mode input report with `bits` in the G-key
    /// byte (bits 120-125 after the report ID).
    fn gkey_input(bits: u8) -> Vec<u8> {
        let mut report = vec![0u8; k95::MESSAGE_SIZE];
        report[0] = crate::gkey::GKEY_REPORT_ID;
        report[1 + crate::gkey::FIRST_GKEY_BIT / 8] = bits;
        report
    }

    /// A probe/scan factory: each path in `transports` opens that transport,
    /// each path in `open_errors` fails to open with that reason, and every
    /// path a test asks for is recorded in `opened`, in order.
    fn scripted_factory(
        transports: Vec<(&'static str, FakeTransport)>,
        open_errors: Vec<(&'static str, &'static str)>,
        opened: Arc<Mutex<Vec<String>>>,
    ) -> TransportFactory {
        let transports: Vec<(String, FakeTransport)> = transports
            .into_iter()
            .map(|(path, transport)| (path.to_string(), transport))
            .collect();
        let open_errors: Vec<(String, String)> = open_errors
            .into_iter()
            .map(|(path, reason)| (path.to_string(), reason.to_string()))
            .collect();
        Arc::new(move |path: &str| {
            opened.lock().unwrap().push(path.to_string());
            if let Some((_, transport)) = transports.iter().find(|(p, _)| p == path) {
                return Ok(Box::new(transport.clone()) as Box<dyn Transport>);
            }
            if let Some((_, reason)) = open_errors.iter().find(|(p, _)| p == path) {
                // Tests describe the failure in words; the probe distinguishes
                // a denied open (a permission problem) from any other error.
                return Err(if reason.contains("denied") {
                    TransportError::AccessDenied
                } else {
                    TransportError::Io(reason.clone())
                });
            }
            Err(TransportError::Io(format!("unexpected path {path}")))
        })
    }

    /// The candidate list the UI now builds: the collection whose descriptor
    /// declares report `0x03` (the Keyboard-role collection) first, and the
    /// unnumbered vendor collection only as an unproven fallback.
    fn scan_candidates() -> Vec<ScanCandidate> {
        vec![
            ScanCandidate {
                path: "keyboard".to_string(),
                label: "keyboard usage 0001:0006".to_string(),
                declares_report: true,
            },
            ScanCandidate {
                path: "vendor".to_string(),
                label: "vendor usage ffc2:0004".to_string(),
                declares_report: false,
            },
        ]
    }

    /// A HID keyboard only sends input reports when a key changes, so an open
    /// collection that has produced no `0x03` is idle, not wrong. The scan must
    /// commit to it and keep reading: no failure event, and the sink receives
    /// nothing while nobody is pressing a key.
    #[test]
    fn a_silent_but_open_candidate_is_committed() {
        // "control" opens like the owner's log shows; "keyboard" opens and is
        // then silently idle. "vendor" is never opened because the first
        // candidate already opened.
        let opened = Arc::new(Mutex::new(Vec::new()));
        let factory = scripted_factory(
            vec![
                ("control", FakeTransport::new()),
                ("keyboard", FakeTransport::new()),
            ],
            vec![],
            Arc::clone(&opened),
        );
        let candidates = scan_candidates();
        let actions: [GAction; 6] = key_actions([85, 4, 4, 4, 4, 4]);
        let (tx, events) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_factory = Arc::clone(&factory);
        let sink = RecordingSink::default();
        let posted = Arc::clone(&sink.calls);
        let heartbeat = Arc::new(RemapHeartbeat::new());
        let thread_heartbeat = Arc::clone(&heartbeat);
        let join = std::thread::spawn(move || {
            let mut sink = sink;
            scan_gkeys(ScanSession {
                factory: &thread_factory,
                control_path: "control",
                candidates: &candidates,
                tx: &tx,
                stop: &thread_stop,
                actions: Some(actions),
                sink: &mut sink,
                heartbeat: &thread_heartbeat,
            });
        });

        let started = next_event(&events);
        assert_eq!(
            started.gkey,
            Some(GkeyState::RemapStarted),
            "an idle but open transport must start the remap, not fail it: {}",
            started.message
        );
        assert!(
            started.message.contains("keyboard usage 0001:0006"),
            "the committed transport must be named: {}",
            started.message
        );
        assert_eq!(
            *opened.lock().unwrap(),
            vec!["control".to_string(), "keyboard".to_string()],
            "the first candidate that opens is committed; the fallback is never opened"
        );

        // Longer than the old 800 ms probe window: the old probe would already
        // have skipped this candidate and failed on the fallback by now.
        std::thread::sleep(Duration::from_millis(1_100));
        assert!(
            posted.lock().unwrap().is_empty(),
            "an idle scan must inject nothing: {:?}",
            posted.lock().unwrap()
        );
        assert!(
            events.try_recv().is_err(),
            "no failure/report event may be emitted while idle"
        );

        stop.store(true, Ordering::SeqCst);
        let stopped = next_event(&events);
        assert_eq!(stopped.gkey, Some(GkeyState::RemapStopped));
        assert!(stopped.ok, "{}", stopped.message);
        join.join().unwrap();
    }

    /// The heartbeat must keep moving while the input loop only sees read
    /// timeouts. Without this the window's derived ACTIVE state would go stale
    /// on a healthy but idle keyboard.
    #[test]
    fn an_idle_scan_keeps_the_heartbeat_fresh() {
        let factory = scripted_factory(
            vec![
                ("control", FakeTransport::new()),
                ("keyboard", FakeTransport::new()),
            ],
            vec![],
            Arc::new(Mutex::new(Vec::new())),
        );
        let candidates = scan_candidates();
        let actions: [GAction; 6] = key_actions([85, 4, 4, 4, 4, 4]);
        let (tx, events) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_factory = Arc::clone(&factory);
        let heartbeat = Arc::new(RemapHeartbeat::new());
        let thread_heartbeat = Arc::clone(&heartbeat);
        let join = std::thread::spawn(move || {
            let mut sink = RecordingSink::default();
            scan_gkeys(ScanSession {
                factory: &thread_factory,
                control_path: "control",
                candidates: &candidates,
                tx: &tx,
                stop: &thread_stop,
                actions: Some(actions),
                sink: &mut sink,
                heartbeat: &thread_heartbeat,
            });
        });

        assert_eq!(next_event(&events).gkey, Some(GkeyState::RemapStarted));
        let before = heartbeat.last_beat_ms();
        std::thread::sleep(Duration::from_millis(350));
        assert!(
            heartbeat.last_beat_ms() > before,
            "an idle, timeout-only loop must still beat"
        );
        assert!(
            heartbeat.age().unwrap() < Duration::from_millis(500),
            "the heartbeat must stay fresh while the thread is alive: {:?}",
            heartbeat.age()
        );

        stop.store(true, Ordering::SeqCst);
        assert_eq!(next_event(&events).gkey, Some(GkeyState::RemapStopped));
        join.join().unwrap();
        assert!(
            heartbeat.exit_reason().is_some(),
            "a thread that ends must record why"
        );
        assert!(heartbeat.stopped_age().is_some());
    }

    /// A panic anywhere in the scan thread must become a terminal
    /// `RemapFailed` event with a reason, never silent death.
    #[test]
    fn a_panicking_scan_thread_still_reports_a_terminal_failure() {
        let heartbeat = Arc::new(RemapHeartbeat::new());
        let (tx, events) = std::sync::mpsc::channel();
        let factory: TransportFactory = Arc::new(|_| panic!("injected control open panic"));
        let actions: [GAction; 6] = std::array::from_fn(|_| GAction::Key { usage: 4 });
        let join = spawn_scan(
            factory,
            "control".to_string(),
            Vec::new(),
            tx,
            Arc::new(AtomicBool::new(false)),
            Some(actions),
            Arc::clone(&heartbeat),
        );
        join.join().expect("the panic is contained by catch_unwind");

        let event = next_event(&events);
        assert_eq!(event.gkey, Some(GkeyState::RemapFailed));
        assert!(
            event.message.contains("panicked"),
            "the event must carry the panic reason: {}",
            event.message
        );
        let reason = heartbeat.exit_reason().expect("a panic must be recorded");
        assert!(reason.contains("panicked"), "{reason}");
        assert!(heartbeat.stopped_age().is_some());
    }

    /// The probe must commit to the Keyboard-role collection that declares
    /// report `0x03` and never even open the unnumbered `ffc2:0004` vendor
    /// fallback. Traffic is irrelevant now: the open alone commits.
    #[test]
    fn probe_selects_the_keyboard_candidate_and_skips_the_unnumbered_fallback() {
        let mut keyboard = FakeTransport::new();
        keyboard.queue_input(vec![0x01u8; k95::MESSAGE_SIZE]); // ordinary traffic, never waited on
        let vendor = FakeTransport::new();

        let opened = Arc::new(Mutex::new(Vec::new()));
        let factory = scripted_factory(
            vec![("keyboard", keyboard), ("vendor", vendor)],
            vec![],
            Arc::clone(&opened),
        );
        let stop = AtomicBool::new(false);
        let mut lines = Vec::new();
        let mut log = |message: &str| lines.push(message.to_string());

        let found = probe_candidates(&factory, &scan_candidates(), "remap", &stop, &mut log)
            .expect("the keyboard candidate opens");

        assert_eq!(found.label, "keyboard usage 0001:0006");
        assert_eq!(
            *opened.lock().unwrap(),
            vec!["keyboard".to_string()],
            "the first candidate that opens is used; the fallback is never opened"
        );
        assert!(
            lines
                .iter()
                .any(|line| line == "G-key remap: using keyboard usage 0001:0006"),
            "{lines:?}"
        );
    }

    #[test]
    fn a_candidate_that_fails_to_open_is_skipped() {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let factory = scripted_factory(
            vec![("vendor", FakeTransport::new())],
            vec![(
                "keyboard",
                "device is busy (claimed by another process or transient error)",
            )],
            Arc::clone(&opened),
        );
        let stop = AtomicBool::new(false);
        let mut lines = Vec::new();
        let mut log = |message: &str| lines.push(message.to_string());

        let found = probe_candidates(&factory, &scan_candidates(), "remap", &stop, &mut log)
            .expect("the vendor fallback is used when the proven candidate cannot open");

        assert_eq!(found.label, "vendor usage ffc2:0004");
        let mut tried = opened.lock().unwrap().clone();
        tried.dedup();
        assert_eq!(
            tried,
            vec!["keyboard".to_string(), "vendor".to_string()],
            "an open failure must fall through to the next candidate"
        );
        assert!(
            lines.iter().any(|line| {
                line.contains("candidate keyboard usage 0001:0006 could not be opened")
                    && line.contains("device is busy")
            }),
            "the skipped candidate must say why: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line == "G-key remap: using vendor usage ffc2:0004"),
            "commit line must name the chosen transport: {lines:?}"
        );
    }

    /// When nothing opens, the failure must name every candidate and its reason
    /// so the status line explains itself.
    #[test]
    fn all_candidates_failing_to_open_is_an_error_naming_each() {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let factory = scripted_factory(
            vec![],
            vec![
                (
                    "keyboard",
                    "device is busy (claimed by another process or transient error)",
                ),
                (
                    "vendor",
                    "device is busy (claimed by another process or transient error)",
                ),
            ],
            Arc::clone(&opened),
        );
        let stop = AtomicBool::new(false);
        let mut lines = Vec::new();
        let mut log = |message: &str| lines.push(message.to_string());

        let error = match probe_candidates(&factory, &scan_candidates(), "remap", &stop, &mut log) {
            Err(error) => error,
            Ok(_) => panic!("no candidate opens"),
        };
        let ProbeFailure::NoCandidate(reason) = error else {
            panic!("expected NoCandidate, got {error:?}");
        };

        assert!(
            reason.contains("no candidate transport could be opened"),
            "{reason:?}"
        );
        for label in ["keyboard usage 0001:0006", "vendor usage ffc2:0004"] {
            assert!(reason.contains(label), "{label} missing from {reason:?}");
        }
        assert!(reason.contains("device is busy"), "{reason:?}");
        let mut tried = opened.lock().unwrap().clone();
        tried.dedup();
        assert_eq!(
            tried,
            vec!["keyboard".to_string(), "vendor".to_string()],
            "every candidate must have been tried"
        );
        for label in ["keyboard usage 0001:0006", "vendor usage ffc2:0004"] {
            assert!(
                lines.iter().any(|line| {
                    line.contains(&format!("candidate {label} could not be opened"))
                }),
                "{label} missing from {lines:?}"
            );
        }
    }

    /// The owner's real probe: the report-`0x03` keyboard collection is
    /// refused with access denied, and the unproven vendor fallback opens but
    /// stays silent. That must be the Input Monitoring state, not the generic
    /// "no candidate delivered 0x03".
    #[test]
    fn probe_denied_report_0x03_candidate_means_input_monitoring() {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let opened_in_factory = Arc::clone(&opened);
        let vendor = FakeTransport::new(); // opens, but never carries 0x03
        let factory: TransportFactory = Arc::new(move |path: &str| {
            opened_in_factory.lock().unwrap().push(path.to_string());
            match path {
                "keyboard" => Err(TransportError::AccessDenied),
                "vendor" => Ok(Box::new(vendor.clone()) as Box<dyn Transport>),
                other => Err(TransportError::Io(format!("unexpected path {other}"))),
            }
        });
        let stop = AtomicBool::new(false);
        let mut lines = Vec::new();
        let mut log = |message: &str| lines.push(message.to_string());

        let error = match probe_candidates(&factory, &scan_candidates(), "remap", &stop, &mut log) {
            Err(error) => error,
            Ok(_) => panic!("access-denied candidates cannot deliver a report"),
        };
        let ProbeFailure::InputMonitoringRequired(reason) = error else {
            panic!("expected InputMonitoringRequired, got {error:?}");
        };

        assert!(reason.contains("Input Monitoring"), "{reason:?}");
        assert!(reason.contains("access denied"), "{reason:?}");
        assert!(reason.contains("keyboard usage 0001:0006"), "{reason:?}");
        let opened = opened.lock().unwrap();
        assert_eq!(
            opened.iter().filter(|path| *path == "keyboard").count(),
            CANDIDATE_OPEN_ATTEMPTS,
            "the denied open is retried before the fallback is probed: {opened:?}"
        );
        assert_eq!(
            opened.last().map(String::as_str),
            Some("vendor"),
            "the fallback is still probed, but its silence must not mask the denial"
        );
        drop(opened);
        assert!(
            lines.iter().any(|line| line
                .contains("candidate keyboard usage 0001:0006 could not be opened")),
            "the denial must be logged as an open failure: {lines:?}"
        );
    }

    /// The probe result must reach the window as the distinct worker state,
    /// not as a generic scan/remap failure: that state is what drives the
    /// INPUT MONITORING NEEDED badge and its system-settings button.
    #[test]
    fn denied_probe_emits_the_input_monitoring_state() {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let opened_in_factory = Arc::clone(&opened);
        let factory: TransportFactory = Arc::new(move |path: &str| {
            opened_in_factory.lock().unwrap().push(path.to_string());
            match path {
                "control" => Ok(Box::new(FakeTransport::new()) as Box<dyn Transport>),
                "keyboard" => Err(TransportError::AccessDenied),
                other => Err(TransportError::Io(format!("unexpected path {other}"))),
            }
        });
        let candidates = vec![ScanCandidate {
            path: "keyboard".to_string(),
            label: "keyboard usage 0001:0006".to_string(),
            declares_report: true,
        }];
        let actions: [GAction; 6] = std::array::from_fn(|_| GAction::Key { usage: 4 });
        let (tx, events) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_factory = Arc::clone(&factory);
        let heartbeat = Arc::new(RemapHeartbeat::new());
        let thread_heartbeat = Arc::clone(&heartbeat);
        let join = std::thread::spawn(move || {
            let mut sink = RecordingSink::default();
            scan_gkeys(ScanSession {
                factory: &thread_factory,
                control_path: "control",
                candidates: &candidates,
                tx: &tx,
                stop: &thread_stop,
                actions: Some(actions),
                sink: &mut sink,
                heartbeat: &thread_heartbeat,
            });
        });

        let event = next_event(&events);
        assert_eq!(event.gkey, Some(GkeyState::InputMonitoringRequired));
        assert!(!event.ok);
        assert!(
            event.message.contains("Input Monitoring"),
            "the event must name the missing grant: {}",
            event.message
        );
        assert_eq!(
            event.gkey.unwrap().activity(),
            (false, false),
            "a denied probe must not leave the window claiming an active session"
        );
        stop.store(true, Ordering::SeqCst);
        join.join().unwrap();
    }

    /// A silent report-`0x03` collection is committed to, not treated as a
    /// failure: a HID keyboard only reports when a key changes, so silence
    /// proves nothing. It must never be mistaken for a missing permission.
    #[test]
    fn probe_commits_to_a_silent_report_0x03_candidate() {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let factory = scripted_factory(
            vec![
                ("keyboard", FakeTransport::new()),
                ("vendor", FakeTransport::new()),
            ],
            vec![],
            Arc::clone(&opened),
        );
        let mut candidates = scan_candidates();
        candidates.truncate(1); // the proven report-0x03 collection only
        let stop = AtomicBool::new(false);
        let mut lines = Vec::new();
        let mut log = |message: &str| lines.push(message.to_string());

        let probed = probe_candidates(&factory, &candidates, "remap", &stop, &mut log)
            .expect("an open candidate is committed even while it is silent");
        assert!(
            probed.label.contains("0001:0006"),
            "committed to the proven collection: {:?}",
            probed.label
        );
        assert_eq!(
            opened.lock().unwrap().len(),
            1,
            "the fallback must not be probed once a candidate opens"
        );
    }

    /// One injected event, as the recording sink saw it.
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Posted {
        Key {
            usage: u16,
            down: bool,
            modifiers: u8,
        },
        Text(String),
        Pause(Duration),
    }

    #[derive(Clone, Default)]
    struct RecordingSink {
        calls: Arc<Mutex<Vec<Posted>>>,
    }

    impl RecordingSink {
        fn calls(&self) -> Vec<Posted> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl KeySink for RecordingSink {
        fn key(&mut self, usage: u16, down: bool, modifiers: u8) -> Result<(), String> {
            self.calls.lock().unwrap().push(Posted::Key {
                usage,
                down,
                modifiers,
            });
            Ok(())
        }

        fn text(&mut self, text: &str) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(Posted::Text(text.to_string()));
            Ok(())
        }

        fn pause(&mut self, duration: Duration) {
            self.calls.lock().unwrap().push(Posted::Pause(duration));
        }
    }

    /// Read scripted reports from a `FakeTransport` and feed each one to
    /// `handle_report`, exactly like the scan loop does. Runs with no hardware
    /// and no sleeping because the recording sink absorbs the sequence pauses.
    fn run_report_script(
        reports: Vec<Vec<u8>>,
        actions: &[GAction; 6],
    ) -> (Vec<Posted>, Vec<String>) {
        let mut transport = FakeTransport::new();
        for report in &reports {
            transport.queue_input(report.clone());
        }
        let mut state = ScanState::new();
        let mut sink = RecordingSink::default();
        let mut lines = Vec::new();
        let mut diagnostics = Vec::new();
        for _ in 0..reports.len() {
            let mut buffer = [0u8; k95::MESSAGE_SIZE];
            let count = transport
                .read(ReportKind::Input, &mut buffer, Duration::from_millis(10))
                .expect("scripted report");
            let mut log = |line: &str| diagnostics.push(line.to_string());
            lines.extend(handle_report(
                &mut state,
                &buffer[..count],
                Some(actions),
                &mut sink,
                &mut log,
            ));
        }
        lines.extend(diagnostics);
        (sink.calls(), lines)
    }

    fn key_actions(usages: [u16; 6]) -> [GAction; 6] {
        usages.map(|usage| GAction::Key { usage })
    }

    /// The headline proof: a `0x03` report with G1's bit set drives the bound
    /// action, so G1 posts exactly one KeypadStar down and one up on release,
    /// and never touches another usage.
    #[test]
    fn g1_press_posts_the_bound_keypad_star() {
        let actions = key_actions([85, 4, 4, 4, 4, 4]);
        let (calls, lines) =
            run_report_script(vec![gkey_input(0b0000_0001), gkey_input(0)], &actions);

        assert_eq!(
            calls,
            vec![
                Posted::Key {
                    usage: 85,
                    down: true,
                    modifiers: 0,
                },
                Posted::Key {
                    usage: 85,
                    down: false,
                    modifiers: 0,
                },
            ],
            "G1 must post exactly one KeypadStar down/up and no other usage"
        );
        assert_eq!(lines.len(), 2, "one line per changed report: {lines:?}");
        assert!(lines[0].contains("G1->KeypadStar"), "{lines:?}");
    }

    /// The binding, not the firmware bit, decides the output: the same G1 press
    /// with PageDown bound posts usage 78 and never the default 85.
    #[test]
    fn g1_press_uses_the_bound_pagedown_not_the_default() {
        let actions = key_actions([78, 4, 4, 4, 4, 4]);
        let (calls, lines) =
            run_report_script(vec![gkey_input(0b0000_0001), gkey_input(0)], &actions);

        assert_eq!(
            calls,
            vec![
                Posted::Key {
                    usage: 78,
                    down: true,
                    modifiers: 0,
                },
                Posted::Key {
                    usage: 78,
                    down: false,
                    modifiers: 0,
                },
            ],
            "the bound PageDown usage must drive the injection"
        );
        assert!(
            calls
                .iter()
                .all(|call| !matches!(call, Posted::Key { usage: 85, .. })),
            "the default KeypadStar must not leak through: {calls:?}"
        );
        assert!(lines[0].contains("G1->PageDown"), "{lines:?}");
    }

    /// A report with no G bits is ordinary state, not a phantom press.
    #[test]
    fn a_report_with_no_g_bits_posts_nothing() {
        let actions = key_actions([85, 78, 4, 5, 6, 7]);
        let (calls, lines) = run_report_script(vec![gkey_input(0)], &actions);

        assert!(calls.is_empty(), "nothing may be injected: {calls:?}");
        assert!(lines.is_empty(), "no event line either: {lines:?}");
    }

    /// Only the bit that changed acts: G2's press must post G2's usage and must
    /// not fire G1's.
    #[test]
    fn g2_press_posts_only_g2s_action() {
        let actions = key_actions([4, 85, 5, 6, 7, 8]);
        let (calls, lines) =
            run_report_script(vec![gkey_input(0b0000_0010), gkey_input(0)], &actions);

        assert_eq!(
            calls,
            vec![
                Posted::Key {
                    usage: 85,
                    down: true,
                    modifiers: 0,
                },
                Posted::Key {
                    usage: 85,
                    down: false,
                    modifiers: 0,
                },
            ],
            "only G2's action may fire: {calls:?}"
        );
        assert!(lines[0].contains("G2->KeypadStar"), "{lines:?}");
        assert!(!lines[0].contains("G1->"), "{lines:?}");
    }

    /// A truncated `0x03` report decodes its missing bytes as released instead
    /// of panicking or inventing a press.
    #[test]
    fn a_short_0x03_report_is_ignored_without_panicking() {
        let actions = key_actions([85, 4, 4, 4, 4, 4]);
        let (calls, lines) = run_report_script(
            vec![vec![crate::gkey::GKEY_REPORT_ID], vec![0x03, 0x00]],
            &actions,
        );

        assert!(
            calls.is_empty(),
            "a short report injects nothing: {calls:?}"
        );
        assert!(lines.is_empty(), "{lines:?}");
    }

    /// A chord keeps its modifiers on both edges, matching the pre-refactor
    /// `key_with_flags` calls.
    #[test]
    fn a_chord_press_keeps_its_modifiers() {
        let modifiers = crate::gkey::MOD_CMD | crate::gkey::MOD_SHIFT;
        let mut config: [GAction; 6] = key_actions([4, 4, 4, 4, 4, 4]);
        config[0] = GAction::Chord {
            modifiers,
            usage: 21,
        };
        let (calls, _) = run_report_script(vec![gkey_input(1), gkey_input(0)], &config);

        assert_eq!(
            calls,
            vec![
                Posted::Key {
                    usage: 21,
                    down: true,
                    modifiers,
                },
                Posted::Key {
                    usage: 21,
                    down: false,
                    modifiers,
                },
            ]
        );
    }

    /// Text and sequence actions still reach the sink; the recording sink also
    /// proves the 12 ms sequence gaps are requested rather than a real sleep.
    #[test]
    fn text_and_sequence_actions_reach_the_sink() {
        let mut config: [GAction; 6] = key_actions([4, 4, 4, 4, 4, 4]);
        config[0] = GAction::Text {
            text: "hello".into(),
        };
        config[1] = GAction::Sequence {
            steps: vec![crate::gkey::Step {
                modifiers: crate::gkey::MOD_SHIFT,
                usage: 21,
            }],
        };
        let (calls, _) = run_report_script(vec![gkey_input(0b0000_0011), gkey_input(0)], &config);

        assert!(
            calls.contains(&Posted::Text("hello".to_string())),
            "{calls:?}"
        );
        assert!(
            calls.contains(&Posted::Key {
                usage: 21,
                down: true,
                modifiers: crate::gkey::MOD_SHIFT,
            }),
            "{calls:?}"
        );
        assert_eq!(
            calls
                .iter()
                .filter(|call| matches!(call, Posted::Pause(_)))
                .count(),
            2,
            "one press gap and one release gap per sequence step: {calls:?}"
        );
    }

    /// Stop must release a key the last report left held, using the same usage
    /// and modifiers, so a binding cannot get stuck down.
    #[test]
    fn a_stop_releases_the_key_a_press_left_held() {
        let actions = key_actions([85, 4, 4, 4, 4, 4]);
        let mut state = ScanState::new();
        let mut sink = RecordingSink::default();
        let mut log = |_: &str| {};
        handle_report(
            &mut state,
            &gkey_input(1),
            Some(&actions),
            &mut sink,
            &mut log,
        );
        release_held(&mut state, Some(&actions), &mut sink);

        assert_eq!(
            sink.calls(),
            vec![
                Posted::Key {
                    usage: 85,
                    down: true,
                    modifiers: 0,
                },
                Posted::Key {
                    usage: 85,
                    down: false,
                    modifiers: 0,
                },
            ]
        );
    }

    /// The window flips to "remap active" once a candidate opens: an open
    /// transport is committed to before any report arrives, because an idle
    /// keyboard legitimately sends nothing.
    #[test]
    fn remap_start_event_fires_once_a_candidate_opens() {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let factory = scripted_factory(
            vec![
                ("control", FakeTransport::new()),
                ("vendor", FakeTransport::new()),
            ],
            vec![],
            Arc::clone(&opened),
        );
        let candidates = vec![ScanCandidate {
            path: "vendor".to_string(),
            label: "vendor usage ffc2:0004".to_string(),
            declares_report: false,
        }];
        let actions: [GAction; 6] = std::array::from_fn(|_| GAction::Key { usage: 4 });
        let (tx, events) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_factory = Arc::clone(&factory);
        let heartbeat = Arc::new(RemapHeartbeat::new());
        let thread_heartbeat = Arc::clone(&heartbeat);
        let join = std::thread::spawn(move || {
            let mut sink = RecordingSink::default();
            scan_gkeys(ScanSession {
                factory: &thread_factory,
                control_path: "control",
                candidates: &candidates,
                tx: &tx,
                stop: &thread_stop,
                actions: Some(actions),
                sink: &mut sink,
                heartbeat: &thread_heartbeat,
            });
        });

        let event = next_event(&events);
        assert_eq!(event.gkey, Some(GkeyState::RemapStarted));
        assert!(
            event.message.contains("vendor usage ffc2:0004"),
            "the start event must name the committed transport: {}",
            event.message
        );
        assert_eq!(event.gkey.unwrap().activity(), (false, true));

        stop.store(true, Ordering::SeqCst);
        join.join().unwrap();
        let stopped = next_event(&events);
        assert_eq!(
            stopped.gkey,
            Some(GkeyState::RemapStopped),
            "a silent but open transport must not fail the session"
        );
        assert!(stopped.ok, "{}", stopped.message);
    }

    #[test]
    fn gkey_lifecycle_states_drive_the_window_active_flags() {
        assert_eq!(GkeyState::ScanStarted.activity(), (true, false));
        assert_eq!(GkeyState::RemapStarted.activity(), (false, true));
        for ended in [
            GkeyState::ScanStopped,
            GkeyState::ScanFailed,
            GkeyState::RemapStopped,
            GkeyState::RemapFailed,
            GkeyState::InputMonitoringRequired,
        ] {
            assert_eq!(ended.activity(), (false, false), "{ended:?}");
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
            23,
            "shutdown must restore lighting, then send the two exit packets"
        );
        assert_eq!(
            writes[20].payload[..6],
            [0x07, 0x05, 0x01, 0x00, 0x03, 0x00]
        );
        assert_eq!(writes[21].payload[..3], [0x07, 0x04, 0x01]);
        assert_eq!(writes[22].payload[..3], [0x07, 0x04, 0x01]);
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
        assert_eq!(recorder.writes.lock().unwrap().len(), 23);

        worker.shutdown();
        assert_eq!(recorder.writes.lock().unwrap().len(), 23);
    }

    #[test]
    fn the_scan_and_remap_entry_never_claims_lighting() {
        let plan = scan_entry_plan();
        assert_eq!(plan.len(), 7);
        assert_eq!(plan[0].payload[..3], [0x07, 0x04, 0x02]);
        for report in &plan {
            assert!(
                !report.payload.starts_with(&[0x07, 0x05]),
                "the G-key scan/remap entry must leave lighting with the keyboard: {}",
                report.hex()
            );
        }
        assert!(plan.iter().all(|report| report.payload.len() == 64));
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
        let factory: TransportFactory = Arc::new(move |_path| Ok(Box::new(fake.clone())));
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
        let factory: TransportFactory = Arc::new(move |_path| Ok(Box::new(fake.clone())));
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
        let factory: TransportFactory = Arc::new(move |_path| Ok(Box::new(fake.clone())));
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
        let factory: TransportFactory =
            Arc::new(|_path| Err(TransportError::Io("no device".into())));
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
