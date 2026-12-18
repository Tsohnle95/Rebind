//! Device worker: owns all HID writes, off the UI thread.
//!
//! One worker serialises every command, so two handles are never open for
//! writing at the same time. Sensei commands open the
//! vendor collection, run one ordered transaction and close it. The K95 keeps
//! its handle while software lighting is active (the mode is host-owned RAM
//! state) and always sends the exit sequence on stop or shutdown.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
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
    /// Read the two hardware slots and, while a 3+-preset host cycle is
    /// active, load the next logical preset into the inactive slot. The
    /// physical button still toggles the two slots; rewriting the inactive
    /// one makes the next press land on the next host preset.
    SenseiDpiCycle {
        path: String,
        presets: Vec<u16>,
        snapshot: Arc<Mutex<Option<DpiCycleSnapshot>>>,
        pending: Arc<AtomicBool>,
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
    /// Host key remap for any keyboard, not just the K95. The reply carries the
    /// outcome back to the window without inventing a device `Event`.
    HostMap {
        target: peripheral_host::HostTarget,
        src: u32,
        dst: u32,
        reply: std::sync::mpsc::Sender<HostReply>,
    },
    /// Remove this app's mappings for one target: one source usage, or every
    /// entry it owns on that keyboard.
    HostClear {
        target: peripheral_host::HostTarget,
        src: Option<u32>,
        reply: std::sync::mpsc::Sender<HostReply>,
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
        /// Collections the read-only brightness-key listener may open. Empty
        /// means the key cannot be observed during this colour session.
        candidates: ScanCandidates,
    },
    K95Stop,
    /// Test-only: panic in the post-command block, after dispatch succeeded.
    /// Proves the whole-loop catch and the panic-safe cleanup.
    #[cfg(test)]
    TestPanicPost,
    /// Handshake: reply once the read-only brightness listener has finished
    /// setup, saying whether it is actually reading. Makes "the listener is
    /// running" observable instead of timing-dependent. No UI sends this yet;
    /// it exists so tests and diagnostics never sleep-and-hope.
    #[allow(dead_code)]
    K95LightingStatus,
    /// Handshake: stop and join the read-only brightness listener, then reply.
    /// Callers that count writes get a settled device log; the listener stays
    /// paused until the next colour or scan command. No UI sends this yet.
    #[allow(dead_code)]
    K95LightingSettle,
    Shutdown,
}

/// Why a lighting-only event was emitted, so the window never has to infer a
/// transaction from a combination of flags.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EventKind {
    /// A brightness-key step re-sent the colour. It is not an Apply and must
    /// never clear edits or record a staged colour as sent.
    BrightnessStep,
    /// The colour-session listener opened a readable collection. Clears a
    /// stale Input Monitoring warning.
    ListenerReading,
    /// A lighting preview finished. It acknowledges the toggle's queued write
    /// and changes no model or applied state, so the window can update the two
    /// properties it owns instead of resyncing the whole UI.
    Preview,
}

#[derive(Clone, Debug)]
pub struct Event {
    pub model: Model,
    pub ok: bool,
    pub message: String,
    pub applied: Option<Settings>,
    pub k95_active: Option<bool>,
    pub k95_color: Option<Rgb>,
    /// Explicit lighting-only event discriminator; `None` for apply/status
    /// events. Kept separate from `k95_color` so a future writer cannot make a
    /// brightness step look like an Apply (M6).
    pub kind: Option<EventKind>,
    pub readback: Option<Readback>,
    /// Set only by the G-key scan thread. It carries the session state
    /// explicitly so the window never has to guess "active" from message text,
    /// and a failed start or a dead scan can clear the active state.
    pub gkey: Option<GkeyState>,
}

/// What the command dispatch wants the worker loop to do next.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Dispatch {
    Continue,
    Break,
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

// ── K95 brightness key ──────────────────────────────────────────────────────

/// Where the brightness key can show up. One place, so identifying it is a
/// one-line change: add an entry to [`BRIGHTNESS_KEYS`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BrightnessIdentity {
    /// A HID keyboard usage in the six-key array of input report `0x01`.
    Usage(u16),
    /// A firmware bit in input report `0x03`. Bit numbers exclude the leading
    /// report-ID byte, exactly like the G-key bits 120-125.
    VendorBit(usize),
}

/// Identity of the K95's own brightness/lighting key.
///
/// Only evidence-backed identities are acted on. The K95's key is a firmware
/// bit: the identification harness (`/tmp/periferal-k95-keys.log`) captured
/// `0x03` bit 71 changing in three press/release pairs, with no `0x01` usage
/// alongside it, so it is not a normal key and is safe to claim.
pub const BRIGHTNESS_KEYS: &[(BrightnessIdentity, &str)] =
    &[(BrightnessIdentity::VendorBit(71), "Lighting key")];

/// Generic HID brightness usages that have **no** evidence on this keyboard.
///
/// These used to be live candidates, which meant an unrelated keyboard's
/// brightness key could change this app's colour. Kept here, empty by default,
/// so a future key log can promote one with a one-line move into
/// [`BRIGHTNESS_KEYS`]. Generic usages: 0x6f BrightnessUp, 0x70
/// BrightnessDown, 0x74 DisplayBrightnessUp, 0x75 DisplayBrightnessDown,
/// 0x79 DisplayBrightnessToggle, 0x7a KeyboardIlluminationToggle.
#[allow(dead_code)] // documented evidence backlog; promoted one line at a time
pub const UNVERIFIED_USAGE_CANDIDATES: &[(BrightnessIdentity, &str)] = &[];

/// Human-readable identity used in the press status line.
fn identity_label(identity: BrightnessIdentity) -> String {
    match identity {
        BrightnessIdentity::VendorBit(bit) => match brightness_candidate(identity) {
            Some(label) => format!("0x03 bit {bit} ({label})"),
            None => format!("0x03 bit {bit}"),
        },
        BrightnessIdentity::Usage(usage) => match brightness_candidate(identity) {
            Some(label) => format!("0x01 usage {usage:#04x} ({label})"),
            None => format!("0x01 usage {usage:#04x}"),
        },
    }
}

/// Human label for a listed candidate identity, or `None` when it is unknown.
fn brightness_candidate(identity: BrightnessIdentity) -> Option<&'static str> {
    BRIGHTNESS_KEYS
        .iter()
        .find(|(candidate, _)| *candidate == identity)
        .map(|(_, label)| *label)
}

/// Identity of the K95's own profile-cycle key.
///
/// **Insertion point:** adding the next profile key is one line in this table.
/// The two tables are disjoint by contract: a `0x03` bit belongs to either
/// [`BRIGHTNESS_KEYS`] or this one, never both. Resolution order is explicit in
/// [`KeyEvent::role`], and brightness wins if a future edit ever adds the same
/// identity to both, so the owner's lighting key (bit 71) can never be stolen.
///
/// Evidence: the owner's key log (`/tmp/periferal-k95-keys.log`) shows two
/// isolated `0x03` bit 107 press/release pairs, at `2026-12-07T22:54:14.815Z`
/// and `2026-12-08T00:43:59.187Z`, each with no accompanying `0x01` usage line.
/// That is the same firmware-bit signature as the lighting key (bit 71): a
/// function key, not a normal HID key, so it is safe to claim.
pub const PROFILE_KEYS: &[(BrightnessIdentity, &str)] = &[
    // The K95's own profile button, captured while the owner described it.
    (BrightnessIdentity::VendorBit(107), "Profile key"),
];

/// Human label for a listed profile-key identity, or `None` when unknown.
fn profile_candidate(identity: BrightnessIdentity) -> Option<&'static str> {
    PROFILE_KEYS
        .iter()
        .find(|(candidate, _)| *candidate == identity)
        .map(|(_, label)| *label)
}

/// What one changed key does in this app.
///
/// Resolved in one place so the two identity tables can never both act on the
/// same press. Brightness is consulted first and wins a hypothetical overlap;
/// bit 71 is therefore always brightness and bit 107 always the profile button.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum KeyRole {
    Brightness,
    Profile,
}

/// The five steps, in the order the keyboard's own key cycles them.
///
/// The owner asked for a quarter of the intensity to come off on every press:
/// the exact factors are 1.0, 0.75, 0.5, 0.25 and 0.0. Off is sent as black
/// (`#000000`) while the keyboard stays in software lighting, so the next press
/// restores the colour without a mode switch.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BrightnessLevel {
    Full,
    ThreeQuarters,
    Half,
    Quarter,
    Off,
}

impl BrightnessLevel {
    /// Exact multiplier applied to every RGB channel.
    pub const fn factor(self) -> f32 {
        match self {
            Self::Full => 1.0,
            Self::ThreeQuarters => 0.75,
            Self::Half => 0.5,
            Self::Quarter => 0.25,
            Self::Off => 0.0,
        }
    }

    /// The next step. `Off` wraps to `Full`, so one press brings the colour back.
    pub const fn next(self) -> Self {
        match self {
            Self::Full => Self::ThreeQuarters,
            Self::ThreeQuarters => Self::Half,
            Self::Half => Self::Quarter,
            Self::Quarter => Self::Off,
            Self::Off => Self::Full,
        }
    }

    /// What the status line says for this level.
    pub const fn status(self) -> &'static str {
        match self {
            Self::Full => "Keyboard lighting 100%",
            Self::ThreeQuarters => "Keyboard lighting 75%",
            Self::Half => "Keyboard lighting 50%",
            Self::Quarter => "Keyboard lighting 25%",
            Self::Off => "Keyboard lighting off",
        }
    }

    /// The visible intensity percentage this level represents.
    pub const fn percent(self) -> u8 {
        match self {
            Self::Full => 100,
            Self::ThreeQuarters => 75,
            Self::Half => 50,
            Self::Quarter => 25,
            Self::Off => 0,
        }
    }

    /// `color` scaled by this level: rounded per channel, clamped to 0-255.
    ///
    /// Rounding is half away from zero (`f32::round`): 127.5 becomes 128 and
    /// 191.25 becomes 191. Channels are unsigned, so no partial product is
    /// negative and the result is clamped before the cast.
    pub fn scale(self, color: Rgb) -> Rgb {
        let scale = |value: u8| {
            let scaled = f32::from(value) * self.factor();
            scaled.round().clamp(0.0, 255.0) as u8
        };
        Rgb::new(scale(color.r), scale(color.g), scale(color.b))
    }
}

/// The colour the app last sent plus the owner's current brightness step.
#[derive(Clone, Debug, PartialEq, Eq)]
struct BrightnessController {
    base: Rgb,
    level: BrightnessLevel,
}

impl BrightnessController {
    /// A fresh software-lighting session starts at 100%.
    fn new(base: Rgb) -> Self {
        Self {
            base,
            level: BrightnessLevel::Full,
        }
    }

    fn level(&self) -> BrightnessLevel {
        self.level
    }

    /// A colour applied from the app replaces the remembered colour but keeps
    /// the owner's current level: the button belongs to the owner, not Apply.
    fn set_base(&mut self, base: Rgb) {
        self.base = base;
    }

    /// The colour the device should show at the current level.
    fn sent_color(&self) -> Rgb {
        self.level.scale(self.base)
    }

    /// Advance one step and return the colour to send.
    fn advance(&mut self) -> Rgb {
        self.level = self.level.next();
        self.sent_color()
    }

    /// Advance `presses` steps; only the final colour is sent.
    fn advance_by(&mut self, presses: u64) -> Rgb {
        for _ in 0..presses {
            self.advance();
        }
        self.sent_color()
    }

    /// What the level and colour would be after `presses` steps, without
    /// mutating the controller. A failed write must not advance the level.
    fn peek_by(&self, presses: u64) -> (BrightnessLevel, Rgb) {
        let mut level = self.level;
        for _ in 0..presses {
            level = level.next();
        }
        (level, level.scale(self.base))
    }
}

/// A changed key, named well enough to identify the brightness key from the log.
#[derive(Clone, Debug, PartialEq, Eq)]
enum KeyEvent {
    /// A firmware bit in input report `0x03`, outside the G-key bits 120-125.
    VendorBit { bit: usize, pressed: bool },
    /// A HID keyboard usage in the six-key array of input report `0x01`.
    Usage { usage: u16, name: &'static str },
}

impl KeyEvent {
    fn describe(&self) -> String {
        match self {
            Self::VendorBit { bit, pressed } => {
                let state = if *pressed { "pressed" } else { "released" };
                let identity = BrightnessIdentity::VendorBit(*bit);
                match (brightness_candidate(identity), profile_candidate(identity)) {
                    (Some(label), _) => {
                        format!("0x03 bit {bit} {state} (brightness candidate: {label})")
                    }
                    (_, Some(label)) => {
                        format!("0x03 bit {bit} {state} (profile candidate: {label})")
                    }
                    (None, None) => format!("0x03 bit {bit} {state}"),
                }
            }
            Self::Usage { usage, name } => {
                let identity = BrightnessIdentity::Usage(*usage);
                match (brightness_candidate(identity), profile_candidate(identity)) {
                    (Some(label), _) => format!(
                        "0x01 usage {usage:#04x} (gkey name: {name}; brightness candidate: {label})"
                    ),
                    (_, Some(label)) => format!(
                        "0x01 usage {usage:#04x} (gkey name: {name}; profile candidate: {label})"
                    ),
                    (None, None) => format!("0x01 usage {usage:#04x} (gkey name: {name})"),
                }
            }
        }
    }

    /// The identity to act on, only when this event is a press of a listed key.
    /// Releases and unknown keys return `None` and are never acted on.
    fn press_identity(&self) -> Option<BrightnessIdentity> {
        match self {
            Self::VendorBit { bit, pressed: true } => Some(BrightnessIdentity::VendorBit(*bit)),
            Self::Usage { usage, .. } => Some(BrightnessIdentity::Usage(*usage)),
            Self::VendorBit { pressed: false, .. } => None,
        }
    }

    /// The brightness key only. A profile identity never answers here.
    fn brightness_press(&self) -> Option<BrightnessIdentity> {
        let identity = self.press_identity()?;
        brightness_candidate(identity).map(|_| identity)
    }

    /// The profile button only. A brightness identity never answers here.
    fn profile_press(&self) -> Option<BrightnessIdentity> {
        let identity = self.press_identity()?;
        profile_candidate(identity).map(|_| identity)
    }

    /// What this changed key does, if it is a listed press.
    ///
    /// The lookup order is the contract: brightness first, then profile. The
    /// tables are disjoint, so this only decides a hypothetical overlap, but
    /// it makes sure the lighting key can never be claimed by a profile entry.
    fn role(&self) -> Option<KeyRole> {
        if self.brightness_press().is_some() {
            Some(KeyRole::Brightness)
        } else if self.profile_press().is_some() {
            Some(KeyRole::Profile)
        } else {
            None
        }
    }

    /// The listed identity of any state change, press or release.
    fn listed_change(&self) -> Option<(BrightnessIdentity, KeyRole)> {
        let identity = match self {
            Self::VendorBit { bit, .. } => BrightnessIdentity::VendorBit(*bit),
            Self::Usage { usage, .. } => BrightnessIdentity::Usage(*usage),
        };
        let role = if brightness_candidate(identity).is_some() {
            KeyRole::Brightness
        } else if profile_candidate(identity).is_some() {
            KeyRole::Profile
        } else {
            return None;
        };
        Some((identity, role))
    }

    /// Rate-limit key: one line per distinct change, not per report.
    fn log_key(&self) -> String {
        match self {
            Self::VendorBit { bit, pressed } => format!("0x03:{bit}:{pressed}"),
            Self::Usage { usage, .. } => format!("0x01:{usage}"),
        }
    }
}

/// Decode every set bit of a `0x03` report that is not a G-key bit.
///
/// Returns `None` for a report that is not the Corsair `0x03` report. Bit
/// numbers use the same origin as the G-key bits: bit 0 is the first bit after
/// the leading report-ID byte.
fn decode_non_gkey_bits(report: &[u8]) -> Option<Vec<usize>> {
    if report.first().copied() != Some(crate::gkey::GKEY_REPORT_ID) {
        return None;
    }
    const G_FIRST: usize = crate::gkey::FIRST_GKEY_BIT;
    const G_END: usize = G_FIRST + crate::gkey::GKEY_COUNT;
    let mut bits = Vec::new();
    for (byte_index, byte) in report.iter().enumerate().skip(1) {
        for bit_in_byte in 0..8usize {
            if byte & (1 << bit_in_byte) == 0 {
                continue;
            }
            let bit = (byte_index - 1) * 8 + bit_in_byte;
            if (G_FIRST..G_END).contains(&bit) {
                continue;
            }
            bits.push(bit);
        }
    }
    Some(bits)
}

/// Decode the six-key array of a HID keyboard input report.
///
/// HIDAPI prepends the report ID, so byte 0 is `0x01`, byte 1 is the modifier
/// bitmap and bytes `2..=7` are the six key usages. Returns `None` for any other
/// report.
fn decode_usages(report: &[u8]) -> Option<Vec<u16>> {
    if report.first().copied() != Some(0x01) {
        return None;
    }
    Some(
        report
            .iter()
            .skip(2)
            .take(6)
            .filter(|usage| **usage != 0)
            .map(|usage| u16::from(*usage))
            .collect(),
    )
}

/// At most one harness line per identity this often. A held key only reports on
/// change, so this is a bounce guard rather than the primary limit.
const KEY_EVENT_MIN_GAP: Duration = Duration::from_millis(20);

/// Whether per-key diagnostic lines are enabled. Release runs do no synchronous
/// file I/O on the reader's hot path unless the owner asks for it.
fn k95_debug_enabled() -> bool {
    std::env::var_os("PERIFERAL_K95_DEBUG").is_some()
}
/// The identification log; truncated when it grows past this size.
#[cfg(not(test))]
const K95_KEYS_LOG_PATH: &str = "/tmp/periferal-k95-keys.log";
#[cfg(not(test))]
const K95_KEYS_LOG_LIMIT: u64 = 256 * 1024;

#[derive(Default)]
struct KeyHarness {
    previous_bits: BTreeSet<usize>,
    previous_usages: BTreeSet<u16>,
    last_logged: HashMap<String, Instant>,
}

impl KeyHarness {
    /// Turn one input report into the key changes it represents. Only changes
    /// are returned, so a held key cannot flood the log.
    fn observe(&mut self, report: &[u8]) -> Vec<KeyEvent> {
        let mut changed = Vec::new();
        if let Some(bits) = decode_non_gkey_bits(report) {
            let current: BTreeSet<usize> = bits.into_iter().collect();
            for bit in current.difference(&self.previous_bits) {
                changed.push(KeyEvent::VendorBit {
                    bit: *bit,
                    pressed: true,
                });
            }
            for bit in self.previous_bits.difference(&current) {
                changed.push(KeyEvent::VendorBit {
                    bit: *bit,
                    pressed: false,
                });
            }
            self.previous_bits = current;
        } else if let Some(usages) = decode_usages(report) {
            let current: BTreeSet<u16> = usages.into_iter().collect();
            for usage in current.difference(&self.previous_usages) {
                changed.push(KeyEvent::Usage {
                    usage: *usage,
                    name: crate::gkey::name_for_usage(*usage),
                });
            }
            self.previous_usages = current;
        }
        changed
    }

    /// Whether the diagnostic line for this change may be written now. Only the
    /// log is rate-limited; every rising edge still reaches the press gate.
    fn allow_log(&mut self, event: &KeyEvent) -> bool {
        let key = event.log_key();
        let now = Instant::now();
        if let Some(previous) = self.last_logged.get(&key)
            && now.duration_since(*previous) < KEY_EVENT_MIN_GAP
        {
            return false;
        }
        self.last_logged.insert(key, now);
        true
    }
}

/// A listed key must stay down this long before its edge counts as a press.
/// A chatter/bounce blip or a short firmware pulse is discarded instead of
/// stepping the keyboard lighting.
const KEY_PRESS_HOLD_MIN: Duration = Duration::from_millis(40);
/// After an accepted press, the key must stay released this long before the
/// next press counts. Keyboard auto-repeat and a bouncy switch re-press far
/// faster than this; a deliberate second press does not.
const KEY_RELEASE_QUIET: Duration = Duration::from_millis(120);

/// A press that passed hold and release validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QualifiedPress {
    decoded_at: Instant,
    identity: BrightnessIdentity,
    role: KeyRole,
}

#[derive(Default)]
struct KeyGate {
    /// Whether the key is currently reported down (including suppressed edges).
    down: bool,
    /// True once any press edge arrived; after that a new press needs a quiet
    /// release even if the first edge was itself a rejected bounce.
    ever_pressed: bool,
    released_at: Option<Instant>,
    pending: Option<QualifiedPress>,
}

/// Validate listed key edges before they become brightness/profile actions.
///
/// The `0x03` report is a level bitmap: a real press is one clean down/up
/// cycle, whereas a bouncing contact, a firmware pulse or a repeating key
/// toggles the bit every few dozen milliseconds. Acting on each raw rising
/// edge let such a stream walk the five-step brightness cycle through Off
/// (black) without a real press. The gate delays a press by
/// [`KEY_PRESS_HOLD_MIN`], drops any down/up shorter than that, and refuses a
/// new press until the previous release has been quiet for
/// [`KEY_RELEASE_QUIET`]. The first press is allowed immediately (after the
/// hold) so a genuine key press is never lost at listener startup.
#[derive(Default)]
struct KeyPressGate {
    keys: BTreeMap<BrightnessIdentity, KeyGate>,
}

impl KeyPressGate {
    /// Record a raw key change. Releases are always recorded; a press only
    /// becomes pending if the release after the previous edge is quiet.
    fn record(&mut self, event: &KeyEvent, now: Instant) {
        let KeyEvent::VendorBit { bit, pressed } = event else {
            return;
        };
        let identity = BrightnessIdentity::VendorBit(*bit);
        let Some((_, role)) = event.listed_change() else {
            return;
        };
        let gate = self.keys.entry(identity).or_default();
        if *pressed {
            if gate.down {
                return;
            }
            gate.down = true;
            let was_pressed = gate.ever_pressed;
            gate.ever_pressed = true;
            let quiet_enough = gate.released_at.is_some_and(|released| {
                now.saturating_duration_since(released) >= KEY_RELEASE_QUIET
            });
            if !was_pressed || quiet_enough {
                gate.pending = Some(QualifiedPress {
                    decoded_at: now,
                    identity,
                    role,
                });
            }
        } else {
            if !gate.down {
                return;
            }
            gate.down = false;
            // A release before the hold window confirms a bounce: discarding
            // the pending press is the whole point of the hold check.
            gate.pending = None;
            gate.released_at = Some(now);
        }
    }

    /// Confirm presses whose hold interval has elapsed. Called from each reader
    /// loop on every iteration, including read timeouts, so a held key does
    /// not wait for a release to act.
    fn poll(&mut self, now: Instant) -> Vec<QualifiedPress> {
        let mut ready = Vec::new();
        for (identity, gate) in &mut self.keys {
            let Some(pending) = gate.pending else {
                continue;
            };
            if now.saturating_duration_since(pending.decoded_at) >= KEY_PRESS_HOLD_MIN {
                gate.pending = None;
                ready.push(QualifiedPress {
                    decoded_at: pending.decoded_at,
                    identity: *identity,
                    role: pending.role,
                });
            }
        }
        ready
    }
}

/// Hand one qualified key action to the reader's signal. This is still just a
/// counter: only the worker writes the keyboard.
fn deliver_qualified_press(
    press: QualifiedPress,
    signal: Option<&BrightnessSignal>,
    profile_signal: Option<&ProfileSignal>,
) {
    match press.role {
        KeyRole::Brightness => {
            if let Some(signal) = signal {
                signal.press_at(press.decoded_at, press.identity);
            }
        }
        KeyRole::Profile => {
            if let Some(profile_signal) = profile_signal {
                profile_signal.press();
            }
        }
    }
}

/// One line per key event, timestamped in UTC.
fn log_key_event(event: &KeyEvent) {
    log_key_line(&event.describe());
}

fn log_key_line(line: &str) {
    #[cfg(test)]
    {
        let _ = line;
    }
    #[cfg(not(test))]
    {
        if !k95_debug_enabled() {
            return;
        }
        use std::io::Write;
        let path = std::path::Path::new(K95_KEYS_LOG_PATH);
        let oversized = std::fs::metadata(path).is_ok_and(|meta| meta.len() >= K95_KEYS_LOG_LIMIT);
        let file = if oversized {
            std::fs::File::create(path)
        } else {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
        };
        if let Ok(mut file) = file {
            let _ = writeln!(file, "{} {line}", utc_timestamp());
        }
        let _ = writeln!(std::io::stderr(), "K95 keys: {line}");
    }
}

#[cfg(not(test))]
fn utc_timestamp() -> String {
    let since_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let total_seconds = since_epoch.as_secs();
    let day_seconds = total_seconds % 86_400;
    let days = i64::try_from(total_seconds / 86_400).unwrap_or(0);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        day_seconds / 3_600,
        (day_seconds % 3_600) / 60,
        day_seconds % 60,
        since_epoch.subsec_millis()
    )
}

/// Inverse of Howard Hinnant's `days_from_civil`; days are counted from
/// 1970-01-01. Kept dependency-free so the harness needs no date crate.
#[cfg(not(test))]
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    (
        if month <= 2 { year + 1 } else { year },
        month as u32,
        day as u32,
    )
}

/// One drain of the brightness signal: how many presses were waiting and when
/// the first of them arrived.
///
/// `queued_at` is the measurement the worker logs: the time from the physical
/// press to the start of the LED write is the part it can actually remove with
/// a shorter poll, and the write time is the part only the pacing can remove.
#[derive(Clone, Copy, Debug, Default)]
struct BrightnessPressBatch {
    presses: u64,
    /// When the reader counted the first press (the signal-side stamp).
    queued_at: Option<Instant>,
    /// When the input report carrying the first press was decoded. This is the
    /// reader latency the "report Nms" diagnostic exists to explain.
    decoded_at: Option<Instant>,
    /// Which identity fired, for the log and the status line.
    identity: Option<BrightnessIdentity>,
}

/// Brightness presses seen by whichever thread is reading the keyboard. The
/// worker owns every write, so readers only count presses.
struct BrightnessSignal {
    presses: AtomicU64,
    /// When the first un-drained press arrived. Protected by the mutex together
    /// with the count swap so a batch can never pair a count with a timestamp
    /// from a later press.
    queued_at: Mutex<Option<Instant>>,
    decoded_at: Mutex<Option<Instant>>,
    identity: Mutex<Option<BrightnessIdentity>>,
    /// Number of live LED-burst claims. On macOS an in-flight read is
    /// serialised with output writes on the same device, so a reader that keeps
    /// a blocking read parked makes every 64-byte report wait for it to drain.
    /// Readers yield while this is non-zero instead of starting another read.
    ///
    /// A count, not a bool: a scan entry and a worker burst can legitimately
    /// overlap, and the inner guard's drop must not release the outer claim.
    led_write: AtomicUsize,
}

impl Default for BrightnessSignal {
    fn default() -> Self {
        Self {
            presses: AtomicU64::new(0),
            queued_at: Mutex::new(None),
            decoded_at: Mutex::new(None),
            identity: Mutex::new(None),
            led_write: AtomicUsize::new(0),
        }
    }
}

impl BrightnessSignal {
    #[cfg(test)]
    fn press(&self) {
        self.press_at(Instant::now(), BrightnessIdentity::VendorBit(71));
    }

    /// Count a press decoded at `decoded_at`, stamping the signal side now.
    fn press_at(&self, decoded_at: Instant, identity: BrightnessIdentity) {
        let mut queued_at = self
            .queued_at
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut decoded = self
            .decoded_at
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut stored_identity = self
            .identity
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if queued_at.is_none() {
            *queued_at = Some(Instant::now());
            *decoded = Some(decoded_at);
            *stored_identity = Some(identity);
        }
        self.presses.fetch_add(1, Ordering::SeqCst);
    }

    /// Test helper: drain only the count. Production consumes the batch so it
    /// can log the press's queue time.
    #[cfg(test)]
    fn take(&self) -> u64 {
        self.take_batch().presses
    }

    /// Drain the count and its first-press time together.
    fn take_batch(&self) -> BrightnessPressBatch {
        let mut queued_at = self
            .queued_at
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut decoded_at = self
            .decoded_at
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut identity = self
            .identity
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let presses = self.presses.swap(0, Ordering::SeqCst);
        BrightnessPressBatch {
            presses,
            queued_at: if presses == 0 {
                // Nothing to measure; do not carry a stale timestamp forward.
                None
            } else {
                queued_at.take()
            },
            decoded_at: if presses == 0 {
                None
            } else {
                decoded_at.take()
            },
            identity: if presses == 0 { None } else { identity.take() },
        }
    }

    fn clear(&self) {
        let mut queued_at = self
            .queued_at
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut decoded_at = self
            .decoded_at
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut identity = self
            .identity
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        self.presses.store(0, Ordering::SeqCst);
        *queued_at = None;
        *decoded_at = None;
        *identity = None;
    }

    /// Claim the device for a whole burst through an RAII guard.
    ///
    /// `Drop` clears the flag, so a panic inside the burst cannot leave both
    /// readers yielding forever.
    fn claim_led_write(&self) -> LedWriteClaim<'_> {
        self.led_write.fetch_add(1, Ordering::SeqCst);
        LedWriteClaim { signal: self }
    }

    fn led_write_in_progress(&self) -> bool {
        self.led_write.load(Ordering::SeqCst) > 0
    }
}

/// RAII claim over one LED burst. Clears [`BrightnessSignal`]'s flag on drop.
struct LedWriteClaim<'a> {
    signal: &'a BrightnessSignal,
}

impl Drop for LedWriteClaim<'_> {
    fn drop(&mut self) {
        self.signal.led_write.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Profile-button presses seen by whichever thread is reading the keyboard.
///
/// Exactly one reader exists at a time (the colour-session listener or the
/// G-key scan/remap thread), so this mirrors [`BrightnessSignal`] instead of
/// introducing a second reader. The worker drains `observed` in its poll loop
/// and moves the count to `pending`, which the window drains from its own tick.
/// Keeping the two stages apart is what lets the worker be the only consumer of
/// what the reader counted, while the window still learns about every press.
#[derive(Default)]
struct ProfileSignal {
    observed: AtomicU64,
    pending: AtomicU64,
}

impl ProfileSignal {
    fn press(&self) {
        self.observed.fetch_add(1, Ordering::SeqCst);
    }

    fn take_observed(&self) -> u64 {
        self.observed.swap(0, Ordering::SeqCst)
    }

    fn take_pending(&self) -> u64 {
        self.pending.swap(0, Ordering::SeqCst)
    }
}

/// Window-side handle to the profile-button presses the worker has consumed.
/// Cheap to clone; the window drains it once per tick and cycles one profile
/// per press. The worker handle keeps ownership of shutdown.
#[derive(Clone)]
pub struct ProfilePresses {
    signal: Arc<ProfileSignal>,
}

impl ProfilePresses {
    /// Presses consumed by the worker since the previous call.
    pub fn take(&self) -> u64 {
        self.signal.take_pending()
    }
}

/// Software-lighting state the worker owns while a colour is active.
struct BrightnessRuntime {
    controller: BrightnessController,
    candidates: ScanCandidates,
    /// The control collection the colour write went to. Kept so a dropped or
    /// refused transport can be reopened for a brightness re-send instead of
    /// ending the lighting session (the G-key remap holds its own control
    /// transport to the same collection).
    control_path: String,
}

impl BrightnessRuntime {
    fn new(color: Rgb, candidates: ScanCandidates, control_path: String) -> Self {
        Self {
            controller: BrightnessController::new(color),
            candidates,
            control_path,
        }
    }
}

/// What the listener thread found when it tried to open a collection.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ListenerReady {
    Reading,
    /// No collection opened. `access_denied` separates the macOS Input
    /// Monitoring grant from a transient Busy/Io failure; only the former may
    /// disable the G-key remap.
    Unavailable {
        access_denied: bool,
    },
}

/// A read-only keyboard listener used when no G-key scan/remap thread is
/// already reading: only one reader may consume input reports.
struct KeyListener {
    stop: Arc<AtomicBool>,
    /// Sent by the thread once its transport is open, or once it knows none
    /// can open. Turns "the listener is reading" into an observable fact the
    /// worker can handshake on instead of sleeping.
    ready: Receiver<ListenerReady>,
    ready_result: Option<ListenerReady>,
    /// Whether the maintained poll already consumed and acted on the ready
    /// report, so it is not reported twice.
    ready_reported: bool,
    join: Option<JoinHandle<()>>,
}

impl KeyListener {
    /// Whether the reader thread is still running. A stored `ready_result` is
    /// not liveness: the thread can exit after setup and leave a stale `true`.
    fn alive(&self) -> bool {
        self.join.as_ref().is_some_and(|join| !join.is_finished())
    }

    /// Non-blocking peek at the thread's setup result. Never parks the worker.
    fn peek_ready(&mut self) -> Option<ListenerReady> {
        if let Some(result) = self.ready_result {
            return Some(result);
        }
        match self.ready.try_recv() {
            Ok(ready) => {
                self.ready_result = Some(ready);
                Some(ready)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            // The sender is gone. Any final report was already queued and is
            // consumed by the `Ok` case above; otherwise the thread died before
            // reporting, which `maintain_key_listener` treats as unavailable.
            Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
        }
    }

    /// Consume a setup result for the poll-loop event, once.
    fn take_ready_report(&mut self) -> Option<ListenerReady> {
        if self.ready_reported {
            return None;
        }
        let ready = self.peek_ready();
        if ready.is_some() {
            self.ready_reported = true;
        }
        ready
    }

    /// Explicit `K95LightingStatus` handshake: the only place a caller waits,
    /// and only because it asked for an answer. Returns `None` if the thread
    /// never reported within the bound.
    fn wait_ready(&mut self) -> Option<ListenerReady> {
        if !self.alive() {
            let ready = self.peek_ready().unwrap_or(ListenerReady::Unavailable {
                access_denied: false,
            });
            self.ready_result = Some(ready);
            self.ready_reported = true;
            return Some(ready);
        }
        if let Some(result) = self.ready_result {
            self.ready_reported = true;
            return Some(result);
        }
        match self.ready.recv_timeout(LISTENER_READY_TIMEOUT) {
            Ok(ready) => {
                self.ready_result = Some(ready);
                self.ready_reported = true;
                Some(ready)
            }
            Err(_) => None,
        }
    }
}

/// Stop and join the listener. Returning from this function is the "listener
/// joined" handshake: no listener thread can touch the shared signal after it.
fn stop_key_listener(listener: &mut Option<KeyListener>) {
    if let Some(mut listener) = listener.take() {
        listener.stop.store(true, Ordering::SeqCst);
        if let Some(join) = listener.join.take() {
            let _ = join.join();
        }
    }
}

fn spawn_key_listener(
    factory: TransportFactory,
    candidates: ScanCandidates,
    signal: Arc<BrightnessSignal>,
    profile_signal: Arc<ProfileSignal>,
) -> KeyListener {
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let (ready_tx, ready_rx) = sync_channel(1);
    let join = std::thread::Builder::new()
        .name("k95-key-listener".into())
        .spawn(move || {
            let mut transport = None;
            let mut access_denied = false;
            'candidates: for candidate in &candidates {
                // The scan retries a just-closed shared collection; the
                // listener uses the same bounded retry so a transient Busy is
                // not reported as a missing grant.
                for attempt in 1..=CANDIDATE_OPEN_ATTEMPTS {
                    if thread_stop.load(Ordering::SeqCst) {
                        let _ = ready_tx.send(ListenerReady::Unavailable { access_denied });
                        return;
                    }
                    match factory(&candidate.path) {
                        Ok(opened) => {
                            log_scan(&format!("K95 keys: listening on {}", candidate.label));
                            transport = Some(opened);
                            break 'candidates;
                        }
                        Err(error) => {
                            if error == TransportError::AccessDenied {
                                access_denied = true;
                            }
                            log_scan(&format!(
                                "K95 keys: could not open {} (attempt {attempt}/\
                                 {CANDIDATE_OPEN_ATTEMPTS}): {error}",
                                candidate.label
                            ));
                            if attempt < CANDIDATE_OPEN_ATTEMPTS {
                                std::thread::sleep(CANDIDATE_OPEN_RETRY_DELAY);
                            }
                        }
                    }
                }
            }
            // Setup is complete: tell the worker whether this listener reads.
            match transport {
                Some(opened) => {
                    let _ = ready_tx.send(ListenerReady::Reading);
                    transport = Some(opened);
                }
                None => {
                    let _ = ready_tx.send(ListenerReady::Unavailable { access_denied });
                }
            }
            let Some(mut transport) = transport else {
                log_scan(
                    "K95 keys: no readable collection; the brightness and profile keys cannot be seen",
                );
                return;
            };
            let mut harness = KeyHarness::default();
            let mut gate = KeyPressGate::default();
            let mut buffer = [0u8; k95::MESSAGE_SIZE];
            while !thread_stop.load(Ordering::SeqCst) {
                let _pool = peripheral_host::AutoreleasePool::new();
                // Confirm any held key even on a timeout/yield iteration, so a
                // genuine press is not delayed until its release report.
                for press in gate.poll(Instant::now()) {
                    deliver_qualified_press(
                        press,
                        Some(signal.as_ref()),
                        Some(profile_signal.as_ref()),
                    );
                }
                // While the worker is writing an LED burst, do not start
                // another read: on macOS the in-flight read serialises with the
                // writes. Yield here instead of parking on the device.
                if reader_must_yield(Some(signal.as_ref())) {
                    std::thread::sleep(READER_YIELD);
                    continue;
                }
                match transport.read(
                    peripheral_core::transport::ReportKind::Input,
                    &mut buffer,
                    READER_READ_TIMEOUT,
                ) {
                    Ok(0) => std::thread::sleep(READER_YIELD),
                    Ok(count) => {
                        let count = count.min(buffer.len());
                        let decoded_at = Instant::now();
                        for event in harness.observe(&buffer[..count]) {
                            // Feed the gate first and log second: a blocked
                            // stderr pipe must never delay the press decision.
                            match &event {
                                KeyEvent::VendorBit { .. } => gate.record(&event, decoded_at),
                                KeyEvent::Usage { .. } => {
                                    if let Some((identity, role)) = event.listed_change() {
                                        deliver_qualified_press(
                                            QualifiedPress {
                                                decoded_at,
                                                identity,
                                                role,
                                            },
                                            Some(signal.as_ref()),
                                            Some(profile_signal.as_ref()),
                                        );
                                    }
                                }
                            }
                            if event.role().is_some()
                                && k95_debug_enabled()
                                && harness.allow_log(&event)
                            {
                                log_key_event(&event);
                                log_scan(&format!("K95 keys: {}", event.describe()));
                            }
                        }
                        for press in gate.poll(Instant::now()) {
                            deliver_qualified_press(
                                press,
                                Some(signal.as_ref()),
                                Some(profile_signal.as_ref()),
                            );
                        }
                    }
                    Err(TransportError::Timeout(_)) => std::thread::sleep(READER_YIELD),
                    Err(error) => {
                        log_scan(&format!("K95 keys: listener read failed: {error}"));
                        break;
                    }
                }
            }
        })
        .expect("spawn the K95 key listener");
    KeyListener {
        stop,
        ready: ready_rx,
        ready_result: None,
        ready_reported: false,
        join: Some(join),
    }
}

/// Per-colour-session listener budget. `given_up` is an explicit latch honoured
/// by [`ensure_key_listener`], so a listener that keeps dying is not respawned
/// on the next 10 ms poll.
#[derive(Default)]
struct ListenerBudget {
    unreadable: bool,
    given_up: bool,
    restarts: u32,
}

impl ListenerBudget {
    fn reset(&mut self) {
        *self = Self::default();
    }
}

/// The read-only listener's collaborators, grouped so the worker's poll-loop
/// call sites stay readable (and under clippy's argument limit).
struct ListenerWiring<'a> {
    factory: &'a TransportFactory,
    signal: &'a Arc<BrightnessSignal>,
    profile_signal: &'a Arc<ProfileSignal>,
    tx: &'a Sender<Event>,
}

/// Start the read-only listener when a colour session exists, no scan/remap
/// thread is already consuming input reports, and the listener was not paused
/// by an explicit settle. Empty candidates mean "do not spawn a listener".
///
/// Candidates that point at the worker's own control collection are filtered
/// out: the listener must never open the writer's handle behind its back.
fn ensure_key_listener(
    listener: &mut Option<KeyListener>,
    brightness: &Option<BrightnessRuntime>,
    scan_active: bool,
    paused: bool,
    wiring: &ListenerWiring<'_>,
    budget: &ListenerBudget,
) -> bool {
    if listener.is_some() || scan_active || paused || budget.unreadable || budget.given_up {
        return budget.unreadable;
    }
    let Some(runtime) = brightness.as_ref() else {
        return false;
    };
    let candidates: ScanCandidates = runtime
        .candidates
        .iter()
        .filter(|candidate| candidate.path != runtime.control_path)
        .cloned()
        .collect();
    if candidates.is_empty() {
        return false;
    }
    *listener = Some(spawn_key_listener(
        Arc::clone(wiring.factory),
        candidates,
        Arc::clone(wiring.signal),
        Arc::clone(wiring.profile_signal),
    ));
    // The setup handshake is polled by `maintain_key_listener`; never wait on
    // it here, because this is the only writer's thread.
    false
}

/// Emit the listener's one setup report and update the budget.
fn report_listener_ready(
    ready: ListenerReady,
    wiring: &ListenerWiring<'_>,
    budget: &mut ListenerBudget,
) {
    match ready {
        ListenerReady::Reading => {
            budget.unreadable = false;
            log_scan("K95 keys: listener is reading");
            let _ = wiring.tx.send(Event {
                model: Model::K95Platinum,
                ok: true,
                message: "K95 brightness listener is reading.".into(),
                applied: None,
                k95_active: None,
                k95_color: None,
                kind: Some(EventKind::ListenerReading),
                gkey: None,
                readback: None,
            });
        }
        ListenerReady::Unavailable { access_denied } => {
            budget.unreadable = true;
            if access_denied {
                log_scan(
                    "K95 keys: every readable collection was denied; the brightness and profile keys need Input Monitoring",
                );
                let _ = wiring.tx.send(Event {
                    model: Model::K95Platinum,
                    ok: false,
                    message: "K95 brightness key: no readable keyboard collection; grant Input Monitoring to this app (System Settings > Privacy & Security > Input Monitoring)."
                        .into(),
                    applied: None,
                    k95_active: None,
                    k95_color: None,
                    kind: None,
                    gkey: Some(GkeyState::InputMonitoringRequired),
                    readback: None,
                });
            } else {
                log_scan(
                    "K95 keys: listener could not open a collection after bounded retries; the brightness key is unavailable until the next colour",
                );
                let _ = wiring.tx.send(Event {
                    model: Model::K95Platinum,
                    ok: false,
                    message: "K95 brightness key: the keyboard collection was busy; re-apply the colour to retry."
                        .into(),
                    applied: None,
                    k95_active: None,
                    k95_color: None,
                    kind: None,
                    gkey: None,
                    readback: None,
                });
            }
        }
    }
}

/// Backoff before respawning a listener that exited on its own.
const LISTENER_RESPAWN_BACKOFF: Duration = Duration::from_millis(20);

/// Reap a listener thread that ended and, once, respawn it. A dead listener
/// must be observable: the window's key-read claim and the status handshake
/// both derive from liveness, not from a cached "ready" result.
fn maintain_key_listener(
    listener: &mut Option<KeyListener>,
    brightness: &Option<BrightnessRuntime>,
    scan_active: bool,
    paused: bool,
    wiring: &ListenerWiring<'_>,
    budget: &mut ListenerBudget,
) {
    // Poll the setup handshake once per worker iteration. No wait here: the
    // worker is the only writer, and a 2 s handshake would delay Stop, the
    // exit and every brightness press.
    if let Some(existing) = listener.as_mut()
        && let Some(ready) = existing.take_ready_report()
    {
        report_listener_ready(ready, wiring, budget);
    }
    if budget.unreadable {
        // The last open attempt found nothing readable. Respawning would spin
        // on the same failure; wait for the next colour command, which resets
        // the budget.
        stop_key_listener(listener);
        return;
    }
    if let Some(listener_ref) = listener.as_ref()
        && !listener_ref.alive()
    {
        let report = listener_ref.ready_result;
        let never_reported = report.is_none();
        let permission_failure = matches!(
            report,
            Some(ListenerReady::Unavailable {
                access_denied: true
            })
        );
        stop_key_listener(listener);
        if never_reported {
            // A thread that died before reporting is not a crash loop: treat
            // it as unavailable so the window gets the Busy guidance and the
            // worker does not respawn on every poll.
            report_listener_ready(
                ListenerReady::Unavailable {
                    access_denied: false,
                },
                wiring,
                budget,
            );
            return;
        }
        if permission_failure {
            budget.unreadable = true;
            return;
        }
        if budget.given_up {
            return;
        }
        if budget.restarts >= 1 {
            budget.given_up = true;
            log_scan(
                "K95 keys: listener exited again; automatic restart disabled until the next colour command",
            );
            let _ = wiring.tx.send(Event {
                model: Model::K95Platinum,
                ok: false,
                message: "K95 brightness listener keeps stopping; it will not be restarted until \
                          the colour is re-applied."
                    .into(),
                applied: None,
                k95_active: None,
                k95_color: None,
                kind: None,
                gkey: None,
                readback: None,
            });
            return;
        }
        budget.restarts += 1;
        log_scan("K95 keys: listener exited; reaping and restarting it once");
        let _ = wiring.tx.send(Event {
            model: Model::K95Platinum,
            ok: false,
            message: "K95 brightness listener stopped; restarting it.".into(),
            applied: None,
            k95_active: None,
            k95_color: None,
            kind: None,
            gkey: None,
            readback: None,
        });
        std::thread::sleep(LISTENER_RESPAWN_BACKOFF);
    }
    let unreadable = ensure_key_listener(listener, brightness, scan_active, paused, wiring, budget);
    budget.unreadable = unreadable;
}

/// The worker polls this often, whether or not a lighting session exists. A
/// press observed by a reader must become a re-send (or an honest "not
/// driving" report) within one interval, never sit in the signal.
///
/// This is the queue bound for the brightness key. It was 50 ms; the complaint
/// was seconds, so 10 ms is cheap insurance and the remaining cost is the write
/// burst itself, which [`BurstTiming::brightness_resend`] paces.
const BRIGHTNESS_POLL_INTERVAL: Duration = Duration::from_millis(10);
/// Longest a keyboard reader may park inside one `read`.
///
/// macOS serialises report I/O per device, so a reader that blocks for 100 ms
/// makes every LED report written meanwhile wait for that read to drain. Both
/// readers (the colour-session listener and the scan/remap thread) use this
/// short bound, then yield.
const READER_READ_TIMEOUT: Duration = Duration::from_millis(20);
/// Yield between reader polls, both after an empty/expired read and while the
/// writer owns the device. One millisecond is enough to stop the reader from
/// immediately re-parking on the device without adding human-scale latency.
const READER_YIELD: Duration = Duration::from_millis(1);

/// Whether a reader must yield rather than start a blocking read.
///
/// `None` is a direct test session with no worker writing to the same device.
fn reader_must_yield(signal: Option<&BrightnessSignal>) -> bool {
    signal.is_some_and(BrightnessSignal::led_write_in_progress)
}
/// Upper bound on the listener setup handshake.
const LISTENER_READY_TIMEOUT: Duration = Duration::from_secs(2);
/// At most one brightness-press log line per this interval. Human presses are
/// slower than this; a bouncy or repeating device cannot flood the log.
const BRIGHTNESS_LOG_MIN_GAP: Duration = Duration::from_millis(100);

/// Rate limiter for the brightness-press log lines. It counts what it
/// suppressed so the next written line can say how many lines were folded in.
#[derive(Default)]
struct BrightnessPressLog {
    last: Option<Instant>,
    suppressed: u64,
}

impl BrightnessPressLog {
    fn allow(&mut self) -> Option<u64> {
        let now = Instant::now();
        if let Some(last) = self.last
            && now.duration_since(last) < BRIGHTNESS_LOG_MIN_GAP
        {
            self.suppressed += 1;
            return None;
        }
        self.last = Some(now);
        Some(std::mem::take(&mut self.suppressed))
    }
}

fn log_brightness_press(log: &mut BrightnessPressLog, message: &str) {
    if let Some(suppressed) = log.allow() {
        if suppressed == 0 {
            log_scan(message);
        } else {
            log_scan(&format!(
                "{message} (+{suppressed} more press lines suppressed)"
            ));
        }
    }
}

/// Send the scaled colour through the worker's control transport.
///
/// The G-key remap holds its own control transport to the same collection, so
/// the worker's handle can be gone or refused. Reopen the collection once
/// (from the path the colour command carried) rather than ending the lighting
/// session: the session is still valid, only the handle is not.
///
/// Returns what the burst cost, including the per-report write time. The
/// brightness re-send is paced by [`BurstTiming::brightness_resend`], not the
/// deliberate [`k95::COMMAND_GAP`].
fn write_brightness(
    runtime: &BrightnessRuntime,
    k95_transport: &mut Option<Box<dyn Transport>>,
    factory: &TransportFactory,
    color: Rgb,
) -> Result<BurstWrites, String> {
    write_brightness_with(runtime, k95_transport, factory, color, &std::thread::sleep)
}

/// [`write_brightness`] with an injectable sleep, so tests can prove the burst
/// is paced with the fast gap without waiting for it.
fn write_brightness_with(
    runtime: &BrightnessRuntime,
    k95_transport: &mut Option<Box<dyn Transport>>,
    factory: &TransportFactory,
    color: Rgb,
    sleep: &dyn Fn(Duration),
) -> Result<BurstWrites, String> {
    let packets = k95::encode_static_color(color);
    let timing = BurstTiming::brightness_resend();
    if let Some(transport) = k95_transport.as_mut() {
        match write_packets_with(transport.as_mut(), &packets, timing, sleep) {
            Ok(writes) => return Ok(writes),
            Err(error) => {
                log_scan(&format!(
                    "brightness write: the worker's control transport was refused \
                     ({error}); reopening the control collection once"
                ));
                *k95_transport = None;
            }
        }
    }
    let transport = factory(&runtime.control_path).map_err(|error| {
        format!(
            "could not reopen the control collection {}: {error}",
            runtime.control_path
        )
    })?;
    log_scan("brightness write: reopened the control collection for the brightness key");
    *k95_transport = Some(transport);
    let transport = k95_transport.as_mut().expect("transport just reopened");
    write_packets_with(transport.as_mut(), &packets, timing, sleep)
        .map_err(|error| error.to_string())
}

/// The one diagnostic line that makes the next real press conclusive: how long
/// the press waited in the signal, how long the burst took, and what each output
/// report cost inside `hidapi` (which excludes the injected sleeps).
fn brightness_write_log(
    decoded_for: Option<Duration>,
    queued_for: Option<Duration>,
    write_for: Duration,
    writes: BurstWrites,
) -> String {
    format!(
        "brightness write: report {}ms, signal {}ms, write {}ms (min {}, avg {}, max {} per report), \
         packets {}",
        decoded_for.map_or(0, |duration| duration.as_millis()),
        queued_for.map_or(0, |duration| duration.as_millis()),
        write_for.as_millis(),
        writes.report_min.as_millis(),
        writes.average_report().as_millis(),
        writes.report_max.as_millis(),
        writes.packets
    )
}

/// What one write burst cost, measured one output report at a time.
#[derive(Clone, Copy, Debug, Default)]
struct BurstWrites {
    packets: usize,
    report_min: Duration,
    report_max: Duration,
    report_total: Duration,
}

impl BurstWrites {
    fn record(&mut self, elapsed: Duration) {
        if self.packets == 0 || elapsed < self.report_min {
            self.report_min = elapsed;
        }
        if elapsed > self.report_max {
            self.report_max = elapsed;
        }
        self.report_total += elapsed;
        self.packets += 1;
    }

    fn average_report(&self) -> Duration {
        if self.packets == 0 {
            Duration::ZERO
        } else {
            self.report_total / self.packets as u32
        }
    }
}

/// How one write burst is paced. The deliberate apply path uses the protocol's
/// [`k95::COMMAND_GAP`] and no trailing settle; the brightness re-send injects
/// no sleep at all (zero gap, zero settle), so no timer can be throttled.
#[derive(Clone, Copy, Debug)]
struct BurstTiming {
    gap: Duration,
    settle_after: Duration,
    /// Indexes after which the slower [`k95::MODE_GAP`] applies instead of
    /// `gap`. Empty for a uniform burst.
    mode_gaps: &'static [usize],
}

impl BurstTiming {
    /// The unchanged slow-but-safe deliberate write (`Apply`/`LIGHTING`).
    const fn command(gap: Duration) -> Self {
        Self {
            gap,
            settle_after: Duration::ZERO,
            mode_gaps: &[],
        }
    }

    /// The 20-packet static-colour plan: the reference uses 30 ms after the
    /// `07 04 02` transition and after the `07 05 02` lighting commit, and
    /// 10 ms between the rest.
    const fn apply_plan() -> Self {
        Self {
            gap: k95::COMMAND_GAP,
            settle_after: Duration::ZERO,
            mode_gaps: k95::STATIC_COLOR_MODE_GAP_AFTER,
        }
    }

    /// The brightness re-send: no mode transition and an already-accepted
    /// colour, so it runs at transport speed with no injected sleeps at all.
    const fn brightness_resend() -> Self {
        Self {
            gap: k95::BRIGHTNESS_RESEND_GAP,
            settle_after: k95::BRIGHTNESS_RESEND_SETTLE,
            mode_gaps: &[],
        }
    }

    fn gap_after(self, index: usize) -> Duration {
        if self.mode_gaps.contains(&index) {
            k95::MODE_GAP
        } else {
            self.gap
        }
    }

    /// The most this burst may sleep: one gap between each pair of packets plus
    /// a single settle. Kept as a helper so the invariant is testable.
    #[cfg(test)]
    fn sleep_budget(self, packets: usize) -> Duration {
        if packets == 0 {
            return Duration::ZERO;
        }
        let mut budget = self.settle_after;
        for index in 0..packets.saturating_sub(1) {
            budget = budget.saturating_add(self.gap_after(index));
        }
        budget
    }
}

/// Turn observed presses into one re-send of the remembered colour at the new
/// level. Off is black while the software lighting session stays active.
///
/// The press is taken even when there is no session, so it is never stranded;
/// the drop is then logged and reported instead of vanishing. A failed write
/// never nulls the runtime: the next press retries the reopened transport.
fn consume_brightness_presses(
    brightness: &mut Option<BrightnessRuntime>,
    k95_transport: &mut Option<Box<dyn Transport>>,
    factory: &TransportFactory,
    tx: &Sender<Event>,
    signal: &BrightnessSignal,
    log: &mut BrightnessPressLog,
) {
    // Arm the LED gate before draining the batch: a reader that starts a read
    // mid-burst would stall every output report on macOS.
    let _claim = signal.claim_led_write();
    let batch = signal.take_batch();
    let presses = batch.presses;
    if presses == 0 {
        return;
    }
    let Some(runtime) = brightness.as_mut() else {
        log_brightness_press(
            log,
            "brightness press dropped: no software-lighting session",
        );
        let _ = tx.send(Event {
            model: Model::K95Platinum,
            ok: false,
            message: "The brightness key was pressed, but this app is not driving the \
                      keyboard LEDs. Apply a static colour first."
                .into(),
            applied: None,
            k95_active: Some(false),
            k95_color: None,
            kind: None,
            gkey: None,
            readback: None,
        });
        return;
    };
    // Peek first: the level advances only after the write is accepted, so a
    // failed write does not silently skip a brightness step.
    let (level, sent) = runtime.controller.peek_by(presses);
    let write_started = Instant::now();
    // The press is stamped when the report is decoded and again when the reader
    // counts it; logging both separates reader latency from signal latency.
    let decoded_for = batch
        .decoded_at
        .map(|at| write_started.saturating_duration_since(at));
    let queued_for = batch
        .queued_at
        .map(|at| write_started.saturating_duration_since(at));
    let result = write_brightness(runtime, k95_transport, factory, sent);
    let write_for = write_started.elapsed();
    match result {
        Ok(writes) => {
            runtime.controller.advance_by(presses);
            log_scan(&brightness_write_log(
                decoded_for,
                queued_for,
                write_for,
                writes,
            ));
            let identity = batch
                .identity
                .map(identity_label)
                .unwrap_or_else(|| "unknown key".to_string());
            log_brightness_press(
                log,
                &format!(
                    "brightness press consumed ({identity}; level {}; colour {}; {presses} press(es))",
                    level.status(),
                    sent.to_hex()
                ),
            );
            let _ = tx.send(Event {
                model: Model::K95Platinum,
                ok: true,
                message: format!("{} {} ({}).", level.status(), identity, sent.to_hex()),
                applied: None,
                k95_active: Some(true),
                k95_color: None,
                kind: Some(EventKind::BrightnessStep),
                gkey: None,
                readback: None,
            });
        }
        Err(error) => {
            // A failure line must never be suppressed by the press rate
            // limiter: it is the evidence the owner needs.
            log_scan(&format!("brightness write FAILED: {error}"));
            // Keep the runtime and the lighting claim: the session is alive,
            // only this write failed. The next press reopens the control
            // collection and tries again.
            let _ = tx.send(Event {
                model: Model::K95Platinum,
                ok: false,
                message: format!(
                    "keyboard brightness write failed: {error}; press the key to retry."
                ),
                applied: None,
                k95_active: None,
                k95_color: None,
                kind: None,
                gkey: None,
                readback: None,
            });
        }
    }
}

/// Hand the profile-button presses the reader counted to the window.
///
/// The worker is the only consumer of `observed`, so a press can never be
/// counted twice or left behind; the window only ever sees `pending`. It runs
/// on every poll, including when a command just executed, exactly like the
/// brightness consume above.
fn consume_profile_presses(signal: &ProfileSignal) {
    let presses = signal.take_observed();
    if presses > 0 {
        signal.pending.fetch_add(presses, Ordering::SeqCst);
    }
}

/// What the Sensei's `0x92` readback reports after a query or write.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Readback {
    pub active_preset: u8,
    pub dpi: [u16; 2],
}

/// The device's two DPI slots after one host-cycle poll. `loaded` is the
/// value just written into the inactive slot, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DpiCycleSnapshot {
    pub active_preset: u8,
    pub values: [u16; 2],
    pub loaded: Option<u16>,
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
    /// The worker-side counter of profile-button presses already consumed. The
    /// window gets a cheap clone through [`WorkerHandle::profile_presses`].
    profile_signal: Arc<ProfileSignal>,
}

/// Start the worker and return the command sender plus the event receiver.
pub fn spawn_worker() -> Result<(WorkerHandle, Receiver<Event>), String> {
    spawn_worker_with(default_factory())
}

/// Start the worker with an injected transport factory (tests).
pub fn spawn_worker_with(
    factory: TransportFactory,
) -> Result<(WorkerHandle, Receiver<Event>), String> {
    let (worker, events, _brightness, _profile) = spawn_worker_full(factory)?;
    Ok((worker, events))
}

/// Everything one worker instance hands its callers: the command handle, the
/// event receiver, and the two press counters the test hooks drive directly.
type WorkerSpawn = (
    WorkerHandle,
    Receiver<Event>,
    Arc<BrightnessSignal>,
    Arc<ProfileSignal>,
);

/// One constructor for every entry point: production and the brightness test
/// hook differ only in which signals they keep.
fn spawn_worker_full(factory: TransportFactory) -> Result<WorkerSpawn, String> {
    let (tx, rx) = sync_channel(8);
    let (event_tx, event_rx) = std::sync::mpsc::channel();
    let signal = Arc::new(BrightnessSignal::default());
    let profile_signal = Arc::new(ProfileSignal::default());
    let thread_signal = Arc::clone(&signal);
    let thread_profile_signal = Arc::clone(&profile_signal);
    let join = std::thread::Builder::new()
        .name("device-worker".into())
        .spawn(move || run(rx, event_tx, factory, thread_signal, thread_profile_signal))
        .map_err(|error| format!("could not start the device worker: {error}"))?;
    Ok((
        WorkerHandle {
            tx,
            join: Some(join),
            profile_signal: Arc::clone(&profile_signal),
        },
        event_rx,
        signal,
        profile_signal,
    ))
}

/// The test entry point: the same worker, plus the signal readers press. Lets a
/// test deliver a press without a hardware listener or a lighting session.
#[cfg(test)]
fn spawn_worker_with_signal(
    factory: TransportFactory,
) -> Result<(WorkerHandle, Receiver<Event>, Arc<BrightnessSignal>), String> {
    let (worker, events, signal, _profile) = spawn_worker_full(factory)?;
    Ok((worker, events, signal))
}

impl WorkerHandle {
    pub fn sender(&self) -> SyncSender<Command> {
        self.tx.clone()
    }

    /// A cloneable handle the window drains from its tick. The worker has
    /// already consumed the reader's count by the time a press appears here.
    pub fn profile_presses(&self) -> ProfilePresses {
        ProfilePresses {
            signal: Arc::clone(&self.profile_signal),
        }
    }

    pub fn shutdown(&mut self) {
        let _ = self.shutdown_outcome();
    }

    /// Send Shutdown and join, returning the worker's panic message if its
    /// thread unwound. The ordinary Drop path logs it so a panic is never
    /// silent; the test hook lets a test assert the inspection happened.
    fn shutdown_outcome(&mut self) -> Option<String> {
        let _ = self.tx.send(Command::Shutdown);
        let join = self.join.take()?;
        match join.join() {
            Ok(()) => None,
            Err(payload) => {
                let reason = panic_message(payload.as_ref());
                log_scan(&format!("device worker: joined with a panic: {reason}"));
                Some(reason)
            }
        }
    }

    #[cfg(test)]
    fn shutdown_panic(&mut self) -> Option<String> {
        self.shutdown_outcome()
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The control transport is the keyboard's hot LED-write path: closing it
/// while the host owns lighting made the next brightness-key step pay a
/// synchronous HID collection reopen (seconds after a wake/idle gap, while
/// every following press was instant). Keep that handle warm for the whole
/// claimed lighting session; the exit sequence drops it. Only an unclaimed
/// idle handle is eligible for the memory-saving close.
fn k95_idle_control_close_due(
    lighting_owned: bool,
    transport_open: bool,
    idle_elapsed: Option<Duration>,
) -> bool {
    !lighting_owned
        && transport_open
        && idle_elapsed.is_some_and(|elapsed| elapsed >= Duration::from_secs(2))
}

fn run(
    rx: Receiver<Command>,
    tx: Sender<Event>,
    factory: TransportFactory,
    signal: Arc<BrightnessSignal>,
    profile_signal: Arc<ProfileSignal>,
) {
    let k95_factory = factory.clone();
    let mut k95_transport: Option<Box<dyn Transport>> = None;
    // The control path the open handle belongs to. A different path means a
    // replug or a different collection: the old handle must not receive the
    // next burst.
    let mut k95_control_path: Option<String> = None;
    let mut k95_idle_since: Option<Instant> = None;
    // Set once the `07 05 02` commit of a successful apply has been written.
    // This is the lighting *claim*, not handle liveness: it survives a lost
    // transport so Stop/Shutdown can reopen the path and still send the exit.
    // Cleared only when the exit sequence's last packet was accepted.
    let mut lighting_owned: Option<String> = None;
    let mut scan_stop: Option<Arc<AtomicBool>> = None;
    let mut scan_join: Option<std::thread::JoinHandle<()>> = None;
    // Shared with the one scan thread. Set when a replacement scan is queued
    // over a live colour session, so the old scan keeps software input (and
    // host lighting) latched instead of releasing it on the way out.
    let handoff = Arc::new(ScanHandoff::default());
    // The collection the live scan thread is using, so a replacement can tell
    // whether the old session is being superseded on the same collection.
    let mut scan_control_path: Option<String> = None;
    // A scan start waiting for the previous thread to finish and for the mode
    // settle deadline. Serviced by the poll loop, so a rebind does not park the
    // only writer in a sleep or a join.
    let mut pending_scan: Option<PendingScan> = None;
    // A Stop that has not told the scan to leave yet: a replacement Start
    // arriving inside the grace window turns it into a handoff instead of an
    // input-mode exit. See `SCAN_STOP_GRACE`.
    let mut pending_stop: Option<Instant> = None;
    // Live while the host owns the LEDs: the remembered colour, the owner's
    // brightness step, and (when no scan thread is reading) the listener that
    // observes the brightness key. The signal is per worker: readers count
    // presses for this worker only, so two worker instances (as in tests) never
    // consume each other's key events.
    let mut brightness: Option<BrightnessRuntime> = None;
    let mut key_listener: Option<KeyListener> = None;
    let mut listener_paused = false;
    // Per-colour-session listener retry/latch state; a new colour resets it so
    // Input Monitoring can be fixed and retried.
    let mut listener_budget = ListenerBudget::default();
    let mut brightness_log = BrightnessPressLog::default();
    // The host DPI cycle polls every 120 ms. Opening a HIDAPI transport for
    // each poll leaked a HID element graph per open (~4 KB) and grew the app by
    // gigabytes per day, so keep one control transport for the whole cycle and
    // close it whenever a normal Sensei command needs the device.
    let mut sensei_cycle: Option<(String, Box<dyn Transport>)> = None;
    #[cfg(test)]
    let mut panic_after_command = false;

    loop {
        let _pool = peripheral_host::AutoreleasePool::new();
        // Always poll, with or without a lighting session: a press observed by
        // a reader must be consumed promptly, and the no-session case must be
        // reported instead of leaving the press stranded in the signal.
        let command = match rx.recv_timeout(BRIGHTNESS_POLL_INTERVAL) {
            Ok(command) => Some(command),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if matches!(
            command,
            Some(Command::K95Color { .. })
                | Some(Command::K95Stop)
                | Some(Command::K95LightingSettle)
        ) {
            k95_idle_since = Some(Instant::now());
        } else if k95_idle_control_close_due(
            lighting_owned.is_some(),
            k95_transport.is_some(),
            k95_idle_since.map(|since| since.elapsed()),
        ) {
            k95_transport = None;
            k95_control_path = None;
            k95_idle_since = None;
            log_scan("K95 worker: control transport closed after 2 s idle");
            #[cfg(target_os = "macos")]
            relieve_scan_memory();
        }
        if let Some(command) = &command
            && closes_sensei_cycle(command)
        {
            sensei_cycle = None;
        }
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(command) = command {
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
                    Command::SenseiDpiCycle {
                        path,
                        presets,
                        snapshot,
                        pending,
                    } => {
                        let reuse = sensei_cycle
                            .as_ref()
                            .is_some_and(|(open_path, _)| open_path == &path);
                        if !reuse {
                            sensei_cycle = None;
                            if let Ok(transport) = factory(&path) {
                                sensei_cycle = Some((path.clone(), transport));
                            }
                        }
                        if let Some((_, transport)) = sensei_cycle.as_mut() {
                            match sensei_dpi_cycle_on(transport, &presets) {
                                Ok(next) => {
                                    *snapshot.lock().unwrap() = Some(next);
                                }
                                Err(_) => {
                                    // A stale handle (unplug/replug) must not keep
                                    // returning errors; the next poll reopens.
                                    sensei_cycle = None;
                                }
                            }
                        }
                        pending.store(false, Ordering::SeqCst);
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
                    Command::HostMap {
                        target,
                        src,
                        dst,
                        reply,
                    } => {
                        let _ = reply.send(host_map(&target, src, dst));
                        return Dispatch::Continue;
                    }
                    Command::HostClear { target, src, reply } => {
                        let _ = reply.send(host_clear(&target, src));
                        return Dispatch::Continue;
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
                        // Only one thread may consume input reports: the scan takes
                        // over from the colour-session listener.
                        stop_key_listener(&mut key_listener);
                        listener_paused = false;
                        // A Start that lands inside the stop grace is the other
                        // half of a rebind. Treat it as a stop for the rejection
                        // test, but do not ask the old scan to leave until the
                        // handoff below is published; otherwise the scan thread can
                        // see the stop and exit before `superseded` is set.
                        let stop_grace = pending_stop.take().is_some();
                        // A scan that has already been asked to stop is on its way
                        // out: queue the restart behind it instead of rejecting it
                        // as "already running". Only a scan nobody asked to stop
                        // blocks a new start.
                        let stopping = stop_grace
                            || scan_stop
                                .as_ref()
                                .is_some_and(|stop| stop.load(Ordering::SeqCst));
                        if (scan_thread_running(&scan_join) && !stopping) || pending_scan.is_some()
                        {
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
                            kind: None,
                            gkey: None,
                            readback: None,
                        });
                            return Dispatch::Continue;
                        }
                        let still_running = scan_thread_running(&scan_join);
                        let had_scan = stop_grace || scan_stop.is_some() || scan_join.is_some();
                        let not_before = if still_running {
                            Instant::now()
                        } else if had_scan {
                            Instant::now() + SCAN_SETTLE
                        } else {
                            Instant::now()
                        };
                        // The poll loop reaps the old thread (even a finished
                        // one), which is where a released colour is re-asserted.
                        // A replacement on the running scan's own collection
                        // must not release input mode on its way out.
                        let replacement_keeps_lighting = had_scan
                            && lighting_owned.is_some()
                            && scan_control_path.as_deref() == Some(control_path.as_str());
                        if replacement_keeps_lighting {
                            handoff.superseded.store(true, Ordering::SeqCst);
                        }
                        // The handoff is published; now it is safe to ask the old
                        // scan to leave input mode.
                        if stop_grace {
                            request_scan_stop(&mut scan_stop);
                        }
                        let stop = Arc::new(AtomicBool::new(false));
                        pending_scan = Some(PendingScan {
                            not_before,
                            settle_on_reap: still_running && had_scan,
                            launch: ScanLaunch {
                                control_path,
                                candidates,
                                stop,
                                signal: Arc::clone(&signal),
                                profile_signal: Arc::clone(&profile_signal),
                                actions: None,
                                heartbeat,
                                handoff: Arc::clone(&handoff),
                            },
                        });
                    }
                    Command::K95ScanStop => {
                        listener_paused = false;
                        // A newer stop command wins over a queued start.
                        pending_scan = None;
                        // Do not release input mode yet. A replacement Start is a
                        // separate message and may already be on its way; this
                        // grace lets it set the handoff before the scan exits.
                        pending_stop = if scan_thread_running(&scan_join) || scan_stop.is_some() {
                            Some(Instant::now() + SCAN_STOP_GRACE)
                        } else {
                            None
                        };
                    }
                    Command::K95RemapStart {
                        control_path,
                        candidates,
                        actions,
                        heartbeat,
                    } => {
                        // A new map replaces whatever is running. The scan thread takes
                        // over reading from the colour-session listener.
                        stop_key_listener(&mut key_listener);
                        listener_paused = false;
                        // A new map replaces whatever is running. Ask the old scan to
                        // stop and queue the replacement; the poll loop reaps the old
                        // thread and waits out SCAN_SETTLE without parking the writer
                        // in a sleep or a join.
                        let had_old = scan_stop.is_some() || scan_join.is_some();
                        let still_running = scan_thread_running(&scan_join);
                        // Mark the replacement before asking the old thread to
                        // stop, so it sees the handoff and keeps software input
                        // (and therefore the host's colour) latched. The new
                        // session re-enters software mode anyway.
                        let replacement_keeps_lighting = had_old
                            && lighting_owned.is_some()
                            && scan_control_path.as_deref() == Some(control_path.as_str());
                        if replacement_keeps_lighting {
                            handoff.superseded.store(true, Ordering::SeqCst);
                        }
                        pending_stop = None;
                        request_scan_stop(&mut scan_stop);
                        // Measure the settle from the join, not from this command.
                        let not_before = Instant::now();
                        let settle_on_reap = still_running && had_old;
                        if !peripheral_host::input::is_trusted() {
                            let _ = tx.send(Event {
                                model: Model::K95Platinum,
                                ok: false,
                                message:
                                    "G-key remap: needs Accessibility permission for this app \
                                  (System Settings > Privacy & Security > Accessibility)."
                                        .into(),
                                applied: None,
                                k95_active: None,
                                k95_color: None,
                                kind: None,
                                gkey: Some(GkeyState::RemapFailed),
                                readback: None,
                            });
                            return Dispatch::Continue;
                        }
                        let mut unsupported = None;
                        for usage in actions.iter().flat_map(|action| match action {
                            GAction::Key { usage } | GAction::Chord { usage, .. } => vec![*usage],
                            GAction::Sequence { steps } => {
                                steps.iter().map(|step| step.usage).collect()
                            }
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
                        kind: None,
                        gkey: Some(GkeyState::RemapFailed),
                        readback: None,
                    });
                            return Dispatch::Continue;
                        }
                        let stop = Arc::new(AtomicBool::new(false));
                        pending_scan = Some(PendingScan {
                            not_before,
                            settle_on_reap,
                            launch: ScanLaunch {
                                control_path,
                                candidates,
                                stop,
                                signal: Arc::clone(&signal),
                                profile_signal: Arc::clone(&profile_signal),
                                actions: Some(actions),
                                heartbeat,
                                handoff: Arc::clone(&handoff),
                            },
                        });
                    }
                    Command::K95RemapStop => {
                        listener_paused = false;
                        pending_scan = None;
                        pending_stop = None;
                        request_scan_stop(&mut scan_stop);
                    }
                    Command::K95Color {
                        path,
                        color,
                        candidates,
                    } => {
                        // A colour command is the explicit start of a lighting session,
                        // so it resumes a listener paused by K95LightingSettle and
                        // retries a listener that could not read.
                        listener_paused = false;
                        listener_budget.reset();
                        // A new path means a replug or a different collection. Reopen
                        // and re-claim lighting: the old handle's claim cannot be
                        // trusted, because the burst would otherwise go to a dead
                        // handle and the session would look live.
                        let mut reopened = false;
                        if k95_transport.is_none()
                            || k95_control_path.as_deref() != Some(path.as_str())
                        {
                            match k95_factory(&path) {
                                Ok(transport) => {
                                    k95_transport = Some(transport);
                                    k95_control_path = Some(path.clone());
                                    reopened = true;
                                }
                                Err(error) => {
                                    brightness = None;
                                    stop_key_listener(&mut key_listener);
                                    signal.clear();
                                    let claimed = lighting_owned.is_some();
                                    let message = if claimed {
                                        format!(
                                            "could not open the keyboard: {error}; the keyboard may \
                                     still be in software lighting; replug it or run \
                                     `periferal k95-leave --yes`."
                                        )
                                    } else {
                                        format!("could not open the keyboard: {error}")
                                    };
                                    let _ = tx.send(Event {
                                        model: Model::K95Platinum,
                                        ok: false,
                                        message,
                                        applied: None,
                                        k95_active: Some(claimed),
                                        k95_color: None,
                                        kind: None,
                                        gkey: None,
                                        readback: None,
                                    });
                                    return Dispatch::Continue;
                                }
                            }
                        }
                        if reopened {
                            // Raw polling cannot notice that its old path vanished:
                            // GetReport failures are indistinguishable from idle
                            // timeouts. Replace the old listener explicitly when the
                            // colour command moves to a new path.
                            stop_key_listener(&mut key_listener);
                        }
                        if reopened && lighting_owned.is_some() {
                            // The claim follows the path: the keyboard may still be
                            // latched from the old session, and Stop must be able to
                            // reopen the new path to send the exit.
                            lighting_owned = Some(path.clone());
                        }
                        let had_claim = lighting_owned.is_some();
                        let fresh = brightness.is_none();
                        let runtime = brightness.get_or_insert_with(|| {
                            BrightnessRuntime::new(color, candidates.clone(), path.clone())
                        });
                        if !fresh {
                            // Apply keeps the owner's brightness step; only the colour
                            // it will be scaled from changes.
                            runtime.controller.set_base(color);
                            runtime.control_path = path.clone();
                        }
                        runtime.candidates = candidates;
                        if fresh {
                            // A fresh session starts at 100%, and no press from before
                            // this session may advance it.
                            signal.clear();
                        }
                        let sent = runtime.controller.sent_color();
                        let level = runtime.controller.level();
                        if runtime.candidates.is_empty() {
                            log_scan(
                                "K95 keys: no readable collection for the brightness key; \
                         add one with Input Monitoring and re-apply the colour",
                            );
                        }
                        // Only re-enter software mode when the session does not already
                        // own the LEDs; a profile cycle must not rewrite the routing
                        // table or pay the entry delay again.
                        let mode = if lighting_owned.is_some() && !reopened {
                            ApplyMode::Recolor
                        } else {
                            ApplyMode::ClaimLighting
                        };
                        // A live scan owns input routing: a failed apply must not
                        // send the two `07 04 01` packets out from under it.
                        let failure_exit = if scan_thread_running(&scan_join) {
                            FailureExit::LightingOnly
                        } else {
                            FailureExit::Full
                        };
                        let outcome = {
                            let transport = k95_transport.as_mut().expect("transport just ensured");
                            let claim = signal.claim_led_write();
                            let outcome = apply_k95(transport.as_mut(), sent, mode, failure_exit);
                            drop(claim);
                            outcome
                        };
                        let commit_written = outcome.commit_written(mode);
                        let event = match outcome {
                            ApplyOutcome::Applied => {
                                lighting_owned = Some(path.clone());
                                Event {
                                    model: Model::K95Platinum,
                                    ok: true,
                                    message: static_colour_status(color, sent, level),
                                    applied: None,
                                    k95_active: Some(true),
                                    k95_color: Some(color),
                                    kind: None,
                                    gkey: None,
                                    readback: None,
                                }
                            }
                            ApplyOutcome::Failed { failure, exit } => {
                                let mut exit = exit;
                                // A reopen can carry a claim from the old handle even
                                // when the new plan fails at packet 0, so the apply's
                                // failure exit was not needed. Try to hand the
                                // keyboard back before deciding the claim.
                                if exit.is_none()
                                    && had_claim
                                    && let Some(handle) = k95_transport.as_mut()
                                {
                                    let claim = signal.claim_led_write();
                                    exit =
                                        Some(leave_k95_with(handle.as_mut(), &std::thread::sleep));
                                    drop(claim);
                                }
                                let exit_ok = matches!(exit, Some(Ok(_)));
                                let lighting_restored = match &exit {
                                    Some(Ok(_)) => true,
                                    Some(Err(error)) => error.writes.packets >= 1,
                                    None => false,
                                };
                                if exit_ok || lighting_restored {
                                    lighting_owned = None;
                                } else if commit_written || had_claim {
                                    // The exit was not accepted: never clear the claim
                                    // on an unsent exit.
                                    lighting_owned = Some(path.clone());
                                } else {
                                    lighting_owned = None;
                                }
                                k95_transport = None;
                                k95_control_path = None;
                                brightness = None;
                                if lighting_owned.is_none() {
                                    // No colour session is left to protect, so a
                                    // queued replacement must not skip its exit
                                    // and leave input mode latched.
                                    handoff.superseded.store(false, Ordering::SeqCst);
                                }
                                stop_key_listener(&mut key_listener);
                                signal.clear();
                                let exit_text = match exit {
                                    None => "no exit was needed".to_string(),
                                    Some(Ok(_)) => "exit sent".to_string(),
                                    Some(Err(error)) => format!("exit FAILED ({error})"),
                                };
                                Event {
                                    model: Model::K95Platinum,
                                    ok: false,
                                    message: format!(
                                        "keyboard write failed at packet {}: {}; {exit_text}.",
                                        failure.index, failure.message
                                    ),
                                    applied: None,
                                    k95_active: Some(lighting_owned.is_some()),
                                    k95_color: None,
                                    kind: None,
                                    gkey: None,
                                    readback: None,
                                }
                            }
                        };
                        let _ = tx.send(event);
                    }
                    Command::K95Stop => {
                        // Stop the remap first: its heartbeat would otherwise keep the
                        // badge ACTIVE while the lighting exit kills G-key input, and
                        // its own exit sequence must not race the lighting exit.
                        pending_scan = None;
                        pending_stop = None;
                        if scan_thread_running(&scan_join) || scan_stop.is_some() {
                            let _ = stop_scan(&mut scan_stop, &mut scan_join);
                        }
                        brightness = None;
                        stop_key_listener(&mut key_listener);
                        signal.clear();
                        let exit = exit_owned_lighting(
                            &mut k95_transport,
                            &mut lighting_owned,
                            &k95_factory,
                            &signal,
                        );
                        k95_control_path = None;
                        let _ = tx.send(Event {
                            model: Model::K95Platinum,
                            ok: exit.ok,
                            message: exit.message(),
                            applied: None,
                            k95_active: Some(exit.claim_kept()),
                            k95_color: None,
                            kind: None,
                            gkey: None,
                            readback: None,
                        });
                    }
                    Command::K95LightingStatus => {
                        let (ok, message) = match key_listener
                            .as_mut()
                            .and_then(KeyListener::wait_ready)
                        {
                            Some(ListenerReady::Reading) => {
                                (true, "K95 brightness listener is reading".to_string())
                            }
                            Some(ListenerReady::Unavailable { .. }) => (
                                false,
                                "K95 brightness listener could not open a readable collection"
                                    .to_string(),
                            ),
                            None => (false, "K95 brightness listener is not running".to_string()),
                        };
                        let _ = tx.send(Event {
                            model: Model::K95Platinum,
                            ok,
                            message,
                            applied: None,
                            k95_active: None,
                            k95_color: None,
                            kind: None,
                            gkey: None,
                            readback: None,
                        });
                    }
                    Command::K95LightingSettle => {
                        let was_running = key_listener.is_some();
                        stop_key_listener(&mut key_listener);
                        // Do not let the post-command restart race the settle: the
                        // listener stays down until the next colour or scan command.
                        listener_paused = true;
                        let _ = tx.send(Event {
                            model: Model::K95Platinum,
                            ok: true,
                            message: if was_running {
                                "K95 brightness listener joined".to_string()
                            } else {
                                "K95 brightness listener was not running".to_string()
                            },
                            applied: None,
                            k95_active: None,
                            k95_color: None,
                            kind: None,
                            gkey: None,
                            readback: None,
                        });
                    }
                    #[cfg(test)]
                    Command::TestPanicPost => {
                        panic_after_command = true;
                    }
                    Command::Shutdown => {
                        // The remap must stop before the lighting exit, not after it.
                        stop_key_listener(&mut key_listener);
                        pending_scan = None;
                        pending_stop = None;
                        if scan_thread_running(&scan_join) || scan_stop.is_some() {
                            stop_scan(&mut scan_stop, &mut scan_join);
                        }
                        let _ = exit_owned_lighting(
                            &mut k95_transport,
                            &mut lighting_owned,
                            &k95_factory,
                            &signal,
                        );
                        return Dispatch::Break;
                    }
                }
            }
            #[cfg(test)]
            if panic_after_command {
                panic_after_command = false;
                panic!("scripted post-command panic");
            }
            // A colour or a scan may just have started/stopped: settle which thread
            // reads the keyboard, then honour any brightness press it observed.
            // This runs without a session too, so a press is never left behind.
            consume_brightness_presses(
                &mut brightness,
                &mut k95_transport,
                &k95_factory,
                &tx,
                &signal,
                &mut brightness_log,
            );
            consume_profile_presses(&profile_signal);
            if brightness.is_none() {
                stop_key_listener(&mut key_listener);
            }
            // A Stop that saw no replacement inside its grace window now asks
            // the live scan to leave input mode. This runs on command and poll
            // iterations alike, so a real Stop is only one grace late.
            if pending_stop.is_some_and(|deadline| Instant::now() >= deadline) {
                pending_stop = None;
                request_scan_stop(&mut scan_stop);
            }
            let reaped_exit = service_pending_scan(
                &mut pending_scan,
                &mut scan_stop,
                &mut scan_join,
                &handoff,
                &mut scan_control_path,
                &factory,
                &tx,
            );
            // On this firmware leaving software input mode releases host
            // lighting implicitly, so a scan's input-only exit hands the LEDs
            // back to the keyboard's onboard colour. The scan thread is gone
            // now: re-claim and re-send the colour the session still owns. A
            // session that skipped its exit kept the claim live, so nothing is
            // sent twice and a rebind does not flash.
            if reaped_exit == Some(false) {
                reassert_lighting_after_scan(
                    &mut k95_transport,
                    &mut k95_control_path,
                    &lighting_owned,
                    &brightness,
                    &factory,
                    &signal,
                    &tx,
                );
            }
            maintain_key_listener(
                &mut key_listener,
                &brightness,
                // A pending start already owns the reader slot: the old scan
                // is exiting and the replacement will start as soon as the
                // settle expires. The colour listener must not slip in.
                scan_thread_running(&scan_join) || pending_scan.is_some(),
                listener_paused,
                &ListenerWiring {
                    factory: &factory,
                    signal: &signal,
                    profile_signal: &profile_signal,
                    tx: &tx,
                },
                &mut listener_budget,
            );
            Dispatch::Continue
        }));
        match outcome {
            Ok(Dispatch::Continue) => {}
            Ok(Dispatch::Break) => break,
            Err(payload) => {
                // A panicking command must still hand the keyboard back. The
                // worker is not reusable after this: report a terminal event
                // and end the loop so Shutdown can join it.
                let reason = panic_message(payload.as_ref());
                log_scan(&format!("device worker: command panicked: {reason}"));
                let control_path = k95_control_path.clone().or_else(|| lighting_owned.clone());
                let exit = exit_after_panic(
                    &mut k95_transport,
                    &mut lighting_owned,
                    control_path.as_deref(),
                    &factory,
                    &signal,
                );
                let message = if exit.claimed {
                    format!("device worker command failed: {reason}; {}", exit.message())
                } else {
                    format!(
                        "device worker command failed: {reason}; no lighting session was active"
                    )
                };
                let _ = tx.send(Event {
                    model: Model::K95Platinum,
                    ok: false,
                    message,
                    applied: None,
                    k95_active: Some(exit.claim_kept()),
                    k95_color: None,
                    kind: None,
                    gkey: None,
                    readback: None,
                });
                break;
            }
        }
    }

    // The command channel closed without an explicit Shutdown: never leave the
    // scan thread (and the keyboard in software mode) behind. Each step is
    // caught separately so one panicking cleanup cannot skip the exit.
    let cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        stop_key_listener(&mut key_listener);
    }));
    if cleanup.is_err() {
        log_scan("device worker: stopping the key listener panicked during cleanup");
    }
    let cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        stop_scan(&mut scan_stop, &mut scan_join);
    }));
    if cleanup.is_err() {
        log_scan("device worker: stopping the scan panicked during cleanup");
    }
    let cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        exit_owned_lighting(
            &mut k95_transport,
            &mut lighting_owned,
            &k95_factory,
            &signal,
        )
    }));
    if let Err(payload) = cleanup {
        log_scan(&format!(
            "device worker: cleanup exit panicked: {}",
            panic_message(payload.as_ref())
        ));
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

/// Ask the scan thread to stop without joining it on the worker thread.
fn request_scan_stop(scan_stop: &mut Option<Arc<AtomicBool>>) -> bool {
    match scan_stop.as_ref() {
        Some(stop) => {
            stop.store(true, Ordering::SeqCst);
            true
        }
        None => false,
    }
}

/// Reap a scan thread that has already finished. `join` on a finished thread is
/// instantaneous, so this never parks the writer.
fn reap_finished_scan(
    scan_stop: &mut Option<Arc<AtomicBool>>,
    scan_join: &mut Option<std::thread::JoinHandle<()>>,
) -> bool {
    if scan_join.as_ref().is_none_or(|join| !join.is_finished()) {
        return false;
    }
    scan_stop.take();
    if let Some(join) = scan_join.take() {
        let _ = join.join();
    }
    true
}

/// Start a queued scan once the previous thread is reaped and the mode-settle
/// deadline has passed. Called from the poll loop, so no sleep or join blocks
/// the writer.
///
/// Returns `Some(exit_skipped)` when a finished scan was reaped this call: the
/// worker then re-asserts the live colour unless that scan deliberately kept
/// software input. The answer is captured before a replacement is spawned,
/// which resets the handoff.
fn service_pending_scan(
    pending: &mut Option<PendingScan>,
    scan_stop: &mut Option<Arc<AtomicBool>>,
    scan_join: &mut Option<std::thread::JoinHandle<()>>,
    handoff: &ScanHandoff,
    running_path: &mut Option<String>,
    factory: &TransportFactory,
    tx: &Sender<Event>,
) -> Option<bool> {
    let reaped = if reap_finished_scan(scan_stop, scan_join) {
        *running_path = None;
        Some(handoff.exit_skipped.load(Ordering::SeqCst))
    } else {
        None
    };
    if reaped.is_some()
        && let Some(queued) = pending.as_mut()
        && queued.settle_on_reap
    {
        queued.not_before = Instant::now() + SCAN_SETTLE;
        queued.settle_on_reap = false;
        return reaped;
    }
    let Some(queued) = pending.as_ref() else {
        return reaped;
    };
    if scan_join.is_some() || scan_stop.is_some() {
        return reaped;
    }
    if Instant::now() < queued.not_before {
        return reaped;
    }
    let queued = pending.take().expect("checked above");
    // The replacement starts from a clean handoff: a skip belongs to the
    // session that just ended, not to this one.
    handoff.superseded.store(false, Ordering::SeqCst);
    handoff.exit_skipped.store(false, Ordering::SeqCst);
    *running_path = Some(queued.launch.control_path.clone());
    *scan_stop = Some(Arc::clone(&queued.launch.stop));
    *scan_join = Some(spawn_scan(Arc::clone(factory), queued.launch, tx.clone()));
    reaped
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
                kind: None,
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
                kind: None,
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
                kind: None,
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
            kind: None,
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
            kind: None,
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
        kind: None,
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
        kind: None,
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

/// Outcome of one host-key request, sent on the command's own reply channel so
/// the window can report it without a model-shaped [`Event`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostReply {
    pub ok: bool,
    pub message: String,
}

#[cfg(target_os = "macos")]
fn host_map(target: &peripheral_host::HostTarget, src: u32, dst: u32) -> HostReply {
    use peripheral_host::hostkeymap::{self, KeyMapping};
    match hostkeymap::apply_for(target, &[KeyMapping::new(src, dst)]) {
        Ok(active) => HostReply {
            ok: true,
            message: format!(
                "Mapped usage {src:#04x} to {dst:#04x}; {} mapping(s) active on this keyboard.",
                active.len()
            ),
        },
        Err(error) => HostReply {
            ok: false,
            message: format!("host mapping failed: {error}"),
        },
    }
}

#[cfg(not(target_os = "macos"))]
fn host_map(_target: &peripheral_host::HostTarget, _src: u32, _dst: u32) -> HostReply {
    HostReply {
        ok: false,
        message: "host key remapping is implemented for macOS only".into(),
    }
}

#[cfg(target_os = "macos")]
fn host_clear(target: &peripheral_host::HostTarget, src: Option<u32>) -> HostReply {
    use peripheral_host::hostkeymap;
    let result = match src {
        Some(src) => {
            hostkeymap::remove_source_for(target, src).map(|removed| if removed { 1 } else { 0 })
        }
        None => hostkeymap::restore_for(target),
    };
    match result {
        Ok(0) => HostReply {
            ok: true,
            message: "No mappings on this keyboard belong to Rebind.".into(),
        },
        Ok(removed) => HostReply {
            ok: true,
            message: format!("Removed {removed} host mapping(s) from this keyboard."),
        },
        Err(error) => HostReply {
            ok: false,
            message: format!("removing host mappings failed: {error}"),
        },
    }
}

#[cfg(not(target_os = "macos"))]
fn host_clear(_target: &peripheral_host::HostTarget, _src: Option<u32>) -> HostReply {
    HostReply {
        ok: false,
        message: "host key remapping is implemented for macOS only".into(),
    }
}

#[cfg(target_os = "macos")]
fn k95_map(src: u32, dst: u32) -> Event {
    use peripheral_host::hostkeymap::{self, K95_TARGET, KeyMapping};
    let mapping = KeyMapping::new(src, dst);
    match hostkeymap::apply_for(&K95_TARGET, &[mapping]) {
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
            kind: None,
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
            kind: None,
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
        kind: None,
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
            kind: None,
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
            kind: None,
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
        kind: None,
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
#[cfg(target_os = "macos")]
fn relieve_scan_memory() {
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    unsafe {
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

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
        let _ = writeln!(std::io::stderr(), "{message}");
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

/// A stop waits this long before it tells the live scan to leave input mode,
/// so an immediately queued replacement can declare the handoff first. The
/// Stop command and the Start command are separate channel messages; without
/// this grace the worker can reap the old scan between them, release software
/// input, and flash the onboard colour before the replacement re-applies it.
/// The poll interval is 10 ms, so this is at most a couple of polls of extra
/// latency on a real Stop.
const SCAN_STOP_GRACE: Duration = Duration::from_millis(50);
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

/// Everything one scan/remap thread needs. Grouped so the spawn call stays
/// readable and the session fields are named at the call site.
struct ScanLaunch {
    control_path: String,
    candidates: ScanCandidates,
    stop: Arc<AtomicBool>,
    signal: Arc<BrightnessSignal>,
    /// The same single reader also sees the profile button; its presses go to
    /// the worker's pending counter, never to a second reader.
    profile_signal: Arc<ProfileSignal>,
    actions: Option<[GAction; 6]>,
    heartbeat: Arc<RemapHeartbeat>,
    /// Shared with the worker: the worker marks a replacement and the scan
    /// records whether it skipped its input-mode exit.
    handoff: Arc<ScanHandoff>,
}

/// A scan start waiting for the previous thread and the settle deadline.
struct PendingScan {
    /// Earliest start. When the previous thread is still running this is
    /// replaced by `join + SCAN_SETTLE` at reap time, so the settle is measured
    /// from the join rather than from the command.
    not_before: Instant,
    settle_on_reap: bool,
    launch: ScanLaunch,
}

fn spawn_scan(
    factory: TransportFactory,
    launch: ScanLaunch,
    tx: Sender<Event>,
) -> std::thread::JoinHandle<()> {
    let ScanLaunch {
        control_path,
        candidates,
        stop,
        signal,
        profile_signal,
        actions,
        heartbeat,
        handoff,
    } = launch;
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
                    signal: Some(&signal),
                    profile_signal: Some(&profile_signal),
                    actions,
                    sink: &mut sink,
                    heartbeat: &heartbeat,
                    handoff: Some(&handoff),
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
                        kind: None,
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

/// Pace for one scan-entry packet. Index 0 is the `07 04 02` mode switch; the
/// reference gives it the longer mode gap. Every later routing packet uses the
/// command gap.
fn scan_entry_gap(index: usize) -> Duration {
    if index == 0 {
        k95::MODE_GAP
    } else {
        k95::COMMAND_GAP
    }
}

/// Enter software input mode one write at a time and log every step: a
/// half-programmed keyboard must never look like total silence again.
fn enter_software_mode(
    control: &mut dyn Transport,
    label: &str,
    signal: Option<&Arc<BrightnessSignal>>,
) -> bool {
    let _claim = signal.map(|signal| signal.claim_led_write());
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
        std::thread::sleep(scan_entry_gap(index));
    }
    true
}

/// Shared handoff between the worker and the one scan thread, so a scan that
/// is being replaced does not release input mode between the two sessions.
///
/// On this firmware leaving software mode (`07 04 01`) also releases host
/// lighting implicitly, even though the exit encoder sends no `07 05 01`. A
/// rebind would otherwise flash the onboard colour for the whole replacement
/// scan. When the worker queues a replacement on the same collection the live
/// scan is using, the scan skips its input exit and records that it did, so the
/// worker does not re-assert a claim that was never dropped.
#[derive(Default)]
struct ScanHandoff {
    /// The worker queued a replacement scan while a colour session owns the
    /// collection: keep software input (and therefore host lighting) latched.
    superseded: AtomicBool,
    /// Set by the scan thread when it actually skipped the input exit.
    exit_skipped: AtomicBool,
}

/// Leave software input mode for a scan, unless a replacement session is
/// already queued. The replacement re-enters software input itself, so there is
/// nothing to restore; skipping keeps the host's colour live on firmware that
/// drops lighting on mode exit.
fn leave_scan_mode(
    control: &mut dyn Transport,
    label: &str,
    signal: Option<&Arc<BrightnessSignal>>,
    handoff: Option<&Arc<ScanHandoff>>,
) {
    if let Some(handoff) = handoff
        && handoff.superseded.load(Ordering::SeqCst)
    {
        handoff.exit_skipped.store(true, Ordering::SeqCst);
        log_scan(&format!(
            "G-key {label}: input-mode exit skipped; a replacement session is queued and the \
             host still owns lighting"
        ));
        return;
    }
    leave_software_mode(control, label, signal);
}

/// Best-effort return to hardware input mode for a scan/remap.
///
/// This sends only the two `07 04 01` routing packets. The scan never claimed
/// lighting, so it must not send `07 05 01` and hand the LEDs back to the
/// keyboard while a colour session is still live (P0-3). Failures are logged
/// rather than fatal: the session is already ending.
fn leave_software_mode(
    control: &mut dyn Transport,
    label: &str,
    signal: Option<&Arc<BrightnessSignal>>,
) {
    let _claim = signal.map(|signal| signal.claim_led_write());
    for (index, report) in k95::encode_leave_software_input().iter().enumerate() {
        if let Err(error) = control.write(report) {
            log_scan(&format!(
                "G-key {label}: hardware-mode write {} failed: {error}",
                index + 1
            ));
        }
        std::thread::sleep(k95::MODE_GAP);
    }
}

/// Outcome of one candidate open attempt loop.
enum CandidateOpen {
    Opened(Box<dyn Transport>),
    /// A replacement scan took over; stop retrying rather than sleeping.
    Stopped,
    Failed(TransportError),
}

/// Open one candidate transport, retrying briefly so a just-closed shared
/// collection can settle before the replacement scan claims it again. The stop
/// flag aborts the retry loop, so a replacement never waits out the backoff.
fn open_candidate(
    factory: &TransportFactory,
    path: &str,
    scan_label: &str,
    candidate_label: &str,
    stop: &AtomicBool,
    log: &mut dyn FnMut(&str),
) -> CandidateOpen {
    log(&format!(
        "G-key {scan_label}: opening candidate transport {path} ({candidate_label})"
    ));
    let mut last_error = None;
    for attempt in 1..=CANDIDATE_OPEN_ATTEMPTS {
        if stop.load(Ordering::SeqCst) {
            return CandidateOpen::Stopped;
        }
        match factory(path) {
            Ok(transport) => {
                log(&format!(
                    "G-key {scan_label}: candidate transport opened (attempt {attempt}/{CANDIDATE_OPEN_ATTEMPTS})"
                ));
                return CandidateOpen::Opened(transport);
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
    CandidateOpen::Failed(
        last_error.unwrap_or_else(|| {
            TransportError::Io("the candidate open never produced a result".into())
        }),
    )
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
        match open_candidate(factory, path, scan_label, label, stop, log) {
            CandidateOpen::Opened(transport) => {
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
            CandidateOpen::Stopped => return Err(ProbeFailure::Stopped),
            CandidateOpen::Failed(error) => {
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
            if action.is_cleared() {
                state.held[index] = false;
                continue;
            }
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
    /// The worker this scan belongs to. A direct test session passes `None`.
    signal: Option<&'a Arc<BrightnessSignal>>,
    /// The profile-button counter of the same worker. `None` in a direct test
    /// session, exactly like `signal`.
    profile_signal: Option<&'a Arc<ProfileSignal>>,
    actions: Option<[GAction; 6]>,
    sink: &'a mut dyn KeySink,
    heartbeat: &'a RemapHeartbeat,
    /// Tells this session whether a replacement scan is queued, so it can keep
    /// software input (and the host's colour) latched on the way out. `None` in
    /// a direct test session, exactly like `signal`.
    handoff: Option<&'a Arc<ScanHandoff>>,
}

fn scan_gkeys(session: ScanSession<'_>) {
    let ScanSession {
        factory,
        control_path,
        candidates,
        tx,
        stop,
        signal,
        profile_signal,
        actions,
        sink,
        heartbeat,
        handoff,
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
        kind: None,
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
        kind: None,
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
        if !enter_software_mode(control.as_mut(), label, signal) {
            leave_scan_mode(control.as_mut(), label, signal, handoff);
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
                leave_scan_mode(control.as_mut(), label, signal, handoff);
                log_scan(STOPPED_MESSAGE);
                let _ = tx.send(session(stopped, true, format!("{STOPPED_MESSAGE}.")));
                return;
            }
            Err(ProbeFailure::InputMonitoringRequired(reasons)) => {
                // Access is refused deterministically: retrying the software
                // mode entry cannot make macOS grant Input Monitoring between
                // two attempts. Report the distinct state immediately so the
                // window can name the grant and open its pane.
                leave_scan_mode(control.as_mut(), label, signal, handoff);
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
                    leave_scan_mode(control.as_mut(), label, signal, handoff);
                    std::thread::sleep(SCAN_SETTLE);
                } else {
                    leave_scan_mode(control.as_mut(), label, signal, handoff);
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

    // The control collection is only needed for mode entry/exit. Holding it
    // during the active session keeps HIDAPI's full element graph resident,
    // so release it and reopen only for the exit sequence.
    drop(control);
    #[cfg(target_os = "macos")]
    relieve_scan_memory();
    let mut state = ScanState::new();
    let mut key_harness = KeyHarness::default();
    let mut key_gate = KeyPressGate::default();
    let mut handle_log = |line: &str| log_scan(line);
    let mut first_input_report = true;
    let mut first_other_report = true;
    let mut seen_gkey_report = false;
    let mut next_silence_log = Instant::now() + SILENCE_LOG_DELAY;
    let mut exit_reason = "stop requested";
    let mut failure: Option<String> = None;

    while !stop.load(Ordering::SeqCst) {
        let _pool = peripheral_host::AutoreleasePool::new();
        // Every iteration, including one where `read` only timed out, proves
        // the thread is alive. The window's ACTIVE badge is derived from this.
        heartbeat.beat();
        for press in key_gate.poll(Instant::now()) {
            deliver_qualified_press(
                press,
                signal.map(|signal| signal.as_ref()),
                profile_signal.map(|profile| profile.as_ref()),
            );
        }
        // The worker has the device for an LED burst: do not start a read that
        // would serialise with (and stall) its output reports. Keep beating so
        // this is visibly a healthy session, not a dead thread.
        if reader_must_yield(signal.map(|signal| signal.as_ref())) {
            std::thread::sleep(READER_YIELD);
            continue;
        }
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
        match keyboard.read(ReportKind::Input, &mut buffer, READER_READ_TIMEOUT) {
            Ok(0) => std::thread::sleep(READER_YIELD),
            Ok(count) => {
                let count = count.min(buffer.len());
                let command = buffer.first().copied().unwrap_or(0);
                if first_input_report {
                    first_input_report = false;
                    log_scan(&format!(
                        "G-key {label}: first input report: command={command:#04x} length={count}"
                    ));
                }
                // The identification harness runs on every report, including
                // ordinary `0x01` keyboard traffic, so the owner can find the
                // brightness key without hardware guesswork.
                let decoded_at = Instant::now();
                for event in key_harness.observe(&buffer[..count]) {
                    // Feed the gate first and log second: the hot path must
                    // not block on a stderr pipe before the edge is recorded.
                    match &event {
                        KeyEvent::VendorBit { .. } => key_gate.record(&event, decoded_at),
                        KeyEvent::Usage { .. } => {
                            if let Some((identity, role)) = event.listed_change() {
                                deliver_qualified_press(
                                    QualifiedPress {
                                        decoded_at,
                                        identity,
                                        role,
                                    },
                                    signal.map(|signal| signal.as_ref()),
                                    profile_signal.map(|profile| profile.as_ref()),
                                );
                            }
                        }
                    }
                    if event.role().is_some()
                        && k95_debug_enabled()
                        && key_harness.allow_log(&event)
                    {
                        log_key_event(&event);
                        log_scan(&format!("G-key {label}: {}", event.describe()));
                    }
                }
                for press in key_gate.poll(Instant::now()) {
                    deliver_qualified_press(
                        press,
                        signal.map(|signal| signal.as_ref()),
                        profile_signal.map(|profile| profile.as_ref()),
                    );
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
            Err(peripheral_core::TransportError::Timeout(_)) => {
                std::thread::sleep(READER_YIELD);
            }
            Err(error) => {
                let message = format!("G-key {label}: transport read failed: {error}");
                log_scan(&message);
                failure = Some(message);
                exit_reason = "transport read error";
                break;
            }
        }
    }

    match factory(control_path) {
        Ok(mut reopened) => leave_scan_mode(reopened.as_mut(), label, signal, handoff),
        Err(error) => log_scan(&format!(
            "G-key {label}: could not reopen the control collection to leave input mode: {error}"
        )),
    }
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
    match hostkeymap::remove_source_for(&hostkeymap::K95_TARGET, src) {
        Ok(true) => Event {
            model: Model::K95Platinum,
            ok: true,
            message: format!("Cleared the host binding for usage {src:#04x}."),
            applied: None,
            k95_active: None,
            k95_color: None,
            kind: None,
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
            kind: None,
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
            kind: None,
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
        kind: None,
        gkey: None,
        readback: None,
    }
}

/// Normal Sensei commands need their own transport; close the long-lived
/// cycle handle first so the control collection is never held twice.
fn closes_sensei_cycle(command: &Command) -> bool {
    matches!(
        command,
        Command::SenseiApply { .. }
            | Command::SenseiPreview { .. }
            | Command::SenseiSave { .. }
            | Command::SenseiSetActiveDpi { .. }
            | Command::SenseiQuery { .. }
            | Command::SenseiButton { .. }
            | Command::SenseiButtonReset { .. }
    )
}

/// The next logical preset after `active` in a host cycle. If the device's
/// active value is not in the list (for example a factory value), start at the
/// first list entry. A two-item list is the firmware's own cycle and never
/// needs a write.
fn dpi_cycle_next(presets: &[u16], active: u16) -> u16 {
    if presets.is_empty() {
        return active;
    }
    match presets.iter().position(|value| *value == active) {
        Some(index) => presets[(index + 1) % presets.len()],
        None => presets[0],
    }
}

/// One host-cycle poll: read the active hardware slot, then load the next
/// logical preset into the inactive slot. The active DPI is never changed, so
/// the pointer does not move until the owner presses the CPI button again.
#[cfg(test)]
fn sensei_dpi_cycle(
    path: &str,
    presets: &[u16],
    factory: &TransportFactory,
) -> Result<DpiCycleSnapshot, String> {
    let mut transport =
        factory(path).map_err(|error| format!("could not open the mouse: {error}"))?;
    sensei_dpi_cycle_on(&mut transport, presets)
}

/// The per-poll body on an already-open control transport.
fn sensei_dpi_cycle_on(
    transport: &mut Box<dyn Transport>,
    presets: &[u16],
) -> Result<DpiCycleSnapshot, String> {
    let before = read_settings_with(transport)?;
    if before.active_preset > 1 {
        return Err(format!("unknown active preset {}", before.active_preset));
    }
    let active = before.active_preset;
    let active_value = before.dpi_presets[usize::from(active)];
    let next = dpi_cycle_next(presets, active_value);
    let inactive = 1 - active;
    let mut values = before.dpi_presets;
    let mut loaded = None;
    // With only the two firmware presets there is no host cycle: leave both
    // slots exactly as Apply wrote them.
    if presets.len() > 2 && values[usize::from(inactive)] != next {
        let preset = if inactive == 0 {
            sensei::DpiPreset::One
        } else {
            sensei::DpiPreset::Two
        };
        let report = sensei::encode_dpi_preset(preset, next).map_err(|error| error.to_string())?;
        transport
            .write(&report)
            .map_err(|error| format!("writing the next DPI preset: {error}"))?;
        values[usize::from(inactive)] = next;
        loaded = Some(next);
    }
    Ok(DpiCycleSnapshot {
        active_preset: active,
        values,
        loaded,
    })
}

fn sensei_query(path: &str, factory: &TransportFactory) -> Event {
    let fail = |message: String| Event {
        model: Model::Sensei310,
        ok: false,
        message,
        applied: None,
        k95_active: None,
        k95_color: None,
        kind: None,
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
            kind: None,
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
        kind: None,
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
        kind: None,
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
                kind: Some(EventKind::Preview),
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
                kind: Some(EventKind::Preview),
                gkey: None,
                readback: None,
            };
        }
        std::thread::sleep(sensei::COMMAND_GAP);
    }
    let previewed = if settings.logo == Rgb::BLACK && settings.wheel == Rgb::BLACK {
        "black for both zones".to_string()
    } else {
        format!(
            "the stored colours (logo {}, wheel {})",
            settings.logo.to_hex(),
            settings.wheel.to_hex()
        )
    };
    Event {
        model: Model::Sensei310,
        ok: true,
        message: format!("Preview sent: {previewed}. Nothing was saved."),
        applied: None,
        k95_active: None,
        k95_color: None,
        kind: Some(EventKind::Preview),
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
                kind: None,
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
            kind: None,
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
            kind: None,
            gkey: None,
            readback: None,
        },
    }
}

/// How one static-colour apply relates to the live lighting session.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ApplyMode {
    /// Claim software lighting: the 8-packet entry plus the 12 colour packets.
    ClaimLighting,
    /// The session already owns lighting: re-send only the 12 colour packets.
    Recolor,
}

/// How a failed apply recovers the LED/input state.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum FailureExit {
    /// The normal three-packet exit: restore lighting and input routing.
    Full,
    /// A live scan owns input routing, so restore lighting only. Writing the
    /// two `07 04 01` packets here would break the remap mid-session.
    LightingOnly,
    /// Write nothing. Used by the post-scan re-assert: handing lighting back
    /// (`07 05 01`) is the very loss the re-assert is repairing, so a failed
    /// re-assert must leave the claim latched for Stop to retry instead.
    Skip,
}

impl ApplyMode {
    fn plan(self, color: Rgb) -> Vec<Report> {
        match self {
            Self::ClaimLighting => k95::encode_static_color_plan(color),
            Self::Recolor => k95::encode_static_color(color),
        }
    }

    fn plan_name(self) -> &'static str {
        match self {
            Self::ClaimLighting => "static-colour plan",
            Self::Recolor => "static-colour re-send",
        }
    }
}

/// One output report that a burst could not write, plus how far it got.
#[derive(Clone, Debug)]
struct PacketWriteError {
    index: usize,
    message: String,
    /// The reports written before the failure.
    writes: BurstWrites,
}

impl std::fmt::Display for PacketWriteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "packet {}: {}", self.index, self.message)
    }
}

/// What an apply did. A failure carries whether the exit sequence was tried and
/// how it went, so the worker can keep the lighting claim when it was not
/// accepted.
#[derive(Clone, Debug)]
enum ApplyOutcome {
    Applied,
    Failed {
        failure: PacketWriteError,
        /// `None` when no exit was needed; `Some(Ok)` only when every exit
        /// packet was accepted.
        exit: Option<Result<BurstWrites, PacketWriteError>>,
    },
}

impl ApplyOutcome {
    /// Whether the `07 05 02` commit was accepted, which is what makes the
    /// host the owner of the LEDs.
    fn commit_written(&self, mode: ApplyMode) -> bool {
        match (mode, self) {
            (ApplyMode::Recolor, _) => true,
            (ApplyMode::ClaimLighting, Self::Applied) => true,
            (ApplyMode::ClaimLighting, Self::Failed { failure, .. }) => {
                failure.index > k95::STATIC_COLOR_COMMIT_INDEX
            }
        }
    }
}

fn apply_k95(
    transport: &mut dyn Transport,
    color: Rgb,
    mode: ApplyMode,
    failure_exit: FailureExit,
) -> ApplyOutcome {
    apply_k95_with(transport, color, mode, failure_exit, &std::thread::sleep)
}

/// [`apply_k95`] with an injectable sleep, so a test can prove the deliberate
/// path still paces the mode transitions with [`k95::MODE_GAP`] and everything
/// else with [`k95::COMMAND_GAP`].
fn apply_k95_with(
    transport: &mut dyn Transport,
    color: Rgb,
    mode: ApplyMode,
    failure_exit: FailureExit,
    sleep: &dyn Fn(Duration),
) -> ApplyOutcome {
    let packets = mode.plan(color);
    match write_packets_with(transport, &packets, BurstTiming::apply_plan(), sleep) {
        Ok(writes) => {
            log_apply_line(mode, color, &writes, None);
            ApplyOutcome::Applied
        }
        Err(failure) => {
            // A re-assert must never hand lighting back; every other mode has
            // to decide whether the device was left latched.
            let exit = match failure_exit {
                FailureExit::Skip => None,
                FailureExit::LightingOnly => Some(write_packets_with(
                    transport,
                    &[k95::encode_restore_hardware_lighting()],
                    BurstTiming::command(k95::MODE_GAP),
                    sleep,
                )),
                FailureExit::Full => {
                    // Packet 0 failing in the entry mode means software mode was
                    // never entered, so there is nothing to undo. Every later
                    // failure left software input or lighting latched: hand
                    // lighting back on the same transport before the caller
                    // drops it.
                    let needs_exit = match mode {
                        ApplyMode::ClaimLighting => failure.index > 0,
                        ApplyMode::Recolor => true,
                    };
                    needs_exit.then(|| leave_k95_with(transport, sleep))
                }
            };
            log_apply_line(mode, color, &failure.writes, Some((&failure, &exit)));
            ApplyOutcome::Failed { failure, exit }
        }
    }
}

/// One `log_scan` line per apply: plan, packet count, colour and timing, plus
/// the failing packet and whether an exit was attempted when it failed.
fn log_apply_line(
    mode: ApplyMode,
    color: Rgb,
    writes: &BurstWrites,
    failure: Option<(
        &PacketWriteError,
        &Option<Result<BurstWrites, PacketWriteError>>,
    )>,
) {
    let mut line = format!(
        "K95 apply: plan {}, packets {}, colour {}, write {}ms (min {}, avg {}, max {} per report)",
        mode.plan_name(),
        writes.packets,
        color.to_hex(),
        writes.report_total.as_millis(),
        writes.report_min.as_millis(),
        writes.average_report().as_millis(),
        writes.report_max.as_millis()
    );
    if let Some((failure, exit)) = failure {
        let exit = match exit {
            None => "exit not needed".to_string(),
            Some(Ok(exit_writes)) => {
                format!("exit sent ({} packets)", exit_writes.packets)
            }
            Some(Err(error)) => format!("exit FAILED ({error})"),
        };
        line.push_str(&format!(
            "; packet {} failed: {}; {exit}",
            failure.index, failure.message
        ));
    }
    log_scan(&line);
}

/// Re-claim software lighting and re-send the session's colour after a
/// scan/remap thread has ended.
///
/// The scan exits with the input-only encoder (two `07 04 01` packets), which
/// the P0-3 fix deliberately keeps free of `07 05 01`. On this firmware leaving
/// software input mode releases lighting implicitly, so the keyboard falls back
/// to its onboard colour even though `lighting_owned` still says the host owns
/// the LEDs. Re-send exactly the plan a claim apply uses (the 8-packet software
/// mode entry including `07 05 02`, then the 12 colour packets) at the normal
/// deliberate pacing, using the current brightness-scaled colour.
///
/// Nothing is sent without both a claim and a known colour, and nothing is sent
/// for a superseded scan (it kept software input, so lighting never left). A
/// failed re-assert is reported and leaves the claim and the window's STOP
/// affordance intact: writing a restoring exit here would be the very loss this
/// function repairs.
fn reassert_lighting_after_scan(
    transport: &mut Option<Box<dyn Transport>>,
    control_path: &mut Option<String>,
    lighting_owned: &Option<String>,
    brightness: &Option<BrightnessRuntime>,
    factory: &TransportFactory,
    signal: &BrightnessSignal,
    tx: &Sender<Event>,
) {
    let (Some(owned_path), Some(runtime)) = (lighting_owned.as_ref(), brightness.as_ref()) else {
        return;
    };
    let colour = runtime.controller.sent_color();
    let level = runtime.controller.level();
    if transport.is_none() || control_path.as_deref() != Some(owned_path.as_str()) {
        match factory(owned_path) {
            Ok(opened) => {
                *transport = Some(opened);
                *control_path = Some(owned_path.clone());
                log_scan(&format!(
                    "K95 lighting re-assert: reopened the owned control collection {owned_path}"
                ));
            }
            Err(error) => {
                log_scan(&format!(
                    "K95 lighting re-assert FAILED after remap stop: colour {} (level {}%); \
                     could not reopen {owned_path}: {error}",
                    colour.to_hex(),
                    level.percent()
                ));
                let _ = tx.send(reassert_event(
                    false,
                    format!(
                        "the G-key session stopped and the keyboard lighting could not be \
                         re-claimed: the control collection {owned_path} did not reopen \
                         ({error}); the colour may be lost. Press STOP G-KEYS and apply the \
                         colour again."
                    ),
                ));
                return;
            }
        }
    }
    let outcome = {
        // The same LED gate every other burst takes: a reader must not start a
        // blocking read in the middle of this repair.
        let claim = signal.claim_led_write();
        let outcome = apply_k95(
            transport
                .as_mut()
                .expect("the transport exists or was reopened above")
                .as_mut(),
            colour,
            ApplyMode::ClaimLighting,
            // Never hand lighting back on failure: the colour is already
            // suspect, and `07 05 01` would make the loss certain.
            FailureExit::Skip,
        );
        drop(claim);
        outcome
    };
    match outcome {
        ApplyOutcome::Applied => {
            log_scan(&format!(
                "K95 lighting re-asserted after remap stop: colour {} (level {}%)",
                colour.to_hex(),
                level.percent()
            ));
            let _ = tx.send(reassert_event(
                true,
                format!(
                    "keyboard colour {} re-sent after the G-key session stopped.",
                    colour.to_hex()
                ),
            ));
        }
        ApplyOutcome::Failed { failure, .. } => {
            log_scan(&format!(
                "K95 lighting re-assert FAILED after remap stop: colour {} (level {}%); \
                 packet {}: {}",
                colour.to_hex(),
                level.percent(),
                failure.index,
                failure.message
            ));
            let _ = tx.send(reassert_event(
                false,
                format!(
                    "the G-key session stopped and the keyboard lighting could not be \
                     re-asserted (packet {}: {}); the colour may be lost. Press STOP G-KEYS \
                     and apply the colour again.",
                    failure.index, failure.message
                ),
            ));
        }
    }
}

/// The status-line event for a post-scan lighting re-assert.
///
/// It carries no `k95_color`: this is a background repair of a colour the
/// window already knows about, not an Apply, so it must never clear the owner's
/// edits or record a staged colour as sent. `k95_active` keeps the session's
/// claim visible even when the re-assert failed.
fn reassert_event(ok: bool, message: String) -> Event {
    Event {
        model: Model::K95Platinum,
        ok,
        message,
        applied: None,
        k95_active: Some(true),
        k95_color: None,
        kind: None,
        gkey: None,
        readback: None,
    }
}

/// Write the three-packet exit sequence, logging it as one line. `Ok` means
/// every packet was accepted.
fn leave_k95_with(
    transport: &mut dyn Transport,
    sleep: &dyn Fn(Duration),
) -> Result<BurstWrites, PacketWriteError> {
    let packets = k95::encode_leave_software_mode();
    match write_packets_with(
        transport,
        &packets,
        BurstTiming::command(k95::MODE_GAP),
        sleep,
    ) {
        Ok(writes) => {
            log_scan(&format!(
                "K95 exit: plan software-mode-exit, packets {}, write {}ms \
                 (min {}, avg {}, max {} per report)",
                writes.packets,
                writes.report_total.as_millis(),
                writes.report_min.as_millis(),
                writes.average_report().as_millis(),
                writes.report_max.as_millis()
            ));
            Ok(writes)
        }
        Err(error) => {
            log_scan(&format!(
                "K95 exit: plan software-mode-exit, packets {}, packet {} failed: {}",
                error.writes.packets, error.index, error.message
            ));
            Err(error)
        }
    }
}

/// Write `packets` in order, sleeping between them and once after the burst.
///
/// Returns what the burst cost, measured per output report, or the failing
/// packet index. The packet bytes and their order are the caller's; only the
/// pacing lives here. `sleep` is injected so tests can assert the exact
/// durations. A zero gap or settle is skipped rather than sleeping for zero:
/// the brightness path must not enter the timer at all.
fn write_packets_with(
    transport: &mut dyn Transport,
    packets: &[Report],
    timing: BurstTiming,
    sleep: &dyn Fn(Duration),
) -> Result<BurstWrites, PacketWriteError> {
    let mut writes = BurstWrites::default();
    for (index, packet) in packets.iter().enumerate() {
        let started = Instant::now();
        transport.write(packet).map_err(|error| PacketWriteError {
            index,
            message: error.to_string(),
            writes,
        })?;
        writes.record(started.elapsed());
        if index + 1 < packets.len() {
            let gap = timing.gap_after(index);
            if !gap.is_zero() {
                sleep(gap);
            }
        }
    }
    if !packets.is_empty() && !timing.settle_after.is_zero() {
        sleep(timing.settle_after);
    }
    Ok(writes)
}

/// The status line for a successful apply, naming the colour the device
/// actually received when the owner's brightness step scaled it.
fn static_colour_status(original: Rgb, sent: Rgb, level: BrightnessLevel) -> String {
    const SUFFIX: &str = "It stays only while this app runs; onboard save is not offered.";
    if level == BrightnessLevel::Full {
        format!(
            "Static colour {} is active. {SUFFIX} {}.",
            original.to_hex(),
            level.status()
        )
    } else {
        format!(
            "Static colour {} ({}% of {}) is active. {SUFFIX} {}.",
            sent.to_hex(),
            level.percent(),
            original.to_hex(),
            level.status()
        )
    }
}

/// What a lighting exit attempt did. `claimed` is the ownership claim, not the
/// handle: a failed reopen or a refused packet keeps it set.
#[derive(Clone, Debug, Default)]
struct LightingExit {
    claimed: bool,
    ok: bool,
    /// The `07 05 01` packet was accepted, so hardware lighting is back even if
    /// a later routing packet failed. The lighting claim ends here.
    lighting_restored: bool,
    error: Option<String>,
}

impl LightingExit {
    /// Whether the host still owes the keyboard an exit sequence.
    fn claim_kept(&self) -> bool {
        self.claimed && !self.ok && !self.lighting_restored
    }

    fn message(&self) -> String {
        if !self.claimed {
            return "No software lighting session was active.".to_string();
        }
        if self.ok {
            return "Sent the exit sequence; onboard lighting should be back.".to_string();
        }
        let detail = self.error.as_deref().unwrap_or("unknown error");
        if self.lighting_restored {
            return format!(
                "exit sequence partially failed after restoring onboard lighting: {detail}; \
                 input routing may remain in software mode."
            );
        }
        format!(
            "exit sequence failed: {detail}; the keyboard may still be in software lighting; \
             replug it or run `periferal k95-leave --yes`."
        )
    }
}

/// Send the exit sequence for a lighting session the worker owns.
///
/// A lost handle is reopened from the owned path, because the claim outlives
/// the transport. The claim is cleared only when every exit packet was
/// accepted; a failed reopen or write keeps it, so a later Stop can retry and
/// the window can keep offering STOP.
fn exit_owned_lighting(
    transport: &mut Option<Box<dyn Transport>>,
    lighting_owned: &mut Option<String>,
    factory: &TransportFactory,
    signal: &BrightnessSignal,
) -> LightingExit {
    let Some(path) = lighting_owned.clone() else {
        // No claim: drop any handle rather than writing an exit nobody owns.
        *transport = None;
        return LightingExit {
            claimed: false,
            ok: true,
            lighting_restored: true,
            error: None,
        };
    };
    if transport.is_none() {
        match factory(&path) {
            Ok(opened) => {
                *transport = Some(opened);
                log_scan(&format!(
                    "K95 exit: reopened the owned control collection {path}"
                ));
            }
            Err(error) => {
                log_scan(&format!(
                    "K95 exit: could not reopen the owned control collection {path}: {error}"
                ));
                return LightingExit {
                    claimed: true,
                    ok: false,
                    lighting_restored: false,
                    error: Some(format!(
                        "could not reopen the control collection {path}: {error}"
                    )),
                };
            }
        }
    }
    let written = {
        let claim = signal.claim_led_write();
        let written = leave_k95_with(
            transport
                .as_mut()
                .expect("the transport exists or was reopened above")
                .as_mut(),
            &std::thread::sleep,
        );
        drop(claim);
        written
    };
    *transport = None;
    match written {
        Ok(_) => {
            *lighting_owned = None;
            LightingExit {
                claimed: true,
                ok: true,
                lighting_restored: true,
                error: None,
            }
        }
        Err(error) => {
            // Packet 0 is `07 05 01`. Once it is accepted, onboard lighting is
            // back and only routing remains; keeping the claim would leave STOP
            // on for a keyboard that is already out of software lighting.
            let lighting_restored = error.writes.packets >= 1;
            if lighting_restored {
                *lighting_owned = None;
            }
            LightingExit {
                claimed: true,
                ok: false,
                lighting_restored,
                error: Some(error.to_string()),
            }
        }
    }
}

/// Best-effort exit after a command panicked.
///
/// A panic can land after the `07 05 02` commit but before the worker records
/// the claim, so a live handle is enough reason to try. The attempt itself is
/// wrapped: a transport that panicked once must not panic the worker again
/// while it is trying to hand the keyboard back.
fn exit_after_panic(
    transport: &mut Option<Box<dyn Transport>>,
    lighting_owned: &mut Option<String>,
    control_path: Option<&str>,
    factory: &TransportFactory,
    signal: &BrightnessSignal,
) -> LightingExit {
    let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if lighting_owned.is_some() {
            return exit_owned_lighting(transport, lighting_owned, factory, signal);
        }
        // Take the handle; whatever happens next, the potentially panicking
        // transport is dropped instead of being reused.
        let Some(mut handle) = transport.take() else {
            return LightingExit {
                claimed: false,
                ok: true,
                lighting_restored: true,
                error: None,
            };
        };
        let claim = signal.claim_led_write();
        let written = leave_k95_with(handle.as_mut(), &std::thread::sleep);
        drop(claim);
        match written {
            Ok(_) => LightingExit {
                claimed: true,
                ok: true,
                lighting_restored: true,
                error: None,
            },
            Err(error) => {
                let lighting_restored = error.writes.packets >= 1;
                // Only an exit that did not restore lighting leaves a claim to
                // retry. A routing-only failure does not keep the LEDs latched.
                if !lighting_restored
                    && lighting_owned.is_none()
                    && let Some(path) = control_path
                {
                    *lighting_owned = Some(path.to_string());
                }
                LightingExit {
                    claimed: true,
                    ok: false,
                    lighting_restored,
                    error: Some(error.to_string()),
                }
            }
        }
    }));
    // Whatever happened, the handle that may have panicked is gone.
    *transport = None;
    attempt.unwrap_or_else(|_| {
        if lighting_owned.is_none()
            && let Some(path) = control_path
        {
            *lighting_owned = Some(path.to_string());
        }
        LightingExit {
            claimed: true,
            ok: false,
            lighting_restored: false,
            error: Some("panic while sending the exit".into()),
        }
    })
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

    /// A control transport that records writes across clones and answers the
    /// one 0x92 read with a fixed settings reply.
    #[derive(Clone)]
    struct CycleTransport {
        writes: Arc<Mutex<Vec<Report>>>,
        reply: Vec<u8>,
    }

    impl Transport for CycleTransport {
        fn write(&mut self, report: &Report) -> Result<(), TransportError> {
            self.writes.lock().unwrap().push(report.clone());
            Ok(())
        }

        fn read(
            &mut self,
            _kind: ReportKind,
            buf: &mut [u8],
            _timeout: Duration,
        ) -> Result<usize, TransportError> {
            let count = self.reply.len().min(buf.len());
            buf[..count].copy_from_slice(&self.reply[..count]);
            Ok(count)
        }
    }

    fn cycle_factory(reply: Vec<u8>) -> (TransportFactory, Arc<Mutex<Vec<Report>>>) {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let w = Arc::clone(&writes);
        (
            Arc::new(move |_path| {
                Ok(Box::new(CycleTransport {
                    writes: Arc::clone(&w),
                    reply: reply.clone(),
                }) as Box<dyn Transport>)
            }),
            writes,
        )
    }

    /// A reader-facing transport: every read times out immediately and records
    /// the timeout the reader asked for, so a test can see whether a reader
    /// parked on the device and for how long.
    #[derive(Clone, Default)]
    struct ReadProbe {
        reads: Arc<Mutex<Vec<Duration>>>,
    }

    impl Transport for ReadProbe {
        fn write(&mut self, _report: &Report) -> Result<(), TransportError> {
            Ok(())
        }

        fn read(
            &mut self,
            _kind: ReportKind,
            _buf: &mut [u8],
            timeout: Duration,
        ) -> Result<usize, TransportError> {
            self.reads.lock().unwrap().push(timeout);
            Err(TransportError::Timeout(timeout))
        }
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

    fn lighting_report(pressed: bool) -> Vec<u8> {
        let mut report = vec![0u8; k95::MESSAGE_SIZE];
        report[0] = crate::gkey::GKEY_REPORT_ID;
        if pressed {
            report[1 + 71 / 8] = 1 << (71 % 8);
        }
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
                signal: None,
                profile_signal: None,
                actions: Some(actions),
                sink: &mut sink,
                heartbeat: &thread_heartbeat,
                handoff: None,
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
                signal: None,
                profile_signal: None,
                actions: Some(actions),
                sink: &mut sink,
                heartbeat: &thread_heartbeat,
                handoff: None,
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
            ScanLaunch {
                control_path: "control".to_string(),
                candidates: Vec::new(),
                stop: Arc::new(AtomicBool::new(false)),
                signal: Arc::new(BrightnessSignal::default()),
                profile_signal: Arc::new(ProfileSignal::default()),
                actions: Some(actions),
                heartbeat: Arc::clone(&heartbeat),
                handoff: Arc::new(ScanHandoff::default()),
            },
            tx,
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
                signal: None,
                profile_signal: None,
                actions: Some(actions),
                sink: &mut sink,
                heartbeat: &thread_heartbeat,
                handoff: None,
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

    #[test]
    fn cleared_gkey_slots_post_nothing_but_other_slots_still_work() {
        let mut actions = key_actions([4, 85, 86, 87, 88, 89]);
        actions[0] = GAction::default();
        actions[2] = GAction::Sequence { steps: Vec::new() };
        let (calls, labels) =
            run_report_script(vec![gkey_input(0b0000_0111), gkey_input(0)], &actions);
        assert!(
            !calls
                .iter()
                .any(|call| matches!(call, Posted::Key { usage: 4, .. })),
            "cleared G1 must not inject A: {calls:?}"
        );
        assert!(
            labels
                .iter()
                .all(|label| !label.starts_with("G1->") && !label.starts_with("G3->")),
            "cleared slots must not be logged as actions: {labels:?}"
        );
        assert!(calls.contains(&Posted::Key {
            usage: 85,
            down: true,
            modifiers: 0
        }));
        assert!(calls.contains(&Posted::Key {
            usage: 85,
            down: false,
            modifiers: 0
        }));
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
                signal: None,
                profile_signal: None,
                actions: Some(actions),
                sink: &mut sink,
                heartbeat: &thread_heartbeat,
                handoff: None,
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
                candidates: Vec::new(),
            })
            .unwrap();
        let event = next_event(&events);
        assert!(event.ok, "{}", event.message);
        assert_eq!(event.k95_active, Some(true));

        // Empty candidates mean no listener is spawned; settle explicitly so
        // the write log cannot move after the assertion.
        commands.send(Command::K95LightingSettle).unwrap();
        let settled = next_event(&events);
        assert!(settled.ok, "{}", settled.message);
        assert!(
            settled.message.contains("not running"),
            "an empty candidate list must not spawn a listener: {}",
            settled.message
        );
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
                candidates: Vec::new(),
            })
            .unwrap();
        assert!(next_event(&events).ok);

        // This test must run without the listener. The status handshake proves
        // no listener was spawned for an empty candidate list, so the stop
        // event below is the first (and only) event left to receive.
        commands.send(Command::K95LightingStatus).unwrap();
        let status = next_event(&events);
        assert!(!status.ok, "{}", status.message);
        assert!(
            status.message.contains("not running"),
            "an empty candidate list must not spawn a listener: {}",
            status.message
        );

        commands.send(Command::K95Stop).unwrap();
        let event = next_event(&events);
        assert!(event.ok);
        assert_eq!(event.k95_active, Some(false));
        // The stop event is sent after the listener is joined, so this log is
        // settled: exactly the apply plus the three exit packets.
        assert_eq!(recorder.writes.lock().unwrap().len(), 23);

        worker.shutdown();
        assert_eq!(recorder.writes.lock().unwrap().len(), 23);
    }

    #[test]
    fn the_scan_entry_paces_its_mode_switch_with_the_mode_gap() {
        assert_eq!(scan_entry_gap(0), k95::MODE_GAP);
        for index in 1..7 {
            assert_eq!(scan_entry_gap(index), k95::COMMAND_GAP);
        }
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

    /// The 120 ms poll must reuse the open control transport. Opening a fresh
    /// HIDAPI handle per poll leaked a HID element graph per open and grew the
    /// process to gigabytes; this test counts opens across two polls.
    #[test]
    fn cycle_polls_reuse_one_open_transport() {
        use std::sync::atomic::AtomicUsize;

        let opens = Arc::new(AtomicUsize::new(0));
        let writes = Arc::new(Mutex::new(Vec::new()));
        let o = Arc::clone(&opens);
        let w = Arc::clone(&writes);
        let factory: TransportFactory = Arc::new(move |_| {
            o.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(CycleTransport {
                writes: Arc::clone(&w),
                reply: vec![0x01, 0x02, 0x08, 0x00, 0x10, 0x00],
            }) as Box<dyn Transport>)
        });
        let (mut worker, _events) = spawn_worker_with(factory).unwrap();
        let snapshot = Arc::new(Mutex::new(None));
        let pending = Arc::new(AtomicBool::new(false));

        for poll in 0..2 {
            *snapshot.lock().unwrap() = None;
            pending.store(true, Ordering::SeqCst);
            worker
                .sender()
                .send(Command::SenseiDpiCycle {
                    path: "test".into(),
                    presets: vec![900, 1700, 2500],
                    snapshot: Arc::clone(&snapshot),
                    pending: Arc::clone(&pending),
                })
                .unwrap();
            for _ in 0..40 {
                if snapshot.lock().unwrap().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            assert!(
                snapshot.lock().unwrap().is_some(),
                "poll {poll} produced no snapshot"
            );
            assert!(!pending.load(Ordering::SeqCst));
        }
        assert_eq!(opens.load(Ordering::SeqCst), 1, "one open for both polls");
        worker.shutdown();
    }

    /// The command path used by the 120 ms window timer: no Event is emitted
    /// (a poll must not clear another command's busy flag), the snapshot is
    /// published, and `pending` is released.
    #[test]
    fn the_cycle_command_publishes_a_snapshot_and_releases_pending() {
        let (factory, _writes) = cycle_factory(vec![0x01, 0x02, 0x08, 0x00, 0x10, 0x00]);
        let (mut worker, _events) = spawn_worker_with(factory).unwrap();
        let snapshot = Arc::new(Mutex::new(None));
        let pending = Arc::new(AtomicBool::new(true));
        worker
            .sender()
            .send(Command::SenseiDpiCycle {
                path: "test".into(),
                presets: vec![900, 1700, 2500],
                snapshot: Arc::clone(&snapshot),
                pending: Arc::clone(&pending),
            })
            .unwrap();
        for _ in 0..40 {
            if snapshot.lock().unwrap().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let published = snapshot.lock().unwrap().expect("cycle snapshot");
        assert_eq!(published.active_preset, 1);
        assert_eq!(published.values, [2500, 1700]);
        assert_eq!(published.loaded, Some(2500));
        assert!(!pending.load(Ordering::SeqCst), "the timer may poll again");
        worker.shutdown();
    }

    /// The host cycle must load 2500 into the inactive slot when the firmware
    /// has just selected 1700, so the next physical CPI press lands on 2500.
    #[test]
    fn host_cycle_loads_the_next_preset_into_the_inactive_slot() {
        // 0x92 reply: active slot 2 (1700), preset 1 900, preset 2 1700.
        let (factory, writes) = cycle_factory(vec![0x01, 0x02, 0x08, 0x00, 0x10, 0x00]);
        let snapshot = sensei_dpi_cycle("test", &[900, 1700, 2500], &factory).unwrap();
        assert_eq!(snapshot.active_preset, 1);
        assert_eq!(snapshot.values, [2500, 1700]);
        assert_eq!(snapshot.loaded, Some(2500));

        let writes = writes.lock().unwrap();
        assert_eq!(writes[0].payload[0], 0x92);
        assert_eq!(writes[1].payload, [0x53, 0x00, 0x01, 24, 0x00, 0x42]);
    }

    /// A two-value list is the mouse's own firmware cycle; the host must not
    /// write it back and forth every poll.
    #[test]
    fn host_cycle_does_not_write_when_only_two_presets_exist() {
        let (factory, writes) = cycle_factory(vec![0x01, 0x01, 0x08, 0x00, 0x10, 0x00]);
        let snapshot = sensei_dpi_cycle("test", &[900, 1700], &factory).unwrap();
        assert_eq!(snapshot.loaded, None);
        let writes = writes.lock().unwrap();
        assert_eq!(writes.len(), 1, "only the 0x92 query may be written");
        assert_eq!(writes[0].payload[0], 0x92);
    }

    /// Simulate the firmware toggle and the host's inactive-slot rewrite: the
    /// physical button sees 900, 1700, 2500, 900, 1700, 2500, 900.
    #[test]
    fn host_cycle_sequence_is_900_1700_2500() {
        let presets = [900, 1700, 2500];
        let mut slots = [900, 1700];
        let mut active = 0usize;
        let mut seen = vec![slots[active]];
        for _ in 0..6 {
            active = 1 - active;
            seen.push(slots[active]);
            let next = dpi_cycle_next(&presets, slots[active]);
            slots[1 - active] = next;
        }
        assert_eq!(seen, [900, 1700, 2500, 900, 1700, 2500, 900]);
    }

    #[test]
    fn host_cycle_walks_900_1700_2500_and_wraps() {
        let presets = [900, 1700, 2500];
        assert_eq!(dpi_cycle_next(&presets, 900), 1700);
        assert_eq!(dpi_cycle_next(&presets, 1700), 2500);
        assert_eq!(dpi_cycle_next(&presets, 2500), 900);
        assert_eq!(dpi_cycle_next(&presets, 800), 900);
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

    /// The preview completion line must say what was actually previewed:
    /// black for both zones while the switch is off, or the stored colours.
    #[test]
    fn the_preview_message_names_the_previewed_state() {
        let recorder = Recorder::default();
        let (mut worker, events) = spawn_worker_with(factory(recorder)).unwrap();
        worker
            .sender()
            .send(Command::SenseiPreview {
                path: "test".into(),
                settings: Settings {
                    logo: Rgb::BLACK,
                    wheel: Rgb::BLACK,
                    ..sensei_settings()
                },
            })
            .unwrap();
        let black = next_event(&events);
        assert!(black.ok, "{}", black.message);
        assert_eq!(
            black.kind,
            Some(EventKind::Preview),
            "a preview must be distinguishable from an apply so the window can update without a resync"
        );
        assert!(
            black.message.contains("black for both zones"),
            "a black preview must say so: {:?}",
            black.message
        );

        worker
            .sender()
            .send(Command::SenseiPreview {
                path: "test".into(),
                settings: sensei_settings(),
            })
            .unwrap();
        let stored = next_event(&events);
        assert!(stored.ok, "{}", stored.message);
        assert!(
            stored.message.contains("the stored colours"),
            "a colour preview must name the stored colours: {:?}",
            stored.message
        );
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

    // ── brightness key ──────────────────────────────────────────────────────

    /// A transport shared by every factory call: writes land in one history and
    /// reads pop from one scripted queue. Used to prove the listener -> worker
    /// -> scaled re-send path without hardware.
    #[derive(Clone, Default)]
    struct SharedDevice {
        writes: Arc<Mutex<Vec<Report>>>,
        inputs: Arc<Mutex<std::collections::VecDeque<Vec<u8>>>>,
    }

    impl Transport for SharedDevice {
        fn write(&mut self, report: &Report) -> Result<(), TransportError> {
            self.writes.lock().unwrap().push(report.clone());
            Ok(())
        }

        fn read(
            &mut self,
            _kind: ReportKind,
            buf: &mut [u8],
            timeout: Duration,
        ) -> Result<usize, TransportError> {
            let next = self.inputs.lock().unwrap().pop_front();
            match next {
                Some(bytes) => {
                    let count = bytes.len().min(buf.len());
                    buf[..count].copy_from_slice(&bytes[..count]);
                    Ok(count)
                }
                None => Err(TransportError::Timeout(timeout)),
            }
        }
    }

    #[test]
    fn a_listener_press_resends_the_colour_at_the_new_level() {
        let colour = Rgb::new(200, 120, 255);
        let device = SharedDevice::default();
        let shared = device.clone();
        let factory: TransportFactory =
            Arc::new(move |_path| Ok(Box::new(shared.clone()) as Box<dyn Transport>));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let commands = worker.sender();
        commands
            .send(Command::K95Color {
                path: "control".into(),
                color: colour,
                candidates: vec![ScanCandidate {
                    path: "keyboard".into(),
                    label: "keyboard usage 0001:0006".into(),
                    declares_report: true,
                }],
            })
            .unwrap();
        assert!(next_event(&events).ok);

        // Wait for the listener startup handshake before handing it a key, so
        // the press cannot be delivered to a thread that is not reading yet.
        commands.send(Command::K95LightingStatus).unwrap();
        let status = next_event(&events);
        assert!(status.ok, "{}", status.message);
        assert!(
            status.message.contains("is reading"),
            "the listener must be reading: {}",
            status.message
        );

        // The keyboard is in software input mode, so a brightness usage arrives
        // as an ordinary 0x01 report even while the host owns the LEDs.
        // The evidence-backed lighting key is `0x03` bit 71, not a generic
        // brightness usage.
        let mut key = vec![0u8; k95::MESSAGE_SIZE];
        key[0] = crate::gkey::GKEY_REPORT_ID;
        key[1 + 71 / 8] = 1 << (71 % 8);
        device.inputs.lock().unwrap().push_back(key);

        let brightness = next_event(&events);
        assert!(brightness.ok, "{}", brightness.message);
        assert!(
            brightness.message.contains("Keyboard lighting 75%"),
            "the status line must name the new level: {}",
            brightness.message
        );

        // Join the listener before counting writes; the re-send itself is
        // already complete because its event was sent after the write loop.
        commands.send(Command::K95LightingSettle).unwrap();
        let settled = next_event(&events);
        assert!(settled.ok, "{}", settled.message);
        assert!(
            settled.message.contains("joined"),
            "the settle handshake must join a running listener: {}",
            settled.message
        );

        {
            let writes = device.writes.lock().unwrap();
            assert_eq!(
                writes.len(),
                32,
                "20 packets for the apply plus 12 for the scaled re-send"
            );
            // 75% of (200, 120, 255) is (150, 90, 191); the three bulk packets
            // of each channel carry that channel's value.
            assert!(writes[20].payload[4..].iter().all(|byte| *byte == 150));
            assert!(writes[24].payload[4..].iter().all(|byte| *byte == 90));
            assert!(writes[28].payload[4..].iter().all(|byte| *byte == 191));
        }
        worker.shutdown();
    }

    #[test]
    fn a_chattering_press_on_the_listener_does_not_resend_or_cycle_the_colour() {
        let colour = Rgb::new(200, 120, 255);
        let device = SharedDevice::default();
        let shared = device.clone();
        let factory: TransportFactory =
            Arc::new(move |_path| Ok(Box::new(shared.clone()) as Box<dyn Transport>));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let commands = worker.sender();
        commands
            .send(Command::K95Color {
                path: "control".into(),
                color: colour,
                candidates: vec![ScanCandidate {
                    path: "keyboard".into(),
                    label: "keyboard usage 0001:0006".into(),
                    declares_report: true,
                }],
            })
            .unwrap();
        assert!(next_event(&events).ok);
        commands.send(Command::K95LightingStatus).unwrap();
        let status = next_event(&events);
        assert!(status.ok, "{}", status.message);
        assert!(status.message.contains("is reading"), "{}", status.message);

        // A short down/up blip followed by a rapid re-press: the reader must
        // not turn either into a write.
        for report in [
            lighting_report(true),
            lighting_report(false),
            lighting_report(true),
            lighting_report(false),
        ] {
            device.inputs.lock().unwrap().push_back(report);
        }
        assert!(
            events.recv_timeout(Duration::from_millis(220)).is_err(),
            "chatting 0x03 bit 71 reports must not produce a brightness step"
        );
        assert_eq!(
            device.writes.lock().unwrap().len(),
            20,
            "only the initial apply may have been written"
        );

        // A genuine held press still works after the chatter.
        device
            .inputs
            .lock()
            .unwrap()
            .push_back(lighting_report(true));
        let brightness = next_event(&events);
        assert!(brightness.ok, "{}", brightness.message);
        assert!(
            brightness.message.contains("Keyboard lighting 75%"),
            "{}",
            brightness.message
        );
        commands.send(Command::K95LightingSettle).unwrap();
        let settled = next_event(&events);
        assert!(settled.ok, "{}", settled.message);
        assert_eq!(
            device.writes.lock().unwrap().len(),
            32,
            "one apply plus exactly one scaled re-send"
        );
        worker.shutdown();
    }

    #[test]
    fn the_remap_reader_also_ignores_a_chattering_lighting_key_blip() {
        let device = SharedDevice::default();
        let shared = device.clone();
        let factory: TransportFactory = Arc::new(move |path: &str| match path {
            "control" => Ok(Box::new(Recorder::default()) as Box<dyn Transport>),
            _ => Ok(Box::new(shared.clone()) as Box<dyn Transport>),
        });
        let signal = Arc::new(BrightnessSignal::default());
        let profile = Arc::new(ProfileSignal::default());
        let candidates = vec![ScanCandidate {
            path: "keyboard".into(),
            label: "keyboard usage 0001:0006".into(),
            declares_report: true,
        }];
        let (tx, events) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_factory = Arc::clone(&factory);
        let thread_signal = Arc::clone(&signal);
        let thread_profile = Arc::clone(&profile);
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
                signal: Some(&thread_signal),
                profile_signal: Some(&thread_profile),
                actions: None,
                sink: &mut sink,
                heartbeat: &thread_heartbeat,
                handoff: None,
            });
        });
        let started = next_event(&events);
        assert_eq!(started.gkey, Some(GkeyState::ScanStarted));

        for report in [
            lighting_report(true),
            lighting_report(false),
            lighting_report(true),
            lighting_report(false),
        ] {
            device.inputs.lock().unwrap().push_back(report);
        }
        std::thread::sleep(Duration::from_millis(180));
        assert_eq!(
            signal.take(),
            0,
            "the remap reader must apply the same chatter gate as the listener"
        );

        device
            .inputs
            .lock()
            .unwrap()
            .push_back(lighting_report(true));
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut presses = 0;
        while presses == 0 && Instant::now() < deadline {
            presses = signal.take();
            if presses == 0 {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        assert_eq!(
            presses, 1,
            "a genuine held press on the remap reader must still step once"
        );
        stop.store(true, Ordering::SeqCst);
        join.join().unwrap();
    }

    #[test]
    fn a_press_with_no_lighting_session_is_reported_not_silently_dropped() {
        // No K95Color was ever applied, so there is no runtime and nothing to
        // scale. The press must still be consumed and reported, not swallowed.
        let (mut worker, events, signal) =
            spawn_worker_with_signal(factory(Recorder::default())).unwrap();
        signal.press();

        let event = next_event(&events);
        assert!(!event.ok, "{}", event.message);
        assert!(
            event.message.contains("not driving the keyboard LEDs"),
            "the status line must say the app is not driving the LEDs: {}",
            event.message
        );
        assert_eq!(
            signal.take(),
            0,
            "the press must be consumed, not left stranded in the signal"
        );

        // The worker is still healthy: an ordinary command still answers.
        worker.sender().send(Command::K95LightingStatus).unwrap();
        let status = next_event(&events);
        assert!(
            status.message.contains("not running"),
            "the no-session worker must still serve commands: {}",
            status.message
        );
        worker.shutdown();
    }

    #[test]
    fn an_owned_lighting_session_keeps_the_control_transport_warm_across_idle() {
        assert!(
            !k95_idle_control_close_due(true, true, Some(Duration::from_secs(600))),
            "an owned lighting session must not close the hot control transport on idle"
        );
        assert!(
            k95_idle_control_close_due(false, true, Some(Duration::from_secs(2))),
            "an unclaimed idle transport may still use the memory-saving close"
        );
        assert!(!k95_idle_control_close_due(
            false,
            false,
            Some(Duration::from_secs(600))
        ));
        assert!(!k95_idle_control_close_due(
            false,
            true,
            Some(Duration::from_millis(999))
        ));
    }

    #[test]
    fn a_brightness_press_after_idle_reuses_the_open_control_transport() {
        let colour = Rgb::new(64, 244, 41);
        let device = SharedDevice::default();
        let shared = device.clone();
        let opened_paths = Arc::new(Mutex::new(Vec::new()));
        let paths = Arc::clone(&opened_paths);
        let factory: TransportFactory = Arc::new(move |path: &str| {
            paths.lock().unwrap().push(path.to_string());
            Ok(Box::new(shared.clone()) as Box<dyn Transport>)
        });
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let commands = worker.sender();
        commands
            .send(Command::K95Color {
                path: "control".into(),
                color: colour,
                candidates: vec![ScanCandidate {
                    path: "keyboard".into(),
                    label: "keyboard usage 0001:0006".into(),
                    declares_report: true,
                }],
            })
            .unwrap();
        assert!(next_event(&events).ok);

        commands.send(Command::K95LightingStatus).unwrap();
        let status = next_event(&events);
        assert!(status.ok, "{}", status.message);

        // Cross the old 2 s idle-close deadline without sending a command.
        std::thread::sleep(Duration::from_millis(2_150));

        let mut key = vec![0u8; k95::MESSAGE_SIZE];
        key[0] = crate::gkey::GKEY_REPORT_ID;
        key[1 + 71 / 8] = 1 << (71 % 8);
        device.inputs.lock().unwrap().push_back(key);

        let brightness = next_event(&events);
        assert!(brightness.ok, "{}", brightness.message);
        assert!(
            brightness.message.contains("Keyboard lighting 75%"),
            "{}",
            brightness.message
        );

        commands.send(Command::K95LightingSettle).unwrap();
        let settled = next_event(&events);
        assert!(settled.ok, "{}", settled.message);
        let control_opens = opened_paths
            .lock()
            .unwrap()
            .iter()
            .filter(|path| path.as_str() == "control")
            .count();
        assert_eq!(
            control_opens, 1,
            "the first press after idle must reuse the open control transport, not reopen HID"
        );
        worker.shutdown();
    }

    #[test]
    fn a_press_resends_the_colour_even_when_the_control_transport_was_dropped() {
        let colour = Rgb::new(200, 120, 255);
        let mut brightness = Some(BrightnessRuntime::new(
            colour,
            scan_candidates(),
            "control".into(),
        ));
        let mut transport: Option<Box<dyn Transport>> = None;
        let recorder = Recorder::default();
        let fresh = recorder.clone();
        let opened = Arc::new(Mutex::new(Vec::new()));
        let opened_by_factory = Arc::clone(&opened);
        let factory: TransportFactory = Arc::new(move |path: &str| {
            opened_by_factory.lock().unwrap().push(path.to_string());
            Ok(Box::new(fresh.clone()) as Box<dyn Transport>)
        });
        let signal = BrightnessSignal::default();
        let (tx, events) = std::sync::mpsc::channel();
        let mut log = BrightnessPressLog::default();

        // The worker's handle is gone (the remap holds its own): one retry must
        // reopen the control collection and write the scaled colour once.
        signal.press();
        consume_brightness_presses(
            &mut brightness,
            &mut transport,
            &factory,
            &tx,
            &signal,
            &mut log,
        );
        let opened_paths = opened.lock().unwrap().clone();
        assert_eq!(
            opened_paths,
            vec!["control".to_string()],
            "the retry must reopen the control path the colour command carried"
        );
        assert!(
            brightness.is_some(),
            "a dropped transport must not end the lighting session"
        );
        assert!(
            transport.is_some(),
            "the reopened transport must be installed for the next press"
        );
        let event = next_event(&events);
        assert!(event.ok, "{}", event.message);
        assert!(
            event.message.contains("Keyboard lighting 75%"),
            "{}",
            event.message
        );
        assert_eq!(signal.take(), 0);
        {
            let writes = recorder.writes.lock().unwrap();
            assert_eq!(writes.len(), 12, "one scaled colour plan, written once");
            // 75% of (200, 120, 255) is (150, 90, 191).
            assert!(writes[0].payload[4..].iter().all(|byte| *byte == 150));
            assert!(writes[4].payload[4..].iter().all(|byte| *byte == 90));
            assert!(writes[8].payload[4..].iter().all(|byte| *byte == 191));
        }

        // The same session with a handle that is still installed but refuses
        // writes (the stale-handle case): the write is retried on a fresh
        // transport instead of nulling the runtime.
        let mut stale = FakeTransport::new();
        stale.disconnect();
        transport = Some(Box::new(stale));
        recorder.writes.lock().unwrap().clear();
        opened.lock().unwrap().clear();
        signal.press();
        consume_brightness_presses(
            &mut brightness,
            &mut transport,
            &factory,
            &tx,
            &signal,
            &mut log,
        );
        let opened_paths = opened.lock().unwrap().clone();
        assert_eq!(
            opened_paths,
            vec!["control".to_string()],
            "a refused write must reopen the control collection exactly once"
        );
        assert!(brightness.is_some());
        let event = next_event(&events);
        assert!(event.ok, "{}", event.message);
        assert!(
            event.message.contains("Keyboard lighting 50%"),
            "{}",
            event.message
        );
        assert_eq!(signal.take(), 0);
        assert_eq!(
            recorder.writes.lock().unwrap().len(),
            12,
            "the retried write must be the scaled colour only"
        );
    }

    #[test]
    fn a_press_while_idle_still_consumes_the_signal() {
        // No session, no command: only the idle poll can notice the press.
        let (mut worker, events, signal) =
            spawn_worker_with_signal(factory(Recorder::default())).unwrap();
        let pressed_at = Instant::now();
        signal.press();
        let event = next_event(&events);
        assert!(
            pressed_at.elapsed() < Duration::from_secs(1),
            "the idle poll must wake promptly, not block on the command channel"
        );
        assert!(!event.ok, "{}", event.message);
        assert!(
            event.message.contains("not driving the keyboard LEDs"),
            "{}",
            event.message
        );
        assert_eq!(signal.take(), 0, "the idle press must be cleared");

        // The loop keeps polling: a second idle press is consumed as well.
        signal.press();
        let second = next_event(&events);
        assert!(
            second.message.contains("not driving the keyboard LEDs"),
            "{}",
            second.message
        );
        assert_eq!(signal.take(), 0);
        worker.shutdown();
    }

    #[test]
    fn a_press_is_consumed_within_one_poll_interval() {
        // The queue bound is the poll interval: a press can wait at most this
        // long in the signal before the worker starts the write. 50 ms was the
        // old bound; the complaint needs the small one.
        assert!(
            BRIGHTNESS_POLL_INTERVAL <= Duration::from_millis(10),
            "the poll interval is the press queue bound and must stay small"
        );

        let (mut worker, events, signal) =
            spawn_worker_with_signal(factory(Recorder::default())).unwrap();
        // Align with the top of a poll: this answer means the worker has just
        // looped back into recv_timeout, so the press below is a clean sample.
        worker.sender().send(Command::K95LightingStatus).unwrap();
        let _ = next_event(&events);

        let pressed_at = Instant::now();
        signal.press();
        let event = next_event(&events);
        let waited = pressed_at.elapsed();
        assert!(
            waited < BRIGHTNESS_POLL_INTERVAL + Duration::from_millis(40),
            "one poll interval must consume the press, waited {waited:?}"
        );
        assert!(!event.ok, "{}", event.message);
        assert_eq!(signal.take(), 0, "the press must not stay in the signal");
        worker.shutdown();
    }

    #[test]
    fn a_press_batch_carries_the_first_press_time() {
        let signal = BrightnessSignal::default();
        let empty = signal.take_batch();
        assert_eq!(empty.presses, 0);
        assert!(
            empty.queued_at.is_none(),
            "an empty batch has nothing to measure"
        );

        let before = Instant::now();
        signal.press();
        signal.press();
        let batch = signal.take_batch();
        assert_eq!(batch.presses, 2);
        let queued_at = batch
            .queued_at
            .expect("a non-empty batch carries the first press time");
        assert!(queued_at >= before, "the stamp is taken inside press()");
        assert!(queued_at <= Instant::now());
        assert_eq!(signal.take(), 0);
    }

    #[test]
    fn the_key_listener_reads_short_and_yields_while_a_write_is_in_progress() {
        let probe = ReadProbe::default();
        let reads = Arc::clone(&probe.reads);
        let factory: TransportFactory =
            Arc::new(move |_path| Ok(Box::new(probe.clone()) as Box<dyn Transport>));
        let signal = Arc::new(BrightnessSignal::default());
        let claim = signal.claim_led_write();
        let mut listener = Some(spawn_key_listener(
            factory,
            vec![ScanCandidate {
                path: "keyboard".to_string(),
                label: "keyboard usage 0001:0006".to_string(),
                declares_report: true,
            }],
            Arc::clone(&signal),
            Arc::new(ProfileSignal::default()),
        ));

        // The listener opens its transport and then must see the write flag.
        // Give the back-off loop plenty of iterations: a reader that only used
        // a short timeout without checking the flag would record reads here.
        std::thread::sleep(Duration::from_millis(40));
        assert!(
            reads.lock().unwrap().is_empty(),
            "the key listener must not park on the device while the worker writes"
        );

        drop(claim);
        let deadline = Instant::now() + Duration::from_secs(1);
        while reads.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        let observed = reads.lock().unwrap().clone();
        assert!(
            !observed.is_empty(),
            "the listener must resume reading once the burst ends"
        );
        assert!(
            observed
                .iter()
                .all(|timeout| *timeout <= READER_READ_TIMEOUT),
            "no blocking read may exceed the short bound: {observed:?}"
        );
        assert_eq!(
            observed[0], READER_READ_TIMEOUT,
            "the listener must ask for the short bound, not 100 ms"
        );

        stop_key_listener(&mut listener);
    }

    #[test]
    fn the_scan_reader_reads_short_and_yields_while_a_write_is_in_progress() {
        let probe = ReadProbe::default();
        let reads = Arc::clone(&probe.reads);
        let factory: TransportFactory =
            Arc::new(move |_path| Ok(Box::new(probe.clone()) as Box<dyn Transport>));
        let signal = Arc::new(BrightnessSignal::default());
        let claim = signal.claim_led_write();
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, events) = std::sync::mpsc::channel();
        let heartbeat = Arc::new(RemapHeartbeat::new());
        let candidates = vec![ScanCandidate {
            path: "keyboard".to_string(),
            label: "keyboard usage 0001:0006".to_string(),
            declares_report: true,
        }];
        let thread_stop = Arc::clone(&stop);
        let thread_signal = Arc::clone(&signal);
        let thread_heartbeat = Arc::clone(&heartbeat);
        let join = std::thread::spawn(move || {
            let mut sink = RecordingSink::default();
            scan_gkeys(ScanSession {
                factory: &factory,
                control_path: "control",
                candidates: &candidates,
                tx: &tx,
                stop: &thread_stop,
                signal: Some(&thread_signal),
                profile_signal: None,
                actions: None,
                sink: &mut sink,
                heartbeat: &thread_heartbeat,
                handoff: None,
            });
        });

        let started = next_event(&events);
        assert_eq!(
            started.gkey,
            Some(GkeyState::ScanStarted),
            "{}",
            started.message
        );
        // The session is live and beating, but the worker owns the device: the
        // scan loop must keep yielding instead of starting a read.
        std::thread::sleep(Duration::from_millis(40));
        assert!(
            reads.lock().unwrap().is_empty(),
            "the scan reader must not park on the device while the worker writes"
        );

        drop(claim);
        let deadline = Instant::now() + Duration::from_secs(1);
        while reads.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        let observed = reads.lock().unwrap().clone();
        assert!(
            !observed.is_empty(),
            "the scan reader must resume once the burst ends"
        );
        assert!(
            observed
                .iter()
                .all(|timeout| *timeout == READER_READ_TIMEOUT),
            "the scan reader must use the short bound: {observed:?}"
        );

        stop.store(true, Ordering::SeqCst);
        let stopped = next_event(&events);
        assert_eq!(stopped.gkey, Some(GkeyState::ScanStopped));
        assert!(stopped.ok, "{}", stopped.message);
        join.join().unwrap();
    }

    #[test]
    fn the_brightness_write_line_reports_report_signal_and_per_report_times() {
        let mut writes = BurstWrites::default();
        // 3 + 6 + 14 + nine 6s = 77 ms over twelve reports, average 6.4 ms.
        for elapsed in [3u64, 6, 14, 6, 6, 6, 6, 6, 6, 6, 6, 6] {
            writes.record(Duration::from_millis(elapsed));
        }
        assert_eq!(writes.average_report().as_millis(), 6);
        assert_eq!(
            brightness_write_log(
                Some(Duration::from_millis(5)),
                Some(Duration::from_millis(7)),
                Duration::from_millis(78),
                writes
            ),
            "brightness write: report 5ms, signal 7ms, write 78ms (min 3, avg 6, max 14 \
             per report), packets 12",
            "this line is the evidence the next real press is judged by"
        );
        // A press drained without a stamp still produces the same shape.
        assert_eq!(
            brightness_write_log(None, None, Duration::from_millis(1), BurstWrites::default()),
            "brightness write: report 0ms, signal 0ms, write 1ms (min 0, avg 0, max 0 \
             per report), packets 0"
        );
    }

    #[test]
    fn the_brightness_burst_injects_no_sleeps() {
        let color = Rgb::new(200, 120, 255);
        let runtime = BrightnessRuntime::new(color, scan_candidates(), "control".to_string());
        let recorder = Recorder::default();
        let mut transport: Option<Box<dyn Transport>> = Some(Box::new(recorder.clone()));
        let factory = factory(Recorder::default());
        let sleeps = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&sleeps);
        let sleep = move |duration: Duration| recorded.lock().unwrap().push(duration);

        let writes = write_brightness_with(&runtime, &mut transport, &factory, color, &sleep)
            .expect("the installed transport accepts the burst");
        assert_eq!(
            writes.packets, 12,
            "the protocol shape is still twelve packets"
        );

        // The bytes and their order are untouched: only pacing changed.
        assert_eq!(
            *recorder.writes.lock().unwrap(),
            k95::encode_static_color(color),
            "the re-send must keep the exact scaled-colour packet stream"
        );

        // The brightness timing itself carries no timer at all.
        let timing = BurstTiming::brightness_resend();
        assert!(
            timing.gap.is_zero(),
            "the brightness gap must be zero: {:?}",
            timing.gap
        );
        assert!(
            timing.settle_after.is_zero(),
            "the brightness burst must not settle: {:?}",
            timing.settle_after
        );
        assert_eq!(k95::BRIGHTNESS_RESEND_GAP, Duration::ZERO);
        assert_eq!(k95::BRIGHTNESS_RESEND_SETTLE, Duration::ZERO);
        assert_eq!(timing.sleep_budget(12), Duration::ZERO);

        // The decisive assertion: the sleep injector is never called, so a
        // twelve-write burst cannot be stretched by App-Napped timers.
        let sleeps = sleeps.lock().unwrap();
        assert!(
            sleeps.is_empty(),
            "the brightness path must inject no sleep calls at all: {sleeps:?}"
        );

        // The deliberate Apply/leave path is untouched and still paced.
        let command = BurstTiming::command(k95::COMMAND_GAP);
        assert_eq!(command.gap, k95::COMMAND_GAP);
        assert!(
            !command.gap.is_zero(),
            "Apply must keep the slow-but-safe command gap"
        );

        // The diagnostic line this test protects must carry the per-report
        // totals, so the next owner log says whether hidden pacing is gone.
        let line = brightness_write_log(None, None, Duration::ZERO, writes);
        assert!(
            line.contains(" per report), packets 12"),
            "the burst log must include per-report totals: {line}"
        );
        assert!(
            writes.report_min <= writes.average_report()
                && writes.average_report() <= writes.report_max,
            "min/avg/max must be consistent with the measured reports: {writes:?}"
        );
    }

    #[test]
    fn the_deliberate_apply_paces_mode_transitions_with_the_mode_gap() {
        let color = Rgb::new(10, 20, 30);
        let recorder = Recorder::default();
        let mut transport = recorder.clone();
        let sleeps = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&sleeps);
        let sleep = move |duration: Duration| recorded.lock().unwrap().push(duration);

        assert!(
            matches!(
                apply_k95_with(
                    &mut transport,
                    color,
                    ApplyMode::ClaimLighting,
                    FailureExit::Full,
                    &sleep,
                ),
                ApplyOutcome::Applied
            ),
            "the recorder accepts apply"
        );

        let expected = k95::encode_static_color_plan(color);
        let writes = recorder.writes.lock().unwrap();
        assert_eq!(
            *writes, expected,
            "the shared plan is the single definition of the apply packets"
        );
        let sleeps = sleeps.lock().unwrap();
        assert_eq!(
            sleeps.len(),
            writes.len() - 1,
            "the deliberate path sleeps between every packet"
        );
        for (index, gap) in sleeps.iter().enumerate() {
            let expected = if k95::STATIC_COLOR_MODE_GAP_AFTER.contains(&index) {
                k95::MODE_GAP
            } else {
                k95::COMMAND_GAP
            };
            assert_eq!(
                *gap, expected,
                "gap after packet {index} must follow the plan's mode transitions: {sleeps:?}"
            );
        }
        assert_eq!(
            k95::STATIC_COLOR_MODE_GAP_AFTER,
            &[0, k95::STATIC_COLOR_COMMIT_INDEX]
        );
    }

    #[test]
    fn the_brightness_key_cycles_through_five_states() {
        let base = Rgb::new(200, 120, 255);
        let mut controller = BrightnessController::new(base);
        assert_eq!(controller.level(), BrightnessLevel::Full);
        assert_eq!(BrightnessLevel::Full.factor(), 1.0_f32);

        // One press drops a quarter of the intensity each time, and off wraps.
        let steps = [
            (BrightnessLevel::ThreeQuarters, 0.75_f32),
            (BrightnessLevel::Half, 0.5_f32),
            (BrightnessLevel::Quarter, 0.25_f32),
            (BrightnessLevel::Off, 0.0_f32),
            (BrightnessLevel::Full, 1.0_f32),
        ];
        for (expected, factor) in steps {
            let sent = controller.advance();
            assert_eq!(controller.level(), expected);
            assert_eq!(expected.factor(), factor, "{}", expected.status());
            assert_eq!(sent, expected.scale(base), "{}", expected.status());
        }
        // Five presses from Full come back to Full, not to the next step.
        assert_eq!(controller.level(), BrightnessLevel::Full);
    }

    #[test]
    fn a_scaled_colour_is_the_sent_colour_at_the_new_level() {
        // Each channel is multiplied by the level's factor, then rounded half
        // away from zero (`f32::round`) and clamped to 0-255:
        //   75%: 200*0.75 = 150.0, 120*0.75 = 90.0, 255*0.75 = 191.25 -> 191
        //   50%: 200*0.5 = 100.0, 120*0.5 = 60.0, 255*0.5 = 127.5 -> 128
        //   25%: 200*0.25 = 50.0, 120*0.25 = 30.0, 255*0.25 = 63.75 -> 64
        let colour = Rgb::new(200, 120, 255);
        assert_eq!(BrightnessLevel::Full.scale(colour), colour);
        assert_eq!(
            BrightnessLevel::ThreeQuarters.scale(colour),
            Rgb::new(150, 90, 191)
        );
        assert_eq!(BrightnessLevel::Half.scale(colour), Rgb::new(100, 60, 128));
        assert_eq!(BrightnessLevel::Quarter.scale(colour), Rgb::new(50, 30, 64));
        assert_eq!(BrightnessLevel::Off.scale(colour), Rgb::BLACK);

        // 255 is the ceiling: rounding must not wrap or overflow.
        assert_eq!(
            BrightnessLevel::ThreeQuarters.scale(Rgb::WHITE),
            Rgb::new(191, 191, 191)
        );
        assert_eq!(
            BrightnessLevel::Half.scale(Rgb::WHITE),
            Rgb::new(128, 128, 128)
        );
        assert_eq!(
            BrightnessLevel::Quarter.scale(Rgb::WHITE),
            Rgb::new(64, 64, 64)
        );
        assert_eq!(BrightnessLevel::Full.scale(Rgb::WHITE), Rgb::WHITE);
    }

    #[test]
    fn applying_a_new_colour_keeps_the_current_brightness_level() {
        let mut controller = BrightnessController::new(Rgb::RED);
        controller.advance();
        assert_eq!(controller.level(), BrightnessLevel::ThreeQuarters);

        // Apply sends a new base colour; the owner's step must survive it.
        controller.set_base(Rgb::BLUE);
        assert_eq!(controller.level(), BrightnessLevel::ThreeQuarters);
        // 75% of blue is (0, 0, 191): 255*0.75 = 191.25 rounds to 191.
        assert_eq!(controller.sent_color(), Rgb::new(0, 0, 191));

        // Off also survives Apply: the owner turned the lighting off.
        controller.advance_by(3);
        assert_eq!(controller.level(), BrightnessLevel::Off);
        controller.set_base(Rgb::WHITE);
        assert_eq!(controller.level(), BrightnessLevel::Off);
        assert_eq!(controller.sent_color(), Rgb::BLACK);
    }

    #[test]
    fn an_unrelated_key_does_not_change_brightness() {
        let controller = BrightnessController::new(Rgb::GREEN);
        let mut harness = KeyHarness::default();

        // A normal letter: usage 0x04 (A) in the first key slot of a 0x01 report.
        let letter = [0x01, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00];
        let events = harness.observe(&letter);
        assert_eq!(events.len(), 1, "the letter must still be reported");
        assert!(
            events
                .iter()
                .all(|event| event.brightness_press().is_none())
        );

        // A G-key press: bit 120 is G1, which the remap owns, not brightness.
        let mut gkey = vec![0u8; k95::MESSAGE_SIZE];
        gkey[0] = crate::gkey::GKEY_REPORT_ID;
        gkey[1 + crate::gkey::FIRST_GKEY_BIT / 8] = 0b0000_0001;
        let events = harness.observe(&gkey);
        assert!(
            events
                .iter()
                .all(|event| event.brightness_press().is_none())
        );
        assert_eq!(
            crate::gkey::decode_report(&gkey),
            Some([true, false, false, false, false, false]),
            "G bits still decode as before"
        );

        assert_eq!(controller.level(), BrightnessLevel::Full);
        assert_eq!(controller.sent_color(), Rgb::GREEN);
    }

    #[test]
    fn the_lighting_key_is_vendor_bit_71_and_advances_once_on_press() {
        const LIGHTING_BIT: usize = 71;

        // One press/release pair as the owner's key log captured it: bit 71 of
        // the 0x03 report, with no 0x01 usage alongside.
        let mut pressed = [0u8; k95::MESSAGE_SIZE];
        pressed[0] = crate::gkey::GKEY_REPORT_ID;
        pressed[1 + LIGHTING_BIT / 8] = 1 << (LIGHTING_BIT % 8);
        let mut released = pressed;
        released[1 + LIGHTING_BIT / 8] = 0;

        let base = Rgb::new(200, 120, 255);
        let mut controller = BrightnessController::new(base);
        let mut harness = KeyHarness::default();

        // The press is one changed bit, identified as the listed lighting key.
        let events = harness.observe(&pressed);
        assert_eq!(events.len(), 1, "one changed bit is one event");
        assert_eq!(
            events[0].brightness_press(),
            Some(BrightnessIdentity::VendorBit(LIGHTING_BIT))
        );
        assert!(
            events[0].describe().contains("Lighting key"),
            "{}",
            events[0].describe()
        );

        // Acting on it advances exactly one step: 100% -> 75%, colour scaled.
        let mut presses = 0;
        for event in &events {
            if event.brightness_press().is_some() {
                controller.advance();
                presses += 1;
            }
        }
        assert_eq!(presses, 1, "a press advances exactly once");
        assert_eq!(controller.level(), BrightnessLevel::ThreeQuarters);
        assert_eq!(
            controller.sent_color(),
            BrightnessLevel::ThreeQuarters.scale(base)
        );

        // Holding the bit down reports no further change, so no further step.
        assert!(harness.observe(&pressed).is_empty());

        // The release is observed but is not a press: the level must not move.
        let events = harness.observe(&released);
        assert_eq!(events.len(), 1, "the release is still one event");
        assert_eq!(events[0].brightness_press(), None);
        assert_eq!(controller.level(), BrightnessLevel::ThreeQuarters);
        assert_eq!(
            controller.sent_color(),
            BrightnessLevel::ThreeQuarters.scale(base)
        );

        // Bit 71 sits outside the G-key bits, so G1-G6 decode as before.
        assert_eq!(decode_non_gkey_bits(&pressed), Some(vec![LIGHTING_BIT]));
        assert_eq!(
            crate::gkey::decode_report(&pressed),
            Some([false; crate::gkey::GKEY_COUNT])
        );
        let mut g_and_lighting = pressed;
        g_and_lighting[1 + crate::gkey::FIRST_GKEY_BIT / 8] = 0b0011_1111;
        assert_eq!(
            decode_non_gkey_bits(&g_and_lighting),
            Some(vec![LIGHTING_BIT]),
            "the G bits stay out of the non-G decoder"
        );
        assert_eq!(
            crate::gkey::decode_report(&g_and_lighting),
            Some([true; crate::gkey::GKEY_COUNT]),
            "bit 71 does not collide with the G-key bits 120-125"
        );
    }

    #[test]
    fn the_profile_key_and_the_lighting_key_never_share_a_role() {
        const LIGHTING_BIT: usize = 71;
        const PROFILE_BIT: usize = 107;

        // Each table only answers for its own key: the capture bound 107 to the
        // profile button, and the brightness table still claims no more than
        // its own candidates.
        assert!(brightness_candidate(BrightnessIdentity::VendorBit(LIGHTING_BIT)).is_some());
        assert!(brightness_candidate(BrightnessIdentity::VendorBit(PROFILE_BIT)).is_none());
        assert!(profile_candidate(BrightnessIdentity::VendorBit(PROFILE_BIT)).is_some());
        assert!(profile_candidate(BrightnessIdentity::VendorBit(LIGHTING_BIT)).is_none());

        let press = |bit: usize| KeyEvent::VendorBit { bit, pressed: true };

        // Bit 71 advances brightness and does not cycle profiles.
        let lighting = press(LIGHTING_BIT);
        assert_eq!(lighting.role(), Some(KeyRole::Brightness));
        assert_eq!(
            lighting.brightness_press(),
            Some(BrightnessIdentity::VendorBit(LIGHTING_BIT))
        );
        assert_eq!(
            lighting.profile_press(),
            None,
            "the lighting key must not cycle profiles"
        );

        // Bit 107 cycles profiles and does not touch brightness.
        let profile = press(PROFILE_BIT);
        assert_eq!(profile.role(), Some(KeyRole::Profile));
        assert_eq!(
            profile.profile_press(),
            Some(BrightnessIdentity::VendorBit(PROFILE_BIT))
        );
        assert_eq!(
            profile.brightness_press(),
            None,
            "the profile key must not advance brightness"
        );
        assert!(
            profile.describe().contains("Profile key"),
            "the identification log must name the profile candidate: {}",
            profile.describe()
        );

        // A release and an unlisted bit stay silent for both roles.
        let release = KeyEvent::VendorBit {
            bit: PROFILE_BIT,
            pressed: false,
        };
        assert_eq!(release.role(), None);
        assert_eq!(release.profile_press(), None);
        assert_eq!(release.brightness_press(), None);
        let unknown = press(200);
        assert_eq!(unknown.role(), None);
        assert_eq!(unknown.profile_press(), None);
        assert_eq!(unknown.brightness_press(), None);
    }

    #[test]
    fn a_profile_press_is_consumed_once_by_the_worker() {
        let signal = ProfileSignal::default();
        signal.press();
        signal.press();

        // The reader only counts observed presses; the window cannot see one
        // until the worker's poll forwards it.
        assert_eq!(signal.take_pending(), 0);
        consume_profile_presses(&signal);
        assert_eq!(
            signal.take_observed(),
            0,
            "the worker must consume the reader's count"
        );
        assert_eq!(signal.take_pending(), 2, "the window sees exactly two");
        assert_eq!(signal.take_pending(), 0, "a drain must not repeat a press");

        // A quiet poll forwards nothing, so no phantom cycle can happen.
        consume_profile_presses(&signal);
        assert_eq!(signal.take_pending(), 0);
    }

    #[test]
    fn the_0x03_decoder_reports_non_gkey_bits() {
        let unknown_bit = 200usize;
        let mut report = [0u8; k95::MESSAGE_SIZE];
        report[0] = crate::gkey::GKEY_REPORT_ID;
        report[1 + unknown_bit / 8] = 1 << (unknown_bit % 8);

        assert_eq!(decode_non_gkey_bits(&report), Some(vec![unknown_bit]));
        assert_eq!(
            crate::gkey::decode_report(&report),
            Some([false; crate::gkey::GKEY_COUNT])
        );

        // G bits are excluded from the non-G decoder, but still decode as G keys.
        let mut g_and_unknown = report;
        g_and_unknown[1 + crate::gkey::FIRST_GKEY_BIT / 8] |=
            1 << (crate::gkey::FIRST_GKEY_BIT % 8);
        assert_eq!(
            decode_non_gkey_bits(&g_and_unknown),
            Some(vec![unknown_bit])
        );
        assert_eq!(
            crate::gkey::decode_report(&g_and_unknown),
            Some([true, false, false, false, false, false])
        );

        // The harness names the bit, and does not act on it while it is unlisted.
        let observed = KeyHarness::default().observe(&report);
        assert_eq!(observed.len(), 1, "one changed non-G bit is one event");
        assert!(
            observed[0]
                .describe()
                .contains(&format!("bit {unknown_bit}")),
            "{}",
            observed[0].describe()
        );
        assert_eq!(
            observed[0].brightness_press(),
            None,
            "unknown keys must never be acted on"
        );
    }

    #[test]
    fn the_0x01_decoder_reports_usages() {
        let report = [0x01, 0x00, 0x6f, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(decode_usages(&report), Some(vec![0x6f]));
        assert_eq!(decode_usages(&[0x03, 0, 0, 0, 0, 0, 0, 0]), None);

        let observed = KeyHarness::default().observe(&report);
        assert_eq!(observed.len(), 1);
        assert!(
            observed[0].describe().contains("0x6f"),
            "{}",
            observed[0].describe()
        );
        assert_eq!(
            observed[0].brightness_press(),
            None,
            "an unverified generic usage must not drive this keyboard's lighting"
        );
        assert_eq!(UNVERIFIED_USAGE_CANDIDATES, &[]);
        assert!(
            BRIGHTNESS_KEYS
                .iter()
                .all(|(identity, _)| { matches!(identity, BrightnessIdentity::VendorBit(71)) })
        );
    }

    // ── consolidated lighting fixes ────────────────────────────────────────

    /// A transport that fails exactly one chosen output report, then accepts
    /// the rest, so the exit sequence after the failure can be observed.
    #[derive(Clone)]
    struct FailingOnce {
        writes: Arc<Mutex<Vec<Report>>>,
        fail_at: usize,
        failed: Arc<Mutex<bool>>,
    }

    impl FailingOnce {
        fn new(writes: Arc<Mutex<Vec<Report>>>, fail_at: usize) -> Self {
            Self {
                writes,
                fail_at,
                failed: Arc::new(Mutex::new(false)),
            }
        }
    }

    impl Transport for FailingOnce {
        fn write(&mut self, report: &Report) -> Result<(), TransportError> {
            let mut failed = self.failed.lock().unwrap();
            let mut writes = self.writes.lock().unwrap();
            if !*failed && writes.len() == self.fail_at {
                *failed = true;
                return Err(TransportError::Io("scripted write failure".into()));
            }
            writes.push(report.clone());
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

    /// A transport that refuses every write after a chosen index, so an apply
    /// can fail and its exit can fail too.
    #[derive(Clone)]
    struct FailAfter {
        writes: Arc<Mutex<Vec<Report>>>,
        fail_from: usize,
    }

    impl FailAfter {
        fn new(writes: Arc<Mutex<Vec<Report>>>, fail_from: usize) -> Self {
            Self { writes, fail_from }
        }
    }

    impl Transport for FailAfter {
        fn write(&mut self, report: &Report) -> Result<(), TransportError> {
            let mut writes = self.writes.lock().unwrap();
            if writes.len() >= self.fail_from {
                return Err(TransportError::Io("scripted write failure".into()));
            }
            writes.push(report.clone());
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

    /// A reader-facing transport whose reads always time out.
    #[derive(Clone, Default)]
    struct TimeoutTransport;

    impl Transport for TimeoutTransport {
        fn write(&mut self, _report: &Report) -> Result<(), TransportError> {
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

    /// A reader that fails immediately, so the listener thread exits on its own.
    #[derive(Clone, Default)]
    struct FailingReader;

    impl Transport for FailingReader {
        fn write(&mut self, _report: &Report) -> Result<(), TransportError> {
            Ok(())
        }

        fn read(
            &mut self,
            _kind: ReportKind,
            _buf: &mut [u8],
            _timeout: Duration,
        ) -> Result<usize, TransportError> {
            Err(TransportError::Io("scripted listener read failure".into()))
        }
    }

    /// A transport whose write panics, for the RAII/unwind tests.
    struct PanicWrite;

    impl Transport for PanicWrite {
        fn write(&mut self, _report: &Report) -> Result<(), TransportError> {
            panic!("simulated write panic");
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

    type FactoryStep = Result<Box<dyn Transport>, TransportError>;

    /// A factory that returns one queued step per call and records the paths.
    fn queued_factory(steps: Vec<FactoryStep>) -> (TransportFactory, Arc<Mutex<Vec<String>>>) {
        let steps = Arc::new(Mutex::new(
            steps.into_iter().collect::<std::collections::VecDeque<_>>(),
        ));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        let factory: TransportFactory = Arc::new(move |path: &str| {
            recorded.lock().unwrap().push(path.to_string());
            match steps.lock().unwrap().pop_front() {
                Some(step) => step,
                None => Err(TransportError::Io("factory exhausted".into())),
            }
        });
        (factory, calls)
    }

    fn k95_colour(worker: &WorkerHandle, path: &str, color: Rgb, candidates: ScanCandidates) {
        worker
            .sender()
            .send(Command::K95Color {
                path: path.into(),
                color,
                candidates,
            })
            .unwrap();
    }

    fn k95_keyboard_candidate() -> ScanCandidates {
        vec![ScanCandidate {
            path: "keyboard".into(),
            label: "keyboard usage 0001:0006".into(),
            declares_report: true,
        }]
    }

    #[test]
    fn a_stop_after_a_lost_handle_reopens_and_sends_the_exit() {
        let apply_writes = Arc::new(Mutex::new(Vec::new()));
        let exit = Recorder::default();
        let (factory, calls) = queued_factory(vec![
            Ok(Box::new(FailingOnce::new(Arc::clone(&apply_writes), 20))),
            Err(TransportError::Io("reopen refused".into())),
            Ok(Box::new(exit.clone())),
        ]);
        let (mut worker, events, signal) = spawn_worker_with_signal(factory).unwrap();
        k95_colour(&worker, "control", Rgb::RED, Vec::new());
        assert!(next_event(&events).ok);

        // The next brightness burst fails on the stale handle and the reopen is
        // refused, so the worker loses the handle but keeps the claim.
        signal.press();
        let failed = next_event(&events);
        assert!(!failed.ok, "{}", failed.message);
        assert_eq!(
            failed.k95_active, None,
            "a failed resend must not claim the lighting is off"
        );

        worker.sender().send(Command::K95Stop).unwrap();
        let stopped = next_event(&events);
        assert!(stopped.ok, "{}", stopped.message);
        assert_eq!(stopped.k95_active, Some(false));
        assert!(
            stopped.message.contains("Sent the exit sequence"),
            "{}",
            stopped.message
        );
        assert_eq!(
            calls.lock().unwrap().len(),
            3,
            "apply, failed brightness reopen, stop reopen"
        );
        assert_eq!(
            exit.writes.lock().unwrap().len(),
            3,
            "the reopened handle must receive the three exit packets"
        );
        worker.shutdown();
    }

    #[test]
    fn a_failed_exit_keeps_the_session_claimed() {
        let apply_writes = Arc::new(Mutex::new(Vec::new()));
        let (factory, _calls) = queued_factory(vec![
            Ok(Box::new(FailingOnce::new(Arc::clone(&apply_writes), 20))),
            Err(TransportError::Io("reopen refused".into())),
            Err(TransportError::Io("reopen refused again".into())),
        ]);
        let (worker, events, signal) = spawn_worker_with_signal(factory).unwrap();
        k95_colour(&worker, "control", Rgb::RED, Vec::new());
        assert!(next_event(&events).ok);
        signal.press();
        assert!(!next_event(&events).ok);

        worker.sender().send(Command::K95Stop).unwrap();
        let stopped = next_event(&events);
        assert!(!stopped.ok, "{}", stopped.message);
        assert_eq!(
            stopped.k95_active,
            Some(true),
            "the claim must survive an exit that was not sent"
        );
        assert!(
            stopped
                .message
                .contains("may still be in software lighting"),
            "{}",
            stopped.message
        );
        assert!(
            stopped.message.contains("periferal k95-leave --yes"),
            "{}",
            stopped.message
        );
    }

    #[test]
    fn a_successful_exit_clears_the_claim() {
        let recorder = Recorder::default();
        let (mut worker, events) = spawn_worker_with(factory(recorder.clone())).unwrap();
        k95_colour(&worker, "control", Rgb::BLUE, Vec::new());
        let applied = next_event(&events);
        assert!(applied.ok, "{}", applied.message);

        worker.sender().send(Command::K95Stop).unwrap();
        let stopped = next_event(&events);
        assert!(stopped.ok, "{}", stopped.message);
        assert_eq!(stopped.k95_active, Some(false));
        assert_eq!(recorder.writes.lock().unwrap().len(), 23);

        // A second Stop has no claim left to spend, so it writes nothing.
        worker.sender().send(Command::K95Stop).unwrap();
        let again = next_event(&events);
        assert!(again.ok, "{}", again.message);
        assert!(
            again.message.contains("No software lighting session"),
            "{}",
            again.message
        );
        assert_eq!(recorder.writes.lock().unwrap().len(), 23);
        worker.shutdown();
    }

    #[test]
    fn a_failed_colour_packet_still_sends_the_exit() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let mut transport = FailingOnce::new(Arc::clone(&writes), 9);
        let sleeps = |_duration: Duration| {};
        let outcome = apply_k95_with(
            &mut transport,
            Rgb::RED,
            ApplyMode::ClaimLighting,
            FailureExit::Full,
            &sleeps,
        );
        match outcome {
            ApplyOutcome::Failed { failure, exit } => {
                assert_eq!(
                    failure.index, 9,
                    "the failing packet index must be reported"
                );
                assert!(
                    matches!(exit, Some(Ok(_))),
                    "the exit must be attempted and accepted after the failure"
                );
            }
            ApplyOutcome::Applied => panic!("packet 9 was scripted to fail"),
        }
        let writes = writes.lock().unwrap();
        assert_eq!(
            writes.len(),
            12,
            "nine accepted packets plus the three exit packets"
        );
        assert_eq!(writes[9].payload[..6], [0x07, 0x05, 0x01, 0x00, 0x03, 0x00]);
        assert_eq!(writes[10].payload[..3], [0x07, 0x04, 0x01]);
        assert_eq!(writes[11].payload[..3], [0x07, 0x04, 0x01]);
    }

    /// Wait until the shared device has accepted `expected` reports. The worker
    /// re-asserts after the scan thread is reaped, which is a separate poll
    /// iteration from the terminal event, so counting writes needs a bound.
    fn wait_for_writes(writes: &Arc<Mutex<Vec<Report>>>, expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while writes.lock().unwrap().len() < expected {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {expected} writes; got {}",
                writes.lock().unwrap().len()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_scan_exit_does_not_restore_hardware_lighting() {
        let device = SharedDevice::default();
        let shared = device.clone();
        let factory: TransportFactory =
            Arc::new(move |_path| Ok(Box::new(shared.clone()) as Box<dyn Transport>));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let commands = worker.sender();
        k95_colour(&worker, "control", Rgb::GREEN, k95_keyboard_candidate());
        assert!(next_event(&events).ok);

        commands
            .send(Command::K95ScanStart {
                control_path: "control".into(),
                candidates: k95_keyboard_candidate(),
                heartbeat: Arc::new(RemapHeartbeat::new()),
            })
            .unwrap();
        let started = next_event(&events);
        assert_eq!(
            started.gkey,
            Some(GkeyState::ScanStarted),
            "{}",
            started.message
        );

        commands.send(Command::K95ScanStop).unwrap();
        let stopped = next_event(&events);
        assert_eq!(
            stopped.gkey,
            Some(GkeyState::ScanStopped),
            "{}",
            stopped.message
        );

        // 20 apply + 7 scan entry + 2 scan exit, then the 20-packet re-assert
        // the firmware's implicit lighting release forces. The re-assert is a
        // claim, never the `07 05 01` hardware-light restore.
        wait_for_writes(&device.writes, 49);
        {
            let writes = device.writes.lock().unwrap();
            assert_eq!(writes.len(), 49);
            assert!(
                writes
                    .iter()
                    .all(|report| !report.payload.starts_with(&[0x07, 0x05, 0x01])),
                "a scan exit must never restore hardware lighting while a colour is live"
            );
            assert_eq!(writes[27].payload[..3], [0x07, 0x04, 0x01]);
            assert_eq!(writes[28].payload[..3], [0x07, 0x04, 0x01]);
        }

        commands.send(Command::K95Stop).unwrap();
        wait_for_writes(&device.writes, 52);
        let writes = device.writes.lock().unwrap();
        assert_eq!(writes.len(), 52);
        assert_eq!(
            writes[49].payload[..6],
            [0x07, 0x05, 0x01, 0x00, 0x03, 0x00]
        );
        drop(writes);
        worker.shutdown();
    }

    /// Owner report: a colour was live, a G-key rebind stopped the scan, and
    /// the keyboard reverted to its onboard colour. The scan's input-only exit
    /// makes this firmware release host lighting implicitly, so the worker must
    /// re-claim and re-send the current colour once the thread is gone.
    #[test]
    fn a_remap_stop_re_asserts_the_live_colour() {
        let device = SharedDevice::default();
        let shared = device.clone();
        let factory: TransportFactory =
            Arc::new(move |_path| Ok(Box::new(shared.clone()) as Box<dyn Transport>));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let commands = worker.sender();
        let colour = Rgb::new(0xe9, 0x00, 0x00);
        k95_colour(&worker, "control", colour, k95_keyboard_candidate());
        assert!(next_event(&events).ok, "the colour must apply first");

        let next_gkey = |events: &Receiver<Event>| loop {
            let event = next_event(events);
            if event.gkey.is_some() {
                return event;
            }
        };
        commands
            .send(Command::K95ScanStart {
                control_path: "control".into(),
                candidates: k95_keyboard_candidate(),
                heartbeat: Arc::new(RemapHeartbeat::new()),
            })
            .unwrap();
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStarted));

        commands.send(Command::K95ScanStop).unwrap();
        assert_eq!(
            next_gkey(&events).gkey,
            Some(GkeyState::ScanStopped),
            "the exit must complete before the repair"
        );

        // 20 apply + 7 scan entry + 2 scan exit + 20 re-assert.
        wait_for_writes(&device.writes, 49);
        let writes = device.writes.lock().unwrap();
        assert_eq!(writes.len(), 49, "the re-assert must follow the scan exit");
        let repair = &writes[29..];
        assert_eq!(repair.len(), 20, "the apply plan is 8 entry + 12 colour");
        assert_eq!(
            repair[7].payload[..6],
            [0x07, 0x05, 0x02, 0x00, 0x03, 0x00],
            "the re-assert must re-claim software lighting"
        );
        assert!(
            repair
                .iter()
                .any(|report| report.payload.starts_with(&[0x07, 0x04, 0x02])),
            "the re-assert entry must re-take software input mode"
        );
        let colour_packets = &repair[8..];
        assert_eq!(colour_packets.len(), 12);
        // The bulk packets carry 168 bytes of one channel each: #e90000.
        assert!(
            colour_packets[0].payload[4..]
                .iter()
                .all(|byte| *byte == 0xe9),
            "the re-assert must send the live red channel"
        );
        assert!(
            colour_packets[4].payload[4..]
                .iter()
                .all(|byte| *byte == 0x00)
                && colour_packets[8].payload[4..]
                    .iter()
                    .all(|byte| *byte == 0x00),
            "green and blue must stay off"
        );
        drop(writes);

        // The repair reports itself so the status line does not keep claiming
        // hardware input mode. Drain lighting-only events until it arrives.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut repaired = None;
        while Instant::now() < deadline {
            if let Ok(event) = events.recv_timeout(Duration::from_millis(50))
                && event
                    .message
                    .contains("re-sent after the G-key session stopped")
            {
                repaired = Some(event);
                break;
            }
        }
        let repaired = repaired.expect("the re-assert must report its outcome");
        assert!(repaired.ok, "{}", repaired.message);
        assert_eq!(
            repaired.k95_color, None,
            "a repair is not an Apply and must not clear the owner's edits"
        );
        worker.shutdown();
    }

    /// A rebind replaces the scan immediately. The old thread must not release
    /// input mode (which drops host lighting on this firmware) when the
    /// replacement is queued on the same collection: no extra colour plan, no
    /// onboard flash between the sessions.
    #[test]
    fn a_rebind_does_not_flash_the_colour_between_scans() {
        let device = SharedDevice::default();
        let shared = device.clone();
        let factory: TransportFactory =
            Arc::new(move |_path| Ok(Box::new(shared.clone()) as Box<dyn Transport>));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let commands = worker.sender();
        let colour = Rgb::new(0xe9, 0x00, 0x00);
        k95_colour(&worker, "control", colour, k95_keyboard_candidate());
        assert!(next_event(&events).ok);

        let next_gkey = |events: &Receiver<Event>| loop {
            let event = next_event(events);
            if event.gkey.is_some() {
                return event;
            }
        };
        commands
            .send(Command::K95ScanStart {
                control_path: "control".into(),
                candidates: k95_keyboard_candidate(),
                heartbeat: Arc::new(RemapHeartbeat::new()),
            })
            .unwrap();
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStarted));

        // Rebind: stop and immediately queue the replacement on the same
        // collection. The old session must skip its input-mode exit.
        commands.send(Command::K95ScanStop).unwrap();
        commands
            .send(Command::K95ScanStart {
                control_path: "control".into(),
                candidates: k95_keyboard_candidate(),
                heartbeat: Arc::new(RemapHeartbeat::new()),
            })
            .unwrap();
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStopped));
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStarted));

        // 20 apply + 7 first entry + 7 replacement entry. No exit, no second
        // colour plan, no lighting restore.
        wait_for_writes(&device.writes, 34);
        let writes = device.writes.lock().unwrap();
        assert_eq!(
            writes.len(),
            34,
            "a rebind must not pay for an exit or a second colour plan"
        );
        assert_eq!(
            writes
                .iter()
                .filter(|report| report.payload.starts_with(&[0x07, 0x05, 0x02]))
                .count(),
            1,
            "the colour plan must be sent at most once across the transition"
        );
        assert!(
            writes
                .iter()
                .all(|report| !report.payload.starts_with(&[0x07, 0x05, 0x01])),
            "the onboard colour must never be restored between scans"
        );
        assert_eq!(
            writes[27].payload[..3],
            [0x07, 0x04, 0x02],
            "the replacement re-enters software input itself"
        );
        assert!(
            writes[27..]
                .iter()
                .all(|report| !report.payload.starts_with(&[0x7f])),
            "no colour burst may follow the replacement entry: the old one is still live"
        );
        drop(writes);
        worker.shutdown();
    }

    /// With no colour session there is nothing to re-assert, and the scan must
    /// still restore input mode. Only the two `07 04 01` exit packets are
    /// allowed: no `07 05` claim and no colour burst.
    #[test]
    fn a_remap_stop_without_a_colour_session_writes_no_lighting() {
        let device = SharedDevice::default();
        let shared = device.clone();
        let factory: TransportFactory =
            Arc::new(move |_path| Ok(Box::new(shared.clone()) as Box<dyn Transport>));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let commands = worker.sender();
        let next_gkey = |events: &Receiver<Event>| loop {
            let event = next_event(events);
            if event.gkey.is_some() {
                return event;
            }
        };
        commands
            .send(Command::K95ScanStart {
                control_path: "control".into(),
                candidates: k95_keyboard_candidate(),
                heartbeat: Arc::new(RemapHeartbeat::new()),
            })
            .unwrap();
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStarted));

        commands.send(Command::K95ScanStop).unwrap();
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStopped));

        // 7 entry + 2 exit, and nothing else.
        wait_for_writes(&device.writes, 9);
        let writes = device.writes.lock().unwrap();
        assert_eq!(writes.len(), 9, "only the scan's own packets may be sent");
        assert!(
            writes
                .iter()
                .all(|report| !report.payload.starts_with(&[0x07, 0x05])),
            "no lighting claim may be written without a colour session"
        );
        assert_eq!(writes[7].payload[..3], [0x07, 0x04, 0x01]);
        assert_eq!(writes[8].payload[..3], [0x07, 0x04, 0x01]);
        drop(writes);
        worker.shutdown();
    }

    /// A failed re-assert must not pretend the colour is live, must keep the
    /// claim so STOP stays available, and must never send the restoring exit as
    /// its own failure handling. A later Stop still sends that exit.
    #[test]
    fn a_failed_re_assert_keeps_the_claim_and_reports_it() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        // 20 apply + 7 entry + 2 exit = 29 accepted reports; the re-assert's
        // first packet is the one scripted failure.
        let transport = FailingOnce::new(Arc::clone(&writes), 29);
        let factory: TransportFactory =
            Arc::new(move |_path| Ok(Box::new(transport.clone()) as Box<dyn Transport>));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let commands = worker.sender();
        k95_colour(
            &worker,
            "control",
            Rgb::new(0xe9, 0x00, 0x00),
            k95_keyboard_candidate(),
        );
        assert!(next_event(&events).ok);

        let next_gkey = |events: &Receiver<Event>| loop {
            let event = next_event(events);
            if event.gkey.is_some() {
                return event;
            }
        };
        commands
            .send(Command::K95ScanStart {
                control_path: "control".into(),
                candidates: k95_keyboard_candidate(),
                heartbeat: Arc::new(RemapHeartbeat::new()),
            })
            .unwrap();
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStarted));
        commands.send(Command::K95ScanStop).unwrap();
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStopped));

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut failure = None;
        while Instant::now() < deadline {
            if let Ok(event) = events.recv_timeout(Duration::from_millis(50))
                && event.message.contains("may be lost")
            {
                failure = Some(event);
                break;
            }
        }
        let failure = failure.expect("a failed re-assert must be reported");
        assert!(!failure.ok);
        assert_eq!(
            failure.k95_active,
            Some(true),
            "the claim must survive a failed repair: {}",
            failure.message
        );
        assert_eq!(failure.k95_color, None);
        {
            let writes = writes.lock().unwrap();
            assert_eq!(writes.len(), 29, "the scripted packet was refused");
            assert!(
                writes
                    .iter()
                    .all(|report| !report.payload.starts_with(&[0x07, 0x05, 0x01])),
                "a failed re-assert must not hand lighting back as its recovery"
            );
        }

        // STOP still owns the session and still sends the exit.
        commands.send(Command::K95Stop).unwrap();
        wait_for_writes(&writes, 32);
        let writes = writes.lock().unwrap();
        assert_eq!(writes.len(), 32);
        assert_eq!(
            writes[29].payload[..6],
            [0x07, 0x05, 0x01, 0x00, 0x03, 0x00],
            "a later Stop must still send the exit"
        );
        drop(writes);
        worker.shutdown();
    }

    #[test]
    fn stopping_lighting_stops_the_remap_first() {
        let device = SharedDevice::default();
        let shared = device.clone();
        let factory: TransportFactory =
            Arc::new(move |_path| Ok(Box::new(shared.clone()) as Box<dyn Transport>));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let commands = worker.sender();
        k95_colour(&worker, "control", Rgb::GREEN, k95_keyboard_candidate());
        assert!(next_event(&events).ok);

        commands
            .send(Command::K95ScanStart {
                control_path: "control".into(),
                candidates: k95_keyboard_candidate(),
                heartbeat: Arc::new(RemapHeartbeat::new()),
            })
            .unwrap();
        assert_eq!(next_event(&events).gkey, Some(GkeyState::ScanStarted));

        commands.send(Command::K95Stop).unwrap();
        let first = next_event(&events);
        assert_eq!(
            first.gkey,
            Some(GkeyState::ScanStopped),
            "the remap/scan terminal event must arrive before the lighting exit: {}",
            first.message
        );
        let second = next_event(&events);
        assert_eq!(second.k95_active, Some(false), "{}", second.message);
        assert!(
            second.message.contains("Sent the exit sequence"),
            "{}",
            second.message
        );
        worker.shutdown();
    }

    #[test]
    fn a_new_control_path_reopens_the_transport() {
        let old = Recorder::default();
        let new = Recorder::default();
        let old_writes = old.clone();
        let new_writes = new.clone();
        let paths = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&paths);
        let factory: TransportFactory = Arc::new(move |path: &str| {
            recorded.lock().unwrap().push(path.to_string());
            match path {
                "old" => Ok(Box::new(old_writes.clone()) as Box<dyn Transport>),
                _ => Ok(Box::new(new_writes.clone()) as Box<dyn Transport>),
            }
        });
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        k95_colour(&worker, "old", Rgb::RED, Vec::new());
        assert!(next_event(&events).ok);
        k95_colour(&worker, "new", Rgb::BLUE, Vec::new());
        assert!(next_event(&events).ok);

        assert_eq!(*paths.lock().unwrap(), vec!["old", "new"]);
        assert_eq!(
            old.writes.lock().unwrap().len(),
            20,
            "the first path keeps only the first apply"
        );
        assert_eq!(
            new.writes.lock().unwrap().len(),
            20,
            "the new path gets a fresh, complete apply plan"
        );
        worker.shutdown();
    }

    #[test]
    fn a_replug_path_change_never_reasserts_lighting_on_the_old_path() {
        let old = SharedDevice::default();
        let new = SharedDevice::default();
        let old_shared = old.clone();
        let new_shared = new.clone();
        let factory: TransportFactory = Arc::new(move |path: &str| match path {
            "old" => Ok(Box::new(old_shared.clone()) as Box<dyn Transport>),
            "new" => Ok(Box::new(new_shared.clone()) as Box<dyn Transport>),
            _ => Err(TransportError::Disconnected),
        });
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let commands = worker.sender();
        let candidate = |path: &str| -> ScanCandidates {
            vec![ScanCandidate {
                path: path.into(),
                label: format!("{path} keyboard"),
                declares_report: true,
            }]
        };
        let next_gkey = |events: &Receiver<Event>| loop {
            let event = next_event(events);
            if event.gkey.is_some() {
                return event;
            }
        };

        k95_colour(&worker, "old", Rgb::RED, Vec::new());
        assert!(next_event(&events).ok);
        commands
            .send(Command::K95ScanStart {
                control_path: "old".into(),
                candidates: candidate("old"),
                heartbeat: Arc::new(RemapHeartbeat::new()),
            })
            .unwrap();
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStarted));

        // Replug: the worker applies the saved colour on the new enumeration
        // while the old scan is still unwinding.
        k95_colour(&worker, "new", Rgb::BLUE, Vec::new());
        assert!(next_event(&events).ok);
        commands.send(Command::K95ScanStop).unwrap();
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStopped));
        commands
            .send(Command::K95ScanStart {
                control_path: "new".into(),
                candidates: candidate("new"),
                heartbeat: Arc::new(RemapHeartbeat::new()),
            })
            .unwrap();
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStarted));
        commands.send(Command::K95ScanStop).unwrap();
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStopped));

        // Old path: complete apply (20), one scan entry (7), one exit (2).
        // It must never get a lighting re-assert after the new path took over.
        wait_for_writes(&old.writes, 29);
        assert_eq!(
            old.writes.lock().unwrap().len(),
            29,
            "the old control path must not receive a re-assert after replug"
        );
        let new_writes = new.writes.lock().unwrap().clone();
        assert!(new_writes.len() >= 20 + 7 + 2);
        assert!(
            new_writes
                .iter()
                .filter(|r| r.payload.starts_with(&[0x07, 0x05, 0x02]))
                .count()
                >= 2,
            "the new path owns lighting and must be re-asserted"
        );
        drop(new_writes);
        worker.shutdown();
    }

    #[test]
    fn a_new_colour_path_replaces_a_listener_stuck_in_raw_timeouts() {
        let paths = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded = Arc::clone(&paths);
        let factory: TransportFactory = Arc::new(move |path: &str| {
            recorded.lock().unwrap().push(path.to_string());
            Ok(Box::new(SharedDevice::default()) as Box<dyn Transport>)
        });
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let candidate = |path: &str| -> ScanCandidates {
            vec![ScanCandidate {
                path: format!("{path}-keyboard"),
                label: format!("{path} keyboard"),
                declares_report: true,
            }]
        };
        k95_colour(&worker, "old", Rgb::RED, candidate("old"));
        assert!(next_event(&events).ok);
        std::thread::sleep(Duration::from_millis(250));
        k95_colour(&worker, "new", Rgb::BLUE, candidate("new"));
        assert!(next_event(&events).ok);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if paths
                .lock()
                .unwrap()
                .iter()
                .filter(|path| *path == "new")
                .count()
                >= 2
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let paths = paths.lock().unwrap().clone();
        assert!(
            paths.iter().any(|path| path == "new-keyboard"),
            "the new path must be opened for listener after the old one stalls: {paths:?}"
        );
        worker.shutdown();
    }

    #[test]
    fn a_failed_brightness_write_leaves_the_level_unchanged() {
        let colour = Rgb::new(200, 120, 255);
        let mut brightness = Some(BrightnessRuntime::new(colour, Vec::new(), "control".into()));
        let mut transport: Option<Box<dyn Transport>> = None;
        let recorder = Recorder::default();
        let (factory, _calls) = queued_factory(vec![
            Err(TransportError::Io("write failed".into())),
            Ok(Box::new(recorder.clone())),
        ]);
        let signal = BrightnessSignal::default();
        let (tx, events) = std::sync::mpsc::channel();
        let mut log = BrightnessPressLog::default();

        signal.press();
        consume_brightness_presses(
            &mut brightness,
            &mut transport,
            &factory,
            &tx,
            &signal,
            &mut log,
        );
        let failed = next_event(&events);
        assert!(!failed.ok, "{}", failed.message);
        assert_eq!(
            brightness.as_ref().unwrap().controller.level(),
            BrightnessLevel::Full,
            "a failed write must not advance the level"
        );

        // The next press reaches the level a single press from the original
        // would have reached: 75%, not 50%.
        signal.press();
        consume_brightness_presses(
            &mut brightness,
            &mut transport,
            &factory,
            &tx,
            &signal,
            &mut log,
        );
        let ok = next_event(&events);
        assert!(ok.ok, "{}", ok.message);
        assert_eq!(
            brightness.as_ref().unwrap().controller.level(),
            BrightnessLevel::ThreeQuarters
        );
        let writes = recorder.writes.lock().unwrap();
        assert_eq!(writes.len(), 12);
        assert!(writes[0].payload[4..].iter().all(|byte| *byte == 150));
    }

    #[test]
    fn a_listener_that_exits_is_reaped_and_respawned() {
        let listener_opens = Arc::new(Mutex::new(0usize));
        let opened = Arc::clone(&listener_opens);
        let factory: TransportFactory = Arc::new(move |path: &str| {
            if path == "control" {
                return Ok(Box::new(Recorder::default()) as Box<dyn Transport>);
            }
            let mut count = opened.lock().unwrap();
            *count += 1;
            if *count == 1 {
                Ok(Box::new(FailingReader) as Box<dyn Transport>)
            } else {
                Ok(Box::new(TimeoutTransport) as Box<dyn Transport>)
            }
        });
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        k95_colour(&worker, "control", Rgb::RED, k95_keyboard_candidate());
        assert!(next_event(&events).ok);

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut restarted = false;
        while Instant::now() < deadline {
            match events.recv_timeout(Duration::from_millis(100)) {
                Ok(event) if event.message.contains("restarting") => restarted = true,
                Ok(_) => {}
                Err(_) => {}
            }
            if restarted && *listener_opens.lock().unwrap() >= 2 {
                break;
            }
        }
        assert!(
            *listener_opens.lock().unwrap() >= 2,
            "the dead listener must be reopened"
        );
        assert!(
            restarted,
            "the window must be told the listener exited and is restarting"
        );
        worker.shutdown();
    }

    #[test]
    fn a_panicking_write_does_not_leave_the_readers_yielding() {
        let signal = Arc::new(BrightnessSignal::default());
        let panic_signal = Arc::clone(&signal);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _claim = panic_signal.claim_led_write();
            let mut transport = PanicWrite;
            let _ = apply_k95(
                &mut transport,
                Rgb::RED,
                ApplyMode::ClaimLighting,
                FailureExit::Full,
            );
        }));
        assert!(result.is_err(), "the scripted write must unwind");
        assert!(
            !signal.led_write_in_progress(),
            "the guard's Drop must clear the gate even on a panic"
        );

        // A later press still works: readers are not stuck yielding.
        let mut brightness = Some(BrightnessRuntime::new(
            Rgb::RED,
            Vec::new(),
            "control".into(),
        ));
        let recorder = Recorder::default();
        let mut transport: Option<Box<dyn Transport>> = Some(Box::new(recorder.clone()));
        let (tx, events) = std::sync::mpsc::channel();
        let mut log = BrightnessPressLog::default();
        signal.press();
        consume_brightness_presses(
            &mut brightness,
            &mut transport,
            &factory(Recorder::default()),
            &tx,
            &signal,
            &mut log,
        );
        assert!(next_event(&events).ok);
        assert_eq!(recorder.writes.lock().unwrap().len(), 12);
    }

    #[test]
    fn a_panicking_command_reports_and_terminates_the_worker() {
        let factory: TransportFactory =
            Arc::new(|_path| Ok(Box::new(PanicWrite) as Box<dyn Transport>));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        k95_colour(&worker, "control", Rgb::RED, Vec::new());
        let event = next_event(&events);
        assert!(!event.ok, "{}", event.message);
        assert!(
            event.message.contains("command failed") && event.message.contains("simulated"),
            "the terminal event must name the panic: {}",
            event.message
        );
        assert!(
            worker.shutdown_panic().is_none(),
            "a caught panic is a clean worker exit, not a join panic"
        );
    }

    #[test]
    fn shutdown_reports_a_panicked_worker() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        // The fake worker never receives, so close the channel; otherwise the
        // Drop impl's Shutdown send could park on a full queue.
        drop(rx);
        let join = std::thread::spawn(|| panic!("simulated worker death"));
        let mut handle = WorkerHandle {
            tx,
            join: Some(join),
            profile_signal: Arc::new(ProfileSignal::default()),
        };
        let reason = handle.shutdown_panic().expect("the join panic is reported");
        assert!(
            reason.contains("simulated worker death"),
            "the joined panic must be logged with its reason: {reason}"
        );
    }

    #[test]
    fn a_failed_resend_keeps_the_session_claimed_and_stop_still_exits() {
        let apply_writes = Arc::new(Mutex::new(Vec::new()));
        let exit = Recorder::default();
        let (factory, _calls) = queued_factory(vec![
            Ok(Box::new(FailingOnce::new(Arc::clone(&apply_writes), 20))),
            Err(TransportError::Io("reopen refused".into())),
            Ok(Box::new(exit.clone())),
        ]);
        let (mut worker, events, signal) = spawn_worker_with_signal(factory).unwrap();
        k95_colour(&worker, "control", Rgb::RED, Vec::new());
        assert!(next_event(&events).ok);
        signal.press();
        let failed = next_event(&events);
        assert!(!failed.ok);
        assert_eq!(
            failed.k95_active, None,
            "the failed resend must not emit Some(false): the session is still claimed"
        );

        worker.sender().send(Command::K95Stop).unwrap();
        let stopped = next_event(&events);
        assert!(stopped.ok, "{}", stopped.message);
        assert_eq!(stopped.k95_active, Some(false));
        assert_eq!(
            exit.writes.lock().unwrap().len(),
            3,
            "Stop must still write the three exit packets after a failed resend"
        );
        worker.shutdown();
    }

    #[test]
    fn a_second_colour_in_one_session_writes_only_the_twelve_colour_packets() {
        let recorder = Recorder::default();
        let (mut worker, events) = spawn_worker_with(factory(recorder.clone())).unwrap();
        k95_colour(&worker, "control", Rgb::RED, Vec::new());
        assert!(next_event(&events).ok);
        assert_eq!(recorder.writes.lock().unwrap().len(), 20);

        k95_colour(&worker, "control", Rgb::BLUE, Vec::new());
        assert!(next_event(&events).ok);
        let writes = recorder.writes.lock().unwrap();
        assert_eq!(
            writes.len(),
            32,
            "the second colour must add exactly twelve packets, not another entry plan"
        );
        assert_eq!(
            writes[20..],
            k95::encode_static_color(Rgb::BLUE)[..],
            "the re-colour must be only the static colour burst"
        );
        drop(writes);
        worker.shutdown();
    }

    #[test]
    fn a_queued_scan_start_is_serviced_without_sleeping_or_joining() {
        let recorder = Recorder::default();
        let factory = factory(recorder.clone());
        let (tx, _events) = std::sync::mpsc::channel();
        let launch = ScanLaunch {
            control_path: "control".into(),
            candidates: Vec::new(),
            stop: Arc::new(AtomicBool::new(false)),
            signal: Arc::new(BrightnessSignal::default()),
            profile_signal: Arc::new(ProfileSignal::default()),
            actions: None,
            heartbeat: Arc::new(RemapHeartbeat::new()),
            handoff: Arc::new(ScanHandoff::default()),
        };
        let mut pending = Some(PendingScan {
            not_before: Instant::now() + Duration::from_millis(500),
            settle_on_reap: false,
            launch,
        });
        let mut scan_stop = None;
        let mut scan_join = None;
        let handoff = ScanHandoff::default();
        let mut running_path = None;

        let started = Instant::now();
        service_pending_scan(
            &mut pending,
            &mut scan_stop,
            &mut scan_join,
            &handoff,
            &mut running_path,
            &factory,
            &tx,
        );
        assert!(pending.is_some(), "the deadline has not arrived");
        assert!(
            scan_join.is_none(),
            "no thread may start before the settle ends"
        );
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "servicing a queued start must not sleep on the worker thread"
        );

        pending.as_mut().unwrap().not_before = Instant::now() - Duration::from_millis(1);
        service_pending_scan(
            &mut pending,
            &mut scan_stop,
            &mut scan_join,
            &handoff,
            &mut running_path,
            &factory,
            &tx,
        );
        assert!(pending.is_none(), "a due start is consumed");
        assert!(scan_join.is_some(), "the due start spawns the scan thread");
        if let Some(stop) = &scan_stop {
            stop.store(true, Ordering::SeqCst);
        }
        if let Some(join) = scan_join.take() {
            let _ = join.join();
        }
    }

    #[test]
    fn a_fast_press_release_press_still_steps_brightness() {
        let mut harness = KeyHarness::default();
        let mut pressed = vec![0u8; k95::MESSAGE_SIZE];
        pressed[0] = crate::gkey::GKEY_REPORT_ID;
        pressed[1 + 71 / 8] = 1 << (71 % 8);
        let mut released = vec![0u8; k95::MESSAGE_SIZE];
        released[0] = crate::gkey::GKEY_REPORT_ID;

        let first = harness.observe(&pressed);
        assert_eq!(first.len(), 1);
        assert!(first[0].brightness_press().is_some());
        // A release immediately followed by another press, inside the 20 ms log
        // window, must not lose the second step. Only the log is rate-limited.
        assert_eq!(harness.observe(&released).len(), 1);
        let second = harness.observe(&pressed);
        assert_eq!(
            second.len(),
            1,
            "the second rising edge must still reach the press signal"
        );
        assert!(second[0].brightness_press().is_some());
    }

    #[test]
    fn a_short_lighting_key_blip_is_rejected_as_chatter() {
        let start = Instant::now();
        let mut harness = KeyHarness::default();
        let mut gate = KeyPressGate::default();
        for event in harness.observe(&lighting_report(true)) {
            gate.record(&event, start);
        }
        for event in harness.observe(&lighting_report(false)) {
            gate.record(&event, start + Duration::from_millis(10));
        }
        assert!(
            gate.poll(start + Duration::from_secs(1)).is_empty(),
            "a 10 ms down/up blip must never become a brightness press"
        );
    }

    #[test]
    fn a_genuine_press_needs_a_quiet_release_before_the_next_press() {
        let start = Instant::now();
        let mut harness = KeyHarness::default();
        let mut gate = KeyPressGate::default();

        for event in harness.observe(&lighting_report(true)) {
            gate.record(&event, start);
        }
        assert!(
            gate.poll(start + Duration::from_millis(39)).is_empty(),
            "the press must be held for the hold window first"
        );
        let first = gate.poll(start + Duration::from_millis(40));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].identity, BrightnessIdentity::VendorBit(71));
        assert_eq!(first[0].role, KeyRole::Brightness);
        assert_eq!(first[0].decoded_at, start);

        // Holding the bit down must not repeat the press.
        assert!(gate.poll(start + Duration::from_secs(10)).is_empty());

        // Release, then a repeat inside the quiet window: rejected.
        let released = start + Duration::from_secs(10);
        for event in harness.observe(&lighting_report(false)) {
            gate.record(&event, released);
        }
        let fast_press = released + Duration::from_millis(50);
        for event in harness.observe(&lighting_report(true)) {
            gate.record(&event, fast_press);
        }
        assert!(
            gate.poll(fast_press + Duration::from_secs(1)).is_empty(),
            "a repeat inside the quiet release window must be rejected"
        );

        // Release again, wait out the quiet window, then press deliberately.
        for event in harness.observe(&lighting_report(false)) {
            gate.record(&event, fast_press + Duration::from_millis(10));
        }
        let deliberate = fast_press + Duration::from_millis(10) + KEY_RELEASE_QUIET;
        for event in harness.observe(&lighting_report(true)) {
            gate.record(&event, deliberate);
        }
        let second = gate.poll(deliberate + KEY_PRESS_HOLD_MIN);
        assert_eq!(second.len(), 1, "a deliberate press must still work");
    }

    #[test]
    fn a_repeating_lighting_key_stream_never_cycles_the_colour_to_off() {
        // Reproduce the live log's failure shape: `0x03` bit 71 toggles in a
        // repeating stream for 12 s while the app is supposed to be idle.
        // Before the gate every rising edge stepped the five-level cycle,
        // hitting Off (black) over and over; now the whole stream counts as at
        // most one genuine press and never reaches Off.
        let start = Instant::now();
        let mut harness = KeyHarness::default();
        let mut gate = KeyPressGate::default();
        let mut controller = BrightnessController::new(Rgb::new(64, 244, 41));
        let mut accepted = 0usize;
        let mut saw_off = false;
        let mut last_state: Option<bool> = None;

        for tick in 0..1_200u64 {
            let now = start + Duration::from_millis(tick * 10);
            let pressed = (tick % 7) < 5;
            if last_state != Some(pressed) {
                last_state = Some(pressed);
                for event in harness.observe(&lighting_report(pressed)) {
                    gate.record(&event, now);
                }
            }
            for _press in gate.poll(now) {
                accepted += 1;
                controller.advance();
                if controller.level() == BrightnessLevel::Off {
                    saw_off = true;
                }
            }
        }

        assert_eq!(accepted, 1, "the repeating stream must yield one press");
        assert_eq!(controller.level(), BrightnessLevel::ThreeQuarters);
        assert!(!saw_off, "the colour must never be sent to Off by chatter");
    }

    #[test]
    fn a_press_batch_carries_the_decode_time_and_identity() {
        let signal = BrightnessSignal::default();
        let decoded_at = Instant::now() - Duration::from_millis(5);
        signal.press_at(decoded_at, BrightnessIdentity::VendorBit(71));
        let batch = signal.take_batch();
        assert_eq!(batch.presses, 1);
        assert_eq!(
            batch.identity,
            Some(BrightnessIdentity::VendorBit(71)),
            "the status/log line must be able to name the identity that fired"
        );
        let recorded = batch.decoded_at.expect("the decode stamp is carried");
        assert_eq!(recorded, decoded_at);
        assert!(
            batch.queued_at.expect("the signal stamp is carried") >= recorded,
            "the signal stamp cannot precede the decode stamp"
        );
    }

    #[test]
    fn the_scaled_colour_status_names_both_colours() {
        assert_eq!(
            static_colour_status(Rgb::RED, Rgb::new(128, 0, 0), BrightnessLevel::Half),
            "Static colour #800000 (50% of #ff0000) is active. It stays only while this app \
             runs; onboard save is not offered. Keyboard lighting 50%."
        );
        assert!(
            static_colour_status(Rgb::RED, Rgb::RED, BrightnessLevel::Full)
                .starts_with("Static colour #ff0000 is active.")
        );
    }

    #[test]
    fn the_listener_never_opens_the_workers_control_collection() {
        let paths = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&paths);
        let factory: TransportFactory = Arc::new(move |path: &str| {
            recorded.lock().unwrap().push(path.to_string());
            Ok(Box::new(TimeoutTransport) as Box<dyn Transport>)
        });
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let candidates = vec![
            ScanCandidate {
                path: "control".into(),
                label: "control vendor ffc2:0004".into(),
                declares_report: true,
            },
            ScanCandidate {
                path: "keyboard".into(),
                label: "keyboard 0001:0006".into(),
                declares_report: true,
            },
        ];
        let commands = worker.sender();
        k95_colour(&worker, "control", Rgb::RED, candidates);
        assert!(next_event(&events).ok);
        commands.send(Command::K95LightingStatus).unwrap();
        let status = next_event(&events);
        assert!(status.ok, "{}", status.message);
        assert!(status.message.contains("is reading"), "{}", status.message);

        let paths = paths.lock().unwrap().clone();
        assert_eq!(
            paths
                .iter()
                .filter(|path| path.as_str() == "control")
                .count(),
            1,
            "only the worker may open its control collection: {paths:?}"
        );
        assert!(paths.iter().any(|path| path == "keyboard"));
        commands.send(Command::K95LightingSettle).unwrap();
        assert!(next_event(&events).ok);
        worker.shutdown();
    }

    #[test]
    fn a_listener_that_cannot_read_reports_input_monitoring() {
        let factory: TransportFactory = Arc::new(|path: &str| {
            if path == "control" {
                Ok(Box::new(Recorder::default()) as Box<dyn Transport>)
            } else {
                Err(TransportError::AccessDenied)
            }
        });
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        k95_colour(&worker, "control", Rgb::RED, k95_keyboard_candidate());
        assert!(next_event(&events).ok);
        let event = next_event(&events);
        assert_eq!(
            event.gkey,
            Some(GkeyState::InputMonitoringRequired),
            "{}",
            event.message
        );
        assert!(
            event.message.contains("Input") || event.message.contains("readable"),
            "{}",
            event.message
        );
        worker.shutdown();
    }

    #[test]
    fn a_candidate_open_aborts_when_the_scan_is_stopped() {
        let calls = Arc::new(Mutex::new(0usize));
        let counted = Arc::clone(&calls);
        let factory: TransportFactory = Arc::new(move |_path| {
            *counted.lock().unwrap() += 1;
            Err(TransportError::Busy)
        });
        let stop = AtomicBool::new(true);
        let mut log = |_message: &str| {};
        match open_candidate(&factory, "keyboard", "scan", "keyboard", &stop, &mut log) {
            CandidateOpen::Stopped => {}
            _ => panic!("a stopped scan must not open another candidate"),
        }
        assert_eq!(
            *calls.lock().unwrap(),
            0,
            "the stop flag is checked before the first open"
        );

        // Stop set during the retry loop also aborts before the next backoff.
        let stop = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(Mutex::new(0usize));
        let counted = Arc::clone(&calls);
        let stopper = Arc::clone(&stop);
        let factory: TransportFactory = Arc::new(move |_path| {
            *counted.lock().unwrap() += 1;
            stopper.store(true, Ordering::SeqCst);
            Err(TransportError::Busy)
        });
        match open_candidate(&factory, "keyboard", "scan", "keyboard", &stop, &mut log) {
            CandidateOpen::Stopped => {}
            _ => panic!("the retry loop must notice the stop flag"),
        }
        assert_eq!(*calls.lock().unwrap(), 1);
    }

    // ── second review pass ─────────────────────────────────────────────────

    #[test]
    fn a_scan_start_is_serviced_with_no_lighting_session() {
        let device = SharedDevice::default();
        let shared = device.clone();
        let factory: TransportFactory =
            Arc::new(move |_path| Ok(Box::new(shared.clone()) as Box<dyn Transport>));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let commands = worker.sender();

        // No K95Color ever runs, so brightness stays None the whole time.
        commands
            .send(Command::K95ScanStart {
                control_path: "control".into(),
                candidates: k95_keyboard_candidate(),
                heartbeat: Arc::new(RemapHeartbeat::new()),
            })
            .unwrap();
        assert_eq!(
            next_event(&events).gkey,
            Some(GkeyState::ScanStarted),
            "the first scan must start without a lighting session"
        );
        commands.send(Command::K95ScanStop).unwrap();
        assert_eq!(
            next_event(&events).gkey,
            Some(GkeyState::ScanStopped),
            "the scan must stop before the retry"
        );

        // The no-session poll used to skip service_pending_scan entirely, so
        // this start was queued forever.
        commands
            .send(Command::K95ScanStart {
                control_path: "control".into(),
                candidates: k95_keyboard_candidate(),
                heartbeat: Arc::new(RemapHeartbeat::new()),
            })
            .unwrap();
        let restarted = next_event(&events);
        assert_eq!(
            restarted.gkey,
            Some(GkeyState::ScanStarted),
            "a queued scan start must be serviced with brightness == None: {}",
            restarted.message
        );
        worker.shutdown();
    }

    #[test]
    fn a_claim_survives_a_reopen_and_a_first_packet_failure() {
        let old = Recorder::default();
        let new_writes = Arc::new(Mutex::new(Vec::new()));
        let exit = Recorder::default();
        let (factory, _calls) = queued_factory(vec![
            Ok(Box::new(old.clone())),
            Ok(Box::new(FailAfter::new(Arc::clone(&new_writes), 0))),
            Ok(Box::new(exit.clone())),
        ]);
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        k95_colour(&worker, "old", Rgb::RED, Vec::new());
        assert!(next_event(&events).ok);

        // The path changes; the new handle accepts nothing. The claim must
        // survive because the old session may still be latched.
        k95_colour(&worker, "new", Rgb::BLUE, Vec::new());
        let failed = next_event(&events);
        assert!(!failed.ok, "{}", failed.message);
        assert_eq!(
            failed.k95_active,
            Some(true),
            "the claim must follow the reopened path, not vanish"
        );

        worker.sender().send(Command::K95Stop).unwrap();
        let stopped = next_event(&events);
        assert!(stopped.ok, "{}", stopped.message);
        assert_eq!(stopped.k95_active, Some(false));
        assert_eq!(
            exit.writes.lock().unwrap().len(),
            3,
            "Stop must reopen the transferred claim and send the exit"
        );
        worker.shutdown();
    }

    #[test]
    fn a_busy_listener_does_not_claim_input_monitoring() {
        let opens = Arc::new(Mutex::new(0usize));
        let counted = Arc::clone(&opens);
        let factory: TransportFactory = Arc::new(move |path: &str| {
            if path == "control" {
                return Ok(Box::new(Recorder::default()) as Box<dyn Transport>);
            }
            *counted.lock().unwrap() += 1;
            Err(TransportError::Busy)
        });
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        k95_colour(&worker, "control", Rgb::RED, k95_keyboard_candidate());
        assert!(next_event(&events).ok);

        let event = next_event(&events);
        assert_eq!(
            event.gkey, None,
            "a transient Busy must never be reported as Input Monitoring: {}",
            event.message
        );
        assert!(
            event.message.contains("busy"),
            "the lighting-only event must say the collection was busy: {}",
            event.message
        );
        assert!(
            *opens.lock().unwrap() >= CANDIDATE_OPEN_ATTEMPTS,
            "the listener must use the scan's bounded open retries"
        );

        // The status handshake is a lighting result, not a remap blocker.
        worker.sender().send(Command::K95LightingStatus).unwrap();
        let status = next_event(&events);
        assert!(!status.ok, "{}", status.message);
        assert!(
            !status.message.contains("Input Monitoring"),
            "the status must not invent a missing grant: {}",
            status.message
        );
        worker.shutdown();
    }

    #[test]
    fn a_failed_apply_does_not_break_a_running_scan() {
        let lighting_writes = Arc::new(Mutex::new(Vec::new()));
        let scan = Recorder::default();
        let scan_recorder = scan.clone();
        let lighting_log = Arc::clone(&lighting_writes);
        let factory: TransportFactory = Arc::new(move |path: &str| match path {
            "scan-control" => Ok(Box::new(scan_recorder.clone()) as Box<dyn Transport>),
            "keyboard" => Ok(Box::new(TimeoutTransport) as Box<dyn Transport>),
            "lighting" => {
                Ok(Box::new(FailingOnce::new(Arc::clone(&lighting_log), 9)) as Box<dyn Transport>)
            }
            _ => Err(TransportError::Io("unexpected path".into())),
        });
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let commands = worker.sender();
        commands
            .send(Command::K95ScanStart {
                control_path: "scan-control".into(),
                candidates: k95_keyboard_candidate(),
                heartbeat: Arc::new(RemapHeartbeat::new()),
            })
            .unwrap();
        assert_eq!(next_event(&events).gkey, Some(GkeyState::ScanStarted));

        // The lighting apply fails at packet 9 while the scan owns input.
        k95_colour(&worker, "lighting", Rgb::RED, Vec::new());
        let failed = next_event(&events);
        assert!(!failed.ok, "{}", failed.message);
        let writes = lighting_writes.lock().unwrap();
        assert_eq!(writes.len(), 10, "nine packets plus a lighting-only exit");
        assert_eq!(
            writes[9].payload[..6],
            [0x07, 0x05, 0x01, 0x00, 0x03, 0x00],
            "the recovery must restore hardware lighting"
        );
        assert!(
            writes
                .iter()
                .all(|report| !report.payload.starts_with(&[0x07, 0x04, 0x01])),
            "a failed lighting apply must never send the input-mode exit under a live scan"
        );
        drop(writes);

        // The scan is still alive; stop it cleanly.
        commands.send(Command::K95ScanStop).unwrap();
        let stopped = next_event(&events);
        assert_eq!(
            stopped.gkey,
            Some(GkeyState::ScanStopped),
            "{}",
            stopped.message
        );
        worker.shutdown();
    }

    #[test]
    fn a_second_listener_death_is_not_respawned_and_a_recolour_resets_it() {
        let opens = Arc::new(Mutex::new(0usize));
        let counted = Arc::clone(&opens);
        let factory: TransportFactory = Arc::new(move |path: &str| {
            if path == "control" {
                return Ok(Box::new(Recorder::default()) as Box<dyn Transport>);
            }
            *counted.lock().unwrap() += 1;
            Ok(Box::new(FailingReader) as Box<dyn Transport>)
        });
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        k95_colour(&worker, "control", Rgb::RED, k95_keyboard_candidate());
        assert!(next_event(&events).ok);

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut gave_up = false;
        while Instant::now() < deadline {
            if let Ok(event) = events.recv_timeout(Duration::from_millis(100))
                && event.message.contains("keeps stopping")
            {
                gave_up = true;
                break;
            }
        }
        assert!(gave_up, "the worker must say it gave up on the listener");
        let settled = *opens.lock().unwrap();
        assert_eq!(settled, 2, "one respawn, then give up");
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(
            *opens.lock().unwrap(),
            settled,
            "a given-up listener must not be respawned by the next poll"
        );

        // A new colour resets the budget and tries again.
        k95_colour(&worker, "control", Rgb::BLUE, k95_keyboard_candidate());
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && *opens.lock().unwrap() <= settled {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            *opens.lock().unwrap() > settled,
            "a recolour must reset the listener budget"
        );
        worker.shutdown();
    }

    #[test]
    fn a_panic_in_the_post_command_block_still_sends_the_exit() {
        let recorder = Recorder::default();
        let (mut worker, events) = spawn_worker_with(factory(recorder.clone())).unwrap();
        k95_colour(&worker, "control", Rgb::RED, Vec::new());
        assert!(next_event(&events).ok);

        worker.sender().send(Command::TestPanicPost).unwrap();
        let terminal = next_event(&events);
        assert!(!terminal.ok, "{}", terminal.message);
        assert!(
            terminal.message.contains("post-command panic"),
            "{}",
            terminal.message
        );
        let writes = recorder.writes.lock().unwrap();
        assert_eq!(writes.len(), 23, "apply plus the panic-path exit");
        assert_eq!(
            writes[20].payload[..6],
            [0x07, 0x05, 0x01, 0x00, 0x03, 0x00]
        );
        assert_eq!(writes[21].payload[..3], [0x07, 0x04, 0x01]);
        assert_eq!(writes[22].payload[..3], [0x07, 0x04, 0x01]);
        drop(writes);
        assert!(worker.shutdown_panic().is_none());
    }

    #[test]
    fn a_failed_exit_after_a_panic_keeps_the_claim() {
        let factory: TransportFactory =
            Arc::new(|_path| Ok(Box::new(PanicWrite) as Box<dyn Transport>));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        k95_colour(&worker, "control", Rgb::RED, Vec::new());
        let terminal = next_event(&events);
        assert!(!terminal.ok, "{}", terminal.message);
        assert_eq!(
            terminal.k95_active,
            Some(true),
            "a failed exit after a panic must keep the lighting claim"
        );
        // The worker is terminal, and its cleanup must survive the panicking
        // transport instead of unwinding the join.
        assert!(worker.shutdown_panic().is_none());
    }

    #[test]
    fn a_failed_colour_apply_keeps_the_claim_when_the_exit_fails() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let exit = Recorder::default();
        let (factory, _calls) = queued_factory(vec![
            Ok(Box::new(FailAfter::new(Arc::clone(&writes), 9))),
            Ok(Box::new(exit.clone())),
        ]);
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        k95_colour(&worker, "control", Rgb::RED, Vec::new());
        let failed = next_event(&events);
        assert!(!failed.ok, "{}", failed.message);
        assert_eq!(
            failed.k95_active,
            Some(true),
            "the exit failed, so the claim must stay"
        );

        worker.sender().send(Command::K95Stop).unwrap();
        let stopped = next_event(&events);
        assert!(stopped.ok, "{}", stopped.message);
        assert_eq!(stopped.k95_active, Some(false));
        assert_eq!(exit.writes.lock().unwrap().len(), 3);
        worker.shutdown();
    }

    #[test]
    fn an_inner_led_claim_does_not_release_the_outer_one() {
        let signal = BrightnessSignal::default();
        let outer = signal.claim_led_write();
        {
            let inner = signal.claim_led_write();
            drop(inner);
        }
        assert!(
            signal.led_write_in_progress(),
            "dropping the inner claim must not release the outer burst"
        );
        drop(outer);
        assert!(!signal.led_write_in_progress());
    }

    #[test]
    fn a_failed_exit_is_retried_by_the_next_stop() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let exit = Recorder::default();
        let (factory, _calls) = queued_factory(vec![
            Ok(Box::new(FailAfter::new(Arc::clone(&writes), 20))),
            Ok(Box::new(exit.clone())),
        ]);
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        k95_colour(&worker, "control", Rgb::RED, Vec::new());
        assert!(next_event(&events).ok);

        worker.sender().send(Command::K95Stop).unwrap();
        let first = next_event(&events);
        assert!(!first.ok, "{}", first.message);
        assert_eq!(first.k95_active, Some(true));

        worker.sender().send(Command::K95Stop).unwrap();
        let second = next_event(&events);
        assert!(second.ok, "{}", second.message);
        assert_eq!(second.k95_active, Some(false));
        assert_eq!(
            exit.writes.lock().unwrap().len(),
            3,
            "the retry must reopen the claim and send the exit"
        );
        worker.shutdown();
    }

    // ── delta review pass ─────────────────────────────────────────────────

    #[test]
    fn a_colour_command_does_not_block_on_the_listener_handshake() {
        let block = Arc::new(AtomicBool::new(true));
        let thread_block = Arc::clone(&block);
        let factory: TransportFactory = Arc::new(move |path: &str| {
            if path == "control" {
                return Ok(Box::new(Recorder::default()) as Box<dyn Transport>);
            }
            // This listener never reports ready while the flag is set. The old
            // synchronous wait_ready would park the only writer for 2 s.
            while thread_block.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(Box::new(TimeoutTransport) as Box<dyn Transport>)
        });
        let (mut worker, events, signal) = spawn_worker_with_signal(factory).unwrap();

        let sent = Instant::now();
        k95_colour(&worker, "control", Rgb::RED, k95_keyboard_candidate());
        let applied = next_event(&events);
        assert!(applied.ok, "{}", applied.message);
        assert!(
            sent.elapsed() < Duration::from_millis(600),
            "the colour command must not wait on the listener handshake: {:?}",
            sent.elapsed()
        );

        let pressed = Instant::now();
        signal.press();
        let brightness = next_event(&events);
        assert!(brightness.ok, "{}", brightness.message);
        assert!(
            pressed.elapsed() < Duration::from_millis(500),
            "a brightness press must still be served while setup is pending: {:?}",
            pressed.elapsed()
        );

        block.store(false, Ordering::SeqCst);
        worker.shutdown();
    }

    #[test]
    fn a_pending_scan_keeps_the_colour_listener_from_starting() {
        let keyboard_opens = Arc::new(Mutex::new(0usize));
        let opened = Arc::clone(&keyboard_opens);
        let factory: TransportFactory = Arc::new(move |path: &str| match path {
            "control" | "scan-control" => Ok(Box::new(Recorder::default()) as Box<dyn Transport>),
            "keyboard" => {
                *opened.lock().unwrap() += 1;
                Ok(Box::new(TimeoutTransport) as Box<dyn Transport>)
            }
            "scan-keyboard" => Ok(Box::new(TimeoutTransport) as Box<dyn Transport>),
            _ => Err(TransportError::Io("unexpected path".into())),
        });
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        let commands = worker.sender();
        // Lighting-only events (listener reading) may interleave with the
        // G-key lifecycle; scan for the state under test.
        let next_gkey = |events: &Receiver<Event>| loop {
            let event = next_event(events);
            if event.gkey.is_some() {
                return event;
            }
        };
        let scan_candidates = vec![ScanCandidate {
            path: "scan-keyboard".into(),
            label: "scan keyboard".into(),
            declares_report: true,
        }];

        k95_colour(&worker, "control", Rgb::RED, k95_keyboard_candidate());
        assert!(next_event(&events).ok);
        // The explicit handshake proves the colour listener opened.
        commands.send(Command::K95LightingStatus).unwrap();
        assert!(next_event(&events).ok);
        assert_eq!(*keyboard_opens.lock().unwrap(), 1);

        commands
            .send(Command::K95ScanStart {
                control_path: "scan-control".into(),
                candidates: scan_candidates.clone(),
                heartbeat: Arc::new(RemapHeartbeat::new()),
            })
            .unwrap();
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStarted));

        // Stop and immediately queue a replacement, so it waits out the settle
        // with pending_scan set. No colour listener may slip into that window.
        commands.send(Command::K95ScanStop).unwrap();
        commands
            .send(Command::K95ScanStart {
                control_path: "scan-control".into(),
                candidates: scan_candidates,
                heartbeat: Arc::new(RemapHeartbeat::new()),
            })
            .unwrap();
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStopped));
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStarted));
        assert_eq!(
            *keyboard_opens.lock().unwrap(),
            1,
            "a pending scan must keep the colour listener from opening a second reader"
        );

        commands.send(Command::K95ScanStop).unwrap();
        assert_eq!(next_gkey(&events).gkey, Some(GkeyState::ScanStopped));
        worker.shutdown();
    }

    #[test]
    fn a_partial_exit_after_the_lighting_packet_clears_the_claim() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let transport = FailingOnce::new(Arc::clone(&writes), 21);
        let factory: TransportFactory =
            Arc::new(move |_path| Ok(Box::new(transport.clone()) as Box<dyn Transport>));
        let (mut worker, events) = spawn_worker_with(factory).unwrap();
        k95_colour(&worker, "control", Rgb::RED, Vec::new());
        assert!(next_event(&events).ok);
        assert_eq!(writes.lock().unwrap().len(), 20);

        // Exit packet 0 (`07 05 01`) is accepted; the first routing packet
        // fails. Onboard lighting is back, so STOP must disappear.
        worker.sender().send(Command::K95Stop).unwrap();
        let failed = next_event(&events);
        assert!(!failed.ok, "{}", failed.message);
        assert_eq!(
            failed.k95_active,
            Some(false),
            "a restored lighting packet ends the claim even if routing failed"
        );
        assert!(
            failed.message.contains("partially failed"),
            "{}",
            failed.message
        );
        assert_eq!(writes.lock().unwrap().len(), 21);

        worker.sender().send(Command::K95Stop).unwrap();
        let again = next_event(&events);
        assert!(again.ok, "{}", again.message);
        assert!(
            again.message.contains("No software lighting session"),
            "{}",
            again.message
        );
        worker.shutdown();
    }
}
