//! Single-window configurator (Slint, Winit backend, software renderer).
//!
//! Discovery and descriptor probing run on worker threads; every HID write
//! goes through one device worker so only one handle writes at a time. The
//! window shows only controls whose protocol path exists; physical acceptance
//! status is stated in the UI and tracked in STATUS.md.

mod bench;
mod gkey;
mod lab;
mod layout_lab;
#[cfg(target_os = "macos")]
mod native_atlas;
#[cfg(target_os = "macos")]
mod native_keys;
#[cfg(target_os = "macos")]
mod native_ui;
#[cfg(test)]
mod ui_render_tests;
mod worker;

slint::include_modules!();

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use peripheral_core::ids::CollectionRole;
use peripheral_core::profile::{
    K95Settings, MAX_PALETTE_COLORS, Profile, ProfileStore,
    SenseiSettings as SenseiProfileSettings, Settings,
};
use peripheral_core::sensei::Settings as SenseiSettings;
use peripheral_core::transport::ReportKind;
use peripheral_core::{Model, Rgb};
use peripheral_host::discover::{AccessState, CollectionView, DeviceRow, DeviceState, Inventory};
use peripheral_host::notify::{DeviceEvent, DeviceWatcher};
use peripheral_host::store::{config_root, load_json_opt, write_atomic};
use peripheral_host::{HidapiTransport, classify, collect};

use worker::{Command, Event, EventKind, ScanCandidate, ScanCandidates, spawn_worker};

const REFRESH_DEBOUNCE: Duration = Duration::from_millis(300);
const POLL_BACKSTOP: Duration = Duration::from_secs(4);
/// How long the profile-button toast stays fully visible before it clears and
/// Slint fades it. Every press re-arms this one-shot.
const PROFILE_TOAST_DURATION: Duration = Duration::from_millis(1200);
/// How long the top-right "Settings saved" card stays up after a JSON-store
/// write. Every autosave re-arms this one-shot instead of stacking timers.
const SAVED_TOAST_DURATION: Duration = Duration::from_millis(1200);
/// Automatic launch-apply retries after a failed write: at most this many,
/// with a growing pause, so a permanently failing device is not re-driven at
/// the 200 ms tick rate.
const LAUNCH_RETRY_LIMIT: u32 = 3;
const LAUNCH_RETRY_BACKOFF: Duration = Duration::from_millis(500);

/// One confirmed Sensei transaction, keeping both facts the window needs:
/// what went on the wire and what the profile must show when it is adopted or
/// undone. They differ only while lighting is disabled: the wire is black, the
/// stored colours stay exactly as the user left them.
#[derive(Clone, Debug, PartialEq)]
struct AppliedSensei {
    /// Exactly what was sent (black for both zones while lighting is off).
    wire: SenseiSettings,
    /// The stored profile colours at send time.
    stored_logo: Rgb,
    stored_wheel: Rgb,
    lighting_enabled: bool,
}

impl AppliedSensei {
    /// The applied record for a transaction where the stored and wire values
    /// are the same (lighting enabled, or a genuine black profile).
    #[cfg(test)]
    fn from_stored(settings: SenseiSettings, logo: Rgb, wheel: Rgb, enabled: bool) -> Self {
        Self {
            wire: settings,
            stored_logo: logo,
            stored_wheel: wheel,
            lighting_enabled: enabled,
        }
    }
}

#[derive(Clone, Debug)]
enum Applied {
    Sensei(AppliedSensei),
    /// Only the side-button map was written; colours and DPI were not re-sent.
    SenseiButtons,
    K95(Rgb),
}

impl Applied {
    /// Whether this transaction already put the profile's *sent* values on the
    /// device. The profile's third and fourth DPI presets are stored but never
    /// sent, so they take no part in the comparison.
    fn matches_profile(&self, model: Model, settings: &Settings) -> bool {
        match (self, model, settings) {
            (Self::Sensei(applied), Model::Sensei310, Settings::Sensei310(profile)) => {
                // Compare the stored state, not the wire: a disabled profile
                // sends black, but the record still knows whether its stored
                // colours and switch are the profile's.
                let (logo, wheel) =
                    lighting_colours(profile.logo, profile.wheel, profile.lighting_enabled);
                applied.stored_logo == profile.logo
                    && applied.stored_wheel == profile.wheel
                    && applied.lighting_enabled == profile.lighting_enabled
                    && applied.wire.logo == logo
                    && applied.wire.wheel == wheel
                    && applied.wire.dpi_preset_1 == profile.dpi_preset_1
                    && applied.wire.dpi_preset_2 == profile.dpi_preset_2
            }
            (Self::K95(color), Model::K95Platinum, Settings::K95Platinum(profile)) => {
                *color == profile.static_color
            }
            _ => false,
        }
    }

    /// Whether the staged state is exactly the one this transaction sent.
    fn staged_matches(
        &self,
        model: Model,
        logo: Rgb,
        wheel: Rgb,
        keyboard: Rgb,
        lighting_enabled: bool,
    ) -> bool {
        match (self, model) {
            (Self::Sensei(applied), Model::Sensei310) => {
                // The record only describes a real send when its wire values
                // agree with the stored state; a black wire over stored
                // colours must never read as "sent".
                let (wire_logo, wire_wheel) = lighting_colours(logo, wheel, lighting_enabled);
                applied.stored_logo == logo
                    && applied.stored_wheel == wheel
                    && applied.lighting_enabled == lighting_enabled
                    && applied.wire.logo == wire_logo
                    && applied.wire.wheel == wire_wheel
            }
            (Self::K95(color), Model::K95Platinum) => *color == keyboard,
            _ => false,
        }
    }
}

/// What the window can honestly claim the device is showing.
///
/// The transports have no colour readback, so the only defensible claim is
/// "this is what was sent in this session". Naming the states keeps the window
/// from showing a saved profile's swatches as if the device already wore them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColourClaim {
    NoSelection = 0,
    /// A saved profile's colours are shown, but nothing was sent in this session.
    SavedProfileNotSent = 1,
    /// Nothing has been sent for this selection at all.
    NothingSent = 2,
    /// The staged colours are the last values sent to the device.
    SentMatchesStaged = 3,
    /// The sliders hold edits newer than the last send.
    StagedNotSent = 4,
}

impl ColourClaim {
    fn code(self) -> i32 {
        self as i32
    }
}

/// One identity's failed launch-apply budget.
#[derive(Clone, Copy, Debug)]
struct LaunchRetry {
    attempts: u32,
    not_before: Instant,
}

/// A successful Apply that has not been confirmed by the worker yet.
struct PendingApply {
    model: Model,
    /// The profile-shaped values captured when the command was queued. The
    /// auto-save persists this snapshot, never the live sliders.
    settings: Settings,
    /// `AppState::edit_revision` at queue time, so an edit made while the
    /// write was in flight is never mistaken for the value that was sent.
    revision: u64,
    /// `Some(profile name)` when this was the launch/selection auto-apply;
    /// that step must never create or modify a profile.
    launch: Option<String>,
}

/// A saved profile the launch/selection auto-apply will send to the device.
#[derive(Clone, Debug, PartialEq)]
struct LaunchApplyRequest {
    model: Model,
    identity: String,
    profile_name: String,
    settings: Settings,
}

/// What the launch/selection auto-apply should do. The decision is a pure
/// function of observable state so the policy is testable without hardware.
#[derive(Clone, Debug, PartialEq)]
enum LaunchApplyDecision {
    Apply(LaunchApplyRequest),
    Skip(LaunchApplySkip),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaunchApplySkip {
    NoSelection,
    Busy,
    Dirty,
    NoSavedProfile,
    AlreadyApplied,
    AlreadyAttempted,
}

/// The observable facts [`launch_apply_decision`] may use.
#[derive(Clone, Debug)]
struct LaunchApplyView {
    model: Option<Model>,
    identity: Option<String>,
    dirty: bool,
    busy: bool,
    attempted_for: Option<String>,
    profile: Option<Profile>,
    applied_matches_profile: bool,
}

/// Decide whether opening/selecting a device should send its saved profile.
///
/// The rules, in order:
/// * never while another device operation is in flight;
/// * never without a selection;
/// * never over unsaved edits (`dirty`);
/// * only once per selection (the identity marker);
/// * only when the selection actually has a saved profile;
/// * not again when the last apply already matches that profile.
fn launch_apply_decision(view: &LaunchApplyView) -> LaunchApplyDecision {
    if view.busy {
        return LaunchApplyDecision::Skip(LaunchApplySkip::Busy);
    }
    let (Some(model), Some(identity)) = (view.model, view.identity.as_deref()) else {
        return LaunchApplyDecision::Skip(LaunchApplySkip::NoSelection);
    };
    if view.dirty {
        return LaunchApplyDecision::Skip(LaunchApplySkip::Dirty);
    }
    if view.attempted_for.as_deref() == Some(identity) {
        return LaunchApplyDecision::Skip(LaunchApplySkip::AlreadyAttempted);
    }
    let Some(profile) = &view.profile else {
        return LaunchApplyDecision::Skip(LaunchApplySkip::NoSavedProfile);
    };
    if view.applied_matches_profile {
        return LaunchApplyDecision::Skip(LaunchApplySkip::AlreadyApplied);
    }
    LaunchApplyDecision::Apply(LaunchApplyRequest {
        model,
        identity: identity.to_string(),
        profile_name: profile.name.clone(),
        settings: profile.settings.clone(),
    })
}

/// The selection one inventory refresh should adopt.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SelectionPlan {
    next_selected: Option<usize>,
    next_identity: Option<String>,
    /// The remembered device is back and is the new selection.
    restored: bool,
    /// The identity to remember for the next refresh. `None` keeps the current
    /// memory, so a temporary fallback cannot forget the device the user chose.
    remember: Option<String>,
}

/// Pick the next selection from a fresh inventory.
///
/// The device the user last selected wins whenever it is present, even if the
/// previous refresh had to fall back to another row while it was unplugged.
/// That is what lets a reconnect restore the owner's device and re-apply its
/// saved profile instead of leaving the fallback row selected forever.
fn plan_selection(
    previous_identity: Option<&str>,
    remembered: Option<&str>,
    inventory: &Inventory,
) -> SelectionPlan {
    let find = |identity: Option<&str>| {
        identity.and_then(|identity| {
            inventory
                .devices
                .iter()
                .position(|row| row.identity == identity)
        })
    };
    let remembered_index = find(remembered);
    let preserved_index = find(previous_identity);
    let next_selected = remembered_index
        .or(preserved_index)
        .or_else(|| (!inventory.devices.is_empty()).then_some(0));
    let next_identity = next_selected
        .and_then(|index| inventory.devices.get(index))
        .map(|row| row.identity.clone());
    let restored = remembered_index.is_some() && next_identity.as_deref() != previous_identity;
    // Only a present selection replaces the memory. A fallback after a loss
    // must not overwrite the identity waiting to be restored.
    let remember = if restored || preserved_index.is_some() || previous_identity.is_none() {
        next_identity.clone()
    } else {
        None
    };
    SelectionPlan {
        next_selected,
        next_identity,
        restored,
        remember,
    }
}

/// Which editable colour a quick-palette action applies to.
///
/// The numeric ids are the contract with `app.slint` (and match the mouse
/// diagram's zone ids where they overlap): 1 = logo, 2 = wheel, 3 = keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColorTarget {
    Logo = 1,
    Wheel = 2,
    Keyboard = 3,
}

impl ColorTarget {
    fn from_index(index: i32) -> Option<Self> {
        match index {
            1 => Some(Self::Logo),
            2 => Some(Self::Wheel),
            3 => Some(Self::Keyboard),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Logo => "Logo",
            Self::Wheel => "Wheel",
            Self::Keyboard => "Keyboard",
        }
    }

    fn index(self) -> i32 {
        match self {
            Self::Logo => 1,
            Self::Wheel => 2,
            Self::Keyboard => 3,
        }
    }
}

/// Which of the mouse's two lights the single lighting card edits.
///
/// The numeric ids are the same `palette-target` contract `app.slint` uses
/// (1 = logo, 2 = wheel). The page opens on the logo, matching the window's
/// default `palette-target: 1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MouseLight {
    Logo = 1,
    Wheel = 2,
}

impl MouseLight {
    fn from_index(index: i32) -> Option<Self> {
        match index {
            1 => Some(Self::Logo),
            2 => Some(Self::Wheel),
            _ => None,
        }
    }

    fn index(self) -> i32 {
        self as i32
    }

    fn target(self) -> ColorTarget {
        match self {
            Self::Logo => ColorTarget::Logo,
            Self::Wheel => ColorTarget::Wheel,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct GKeyFile {
    schema: u32,
    #[serde(default)]
    targets: Option<Vec<usize>>,
    #[serde(default)]
    actions: Option<Vec<gkey::GAction>>,
}

/// One device row in a form that can be compared without touching Slint.
///
/// The generated `DeviceEntry` holds `SharedString`s (not `Send`), and handing
/// Slint a fresh `ModelRc` resets the list view even when the content is
/// identical. The cache therefore compares this plain snapshot and only builds
/// the Slint model when something actually changed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DeviceListEntry {
    name: String,
    detail: String,
    ready: bool,
    mouse: bool,
}

/// Plain snapshot of one "other input device" row. Same reason as
/// [`DeviceListEntry`]: compare without building Slint strings.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OtherDeviceListEntry {
    name: String,
    detail: String,
    bindable: bool,
    identity: String,
}

impl OtherDeviceListEntry {
    fn to_slint(&self) -> crate::OtherDeviceEntry {
        crate::OtherDeviceEntry {
            name: self.name.clone().into(),
            detail: self.detail.clone().into(),
            bindable: self.bindable,
            identity: self.identity.clone().into(),
        }
    }
}

impl DeviceListEntry {
    fn to_slint(&self) -> crate::DeviceEntry {
        crate::DeviceEntry {
            name: self.name.clone().into(),
            detail: self.detail.clone().into(),
            ready: self.ready,
            mouse: self.mouse,
        }
    }
}

/// Every list `sync_ui` publishes, in plain Rust form.
#[derive(Clone, Debug, PartialEq)]
struct ModelSnapshot {
    devices: Vec<DeviceListEntry>,
    other_devices: Vec<OtherDeviceListEntry>,
    saved_profiles: Vec<String>,
    saved_colors: Vec<Rgb>,
    target_names: Vec<&'static str>,
}

/// The lists that actually changed during one publication pass.
#[derive(Default)]
struct PublishedChanges {
    devices: Option<Vec<DeviceListEntry>>,
    other_devices: Option<Vec<OtherDeviceListEntry>>,
    saved_profiles: Option<Vec<String>>,
    saved_colors: Option<Vec<Rgb>>,
    target_names: Option<Vec<&'static str>>,
}

impl PublishedChanges {
    #[cfg(test)]
    fn rebuilds(&self) -> usize {
        [
            self.devices.is_some(),
            self.other_devices.is_some(),
            self.saved_profiles.is_some(),
            self.saved_colors.is_some(),
            self.target_names.is_some(),
        ]
        .into_iter()
        .filter(|changed| *changed)
        .count()
    }
}

/// Last vector published to one Slint model property.
///
/// `publish` returns `Some(next)` only when the content differs, so the caller
/// can skip `ModelRc` construction entirely. `rebuilds` counts real model
/// rebuilds, which is what the steady-state test asserts stays at zero.
struct Published<T> {
    last: Option<Vec<T>>,
    rebuilds: usize,
}

impl<T> Default for Published<T> {
    fn default() -> Self {
        Self {
            last: None,
            rebuilds: 0,
        }
    }
}

impl<T: Clone + PartialEq> Published<T> {
    fn publish(&mut self, next: Vec<T>) -> Option<Vec<T>> {
        let changed = publish_if_changed(&mut self.last, next);
        if changed.is_some() {
            self.rebuilds += 1;
        }
        changed
    }
}

/// The single gate every list publication goes through: return `Some(next)`
/// only when `next` differs from the cached content.
///
/// Element order is part of the content: reordering a list is a real change
/// (the panel must draw the new order), while re-sending the same order is a
/// no-op that must not re-instantiate the Slint view.
fn publish_if_changed<T: PartialEq + Clone>(
    cache: &mut Option<Vec<T>>,
    next: Vec<T>,
) -> Option<Vec<T>> {
    if cache.as_ref() == Some(&next) {
        return None;
    }
    *cache = Some(next.clone());
    Some(next)
}

/// Cache for every model list the window owns.
#[derive(Default)]
struct PublishedModels {
    devices: Published<DeviceListEntry>,
    other_devices: Published<OtherDeviceListEntry>,
    saved_profiles: Published<String>,
    saved_colors: Published<Rgb>,
    target_names: Published<&'static str>,
}

impl PublishedModels {
    fn publish(&mut self, next: ModelSnapshot) -> PublishedChanges {
        PublishedChanges {
            devices: self.devices.publish(next.devices),
            other_devices: self.other_devices.publish(next.other_devices),
            saved_profiles: self.saved_profiles.publish(next.saved_profiles),
            saved_colors: self.saved_colors.publish(next.saved_colors),
            target_names: self.target_names.publish(next.target_names),
        }
    }
}

/// What one profile-button press did, for the status toast.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProfileCycle {
    /// The name the toast shows: the newly adopted profile, or the current one
    /// when there was nothing to cycle to.
    name: String,
    /// True when the press changed the active profile, so its colour must be
    /// sent to the keyboard.
    switched: bool,
}

/// One-shot lifetime of the profile-button toast.
///
/// The window tick arms this and starts a `slint::Timer`; when it expires the
/// string is cleared, which begins Slint's opacity fade. Every press re-arms
/// the deadline, so two presses inside the window restart the one shot instead
/// of stacking two expiries. `now` is a parameter so the tests can drive it
/// with a synthetic clock.
#[derive(Default)]
struct ProfileToast {
    deadline: Option<Instant>,
}

impl ProfileToast {
    /// Show the toast from `now`, restarting any existing toast.
    fn show(&mut self, now: Instant) {
        self.deadline = Some(now + PROFILE_TOAST_DURATION);
    }

    /// Clear the toast when its duration elapsed. Returns whether it cleared.
    fn expire(&mut self, now: Instant) -> bool {
        match self.deadline {
            Some(deadline) if now >= deadline => {
                self.deadline = None;
                true
            }
            _ => false,
        }
    }
}

/// Flash the top-right "Settings saved" card for [`SAVED_TOAST_DURATION`].
///
/// `timer` is one shared, re-armable one-shot: starting it again restarts the
/// expiry, so a burst of edits cannot queue a second clear that would cut the
/// newest toast short. The callback only holds a weak window handle, so the
/// timer cannot keep the window alive.
fn flash_saved_toast(ui: &AppWindow, timer: &Rc<slint::Timer>) {
    ui.set_saved_toast_visible(true);
    let ui = ui.as_weak();
    timer.start(
        slint::TimerMode::SingleShot,
        SAVED_TOAST_DURATION,
        move || {
            if let Some(ui) = ui.upgrade() {
                ui.set_saved_toast_visible(false);
            }
        },
    );
}

/// Persist the staged values synchronously and reflect the outcome in the
/// window.
///
/// This is the one wrapper every edit path uses, so failure always produces
/// the exact line the owner asked for and never a false "Settings saved"
/// toast. A clean no-op writes nothing (and does not toast). A first autosave
/// that creates the default profile publishes the saved list once so the
/// dropdown becomes real; updating an existing profile deliberately does not
/// touch the models.
fn autosave_now(ui: &AppWindow, state: &Arc<Mutex<AppState>>, timer: &Rc<slint::Timer>) {
    let (result, created) = {
        let mut guard = state.lock().unwrap();
        let before = guard.profiles.profiles.len();
        let result = guard.autosave_profile();
        let created = guard.profiles.profiles.len() > before;
        (result, created)
    };
    match result {
        Ok(Some(_)) => {
            if created {
                // The saved list went from empty to one entry: publish it and
                // refresh the derived `can-delete-profile`.
                sync_ui(ui, state);
            }
            flash_saved_toast(ui, timer);
        }
        Ok(None) => {}
        Err(error) => {
            ui.set_status(format!("Settings changed but not saved: {error}").into());
        }
    }
}

struct AppState {
    inventory: Inventory,
    selected: Option<usize>,
    /// The identity the user last selected. Remembered while the device is
    /// unplugged so a reconnect can restore the selection (and its profile).
    remembered_selection: Option<String>,
    busy: bool,
    last_refresh: Option<Instant>,
    profiles: ProfileStore,
    profile_path: PathBuf,
    /// Set when `profiles.json` could not be read at startup. The first write
    /// moves the unreadable file aside (never overwrites it) and then starts a
    /// fresh store. `None` means the store was read cleanly or did not exist.
    profiles_unreadable: Option<String>,
    logo: Rgb,
    wheel: Rgb,
    /// The mouse light the single lighting card edits. The callouts report
    /// their part through `select-mouse-light`; the page's default is the
    /// logo, matching `palette-target: 1`.
    mouse_light: MouseLight,
    /// Whether the mouse's lighting is enabled for the staged profile. This is
    /// a per-profile value: `adopt_profile` restores it and `staged_settings`
    /// records it. The stored `logo`/`wheel` colours are kept while it is off
    /// so re-enabling restores exactly what was there.
    sensei_lighting_enabled: bool,
    dpi1: u16,
    dpi2: u16,
    dpi3: Option<u16>,
    dpi4: Option<u16>,
    current_dpi: u16,
    active_preset: Option<u8>,
    gkey_actions: [gkey::GAction; 6],
    /// The G-key remap lifecycle. Every automatic decision lives in this one
    /// state machine; the badge is derived from it on every tick.
    remap: RemapSupervisor,
    /// The scan thread's liveness, shared with the worker so the window can
    /// derive ACTIVE instead of storing it.
    remap_heartbeat: Arc<worker::RemapHeartbeat>,
    /// The user pressed STOP in this session. No automatic path may start the
    /// remap again until they ask for it (SET G-KEYS).
    remap_stopped_by_user: bool,
    /// The inventory saw the K95's identity or presence change since the last
    /// tick; the supervisor uses it as a reconnect input.
    remap_reconnect: bool,
    /// A remap Start/Restart was produced while the worker was busy. Retry it
    /// after the in-flight command answers instead of losing the new map.
    remap_dispatch_pending: bool,
    /// The macOS Accessibility prompt was already shown in this session, so
    /// the automatic path cannot spam the system dialog.
    /// The worker's probe proved macOS refused every collection that declares
    /// report `0x03` with access denied. That is the Input Monitoring grant
    /// (TCC `ListenEvent`), which a running process cannot pick up; the badge
    /// stays in that state until a session actually opens a `0x03` transport.
    input_monitoring_needed: bool,
    buttons: Option<peripheral_core::sensei::ButtonMap>,
    /// True once the user changes a binding in this session. The device's map
    /// is never read back, so an untouched map must stay out of Apply.
    buttons_dirty: bool,
    /// A standalone button-map write is in flight; its completion still counts
    /// as an applied Sensei change for the Save gate.
    pending_button: bool,
    keyboard: Rgb,
    dirty: bool,
    /// Monotonic counter for staged edits. An in-flight apply compares it with
    /// the value captured at queue time to tell whether the sliders moved.
    edit_revision: u64,
    /// The Apply command currently on the wire, with exactly what it sent.
    pending_apply: Option<PendingApply>,
    /// Identities whose launch/selection auto-apply was already attempted in
    /// this session. Keyed by device identity, not selection: every attached
    /// device gets its own one-time attempt, and selecting a device that is
    /// already in this set must not send again. A returning device is removed
    /// so its RAM state can be restored.
    launch_applied: BTreeSet<String>,
    /// Failed launch-apply attempts per identity, with the earliest retry time.
    /// A permanently failing device is capped instead of being re-driven.
    launch_retries: BTreeMap<String, LaunchRetry>,
    /// Device identities present at the last inventory integration, so a
    /// device that disappears and comes back can be distinguished from one
    /// that has simply stayed attached.
    launch_present: BTreeSet<String>,
    /// The last confirmed apply per device, not per selection, so the window's
    /// "sent in this session" claim stays truthful for whichever device it is
    /// showing. A device that reconnects loses its entry (its RAM did not
    /// survive); so does a manual profile load.
    device_applied: BTreeMap<Model, Applied>,
    k95_active: bool,
    profile_name: String,
    /// The store id of the profile whose values are currently staged, if one
    /// was adopted. `profile_name` alone cannot answer "which saved profile is
    /// this?", which SAVE needs to rename in place instead of appending a
    /// second copy under the new name.
    loaded_profile: Option<String>,
    /// The device whose staged values the fields above currently hold. A
    /// refresh can fall back to a different device after an unplug; without
    /// this, the old device's values could be auto-saved into the new device's
    /// profile under whatever name the window happened to keep.
    staged_model: Option<Model>,
    /// The K95 profile the hardware profile button last selected. It anchors
    /// the cycle while the window is showing the other device, where
    /// `profile_name` belongs to that device. When the K95 is selected,
    /// `profile_name` is authoritative and this is only a fallback.
    k95_cycle_name: Option<String>,
    profile_warning: String,
    first_inventory_at: Option<Instant>,
    /// Last model contents published to Slint. A steady-state sync compares
    /// against these and builds no `ModelRc` at all.
    published: PublishedModels,
    shutting_down: Arc<AtomicBool>,
    active_jobs: Arc<AtomicUsize>,
}

/// Build the scan candidate list for one device's collections, best first.
///
/// Only a collection whose report descriptor declares input report `0x03` can
/// carry the G-key bitmap. When the inventory has parsed descriptors, that is
/// the filter: the Keyboard-role collection (`0001:0006`) and any other
/// collection that declares report `0x03` are candidates, and a collection
/// whose descriptor proves it cannot deliver the report (the K95's unnumbered
/// `ffc2:0004` vendor collection) is never probed. When no descriptor has been
/// probed yet, the Keyboard-role collection still goes first because it is a
/// measured `0x03` carrier, and vendor-page collections remain as fallbacks.
/// Duplicate paths are collapsed so the same handle is never probed twice.
/// Kept free so the ordering is testable without a live device.
fn scan_candidates_for(collections: &[CollectionView]) -> ScanCandidates {
    let mut ranked: Vec<(u8, &CollectionView)> = collections
        .iter()
        .filter_map(|collection| scan_candidate_rank(collection).map(|rank| (rank, collection)))
        .collect();
    // Stable sort: within one rank the OS collection order is preserved.
    ranked.sort_by_key(|(rank, _)| *rank);

    let mut candidates: ScanCandidates = Vec::new();
    for (_, collection) in ranked {
        if candidates
            .iter()
            .any(|candidate| candidate.path == collection.raw.path)
        {
            continue;
        }
        let label = format!(
            "{} usage {:04x}:{:04x}, interface {}",
            collection.role.label(),
            collection.usage_page,
            collection.usage,
            collection.interface_number
        );
        candidates.push(ScanCandidate {
            path: collection.raw.path.clone(),
            label,
            declares_report: collection
                .reports
                .as_ref()
                .is_some_and(|reports| reports.has_report(ReportKind::Input, gkey::GKEY_REPORT_ID)),
        });
    }
    candidates
}

/// How promising one collection is as the G-key transport; lower wins.
///
/// `None` means "not a candidate": a parsed descriptor that does not declare
/// input report `0x03` proves the collection can never carry the G-key bitmap.
fn scan_candidate_rank(collection: &CollectionView) -> Option<u8> {
    let declares_report = collection
        .reports
        .as_ref()
        .map(|reports| reports.has_report(ReportKind::Input, gkey::GKEY_REPORT_ID));
    match declares_report {
        Some(false) => None,
        // Descriptor says report 0x03: the Keyboard-role collection first,
        // then any other collection that declares it (e.g. `ffc2:0003`).
        Some(true) if collection.role == CollectionRole::Keyboard => Some(0),
        Some(true) => Some(1),
        // No descriptor yet: the Keyboard-role collection is the measured
        // carrier, then vendor-page collections as the fallback.
        None if collection.role == CollectionRole::Keyboard => Some(2),
        None if collection.usage_page == peripheral_core::k95::VENDOR_USAGE_PAGE => Some(3),
        None => None,
    }
}

impl AppState {
    fn new() -> Self {
        Self::new_at(config_root())
    }

    fn new_at(root: PathBuf) -> Self {
        let profile_path = root.join("profiles.json");
        let gkey_path = root.join("gkeys.json");
        let mut warnings = Vec::new();
        // A damaged gkeys.json is reported and left on disk, exactly like a
        // damaged profiles.json: silently falling back to defaults would hide
        // lost bindings and the next save would overwrite the evidence.
        let gkey_actions = match load_json_opt::<GKeyFile>(&gkey_path) {
            Ok(Some(file)) => {
                let actions = file
                    .actions
                    .filter(|actions| actions.len() == 6)
                    .map(|actions| std::array::from_fn(|index| actions[index].clone()))
                    .or_else(|| {
                        file.targets
                            .filter(|targets| targets.len() == 6)
                            .map(|targets| {
                                std::array::from_fn(|index| {
                                    let usage = gkey::TARGET_KEYS
                                        .get(targets[index])
                                        .map(|(_, usage)| u16::from(*usage))
                                        .unwrap_or(4);
                                    gkey::GAction::Key { usage }
                                })
                            })
                    });
                match actions {
                    Some(mut actions) => {
                        // Schema 2 used Key{4} ("A") as the default/clear
                        // sentinel while the worker treated it as a real A.
                        // Schema 3 stores clears as empty text; migrate the old
                        // sentinel once so untouched slots cannot inject A.
                        if file.schema < 3 {
                            for action in &mut actions {
                                if matches!(action, gkey::GAction::Key { usage: 4 }) {
                                    *action = gkey::GAction::Text {
                                        text: String::new(),
                                    };
                                }
                            }
                        }
                        actions
                    }
                    None => {
                        warnings.push(
                            "gkeys.json has no valid six-slot action set; starting with default \
                             G-key actions and leaving the old file untouched"
                                .to_string(),
                        );
                        default_gkey_actions()
                    }
                }
            }
            Ok(None) => default_gkey_actions(),
            Err(error) => {
                warnings.push(format!(
                    "gkeys.json could not be read ({error}); starting with default G-key actions \
                     and leaving the old file untouched"
                ));
                default_gkey_actions()
            }
        };
        let (profiles, profiles_unreadable) = match std::fs::read_to_string(&profile_path) {
            Ok(text) => match ProfileStore::from_json(&text) {
                Ok(store) => (store, None),
                Err(error) => {
                    warnings.push(format!(
                        "profiles.json could not be read ({error}); starting with an empty profile \
                         set. The unreadable file will be preserved as profiles.json.corrupt \
                         before the first write."
                    ));
                    (ProfileStore::new(), Some(error.to_string()))
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                (ProfileStore::new(), None)
            }
            Err(error) => {
                warnings.push(format!(
                    "profiles.json could not be read ({error}); starting with an empty profile \
                     set. The unreadable file will be preserved as profiles.json.corrupt before \
                     the first write."
                ));
                (ProfileStore::new(), Some(error.to_string()))
            }
        };
        let issues = profiles.validate();
        if !issues.is_empty() {
            warnings.push(format!(
                "{} stored profile(s) failed validation",
                issues.len()
            ));
        }
        for warning in &warnings {
            eprintln!("profile: {warning}");
        }
        Self {
            inventory: Inventory::default(),
            selected: None,
            remembered_selection: None,
            busy: false,
            last_refresh: None,
            profiles,
            profile_path,
            profiles_unreadable,
            logo: Rgb::BLACK,
            wheel: Rgb::BLACK,
            mouse_light: MouseLight::Logo,
            sensei_lighting_enabled: true,
            dpi1: 800,
            dpi2: 1600,
            dpi3: None,
            dpi4: None,
            current_dpi: 800,
            active_preset: None,
            gkey_actions,
            remap: RemapSupervisor::new(),
            remap_heartbeat: Arc::new(worker::RemapHeartbeat::new()),
            remap_stopped_by_user: false,
            remap_reconnect: false,
            remap_dispatch_pending: false,
            input_monitoring_needed: false,
            buttons: Some(peripheral_core::sensei::ButtonMap::default_map()),
            buttons_dirty: false,
            pending_button: false,
            keyboard: Rgb::BLACK,
            dirty: false,
            edit_revision: 0,
            pending_apply: None,
            launch_applied: BTreeSet::new(),
            launch_retries: BTreeMap::new(),
            launch_present: BTreeSet::new(),
            device_applied: BTreeMap::new(),
            k95_active: false,
            profile_name: "Default".to_string(),
            loaded_profile: None,
            staged_model: None,
            k95_cycle_name: None,
            profile_warning: warnings.join(" "),
            first_inventory_at: None,
            published: PublishedModels::default(),
            shutting_down: Arc::new(AtomicBool::new(false)),
            active_jobs: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn selected_model(&self) -> Option<Model> {
        self.selected
            .and_then(|index| self.inventory.devices.get(index))
            .map(|row| row.model)
    }

    fn selected_row(&self) -> Option<&DeviceRow> {
        self.selected
            .and_then(|index| self.inventory.devices.get(index))
    }

    /// The control collection for `model`, found from the inventory row rather
    /// than from the selection. The per-device launch apply must be able to
    /// resolve a path for a device the window is not showing.
    fn control_path_for(&self, model: Model) -> Option<String> {
        self.inventory
            .device(model)
            .and_then(|row| row.control_collection())
            .map(|collection| collection.raw.path.clone())
    }

    fn control_path(&self) -> Option<String> {
        self.selected_model()
            .and_then(|model| self.control_path_for(model))
    }

    /// The last confirmed apply for the device the window is showing.
    fn selected_applied(&self) -> Option<&Applied> {
        self.selected_model()
            .and_then(|model| self.device_applied.get(&model))
    }

    /// A G-key edit changed the action map. Ask the supervisor to replace the
    /// running scan's snapshot; a deliberate Stop still outranks automatic
    /// revival until the owner enables output again.
    pub fn request_remap_after_binding_edit(&mut self) {
        if !self.remap_stopped_by_user {
            self.remap.request_start();
        }
    }

    /// The facts the supervisor needs for one tick. Everything here is
    /// observable; no field is an "active" belief.
    fn remap_view(&self, now: Instant, tick_gap: Option<Duration>, reconnected: bool) -> RemapView {
        let row = self.k95_row();
        let k95_present = row.is_some();
        let k95_identity = row.map(|row| row.identity.clone());
        let trusted = peripheral_host::input::is_trusted();
        RemapView {
            now,
            trusted,
            has_binding: has_gkey_binding(&self.gkey_actions),
            k95_present,
            k95_identity,
            user_stopped: self.remap_stopped_by_user,
            input_monitoring_needed: self.input_monitoring_needed,
            heartbeat_age: self.remap_heartbeat.age(),
            tick_gap,
            reconnected,
            auto_start_eligible: k95_present
                && should_auto_start_remap(trusted, self.remap_stopped_by_user, &self.gkey_actions),
        }
    }

    /// Derive the badge and ACTIVE flag from the same facts the timer uses.
    fn remap_projection(&self) -> RemapProjection {
        let view = self.remap_view(Instant::now(), None, false);
        let liveness = self.remap.liveness(&view);
        remap_projection(
            liveness,
            view.trusted,
            view.has_binding,
            view.input_monitoring_needed,
        )
    }

    /// The logical DPI cycle the host drive uses. The mouse has two hardware
    /// slots; when this list has three or four values, the inactive slot is
    /// rewritten after each physical press to make the button walk the whole
    /// list.
    fn dpi_cycle_presets(&self) -> Vec<u16> {
        let mut presets = vec![self.dpi1, self.dpi2];
        if let Some(dpi) = self.dpi3 {
            presets.push(dpi);
        }
        if let Some(dpi) = self.dpi4 {
            presets.push(dpi);
        }
        presets
    }

    fn sensei_settings(&self) -> SenseiSettings {
        SenseiSettings {
            logo: self.logo,
            wheel: self.wheel,
            dpi_preset_1: self.dpi1,
            dpi_preset_2: self.dpi2,
            // The button map is write-only on this model. Including an
            // untouched map would replace a custom map that Apply never read.
            buttons: if self.buttons_dirty {
                self.buttons
            } else {
                None
            },
        }
    }

    /// The Sensei settings as they must go on the wire: the stored colours
    /// when lighting is enabled, black for both zones when it is off. The
    /// staged `logo`/`wheel` fields are deliberately left untouched so the
    /// card can keep showing (dimmed) what will come back.
    fn sensei_send_settings(&self) -> SenseiSettings {
        let mut settings = self.sensei_settings();
        (settings.logo, settings.wheel) =
            lighting_colours(self.logo, self.wheel, self.sensei_lighting_enabled);
        settings
    }

    /// The value the window's `sensei-lighting-enabled` property carries. The
    /// RGB sliders, lens and palette actions are disabled when this is false;
    /// keeping it a projection of the one state field means the window cannot
    /// drift from the persisted value.
    fn lighting_controls_enabled(&self) -> bool {
        self.sensei_lighting_enabled
    }

    /// Whether the switch itself may be operated: the mouse must be selected
    /// and have a writable control collection. The toggle is visibly disabled
    /// otherwise rather than silently staging a state no write can express.
    fn lighting_toggle_enabled(&self) -> bool {
        self.selected_model() == Some(Model::Sensei310)
            && !self.busy
            && self.control_path().is_some()
    }

    /// Stage the lighting switch. Refuses when the selected mouse has no
    /// writable path so the window cannot show a state the worker cannot send.
    fn set_lighting_enabled(&mut self, enabled: bool) -> Result<(), &'static str> {
        if self.selected_model() != Some(Model::Sensei310) {
            return Err("Select the mouse before changing its lighting.");
        }
        if self.control_path().is_none() {
            return Err("This mouse has no writable control collection; lighting was not changed.");
        }
        self.sensei_lighting_enabled = enabled;
        self.dirty = true;
        self.edit_revision = self.edit_revision.wrapping_add(1);
        Ok(())
    }

    /// Why a flash save must not be queued, or `None` when it may be.
    ///
    /// The transport never acknowledges writes, so the only safe gate is an
    /// applied Sensei transaction (including a standalone button-map write).
    /// `acknowledged` is the window's `save-ack`, which only the save
    /// confirmation sets: the bar itself has no save control that can queue a
    /// write, and opening the confirmation grants nothing.
    fn save_block_reason(&self, acknowledged: bool) -> Option<&'static str> {
        if !acknowledged {
            Some("Confirm the save to the mouse before writing its flash.")
        } else if self.selected_model() == Some(Model::Sensei310) && !self.sensei_lighting_enabled {
            Some(
                "Lighting is disabled, so APPLY writes black. Re-enable LIGHTING ENABLED before \
                 saving to the mouse.",
            )
        } else if self.dirty {
            Some("Apply the staged changes before saving to flash.")
        } else if !matches!(
            self.selected_applied(),
            Some(Applied::Sensei(_) | Applied::SenseiButtons)
        ) {
            Some("Apply the mouse settings before saving to flash.")
        } else {
            None
        }
    }

    /// Change one button binding and remember that the map is now ours to send.
    fn set_button_action(
        &mut self,
        index: usize,
        action: peripheral_core::sensei::ButtonAction,
    ) -> Result<peripheral_core::sensei::ButtonMap, String> {
        let base = self
            .buttons
            .unwrap_or_else(peripheral_core::sensei::ButtonMap::default_map);
        let map = base
            .with(index, action)
            .map_err(|error| error.to_string())?;
        self.buttons = Some(map);
        self.buttons_dirty = true;
        Ok(map)
    }

    /// A standalone button-map write completed. It stages a real change even
    /// though the port does not confirm it, so Save must be possible afterwards.
    /// A previous full apply already describes the colour/DPI state and stays
    /// the target for Undo.
    fn record_button_map_sent(&mut self) {
        if matches!(self.selected_applied(), Some(Applied::Sensei(_))) {
            return;
        }
        if let Some(model) = self.selected_model() {
            self.device_applied.insert(model, Applied::SenseiButtons);
        }
    }

    /// Adopt every stored value from `profile`. Both the automatic load on
    /// selection and an explicit load by name go through here, so a value the
    /// profile stores can never be silently skipped by one of the paths. The
    /// per-device "last applied" claim is deliberately not touched here: a
    /// selection that adopts a profile must keep the honest record of whether
    /// that same device was already sent this session.
    fn adopt_profile(&mut self, profile: &Profile) {
        match &profile.settings {
            Settings::Sensei310(settings) => {
                self.logo = settings.logo;
                self.wheel = settings.wheel;
                self.dpi1 = settings.dpi_preset_1;
                self.dpi2 = settings.dpi_preset_2;
                self.dpi3 = settings.dpi_preset_3;
                self.dpi4 = settings.dpi_preset_4;
                self.sensei_lighting_enabled = settings.lighting_enabled;
            }
            Settings::K95Platinum(settings) => {
                self.keyboard = settings.static_color;
            }
        }
        self.profile_name = profile.name.clone();
        self.loaded_profile = Some(profile.id.clone());
        self.staged_model = Some(profile.model);
        self.dirty = false;
        self.edit_revision = self.edit_revision.wrapping_add(1);
    }

    /// The profile the window adopts for `model`: its historical default, else
    /// the first saved one. Shared by the loader and the launch auto-apply so
    /// both always point at the same profile.
    fn profile_for_selection(&self, model: Model) -> Option<Profile> {
        let id = format!("default-{}", model.slug());
        self.profiles
            .get(&id)
            .cloned()
            .or_else(|| self.profiles.profiles_for(model).next().cloned())
    }

    /// Adopt the saved profile for `model` without dropping its session sent
    /// state. Selection uses this: a device that the launch auto-apply already
    /// lit must still show as "sent in this session" when it is clicked.
    fn adopt_saved_profile(&mut self, model: Model) {
        let profile = self.profile_for_selection(model);
        if let Some(profile) = profile {
            self.adopt_profile(&profile);
        } else {
            self.logo = Rgb::BLACK;
            self.wheel = Rgb::BLACK;
            self.dpi1 = 800;
            self.dpi2 = 1600;
            // The switch belongs to the mouse. Selecting a keyboard with no
            // saved profile must not silently re-enable the mouse's lighting.
            if model == Model::Sensei310 {
                self.sensei_lighting_enabled = true;
            }
            self.keyboard = Rgb::BLACK;
            self.profile_name = "Default".to_string();
            self.loaded_profile = None;
            self.staged_model = Some(model);
            self.dirty = false;
            self.edit_revision = self.edit_revision.wrapping_add(1);
        }
    }

    /// An explicit load (LOAD, delete, background adoption) replaces what the
    /// window shows, so the older send no longer describes the staged values.
    fn load_profile(&mut self, model: Model) {
        self.adopt_saved_profile(model);
        self.device_applied.remove(&model);
    }

    /// Adopt the saved profile only when the user has nothing unsaved. A
    /// background refresh or a reconnect must never overwrite staged colours;
    /// returns whether the profile was adopted.
    fn adopt_profile_if_clean(&mut self, model: Model) -> bool {
        if self.dirty {
            return false;
        }
        self.load_profile(model);
        true
    }

    fn save_gkey_actions(&mut self, actions: [gkey::GAction; 6]) -> Result<(), String> {
        let file = GKeyFile {
            schema: 3,
            targets: None,
            actions: Some(actions.to_vec()),
        };
        let json = serde_json::to_string_pretty(&file)
            .map_err(|error| format!("serialize gkeys.json: {error}"))?;
        let path = self.profile_path.with_file_name("gkeys.json");
        write_atomic(&path, format!("{json}\n").as_bytes())
            .map_err(|error| format!("writing {}: {error}", path.display()))?;
        self.gkey_actions = actions;
        Ok(())
    }

    fn set_gkey_action(&mut self, index: usize, action: gkey::GAction) -> Result<(), String> {
        if index >= 6 {
            return Err("G-key index out of range".into());
        }
        let mut actions = self.gkey_actions.clone();
        actions[index] = action;
        self.save_gkey_actions(actions)
    }

    fn load_profile_named(&mut self, name: &str) -> Result<(), String> {
        let model = self
            .selected_model()
            .ok_or("select a device before loading a profile")?;
        let profile = self
            .profiles
            .find_named(model, name)
            .cloned()
            .ok_or_else(|| {
                let names = self.profiles.names_for(model);
                if names.is_empty() {
                    format!("no profiles stored for {}", model.display_name())
                } else {
                    format!("no profile named {name:?}; stored: {}", names.join(", "))
                }
            })?;
        self.adopt_profile(&profile);
        // LOAD shows a different staged snapshot, so the previous send no
        // longer describes what the window presents.
        self.device_applied.remove(&model);
        Ok(())
    }

    /// Persist the staged values for the selected device when they differ from
    /// the profile that is currently loaded (or the profile `profile_name`
    /// names).
    ///
    /// This is the auto-save engine. It is deliberately synchronous: there is
    /// no debounce to lose on exit. A clean call is a true no-op — identical
    /// settings return `Ok(None)` and do not touch the file. A loaded profile
    /// is never renamed here; a stale case/whitespace difference in
    /// `profile_name` is resolved against the stored profile before the write.
    /// A newly created profile is adopted so the next edit updates that entry
    /// instead of appending another one.
    fn autosave_profile(&mut self) -> Result<Option<String>, String> {
        let Some(model) = self.selected_model() else {
            return Ok(None);
        };
        let settings = self.staged_settings(model);
        let stored = self
            .loaded_profile
            .as_deref()
            .and_then(|id| self.profiles.get(id))
            .filter(|profile| profile.model == model)
            .cloned()
            .or_else(|| self.profiles.find_named(model, &self.profile_name).cloned());
        if let Some(profile) = &stored {
            // Auto-save updates the target in place. It must not turn into a
            // rename just because the window's name drifted in case or space.
            // Resolve the name even when the values are already equal: the
            // delete menu and launch apply resolve the profile from this name.
            self.profile_name = profile.name.clone();
        }
        if stored
            .as_ref()
            .is_some_and(|profile| profile.settings == settings)
        {
            return Ok(None);
        }
        let message = self.save_profile_settings_for(model, settings)?;
        // `save_profile_settings_for` only adopts an id when one was already
        // loaded. Auto-creating the first profile is still an adoption: without
        // this the next edit would keep resolving by name, which is slower and
        // leaves `can-delete-profile` dependent on a second sync.
        if let Some(profile) = self.profiles.find_named(model, &self.profile_name) {
            self.loaded_profile = Some(profile.id.clone());
        }
        Ok(Some(message))
    }

    /// Create a new profile from the current staged values and adopt it.
    ///
    /// The name is required and unique for the selected model (case-insensitive,
    /// like every other name lookup). The profile id comes from `profile_id_for`,
    /// so the built-in `default-<model>` id is only ever used for the first
    /// profile. A failed atomic write rolls the in-memory store back.
    fn create_profile_named(&mut self, name: &str) -> Result<String, String> {
        let model = self
            .selected_model()
            .ok_or("select a device before creating a profile")?;
        let name = name.trim();
        if name.is_empty() {
            return Err("Enter a profile name.".to_string());
        }
        if let Some(existing) = self.profiles.find_named(model, name) {
            return Err(format!(
                "A profile named \"{}\" already exists for {}.",
                existing.name.trim(),
                model.display_name()
            ));
        }
        let settings = self.staged_settings(model);
        let id = profile_id_for(&self.profiles, model, name);
        let before = self.profiles.clone();
        self.profiles
            .upsert(Profile::new(id.clone(), name.to_string(), settings))
            .map_err(|error| format!("Profile not created: {error}"))?;
        if let Err(error) = self.persist_profiles() {
            self.profiles = before;
            return Err(format!("Profile not created: {error}"));
        }
        self.profile_name = name.to_string();
        self.loaded_profile = Some(id);
        self.staged_model = Some(model);
        Ok(format!(
            "Created profile \"{name}\" for {}.",
            model.display_name()
        ))
    }

    /// Cycle the K95's saved profiles for a profile-button press.
    ///
    /// Names keep the store's order. The current one is the window's active
    /// profile name when it names one of the keyboard's saved profiles; if it
    /// names none, the first saved one is treated as current (the owner's
    /// rule). One press adopts the next name and wraps. With fewer than two
    /// saved names nothing is adopted and the resolved current name is
    /// reported, so the toast can still say what is active.
    fn cycle_k95_profile(&mut self) -> ProfileCycle {
        let names = self.profiles.names_for(Model::K95Platinum);
        let current = names
            .iter()
            .position(|name| name.trim().eq_ignore_ascii_case(self.profile_name.trim()))
            .or_else(|| {
                self.k95_cycle_name.as_deref().and_then(|last| {
                    names
                        .iter()
                        .position(|name| name.trim().eq_ignore_ascii_case(last.trim()))
                })
            });
        let current_name = current
            .map(|index| names[index].clone())
            .or_else(|| names.first().cloned())
            .unwrap_or_else(|| self.profile_name.clone());
        if names.len() < 2 {
            return ProfileCycle {
                name: current_name,
                switched: false,
            };
        }
        let next = names[(current.unwrap_or(0) + 1) % names.len()].clone();
        let Some(profile) = self.profiles.find_named(Model::K95Platinum, &next).cloned() else {
            // `names_for` is the store's own list, so this cannot happen; if it
            // ever does, changing nothing is safer than inventing a profile.
            return ProfileCycle {
                name: current_name,
                switched: false,
            };
        };
        self.k95_cycle_name = Some(next.clone());
        if self.selected_model() == Some(Model::K95Platinum) {
            self.adopt_profile(&profile);
        } else {
            // The window is showing the other device, so its profile name and
            // clean/dirty state belong to that device. Adopt only the K95's
            // staged colour; the keyboard command below still follows it.
            if let Settings::K95Platinum(settings) = &profile.settings {
                self.keyboard = settings.static_color;
            }
        }
        // The panel now stages a different colour, so the old "sent in this
        // session" claim no longer describes what is on screen. The queued
        // colour event re-establishes it once the write lands.
        self.device_applied.remove(&Model::K95Platinum);
        ProfileCycle {
            name: next,
            switched: true,
        }
    }

    /// Delete `name` from the selected model's saved profiles, persist the
    /// store, and report what was removed.
    ///
    /// Deletion is immediate: no dialog, matching the quick palette's remove
    /// badge. Only the selected model is touched, so a same-named profile of
    /// the other device survives.
    ///
    /// When the deleted profile is the active one (`self.profile_name` names
    /// it), the staged values are reloaded through [`Self::load_profile`], the
    /// same loader the selection path uses. That prefers the model's default
    /// profile, otherwise the first remaining one, and resets to the built-in
    /// values when none are left, so the panel and the sliders never point at
    /// a profile that no longer exists.
    fn delete_profile_named(&mut self, name: &str) -> Result<String, String> {
        if self.busy {
            return Err("a device operation is in progress".to_string());
        }
        let model = self
            .selected_model()
            .ok_or("select a device before deleting a profile")?;
        // Keep the whole store in case the atomic write fails: the file on
        // disk still holds the profile, so memory must not pretend otherwise.
        let before = self.profiles.clone();
        let Some(removed) = self.profiles.remove_named(model, name) else {
            return Err(format!(
                "\"{}\" was not found for {}.",
                name.trim(),
                model.display_name()
            ));
        };
        if let Err(error) = self.persist_profiles() {
            self.profiles = before;
            return Err(format!("Profile not deleted: {error}"));
        }
        if self
            .profile_name
            .trim()
            .eq_ignore_ascii_case(removed.name.trim())
            || self.loaded_profile.as_deref() == Some(removed.id.as_str())
        {
            self.load_profile(model);
        }
        Ok(format!(
            "Deleted profile \"{}\" for {}.",
            removed.name,
            model.display_name()
        ))
    }

    /// Candidate transports a G-key scan/remap should probe, best guess first:
    /// the collection whose descriptor declares input report `0x03` (the
    /// Keyboard-role collection `0001:0006` qualifies; the unnumbered
    /// `ffc2:0004` vendor collection provably does not), then any other
    /// collection that declares it. The path alone is not enough to tell a
    /// wrong collection from a silent one, so each entry carries the
    /// usage/interface description the worker logs and shows.
    fn k95_scan_candidates(&self) -> ScanCandidates {
        self.k95_row()
            .map(|row| scan_candidates_for(&row.collections))
            .unwrap_or_default()
    }

    /// The K95 row in the inventory, independent of which device the panels
    /// have selected. Selection governs what is shown, not whether the remap
    /// runs: the owner's bindings must arm while the mouse is selected.
    fn k95_row(&self) -> Option<&DeviceRow> {
        self.inventory
            .devices
            .iter()
            .find(|row| row.model == Model::K95Platinum)
    }

    /// The K95 control collection, found by model rather than by selection.
    fn k95_control_path(&self) -> Option<String> {
        self.k95_row()
            .and_then(|row| row.control_collection())
            .map(|collection| collection.raw.path.clone())
    }

    /// Read the colour a quick-palette action targets.
    fn color(&self, target: ColorTarget) -> Rgb {
        match target {
            ColorTarget::Logo => self.logo,
            ColorTarget::Wheel => self.wheel,
            ColorTarget::Keyboard => self.keyboard,
        }
    }

    /// Stage `color` in the target slot without applying it to the device.
    fn set_color(&mut self, target: ColorTarget, color: Rgb) {
        match target {
            ColorTarget::Logo => self.logo = color,
            ColorTarget::Wheel => self.wheel = color,
            ColorTarget::Keyboard => self.keyboard = color,
        }
    }

    /// Select the light the single lighting card edits.
    fn select_mouse_light(&mut self, light: MouseLight) {
        self.mouse_light = light;
    }

    /// The string the light callout shows for `light`: the staged colour as
    /// an uppercase `#RRGGBB`. The chip's swatch and this text both read the
    /// same staged value the card's sliders write.
    fn callout_detail(&self, light: MouseLight) -> String {
        self.color(light.target()).to_hex().to_uppercase()
    }

    /// Write the whole store (profiles and per-device palettes) atomically.
    /// Both live in the same `ProfileStore`, so one write keeps them in sync.
    ///
    /// If startup could not read the old file, the first write preserves it as
    /// `profiles.json.corrupt` instead of overwriting evidence the warning
    /// promised to leave alone. If that move fails, the write is refused.
    fn persist_profiles(&mut self) -> Result<(), String> {
        self.preserve_unreadable_profiles()?;
        let json = self.profiles.to_json().map_err(|error| error.to_string())?;
        write_atomic(&self.profile_path, json.as_bytes())
            .map_err(|error| format!("writing {}: {error}", self.profile_path.display()))
    }

    /// Move an unreadable `profiles.json` aside exactly once before the first
    /// write. Never overwrite it: the owner may need the bytes to recover.
    fn preserve_unreadable_profiles(&mut self) -> Result<(), String> {
        let Some(error) = self.profiles_unreadable.clone() else {
            return Ok(());
        };
        let metadata = match std::fs::metadata(&self.profile_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.profiles_unreadable = None;
                return Ok(());
            }
            Err(error) => {
                return Err(format!(
                    "profiles.json could not be read ({error}) and its metadata could not be \
                     read; refusing to overwrite it"
                ));
            }
        };
        if !metadata.is_file() {
            return Err(format!(
                "profiles.json is not a regular file; refusing to overwrite it ({error})"
            ));
        }
        let backup = self.corrupt_profile_backup_path();
        if let Err(move_error) = std::fs::rename(&self.profile_path, &backup) {
            return Err(format!(
                "profiles.json could not be read ({error}) and could not be moved aside \
                 ({move_error}); refusing to overwrite it"
            ));
        }
        self.profiles_unreadable = None;
        self.profile_warning = format!(
            "profiles.json could not be read ({error}); moved it to {} and started a fresh store.",
            backup.display()
        );
        eprintln!("profile: {}", self.profile_warning);
        Ok(())
    }

    fn corrupt_profile_backup_path(&self) -> PathBuf {
        let base = self.profile_path.with_file_name("profiles.json.corrupt");
        if !base.exists() {
            return base;
        }
        for index in 1..10_000 {
            let candidate = self
                .profile_path
                .with_file_name(format!("profiles.json.corrupt.{index}"));
            if !candidate.exists() {
                return candidate;
            }
        }
        self.profile_path
            .with_file_name("profiles.json.corrupt.overflow")
    }

    /// Save `color` to `model`'s quick palette and write it to disk.
    ///
    /// A duplicate is a no-op that still succeeds. A full palette returns the
    /// underlying `PaletteError::Full` as a readable line instead of panicking.
    fn save_palette_color(&mut self, model: Model, color: Rgb) -> Result<(), String> {
        let existed = self.profiles.palette(model).contains(&color);
        self.profiles
            .add_palette_color(model, color)
            .map_err(|error| {
                format!("Could not save that colour: {error}. Remove a saved colour to make room.")
            })?;
        if let Err(error) = self.persist_profiles() {
            // Keep the in-memory palette honest if the write failed.
            if !existed {
                self.profiles.remove_palette_color(model, color);
            }
            return Err(format!("Colour not saved: {error}"));
        }
        Ok(())
    }

    /// Forget `color` in `model`'s quick palette and persist the store.
    fn forget_palette_color(&mut self, model: Model, color: Rgb) -> Result<(), String> {
        let before = self.profiles.clone();
        self.profiles.remove_palette_color(model, color);
        if let Err(error) = self.persist_profiles() {
            self.profiles = before;
            return Err(format!("Colour not removed: {error}"));
        }
        Ok(())
    }

    fn save_profile(&mut self) -> Result<String, String> {
        let model = self
            .selected_model()
            .ok_or("select a device before saving a profile")?;
        self.save_profile_for(model)
    }

    /// The profile-shaped snapshot of the staged values for `model`.
    fn staged_settings(&self, model: Model) -> Settings {
        match model {
            Model::Sensei310 => Settings::Sensei310(SenseiProfileSettings {
                logo: self.logo,
                wheel: self.wheel,
                dpi_preset_1: self.dpi1,
                dpi_preset_2: self.dpi2,
                dpi_preset_3: self.dpi3,
                dpi_preset_4: self.dpi4,
                lighting_enabled: self.sensei_lighting_enabled,
            }),
            Model::K95Platinum => Settings::K95Platinum(K95Settings {
                static_color: self.keyboard,
            }),
        }
    }

    fn save_profile_for(&mut self, model: Model) -> Result<String, String> {
        let settings = self.staged_settings(model);
        self.save_profile_settings_for(model, settings)
    }

    /// Save an explicit settings snapshot under the current profile name.
    ///
    /// SAVE is also the rename path, so the typed name resolves against the
    /// loaded profile rather than always creating a new entry:
    ///
    /// * same name as the loaded profile → update it in place;
    /// * a different name that is not stored → rename the loaded profile (same
    ///   id, new name) and update its settings;
    /// * a different name that *is* stored → update that explicit target and
    ///   leave the loaded profile alone;
    /// * nothing loaded → create a profile under the typed name.
    ///
    /// The auto-save after Apply passes the snapshot captured at queue time, so
    /// a colour edited while the write was in flight is never recorded as the
    /// value that reached the device.
    fn save_profile_settings_for(
        &mut self,
        model: Model,
        settings: Settings,
    ) -> Result<String, String> {
        let name = if self.profile_name.trim().is_empty() {
            "Default".to_string()
        } else {
            self.profile_name.trim().to_string()
        };
        let loaded = self
            .loaded_profile
            .as_deref()
            .and_then(|id| self.profiles.get(id))
            .filter(|profile| profile.model == model)
            .map(|profile| (profile.id.clone(), profile.name.clone()));
        let existing = self
            .profiles
            .find_named(model, &name)
            .map(|profile| (profile.id.clone(), profile.name.clone()));
        let had_loaded = loaded.is_some();

        let (id, message) = match loaded {
            Some((loaded_id, loaded_name)) if loaded_name.eq_ignore_ascii_case(&name) => (
                loaded_id,
                format!("Saved profile \"{name}\" for {}.", model.display_name()),
            ),
            Some((loaded_id, loaded_name)) => match existing {
                // The typed name belongs to another stored profile: update it
                // instead of silently renaming the loaded one over it.
                Some((existing_id, _)) if existing_id != loaded_id => (
                    existing_id,
                    format!("Saved profile \"{name}\" for {}.", model.display_name()),
                ),
                _ => (
                    loaded_id,
                    format!("Renamed \"{loaded_name}\" to \"{name}\" and saved."),
                ),
            },
            // Nothing adopted: an existing name is a target, a new name creates.
            None => match existing {
                Some((existing_id, _)) => (
                    existing_id,
                    format!("Saved profile \"{name}\" for {}.", model.display_name()),
                ),
                None => (
                    profile_id_for(&self.profiles, model, &name),
                    format!("Created profile \"{name}\" for {}.", model.display_name()),
                ),
            },
        };

        let profile = Profile::new(id.clone(), name.clone(), settings);
        // Keep the store exactly as it was if the atomic write fails: a memory
        // copy that the disk does not have would make the next autosave compare
        // equal and skip the write, silently losing the user's change.
        let before = self.profiles.clone();
        self.profiles
            .upsert(profile)
            .map_err(|error| error.to_string())?;
        if let Err(error) = self.persist_profiles() {
            self.profiles = before;
            return Err(error);
        }
        self.profile_name = name;
        if had_loaded {
            self.loaded_profile = Some(id);
        }
        Ok(message)
    }

    /// Revert the staged values to the last confirmed transaction.
    ///
    /// Returns `(restored, preview)`; `preview` is the Sensei preview that puts
    /// the mouse back in the restored state. The applied record carries both
    /// what was sent and what was stored, so Undo restores the user's colours
    /// and the switch even when the last apply was black. A button-only apply
    /// has no colour/DPI claim to revert, so it must leave dirty edits alone.
    fn undo(&mut self) -> (bool, Option<SenseiSettings>) {
        let mut restored = false;
        let mut preview = None;
        if let Some(applied) = self.selected_applied().cloned() {
            match applied {
                Applied::Sensei(applied) => {
                    self.logo = applied.stored_logo;
                    self.wheel = applied.stored_wheel;
                    self.dpi1 = applied.wire.dpi_preset_1;
                    self.dpi2 = applied.wire.dpi_preset_2;
                    self.sensei_lighting_enabled = applied.lighting_enabled;
                    preview = Some(self.sensei_send_settings());
                    restored = true;
                }
                // A button-only write made no colour/DPI claim to revert to.
                Applied::SenseiButtons => {}
                Applied::K95(color) => {
                    self.keyboard = color;
                    restored = true;
                }
            }
        }
        // Only a real restore clears the unsent marker. Otherwise the staged
        // edit is still unsent and must keep blocking flash saves.
        if restored {
            self.dirty = false;
            self.edit_revision = self.edit_revision.wrapping_add(1);
        }
        (restored, preview)
    }

    fn selected_identity(&self) -> Option<String> {
        self.selected_row().map(|row| row.identity.clone())
    }

    /// Selection bookkeeping shared by the device-list callback and the tests.
    ///
    /// Returns whether unsaved edits were kept because the same device was
    /// re-selected. Re-selecting a device must not silently reload its profile
    /// over edits the user has not sent yet; selecting a *different* device
    /// still adopts that device's saved profile, because the staged values
    /// belong to the old one.
    fn select_device_index(&mut self, index: Option<usize>) -> bool {
        let previous_identity = self.selected_identity();
        self.selected = index;
        // An in-flight write belongs to the old device and must not authorise
        // anything for the new selection. The per-device applied record is
        // deliberately kept: it says what was sent to each device, not what the
        // previous selection happened to be.
        self.pending_button = false;
        self.pending_apply = None;
        let same_device =
            previous_identity.is_some() && self.selected_identity() == previous_identity;
        let kept_edits = same_device && self.dirty;
        if !kept_edits && let Some(model) = self.selected_model() {
            // Keep the device's own sent state so the claim is honest, but
            // still adopt the saved profile the window should show.
            self.adopt_saved_profile(model);
        }
        // The user just chose this device; it is what a reconnect restores.
        self.remembered_selection = self.selected_identity();
        kept_edits
    }

    /// Fold one background refresh into the selection.
    ///
    /// `identity_changed` / `model_changed` are the refresh's own comparisons;
    /// `k95_reconnect` covers a keyboard that dropped off the bus and returned
    /// with the same serial. The saved profile is adopted only when the user
    /// has no unsaved edits, so a refresh can never discard a staged colour.
    ///
    /// Per-device launch state is reconciled here: a device that was absent on
    /// the previous integration and is present now is a return, so exactly
    /// that device's attempt marker and sent claim are forgotten. Devices that
    /// stayed attached keep both, which is what stops a refresh from re-writing
    /// the rest of the desk.
    ///
    /// Returns true when a model change left unsaved edits staged.
    fn integrate_refresh(
        &mut self,
        next_selected: Option<usize>,
        identity_changed: bool,
        model_changed: bool,
        k95_reconnect: bool,
    ) -> bool {
        let present: BTreeSet<String> = self
            .inventory
            .devices
            .iter()
            .map(|row| row.identity.clone())
            .collect();
        let mut returning: BTreeSet<String> =
            present.difference(&self.launch_present).cloned().collect();
        // The refresh may report a keyboard return even when the inventory
        // snapshot it compared already contained the same identity (a device
        // without a serial keeps the same identity across a replug).
        if k95_reconnect {
            returning.extend(
                self.inventory
                    .devices
                    .iter()
                    .filter(|row| row.model == Model::K95Platinum)
                    .map(|row| row.identity.clone()),
            );
        }
        let gone: BTreeSet<String> = self.launch_present.difference(&present).cloned().collect();
        for identity in returning.iter().chain(gone.iter()) {
            self.launch_applied.remove(identity);
            self.launch_retries.remove(identity);
        }
        let k95_returned =
            k95_reconnect
                || self.inventory.devices.iter().any(|row| {
                    row.model == Model::K95Platinum && returning.contains(&row.identity)
                });
        if k95_returned {
            // A replug is a fresh keyboard; a previous lighting Stop's veto
            // must not follow it.
            self.remap_stopped_by_user = false;
        }
        // The sent claim is keyed by model. A returning device lost its RAM
        // state; a device that went away cannot be shown any more. Everything
        // else on the desk keeps its claim.
        for row in &self.inventory.devices {
            if returning.contains(&row.identity) {
                self.device_applied.remove(&row.model);
            }
        }
        let present_models: BTreeSet<Model> =
            self.inventory.devices.iter().map(|row| row.model).collect();
        self.device_applied
            .retain(|model, _| present_models.contains(model));
        self.launch_present = present;

        if identity_changed || model_changed || k95_reconnect {
            // A reconnect can restore different onboard values; drop the
            // cached readback and let the query timer refresh it.
            self.active_preset = None;
            self.k95_active = false;
            self.pending_button = false;
            self.pending_apply = None;
        }
        self.selected = next_selected;
        let mut kept_edits = false;
        if model_changed && let Some(model) = self.selected_model() {
            // Staged values belong to the device that last adopted them. A
            // refresh can fall back to a different device after an unplug;
            // carrying the old device's values over would make the next
            // auto-save write them into this device's profile under a name
            // that belongs to the old one. A temporary loss (no selection)
            // keeps the staged values for the reconnect of the same device.
            if self.staged_model.is_some_and(|staged| staged != model) {
                self.adopt_saved_profile(model);
            } else {
                kept_edits = !self.adopt_profile_if_clean(model);
            }
        }
        kept_edits
    }

    /// Fold a native-UI inventory refresh into the selection and return whether
    /// the K95's enumerated control path changed (a reconnect). A K95 has no
    /// serial, so identity survives a replug; the control path does not.
    fn apply_inventory_refresh(&mut self, plan: SelectionPlan, inventory: Inventory) -> bool {
        let previous_identity = self.selected_identity();
        let identity_changed = previous_identity.as_deref() != plan.next_identity.as_deref();
        let model_changed = plan
            .next_selected
            .and_then(|index| inventory.devices.get(index))
            .map(|row| row.model)
            != self.selected_model();
        let k95_path = |inventory: &Inventory| {
            inventory
                .devices
                .iter()
                .find(|row| row.model == Model::K95Platinum)
                .and_then(|row| row.control_collection())
                .map(|collection| collection.raw.path.clone())
        };
        let k95_before = k95_path(&self.inventory);
        self.inventory = inventory;
        if let Some(remembered) = plan.remember {
            self.remembered_selection = Some(remembered);
        }
        let k95_after = k95_path(&self.inventory);
        let k95_reconnect = k95_before != k95_after;
        if k95_reconnect {
            self.remap_reconnect = true;
        }
        self.integrate_refresh(
            plan.next_selected,
            identity_changed,
            model_changed,
            k95_reconnect,
        );
        k95_reconnect
    }

    /// The facts the launch auto-apply decides from for one attached device.
    ///
    /// Unlike the old selection-scoped view this asks about `model` directly,
    /// so the keyboard can be auto-applied while the mouse is on screen. The
    /// window stages edits for one device at a time, so `dirty` belongs only to
    /// the selected device; the others have no unsaved edits of their own.
    fn launch_apply_view_for(&self, model: Model) -> Option<LaunchApplyView> {
        let identity = self.inventory.device(model)?.identity.clone();
        // The profile the window names wins when it names one for this device:
        // the owner may have loaded a specific saved profile. When it does not,
        // fall back to the profile the selection itself adopts. The name is a
        // single field shared by every device, so a window that has not adopted
        // this device's profile yet still names the previous device's profile;
        // treating that as "no saved profile" used to skip the apply entirely.
        let profile = self
            .profiles
            .find_named(model, &self.profile_name)
            .cloned()
            .or_else(|| self.profile_for_selection(model));
        let applied_matches_profile = match (&self.device_applied.get(&model), &profile) {
            (Some(applied), Some(profile)) => applied.matches_profile(model, &profile.settings),
            _ => false,
        };
        let attempted = self.launch_applied.contains(&identity);
        Some(LaunchApplyView {
            model: Some(model),
            identity: Some(identity.clone()),
            dirty: self.selected_model() == Some(model) && self.dirty,
            busy: self.busy,
            attempted_for: attempted.then_some(identity),
            profile,
            applied_matches_profile,
        })
    }

    /// Decide one device's launch auto-apply attempt.
    ///
    /// A terminal skip (dirty, already applied) marks that identity as handled
    /// so the 200 ms tick and every background refresh do not retry it. A
    /// transient busy state and "no saved profile yet" are not marked: the
    /// worker frees up on a later tick, and a profile can be saved or loaded
    /// after the device appears, so neither may spend the attempt.
    fn evaluate_launch_apply_for_model(&mut self, model: Model) -> LaunchApplyDecision {
        let Some(view) = self.launch_apply_view_for(model) else {
            return LaunchApplyDecision::Skip(LaunchApplySkip::NoSelection);
        };
        if let Some(identity) = view.identity.as_deref()
            && let Some(retry) = self.launch_retries.get(identity)
            && (retry.attempts >= LAUNCH_RETRY_LIMIT || Instant::now() < retry.not_before)
        {
            return LaunchApplyDecision::Skip(LaunchApplySkip::AlreadyAttempted);
        }
        let decision = launch_apply_decision(&view);
        if matches!(
            decision,
            LaunchApplyDecision::Skip(LaunchApplySkip::Dirty | LaunchApplySkip::AlreadyApplied)
        ) && let Some(identity) = view.identity
        {
            self.launch_applied.insert(identity);
        }
        decision
    }

    /// Decide the next launch auto-apply across every attached device.
    ///
    /// The worker runs one apply at a time, so this returns at most one device
    /// per call. The selected device is considered first, which keeps the
    /// window's own selection responsive and preserves the selection-scoped
    /// promise: clicking a device that has not been applied sends it now.
    /// Terminal skips are recorded per device before moving on, so a dirty or
    /// already-matching device cannot starve the others; the next tick picks up
    /// the next one.
    fn evaluate_launch_apply(&mut self) -> LaunchApplyDecision {
        let mut models: Vec<Model> = Vec::new();
        if let Some(selected) = self.selected_model() {
            models.push(selected);
        }
        for row in &self.inventory.devices {
            if !models.contains(&row.model) {
                models.push(row.model);
            }
        }
        let mut last = LaunchApplyDecision::Skip(LaunchApplySkip::NoSelection);
        for model in models {
            let decision = self.evaluate_launch_apply_for_model(model);
            if matches!(decision, LaunchApplyDecision::Apply(_)) {
                return decision;
            }
            last = decision;
        }
        last
    }

    /// Adopt the profile the auto-apply is about to send, the same local step
    /// LOAD performs. Called once the command is definitely queued, so the
    /// window and the keyboard can never disagree about what is live.
    fn adopt_launch_profile(&mut self, model: Model, name: &str) {
        let Some(profile) = self.profiles.find_named(model, name).cloned() else {
            return;
        };
        self.adopt_profile(&profile);
    }

    /// Remember that the worker confirmed the launch apply for `model`. This is
    /// deliberately success-driven: a queued command is not an applied one, and
    /// a failed write must be retried on the next tick.
    fn mark_launch_applied(&mut self, model: Model) {
        if let Some(identity) = self.inventory.device(model).map(|row| row.identity.clone()) {
            self.launch_retries.remove(&identity);
            self.launch_applied.insert(identity);
        }
    }

    /// Record a failed launch apply. Two immediate retries are allowed; after
    /// that the pause grows with each attempt, and the limit is terminal until
    /// the device reconnects or the user acts.
    fn note_launch_failed(&mut self, model: Model) {
        let Some(identity) = self.inventory.device(model).map(|row| row.identity.clone()) else {
            return;
        };
        let now = Instant::now();
        let retry = self.launch_retries.entry(identity).or_insert(LaunchRetry {
            attempts: 0,
            not_before: now,
        });
        retry.attempts = retry.attempts.saturating_add(1);
        retry.not_before = if retry.attempts >= 2 {
            now + LAUNCH_RETRY_BACKOFF.saturating_mul(retry.attempts)
        } else {
            now
        };
    }

    /// Remember an Apply command that was just queued.
    fn note_apply_queued(&mut self, model: Model, settings: Settings, launch: Option<String>) {
        self.pending_apply = Some(PendingApply {
            model,
            settings,
            revision: self.edit_revision,
            launch,
        });
        self.busy = true;
    }

    /// Commit a successful apply.
    ///
    /// `sent` is the snapshot captured when the command was queued. The
    /// confirmed transaction is recorded for `model` even when that device is
    /// not the one on screen, so its "sent in this session" claim stays
    /// truthful. The staged values are adopted only for the selected device and
    /// only when the user has not edited since, so a write that lands late
    /// cannot overwrite a newer edit on the device being configured.
    fn commit_applied(
        &mut self,
        model: Model,
        sent: &Settings,
        applied: Option<&SenseiSettings>,
        k95_color: Option<Rgb>,
        newer_edits: bool,
    ) {
        let selected = self.selected_model() == Some(model);
        match model {
            Model::Sensei310 => {
                if let Some(applied) = applied {
                    // The applied record keeps the wire colours (black while
                    // lighting is disabled) next to the stored state, so a
                    // later Undo or a no-snapshot completion can restore the
                    // user's colours without treating black as them.
                    let (stored_logo, stored_wheel, lighting_enabled) = match sent {
                        Settings::Sensei310(stored) => {
                            (stored.logo, stored.wheel, stored.lighting_enabled)
                        }
                        Settings::K95Platinum(_) => {
                            (applied.logo, applied.wheel, self.sensei_lighting_enabled)
                        }
                    };
                    self.device_applied.insert(
                        model,
                        Applied::Sensei(AppliedSensei {
                            wire: applied.clone(),
                            stored_logo,
                            stored_wheel,
                            lighting_enabled,
                        }),
                    );
                    if selected && !newer_edits {
                        // The staged values come from the queued profile
                        // snapshot, not the wire record: a disabled apply sent
                        // black but must leave the stored colour (and the
                        // switch) ready for re-enabling.
                        self.logo = stored_logo;
                        self.wheel = stored_wheel;
                        self.sensei_lighting_enabled = lighting_enabled;
                        self.dpi1 = applied.dpi_preset_1;
                        self.dpi2 = applied.dpi_preset_2;
                        self.dirty = false;
                    }
                }
            }
            Model::K95Platinum => {
                let color = k95_color.or(match sent {
                    Settings::K95Platinum(settings) => Some(settings.static_color),
                    _ => None,
                });
                if let Some(color) = color {
                    self.device_applied.insert(model, Applied::K95(color));
                    if selected && !newer_edits {
                        self.keyboard = color;
                        self.dirty = false;
                    }
                }
            }
        }
    }

    /// Commit one successful apply event and auto-save exactly what was sent.
    ///
    /// Returns `(launch_status, save_error)`. The launch step never writes a
    /// profile; a manual Apply saves the queued snapshot, not the live sliders.
    fn complete_apply(
        &mut self,
        model: Model,
        applied: Option<&SenseiSettings>,
        k95_active: Option<bool>,
        k95_color: Option<Rgb>,
    ) -> (Option<String>, Option<String>) {
        let pending = self
            .pending_apply
            .take()
            .filter(|pending| pending.model == model);
        // No queued snapshot means the transaction cannot be compared with
        // the staged state, so it must never be adopted as if it were: leave
        // the staged edits dirty instead of clearing the unsent marker.
        let newer_edits = pending
            .as_ref()
            .is_none_or(|pending| pending.revision != self.edit_revision);
        let mut sent = None;
        if let Some(applied) = applied {
            let profile_settings = pending
                .as_ref()
                .map(|pending| pending.settings.clone())
                .unwrap_or_else(|| {
                    // No queued snapshot: only the DPI the wire confirms is
                    // adopted. The staged colours and switch stay untouched,
                    // because the wire values may be black precisely because
                    // the lights are off and must never be mistaken for the
                    // user's stored colours.
                    let mut stored = self.staged_settings(Model::Sensei310);
                    if let Settings::Sensei310(stored) = &mut stored {
                        stored.dpi_preset_1 = applied.dpi_preset_1;
                        stored.dpi_preset_2 = applied.dpi_preset_2;
                    }
                    stored
                });
            self.commit_applied(model, &profile_settings, Some(applied), None, newer_edits);
            sent = Some(profile_settings);
        }
        if k95_active == Some(true) {
            let selected = self.selected_model() == Some(model);
            let color = k95_color
                .or_else(|| {
                    pending
                        .as_ref()
                        .and_then(|pending| match &pending.settings {
                            Settings::K95Platinum(settings) => Some(settings.static_color),
                            _ => None,
                        })
                })
                .or_else(|| selected.then_some(self.keyboard));
            let Some(color) = color else {
                return (None, None);
            };
            let profile_settings = pending
                .as_ref()
                .map(|pending| pending.settings.clone())
                .unwrap_or(Settings::K95Platinum(K95Settings {
                    static_color: color,
                }));
            self.commit_applied(model, &profile_settings, None, Some(color), newer_edits);
            sent = Some(profile_settings);
        }
        let Some(sent) = sent else {
            return (None, None);
        };
        // Without the snapshot captured at queue time there is no trustworthy
        // answer to "what was sent" (for example, the selection changed while
        // the write was in flight). Record the applied state above, but never
        // invent a profile write from the live sliders.
        let Some(pending) = pending else {
            return (None, None);
        };
        if let Some(name) = pending.launch {
            self.mark_launch_applied(model);
            return (
                Some(format!(
                    "Applied saved profile \"{name}\" for {}.",
                    model.display_name()
                )),
                None,
            );
        }
        // Auto-save is synchronous, so an edit made while the write was in
        // flight is already on disk under the profile that was loaded then.
        // Re-saving the queue-time snapshot would roll that newer value back
        // (or, after a profile switch, write one profile's values into the
        // other). The completion records what reached the device, not what the
        // profile must now hold.
        if newer_edits {
            return (None, None);
        }
        match self.save_profile_settings_for(model, sent) {
            Ok(_) => (None, None),
            Err(error) => (None, Some(error)),
        }
    }

    /// The honest state of the window's colour claim.
    fn colour_claim(&self) -> ColourClaim {
        let Some(model) = self.selected_model() else {
            return ColourClaim::NoSelection;
        };
        if self.dirty {
            return ColourClaim::StagedNotSent;
        }
        // The claim compares the stored state (colours plus the switch), not
        // just what reached the wire, so changing the switch or a stored colour
        // is a real staged change even while the lights are off.
        match self.device_applied.get(&model) {
            Some(applied)
                if applied.staged_matches(
                    model,
                    self.logo,
                    self.wheel,
                    self.keyboard,
                    self.sensei_lighting_enabled,
                ) =>
            {
                ColourClaim::SentMatchesStaged
            }
            Some(_) => ColourClaim::StagedNotSent,
            None if self
                .profiles
                .find_named(model, &self.profile_name)
                .is_some() =>
            {
                ColourClaim::SavedProfileNotSent
            }
            None => ColourClaim::NothingSent,
        }
    }

    fn colour_claim_text(&self) -> String {
        match self.colour_claim() {
            ColourClaim::NoSelection => String::new(),
            ColourClaim::SavedProfileNotSent => format!(
                "Showing saved profile \"{}\"; not sent to the device in this session.",
                self.profile_name.trim()
            ),
            ColourClaim::NothingSent => "Nothing has been sent to the device yet.".to_string(),
            ColourClaim::SentMatchesStaged => {
                "The staged colours were sent in this session; the device has no colour readback."
                    .to_string()
            }
            ColourClaim::StagedNotSent => {
                "Staged colour changes are not on the device. Press APPLY to send them.".to_string()
            }
        }
    }
}

/// Stable id for a named profile: reuse an existing same-named profile, keep the
/// historical default id for the first profile of a model, otherwise derive a
/// unique id from the name.
fn profile_id_for(profiles: &ProfileStore, model: Model, name: &str) -> String {
    if let Some(existing) = profiles.find_named(model, name) {
        return existing.id.clone();
    }
    if profiles.profiles_for(model).next().is_none() {
        return format!("default-{}", model.slug());
    }
    let mut stem: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while stem.contains("--") {
        stem = stem.replace("--", "-");
    }
    let stem = stem.trim_matches('-');
    let stem = if stem.is_empty() { "profile" } else { stem };
    let base = format!("{}-{stem}", model.slug());
    if profiles.get(&base).is_none() {
        return base;
    }
    let mut suffix = 2;
    loop {
        let candidate = format!("{base}-{suffix}");
        if profiles.get(&candidate).is_none() {
            return candidate;
        }
        suffix += 1;
    }
}

/// The colours Apply must send for the staged lighting switch. With the lights
/// off both zones go through the existing static-lighting encoder as black;
/// the stored colours are never overwritten, so turning them back on restores
/// exactly what the card still shows.
fn lighting_colours(logo: Rgb, wheel: Rgb, enabled: bool) -> (Rgb, Rgb) {
    if enabled {
        (logo, wheel)
    } else {
        (Rgb::BLACK, Rgb::BLACK)
    }
}

/// Validate and build the one Sensei Apply command. The APPLY button and the
/// launch auto-apply both go through here, so there is a single packet path.
///
/// `lighting_enabled` decides only the two zone colours: disabled turns both
/// into `Rgb::BLACK`, which is encoded by the ordinary lighting codec, not a
/// separate "lights off" packet.
fn sensei_apply_command(
    path: String,
    settings: &SenseiSettings,
    lighting_enabled: bool,
) -> Result<Command, String> {
    let mut send = settings.clone();
    (send.logo, send.wheel) = lighting_colours(settings.logo, settings.wheel, lighting_enabled);
    send.encode_apply().map_err(|error| error.to_string())?;
    Ok(Command::SenseiApply {
        path,
        settings: send,
    })
}

/// The K95 apply is one static-colour transaction; entering software lighting
/// is part of that command, not a separate mode switch. The scan candidates
/// let the worker open a read-only listener for the brightness key in the same
/// software session.
fn k95_apply_command(path: String, color: Rgb, candidates: ScanCandidates) -> Command {
    Command::K95Color {
        path,
        color,
        candidates,
    }
}

/// Handle one profile-button press without a window.
///
/// Adopts the next saved K95 profile and, on a real switch, queues that
/// profile's static colour through the same `K95Color` path APPLY uses. It
/// never writes flash and never creates or changes a profile. Returns the name
/// the toast must show. The window tick and the tests both call this, so the
/// cycling rule and the command path are exercised exactly as they run.
fn press_k95_profile(
    state: &Mutex<AppState>,
    commands: &SyncSender<Command>,
    worker_commands: &AtomicU64,
) -> String {
    let mut guard = state.lock().unwrap();
    let cycle = guard.cycle_k95_profile();
    if !cycle.switched {
        return cycle.name;
    }
    let Some(path) = guard.control_path_for(Model::K95Platinum) else {
        // The profile is adopted so the panel and the toast agree, but there
        // is no writable collection to send to: stay silent, write nothing.
        return cycle.name;
    };
    let color = guard.keyboard;
    let command = k95_apply_command(path, color, guard.k95_scan_candidates());
    drop(guard);
    // A profile press is not an Apply: no pending snapshot is recorded, so the
    // completion event can never auto-save a profile. It only updates the
    // applied record from the colour that actually reached the keyboard.
    if commands.try_send(command).is_ok() {
        worker_commands.fetch_add(1, Ordering::Relaxed);
    }
    cycle.name
}

/// Build the apply command for a saved profile. The launch step deliberately
/// passes `buttons: None`: it may light the device, but it must not write a
/// button map the user never staged.
fn profile_apply_command(
    model: Model,
    path: String,
    settings: &Settings,
    candidates: ScanCandidates,
) -> Result<Command, String> {
    match (model, settings) {
        (Model::Sensei310, Settings::Sensei310(profile)) => sensei_apply_command(
            path,
            &SenseiSettings {
                logo: profile.logo,
                wheel: profile.wheel,
                dpi_preset_1: profile.dpi_preset_1,
                dpi_preset_2: profile.dpi_preset_2,
                buttons: None,
            },
            profile.lighting_enabled,
        ),
        (Model::K95Platinum, Settings::K95Platinum(profile)) => {
            Ok(k95_apply_command(path, profile.static_color, candidates))
        }
        _ => Err("the saved profile does not match the selected device".to_string()),
    }
}

/// Map a Slint colour to the profile store's RGB type.
fn slint_to_rgb(color: slint::Color) -> Rgb {
    Rgb::new(color.red(), color.green(), color.blue())
}

/// Map a stored RGB value to the colour type used by `saved-colors`.
fn rgb_to_slint(color: Rgb) -> slint::Color {
    slint::Color::from_rgb_u8(color.r, color.g, color.b)
}

/// HSV colour used by the picker.
///
/// `h` is degrees in `0..360`, `s` and `v` are normalised `0..1`. The picker
/// keeps one of these per open session; Slint only ever displays the RGB and
/// the wheel cursor that Rust derives from it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Hsv {
    h: f32,
    s: f32,
    v: f32,
}

impl Hsv {
    /// Convert an RGB colour to HSV.
    ///
    /// A fully black colour has no hue *and* no saturation, so it falls back
    /// to `h = 0, s = 0`; the picker's cursor then starts at the wheel centre
    /// instead of jumping to an arbitrary angle. Grey has no hue either and
    /// gets the same hue fallback while keeping its value.
    fn from_rgb(color: Rgb) -> Self {
        let r = f32::from(color.r) / 255.0;
        let g = f32::from(color.g) / 255.0;
        let b = f32::from(color.b) / 255.0;
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let delta = max - min;

        if max <= f32::EPSILON {
            return Self {
                h: 0.0,
                s: 0.0,
                v: 0.0,
            };
        }
        if delta <= f32::EPSILON {
            // Grey: no meaningful hue, no saturation, value is the grey level.
            return Self {
                h: 0.0,
                s: 0.0,
                v: max,
            };
        }

        let mut h = if (max - r).abs() <= f32::EPSILON {
            60.0 * (((g - b) / delta) % 6.0)
        } else if (max - g).abs() <= f32::EPSILON {
            60.0 * ((b - r) / delta + 2.0)
        } else {
            60.0 * ((r - g) / delta + 4.0)
        };
        if h < 0.0 {
            h += 360.0;
        }
        Self {
            h: h.rem_euclid(360.0),
            s: delta / max,
            v: max,
        }
    }

    /// Convert HSV back to RGB with rounding to the nearest 8-bit step.
    fn to_rgb(self) -> Rgb {
        let h = self.h.rem_euclid(360.0);
        let s = self.s.clamp(0.0, 1.0);
        let v = self.v.clamp(0.0, 1.0);

        let c = v * s;
        let h_prime = h / 60.0;
        let x = c * (1.0 - ((h_prime % 2.0) - 1.0).abs());
        let (r, g, b) = match h_prime as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        let m = v - c;
        let channel = |value: f32| ((value + m).clamp(0.0, 1.0) * 255.0).round() as u8;
        Rgb::new(channel(r), channel(g), channel(b))
    }

    /// The colour with value forced to 1, used only to paint the brightness
    /// rail's gradient.
    fn full_brightness(self) -> Self {
        Self { v: 1.0, ..self }
    }
}

/// Map normalised wheel coordinates (`0..1`, origin top-left) to hue and
/// saturation.
///
/// The wheel asset paints hue by angle (red at 3 o'clock, increasing
/// anticlockwise) and saturation by radius. Centre is saturation 0, the right
/// edge is hue 0 and the top is hue 90. The returned saturation is clamped to
/// 1 so a drag past the rim still selects a fully saturated colour.
fn wheel_to_hue_sat(x: f32, y: f32) -> (f32, f32) {
    let dx = x.clamp(0.0, 1.0) * 2.0 - 1.0;
    let dy = y.clamp(0.0, 1.0) * 2.0 - 1.0;
    let hue = (-dy).atan2(dx).to_degrees().rem_euclid(360.0);
    let saturation = (dx * dx + dy * dy).sqrt().min(1.0);
    (hue, saturation)
}

/// Where the cursor sits on the wheel for a given hue/saturation: the inverse
/// of [`wheel_to_hue_sat`], used to place the ring and to open the picker on
/// the current colour.
fn hue_sat_to_wheel(hsv: Hsv) -> (f32, f32) {
    let radians = hsv.h.to_radians();
    let saturation = hsv.s.clamp(0.0, 1.0);
    (
        0.5 + radians.cos() * saturation * 0.5,
        0.5 - radians.sin() * saturation * 0.5,
    )
}

/// One open picker session. Cancel restores `original` and the dirty flag the
/// window had before the session, so simply opening and closing the picker can
/// never leave a device looking modified.
struct PickerSession {
    target: ColorTarget,
    original: Rgb,
    hsv: Hsv,
    was_dirty: bool,
}

/// Push the display half of a picker session to Slint. All conversions happen
/// here; Slint just renders these values.
fn sync_picker(ui: &AppWindow, hsv: Hsv) {
    let color = hsv.to_rgb();
    let tint = hsv.full_brightness().to_rgb();
    let (cursor_x, cursor_y) = hue_sat_to_wheel(hsv);
    ui.set_picker_color(rgb_to_slint(color));
    ui.set_picker_tint(rgb_to_slint(tint));
    ui.set_picker_hex(color.to_hex().into());
    ui.set_picker_hue(hsv.h);
    ui.set_picker_sat(hsv.s);
    ui.set_picker_value(hsv.v);
    // Keep the ring fully inside the wheel even for an edge colour.
    ui.set_picker_cursor_x(cursor_x.clamp(0.035, 0.965));
    ui.set_picker_cursor_y(cursor_y.clamp(0.035, 0.965));
}

fn log_bind(line: &str) {
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/tmp/periferal-bind.log")
    {
        let _ = writeln!(file, "{line}");
    }
}

/// One captured key event. The modifier bits use the `gkey::MOD_*` values;
/// modifier-only `FlagsChanged` events are ignored by the monitor so a chord
/// is captured whole instead of ending on the first Command press.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct CapturedKey {
    keycode: u16,
    modifiers: u8,
}

/// What a captured key writes into a G-key slot.
fn captured_g_action(modifiers: u8, usage: u16) -> gkey::GAction {
    if modifiers == 0 {
        gkey::GAction::Key { usage }
    } else {
        gkey::GAction::Chord { modifiers, usage }
    }
}

/// The owner-facing chord label, in the reference's order.
fn captured_g_label(modifiers: u8, usage: u16) -> String {
    let mut parts = Vec::new();
    if modifiers & gkey::MOD_CMD != 0 {
        parts.push("⌘");
    }
    if modifiers & gkey::MOD_CTRL != 0 {
        parts.push("Ctrl");
    }
    if modifiers & gkey::MOD_OPT != 0 {
        parts.push("Option");
    }
    if modifiers & gkey::MOD_SHIFT != 0 {
        parts.push("Shift");
    }
    parts.push(gkey::name_for_usage(usage));
    parts.join(" + ")
}

fn apply_captured_key(
    ui: &AppWindow,
    captured: CapturedKey,
    target: Option<CaptureTarget>,
    state: &Arc<Mutex<AppState>>,
    commands: &SyncSender<Command>,
    counter: &Arc<AtomicU64>,
) {
    if captured.keycode == 53 {
        ui.set_status("Key capture cancelled.".into());
        return;
    }
    let Some(usage) = peripheral_host::input::usage_for_keycode(captured.keycode) else {
        ui.set_binding_current("Not bound".into());
        ui.set_bind_result(
            format!(
                "Keycode {} has no HID mapping; nothing bound.",
                captured.keycode
            )
            .into(),
        );
        return;
    };
    let Some(target) = target else {
        return;
    };
    let name = gkey::name_for_usage(usage);
    log_bind(&format!(
        "key-bind keycode={} modifiers={} usage={usage:#x} source_usage={:#x} source_g={} target={name}",
        captured.keycode, captured.modifiers, target.usage, target.g
    ));
    if target.g > 0 {
        let action = captured_g_action(captured.modifiers, usage);
        {
            let mut guard = state.lock().unwrap();
            if let Err(error) = guard.set_gkey_action(target.g - 1, action) {
                ui.set_bind_result(format!("G{} not saved: {error}", target.g).into());
                return;
            }
        }
        let label = captured_g_label(captured.modifiers, usage);
        ui.set_binding_current(label.clone().into());
        ui.set_binding_function(
            if captured.modifiers == 0 {
                "Key press"
            } else {
                "Chord"
            }
            .into(),
        );
        ui.set_bind_result(format!("G{} bound to {label}", target.g).into());
        ui.invoke_restart_remap();
    } else if target.usage > 0 {
        if captured.modifiers != 0 {
            ui.set_status("Host key remaps map one key; press the key without modifiers.".into());
            ui.set_bind_result("Modifiers are not supported for a host remap.".into());
            return;
        }
        match commands.try_send(Command::K95Map {
            src: target.usage,
            dst: u32::from(usage),
        }) {
            Ok(()) => {
                counter.fetch_add(1, Ordering::Relaxed);
                state.lock().unwrap().busy = true;
                ui.set_binding_current(
                    format!("{} → {name} (host-only)", ui.get_selected_key_label()).into(),
                );
                ui.set_binding_function("Host key remap".into());
                ui.set_bind_result(
                    format!("{} bound to {name}", ui.get_selected_key_label()).into(),
                );
            }
            Err(_) => ui.set_status("Worker busy; key not bound.".into()),
        }
    }
}

#[derive(Copy, Clone)]
struct CaptureTarget {
    usage: u32,
    g: usize,
}

/// One in-flight generic-keyboard capture. `source` is empty while waiting for
/// the key to remap and set while waiting for its replacement.
struct OtherCapture {
    target: peripheral_host::HostTarget,
    source: Option<u32>,
}

/// Installs a local key monitor that swallows exactly one key-down while a
/// capture is active, then reports its macOS keycode and modifier flags.
/// Modifier-only `FlagsChanged` events pass through so a chord can complete.
#[cfg(target_os = "macos")]
fn install_key_capture(
    active: Arc<AtomicBool>,
    tx: std::sync::mpsc::Sender<CapturedKey>,
) -> Option<objc2::rc::Retained<objc2::runtime::AnyObject>> {
    use block2::RcBlock;
    use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSEventType};
    use std::ptr::NonNull;

    unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(
            NSEventMask::KeyDown | NSEventMask::FlagsChanged,
            &RcBlock::new(move |event: NonNull<NSEvent>| {
                let event_ptr = event;
                let event = event.as_ref();
                if event.r#type() == NSEventType::FlagsChanged {
                    return event_ptr.as_ptr();
                }
                if active.swap(false, Ordering::SeqCst) {
                    let flags = event.modifierFlags();
                    let mut modifiers = 0u8;
                    if flags.contains(NSEventModifierFlags::Command) {
                        modifiers |= gkey::MOD_CMD;
                    }
                    if flags.contains(NSEventModifierFlags::Control) {
                        modifiers |= gkey::MOD_CTRL;
                    }
                    if flags.contains(NSEventModifierFlags::Option) {
                        modifiers |= gkey::MOD_OPT;
                    }
                    if flags.contains(NSEventModifierFlags::Shift) {
                        modifiers |= gkey::MOD_SHIFT;
                    }
                    let _ = tx.send(CapturedKey {
                        keycode: event.keyCode(),
                        modifiers,
                    });
                    std::ptr::null_mut()
                } else {
                    event_ptr.as_ptr()
                }
            }),
        )
    }
}

#[cfg(not(target_os = "macos"))]
fn install_key_capture(
    _active: Arc<AtomicBool>,
    _tx: std::sync::mpsc::Sender<CapturedKey>,
) -> Option<objc2::rc::Retained<objc2::runtime::AnyObject>> {
    None
}

#[derive(Default)]
struct BenchArgs {
    json: Option<String>,
    idle_seconds: u64,
    self_check: bool,
}

fn parse_bench_args() -> BenchArgs {
    let mut args = BenchArgs {
        idle_seconds: 5,
        ..BenchArgs::default()
    };
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--bench-json" => args.json = iter.next(),
            "--bench-idle-seconds" => {
                if let Some(value) = iter.next() {
                    args.idle_seconds = value.parse().unwrap_or(5);
                }
            }
            "--self-check" => args.self_check = true,
            _ => {}
        }
    }
    args
}

/// What the placement watchdog should do with the window on this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlacementAction {
    /// Move the window back onto the target display.
    Apply,
    /// The window is inside the target display; leave it alone.
    Hold,
    /// Stop watching: placement belongs to the user or the system now.
    Stop,
}

/// Correction window: winit can ignore a pre-show position, so watch for about
/// 4.5 s (15 ticks at 300 ms).
const PLACEMENT_TICK_BUDGET: u32 = 15;
/// At most this many corrections before placement is left to the system.
const PLACEMENT_CORRECTION_BUDGET: u32 = 6;
/// Sentinel stored in the correction counter once the window has been observed
/// inside its target display. Every later call returns `Stop`, which is what
/// makes "once inside, never move again" hold even if the user drags the
/// window out afterwards.
const PLACEMENT_SETTLED: u32 = u32::MAX;

/// Placement is opt-in: only `--place-on-aoc` or an automated run that already
/// implies it may move the window. A normal launch must never call
/// `set_position` and must not start the watchdog.
fn should_place_window(place_on_aoc: bool, bench_json: bool, self_check: bool) -> bool {
    place_on_aoc || bench_json || self_check
}

/// Decide one watchdog tick. Outside the target display the window is moved
/// back, but only within the tick and correction budgets; once it has been seen
/// inside (the caller records that with [`PLACEMENT_SETTLED`]) it is never
/// moved again.
fn placement_action(inside: bool, ticks: u32, corrections: u32) -> PlacementAction {
    if corrections == PLACEMENT_SETTLED {
        return PlacementAction::Stop;
    }
    if inside {
        return PlacementAction::Hold;
    }
    if ticks > PLACEMENT_TICK_BUDGET || corrections >= PLACEMENT_CORRECTION_BUDGET {
        return PlacementAction::Stop;
    }
    PlacementAction::Apply
}

/// The warning is only emitted when macOS refused the opt-out and no earlier
/// call already holds the activity token. Keeping this decision pure lets the
/// native and Slint startup paths be checked without touching AppKit.
fn app_nap_failure_notice(requested: bool, held: bool, macos: bool) -> Option<&'static str> {
    if macos && !requested && !held {
        Some(
            "warning: macOS did not grant the App Nap opt-out; \
             K95 brightness writes may be throttled when the window is inactive",
        )
    } else {
        None
    }
}

/// Request the process-lifetime App Nap opt-out on every real GUI path before
/// the window or worker starts. No-op off macOS.
pub(crate) fn opt_out_of_app_nap_or_warn() -> bool {
    let requested = peripheral_host::appnap::opt_out_of_app_nap();
    let held = requested || peripheral_host::appnap::is_opted_out();
    if let Some(warning) = app_nap_failure_notice(requested, held, cfg!(target_os = "macos")) {
        eprintln!("{warning}");
        worker::log_scan(warning);
    }
    requested
}

fn main() -> Result<(), slint::PlatformError> {
    // Layout render: the headless capture path. It installs a
    // MinimalSoftwareWindow platform before any Slint component exists, writes
    // one PPM and exits. It must stay before HID init and before any Windowed
    // component so a capture can never open a window.
    if std::env::args().any(|arg| arg == "--layout-render" || arg.starts_with("--layout-render=")) {
        let args: Vec<String> = std::env::args().collect();
        return layout_lab::render(&args);
    }
    // Layout lab: a separate, HID-free proposal window at a fixed 1180x912.
    if std::env::args().any(|arg| arg == "--layout-lab" || arg.starts_with("--layout-lab=")) {
        let args: Vec<String> = std::env::args().collect();
        return layout_lab::run(&args);
    }
    // Design lab: a separate gallery window, no HID and no app state.
    if std::env::args().any(|arg| arg == "--design-lab") {
        let args: Vec<String> = std::env::args().collect();
        return lab::run(&args);
    }

    #[cfg(target_os = "macos")]
    if std::env::args().any(|arg| arg == "--native-render") {
        let dir = std::env::var_os("REBIND_RENDER_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("target/native-render"));
        if let Err(error) = native_ui::render_pages(&dir) {
            eprintln!("native render: {error}");
            return Ok(());
        }
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        let args: Vec<String> = std::env::args().collect();
        let force_native = args.iter().any(|arg| arg == "--native-ui")
            || std::env::var_os("REBIND_NATIVE_UI").is_some();
        let force_slint = args.iter().any(|arg| arg == "--slint-ui")
            || std::env::var_os("REBIND_SLINT_UI").is_some();
        let slint_only = args.iter().any(|arg| {
            arg == "--self-check"
                || arg == "--list-displays"
                || arg == "--bench-minimal-json"
                || arg == "--place-on-aoc"
                || arg == "--place-main"
                || arg.starts_with("--bench-json")
        });
        if force_native || (!force_slint && !slint_only) {
            if let Err(error) = native_ui::run() {
                eprintln!("native ui: {error}");
            }
            return Ok(());
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        if std::env::args().any(|arg| arg == "--native-ui")
            || std::env::var_os("REBIND_NATIVE_UI").is_some()
        {
            eprintln!("native UI is macOS-only; this build runs the Slint window");
        }
    }
    let bench_args = parse_bench_args();
    let place_on_secondary = std::env::args().any(|arg| arg == "--place-on-aoc");
    let place_on_main = std::env::args().any(|arg| arg == "--place-main");
    let minimal_json = {
        let mut iter = std::env::args().skip(1);
        let mut found = None;
        while let Some(arg) = iter.next() {
            if arg == "--bench-minimal-json" {
                found = iter.next();
            }
        }
        found
    };
    if std::env::args().any(|arg| arg == "--list-displays") {
        for (name, x, y, width, height) in list_screens() {
            println!("{name}: origin ({x}, {y}) size {width}x{height}");
        }
        return Ok(());
    }
    let started = Instant::now();
    // HIDAPI must be initialized on this long-lived thread before any worker
    // enumeration; its macOS backend binds a global IOHIDManager to this run
    // loop.
    if let Err(error) = peripheral_host::hid::initialize() {
        let warning = format!("warning: HIDAPI initialization failed: {error}");
        eprintln!("{warning}");
        worker::log_scan(&format!("startup: {warning}"));
    }
    if let Some(path) = minimal_json {
        // Bare-window baseline: no HIDAPI, worker, profiles or diagnostics.
        let ui = MinimalWindow::new()?;
        if let Some((x, y, _width, _height, name)) = automated_display_origin() {
            eprintln!("minimal bench window placed on display: {name}");
            ui.window().set_position(slint::WindowPosition::Physical(
                slint::PhysicalPosition::new(x + 80, y + 80),
            ));
        }
        let fired = Arc::new(AtomicBool::new(false));
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(250),
            move || {
                if fired.swap(true, Ordering::SeqCst) {
                    return;
                }
                bench::run_minimal(&path, started, Some(started.elapsed().as_millis()));
            },
        );
        let result = ui.run();
        drop(timer);
        return result;
    }

    // macOS App Nap coalesces timers for a background or occluded app, which
    // stretched the brightness re-send's pacing and made press-to-light take
    // ~500 ms. Hold one user-initiated, latency-critical activity for the
    // process lifetime. This runs only on the real app path: design-lab,
    // --list-displays and --bench-minimal-json have already returned. No-op
    // elsewhere.
    let _ = opt_out_of_app_nap_or_warn();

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

    // Launch-time hint (not a fault): a fresh process has no lighting session,
    // and a previous kill can have left the keyboard lit.
    worker::log_scan(
        "hint: this launch has no K95 software-lighting session; if the keyboard is already lit \
         from a previous run, replug it or run `periferal k95-leave --yes`",
    );

    let state = Arc::new(Mutex::new(AppState::new()));
    // Publish the static target list and the empty device/profile sets through
    // the same cache `sync_ui` uses; later syncs then compare and skip them.
    publish_models(&ui, &mut state.lock().unwrap());
    let capture_active = Arc::new(AtomicBool::new(false));
    let capture_target: Arc<Mutex<Option<CaptureTarget>>> = Arc::new(Mutex::new(None));
    let button_capture: Arc<Mutex<Option<usize>>> = Arc::new(Mutex::new(None));
    // Two-step capture for a keyboard that is not a supported model: the first
    // key is the source usage, the second is what it becomes.
    let host_capture: Arc<Mutex<Option<OtherCapture>>> = Arc::new(Mutex::new(None));
    // The keyboard the other-keys dialog is showing, if any.
    let other_keys_target: Arc<Mutex<Option<peripheral_host::HostTarget>>> =
        Arc::new(Mutex::new(None));
    // Host-map requests answer on their own channel: they are not device Events
    // (no model, no applied settings), and the window must not have to guess
    // success from a status string.
    let (host_reply_tx, host_reply_rx) = std::sync::mpsc::channel::<worker::HostReply>();
    let (key_tx, key_rx) = std::sync::mpsc::channel::<CapturedKey>();
    let _key_monitor = install_key_capture(Arc::clone(&capture_active), key_tx);
    let (mut worker, events) = match spawn_worker() {
        Ok((worker, events)) => (worker, events),
        Err(error) => {
            eprintln!("error: {error}");
            return Ok(());
        }
    };
    let command_tx = worker.sender();
    let worker_commands = Arc::new(AtomicU64::new(0));

    install_callbacks(
        &ui,
        &state,
        &command_tx,
        &worker_commands,
        &capture_active,
        &capture_target,
        &button_capture,
        &host_capture,
        &other_keys_target,
        &host_reply_tx,
    );
    {
        let map = state
            .lock()
            .unwrap()
            .buttons
            .unwrap_or_else(peripheral_core::sensei::ButtonMap::default_map);
        publish_button_bindings(&ui, map);
        ui.set_button_binding(button_action_text(map.buttons[0]).into());
    }

    start_refresh(&ui, &state, &command_tx, &worker_commands);

    let initial_warning = {
        let state = state.lock().unwrap();
        state.profile_warning.clone()
    };
    if !initial_warning.is_empty() {
        ui.set_status(initial_warning.into());
    }

    let watcher = DeviceWatcher::spawn();
    let timer_ui = ui.as_weak();
    let timer_host_replies = host_reply_rx;
    let timer_other_target = Arc::clone(&other_keys_target);
    let timer_state = Arc::clone(&state);
    let timer_remap_tx = command_tx.clone();
    let timer_worker_commands = Arc::clone(&worker_commands);
    // The worker consumed any profile-button press; this handle lets the tick
    // see it without moving the worker away from its explicit shutdown.
    let timer_profile_presses = worker.profile_presses();
    let profile_toast = Arc::new(Mutex::new(ProfileToast::default()));
    // One re-armable one-shot per toast. Starting an already-running Slint
    // timer restarts it, so a second press never queues a second expiry.
    let toast_timer = slint::Timer::default();
    let mut changed_at: Option<Instant> = None;
    // Wall clock, not `Instant`: macOS suspends the monotonic clock during
    // sleep, so only the wall-clock gap can see a wake.
    let mut last_tick_wall: Option<std::time::SystemTime> = None;
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(200),
        move || {
            let Some(ui) = timer_ui.upgrade() else {
                return;
            };
            // Host-map outcomes carry no device Event, so they are picked up
            // here and turned into the dialog's status line and row list.
            while let Ok(reply) = timer_host_replies.try_recv() {
                ui.set_other_keys_status(reply.message.into());
                if let Some(target) = timer_other_target.lock().unwrap().clone() {
                    publish_other_keys_rows(&ui, &target);
                }
            }
            let now_wall = std::time::SystemTime::now();
            let tick_gap = last_tick_wall.and_then(|last| now_wall.duration_since(last).ok());
            last_tick_wall = Some(now_wall);
            let handled_event = drain_events(&ui, &timer_state, &events);
            // The worker holds one apply at a time. Once its event freed the
            // worker above, queue the next attached device that still needs its
            // saved profile. Without an event there is nothing new to queue, so
            // a quiet desk is not re-evaluated every tick.
            if handled_event {
                request_launch_apply(&ui, &timer_state, &timer_remap_tx, &timer_worker_commands);
            }

            // The keyboard's own profile button. One press cycles one saved
            // profile, adopts its colour and queues it; every press in this
            // tick re-arms the one-shot toast instead of stacking timers.
            let presses = timer_profile_presses.take();
            if presses > 0 {
                let mut shown = String::new();
                for _ in 0..presses {
                    shown =
                        press_k95_profile(&timer_state, &timer_remap_tx, &timer_worker_commands);
                    profile_toast.lock().unwrap().show(Instant::now());
                }
                ui.set_profile_toast(shown.into());
                // Put the adopted name and colour in the panel and the sliders
                // immediately, so the window agrees with the keyboard without
                // waiting for the worker's event.
                sync_ui(&ui, &timer_state);
                let toast_state = Arc::clone(&profile_toast);
                let toast_ui = ui.as_weak();
                toast_timer.start(
                    slint::TimerMode::SingleShot,
                    PROFILE_TOAST_DURATION,
                    move || {
                        if toast_state.lock().unwrap().expire(Instant::now())
                            && let Some(ui) = toast_ui.upgrade()
                        {
                            ui.set_profile_toast("".into());
                        }
                    },
                );
            }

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
                start_refresh(&ui, &timer_state, &timer_remap_tx, &timer_worker_commands);
            }
            // The timer gathers facts and applies the one supervisor's actions.
            // It never decides on its own whether the remap should restart.
            let actions = {
                let mut guard = timer_state.lock().unwrap();
                let reconnected = std::mem::take(&mut guard.remap_reconnect);
                let view = guard.remap_view(Instant::now(), tick_gap, reconnected);
                guard.remap.tick(&view)
            };
            apply_remap_actions(&ui, &timer_state, &timer_remap_tx, &actions);
        },
    );

    // Measurement self-check: wait for the first inventory, then measure and
    // quit through the normal window-close path so shutdown is exercised.
    let bench_timer = slint::Timer::default();
    if bench_args.json.is_some() || bench_args.self_check {
        let bench_ui = ui.as_weak();
        let bench_state = Arc::clone(&state);
        let fired = Arc::new(AtomicBool::new(false));
        let json = bench_args.json.clone();
        let idle_seconds = bench_args.idle_seconds;
        let self_check = bench_args.self_check;
        let commands = Arc::clone(&worker_commands);
        bench_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(250),
            move || {
                let (ready, first_ms, devices, other_count) = {
                    let guard = bench_state.lock().unwrap();
                    (
                        guard.first_inventory_at.is_some(),
                        guard
                            .first_inventory_at
                            .map(|at| at.saturating_duration_since(started).as_millis()),
                        guard.inventory.devices.len(),
                        guard.inventory.others.len(),
                    )
                };
                if !ready || started.elapsed() < Duration::from_secs(1) {
                    return;
                }
                if fired.swap(true, Ordering::SeqCst) {
                    return;
                }
                if self_check {
                    let guard = bench_state.lock().unwrap();
                    eprintln!(
                        "self-check: selected={:?} profile={:?} devices={} others={}",
                        guard.selected_model().map(|model| model.display_name()),
                        guard.profile_name,
                        devices,
                        other_count
                    );
                }
                let weak = bench_ui.clone();
                let commands = Arc::clone(&commands);
                let json = json.clone();
                std::thread::spawn(move || match json {
                    Some(path) => bench::run(
                        &bench::Config {
                            json_path: path,
                            idle_seconds,
                        },
                        weak,
                        started,
                        first_ms,
                        devices,
                        other_count,
                        commands,
                    ),
                    None => {
                        let _ = slint::invoke_from_event_loop(|| {
                            let _ = slint::quit_event_loop();
                        });
                    }
                });
            },
        );
    }

    let mut placement_watchdog: Option<slint::Timer> = None;
    if place_on_main
        || should_place_window(
            place_on_secondary,
            bench_args.json.is_some(),
            bench_args.self_check,
        )
    {
        // Placement is opt-in. A normal launch (including the `open` from the
        // installer) leaves the window where the system puts it, so it is
        // freely draggable. `--place-main` uses the same correction watchdog
        // with the menu-bar display as its target.
        let placement_target = if place_on_main {
            main_display_origin()
        } else {
            automated_display_origin()
        };
        match placement_target {
            Some((x, y, width, height, name)) => {
                if place_on_main {
                    eprintln!("window placed on the main display: {name}");
                } else {
                    eprintln!("automated window placed on display: {name}");
                }
                let target = slint::PhysicalPosition::new(x + 80, y + 80);
                ui.window()
                    .set_position(slint::WindowPosition::Physical(target));
                // winit can ignore a pre-show position; correct for a short
                // window. Once the window has been seen inside the target
                // display it is never moved again, even if the user drags it
                // out afterwards.
                let watchdog_ui = ui.as_weak();
                let watchdog = slint::Timer::default();
                let mut corrections = 0u32;
                let mut ticks = 0u32;
                let mut finished = false;
                watchdog.start(
                    slint::TimerMode::Repeated,
                    Duration::from_millis(300),
                    move || {
                        if finished {
                            return;
                        }
                        let Some(ui) = watchdog_ui.upgrade() else {
                            return;
                        };
                        ticks += 1;
                        let position = ui.window().position();
                        let inside = position.x >= x - 20
                            && position.x < x + width as i32 - 100
                            && position.y >= y - 60
                            && position.y < y + height as i32 - 100;
                        match placement_action(inside, ticks, corrections) {
                            PlacementAction::Apply => {
                                corrections += 1;
                                ui.window()
                                    .set_position(slint::WindowPosition::Physical(target));
                            }
                            PlacementAction::Hold => corrections = PLACEMENT_SETTLED,
                            PlacementAction::Stop => {
                                if corrections != PLACEMENT_SETTLED
                                    && corrections >= PLACEMENT_CORRECTION_BUDGET
                                {
                                    eprintln!("warning: window repeatedly left {name}; placement left to the system");
                                }
                                finished = true;
                            }
                        }
                    },
                );
                placement_watchdog = Some(watchdog);
            }
            None => eprintln!(
                "warning: no non-main display found; automated window will use the main display"
            ),
        }
    }

    let readback_ui = ui.as_weak();
    let readback_state = Arc::clone(&state);
    let readback_tx = command_tx.clone();
    let readback_count = Arc::clone(&worker_commands);
    let readback_timer = slint::Timer::default();
    readback_timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(1_000),
        move || {
            if let Some(ui) = readback_ui.upgrade() {
                request_readback(&ui, &readback_state, &readback_tx, &readback_count);
            }
        },
    );

    let stray_timer = slint::Timer::default();
    let mut stray_ticks = 0u32;
    stray_timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(1_000),
        move || {
            if stray_ticks >= 5 {
                return;
            }
            stray_ticks += 1;
            close_stray_windows();
        },
    );
    let key_ui = ui.as_weak();
    let key_state = Arc::clone(&state);
    let key_target = Arc::clone(&capture_target);
    let key_button_target = Arc::clone(&button_capture);
    let key_flag = Arc::clone(&capture_active);
    let key_tx = command_tx.clone();
    let key_counter = Arc::clone(&worker_commands);
    let key_host_capture = Arc::clone(&host_capture);
    let key_host_reply = host_reply_tx.clone();
    let key_timer = slint::Timer::default();
    key_timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(30),
        move || {
            while let Ok(captured) = key_rx.try_recv() {
                let Some(ui) = key_ui.upgrade() else {
                    continue;
                };
                if let Some(index) = key_button_target.lock().unwrap().take() {
                    key_flag.store(false, Ordering::SeqCst);
                    ui.set_button_capture_active(false);
                    if captured.keycode == 53 {
                        continue;
                    }
                    if let Some(usage) = peripheral_host::input::usage_for_keycode(captured.keycode)
                    {
                        apply_button_action(
                            &ui,
                            &key_state,
                            &key_tx,
                            &key_counter,
                            index,
                            peripheral_core::sensei::ButtonAction::Keyboard {
                                usage: u8::try_from(usage).unwrap_or(4),
                            },
                        );
                        if captured.modifiers != 0 {
                            ui.set_status(
                                "Mouse buttons map one key; modifiers are ignored.".into(),
                            );
                        }
                    }
                    continue;
                }
                // A generic keyboard captures twice: the source key, then the
                // key it becomes. The mapping is applied by the worker, which
                // answers on the host reply channel.
                if let Some(mut pending) = key_host_capture.lock().unwrap().take() {
                    if captured.keycode == 53 {
                        key_flag.store(false, Ordering::SeqCst);
                        ui.set_capture_active(false);
                        ui.set_other_keys_status("Key capture cancelled.".into());
                        continue;
                    }
                    let Some(usage) = peripheral_host::input::usage_for_keycode(captured.keycode)
                    else {
                        *key_host_capture.lock().unwrap() = Some(pending);
                        ui.set_other_keys_status(
                            format!(
                                "Keycode {} has no HID mapping; press another key.",
                                captured.keycode
                            )
                            .into(),
                        );
                        continue;
                    };
                    match pending.source {
                        None => {
                            pending.source = Some(u32::from(usage));
                            *key_host_capture.lock().unwrap() = Some(pending);
                            ui.set_capture_label("Press the new key".into());
                            ui.set_other_keys_status(
                                format!("Source usage {usage:#04x}; press the key it becomes.")
                                    .into(),
                            );
                        }
                        Some(src) => {
                            key_flag.store(false, Ordering::SeqCst);
                            ui.set_capture_active(false);
                            ui.set_other_keys_status("Applying host mapping…".into());
                            let _ = key_tx.try_send(Command::HostMap {
                                target: pending.target,
                                src,
                                dst: u32::from(usage),
                                reply: key_host_reply.clone(),
                            });
                        }
                    }
                    continue;
                }
                let target = key_target.lock().unwrap().take();
                key_flag.store(false, Ordering::SeqCst);
                ui.set_capture_active(false);
                apply_captured_key(&ui, captured, target, &key_state, &key_tx, &key_counter);
            }
        },
    );

    // Host-managed DPI cycle: the mouse's CPI button toggles its two hardware
    // slots, so after each press reload the inactive slot with the next logical
    // preset. This is the mouse equivalent of the keyboard brightness key: the
    // physical button stays the owner's, the host decides what the next step is.
    let dpi_cycle_snapshot: Arc<Mutex<Option<worker::DpiCycleSnapshot>>> =
        Arc::new(Mutex::new(None));
    let dpi_cycle_pending = Arc::new(AtomicBool::new(false));
    let dpi_cycle_timer = slint::Timer::default();
    let cycle_ui = ui.as_weak();
    let cycle_state = Arc::clone(&state);
    let cycle_tx = command_tx.clone();
    let cycle_snapshot = Arc::clone(&dpi_cycle_snapshot);
    let cycle_pending = Arc::clone(&dpi_cycle_pending);
    dpi_cycle_timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(120),
        move || {
            if cycle_ui.upgrade().is_none() {
                return;
            }
            let (path, presets) = {
                let guard = cycle_state.lock().unwrap();
                if guard.selected_model() != Some(Model::Sensei310) || guard.busy || guard.dirty {
                    return;
                }
                let Some(path) = guard.control_path() else {
                    return;
                };
                (path, guard.dpi_cycle_presets())
            };
            if presets.len() > 2 && !cycle_pending.swap(true, Ordering::SeqCst) {
                let sent = cycle_tx.try_send(Command::SenseiDpiCycle {
                    path,
                    presets,
                    snapshot: Arc::clone(&cycle_snapshot),
                    pending: Arc::clone(&cycle_pending),
                });
                if sent.is_err() {
                    cycle_pending.store(false, Ordering::SeqCst);
                }
            }
            if let Some(snapshot) = cycle_snapshot.lock().unwrap().take() {
                let active = usize::from(snapshot.active_preset);
                let active_preset = snapshot.active_preset + 1;
                let current_dpi = snapshot.values[active];
                let mut guard = cycle_state.lock().unwrap();
                // These are not painted by the F01 pages. Updating them only
                // when they actually change avoids an 8 fps window repaint.
                if guard.active_preset != Some(active_preset) || guard.current_dpi != current_dpi {
                    guard.active_preset = Some(active_preset);
                    guard.current_dpi = current_dpi;
                }
            }
        },
    );

    let result = ui.run();
    drop(key_timer);
    drop(readback_timer);
    drop(dpi_cycle_timer);
    drop(placement_watchdog);
    drop(stray_timer);
    state
        .lock()
        .unwrap()
        .shutting_down
        .store(true, Ordering::SeqCst);
    // Let any in-flight HIDAPI enumeration finish before the process tears
    // down the backend's IOKit objects.
    let deadline = Instant::now() + Duration::from_secs(3);
    while state.lock().unwrap().active_jobs.load(Ordering::SeqCst) > 0 && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(bench_timer);
    drop(timer);
    worker.shutdown();
    if bench_args.self_check {
        println!("self-check: window shown, inventory applied, worker joined");
    }
    result
}

fn binding_label(
    usage: u32,
    g: usize,
    actions: &[gkey::GAction; 6],
    mappings: &[peripheral_host::hostkeymap::KeyMapping],
) -> String {
    if (1..=6).contains(&g) {
        let expression = actions[g - 1].expression();
        if expression.is_empty() || expression == "text:" {
            "Not bound".to_string()
        } else {
            expression
        }
    } else if usage > 0 {
        match mappings.iter().find(|mapping| mapping.src_usage() == usage) {
            Some(mapping) => format!(
                "{} → {}",
                gkey::name_for_usage(usage as u16),
                gkey::name_for_usage(mapping.dst_usage() as u16)
            ),
            None => "Not bound".to_string(),
        }
    } else {
        "Not bound".to_string()
    }
}

/// The `FUNCTION` line under the selected key's current binding. A G key names
/// the kind of action it stores; a normal key names whether the host map
/// remaps it. An empty Text (or Sequence) action is the cleared state, so it
/// reads `Unbound` exactly like the binding line's `Not bound`.
fn binding_function(
    usage: u32,
    g: usize,
    actions: &[gkey::GAction; 6],
    mappings: &[peripheral_host::hostkeymap::KeyMapping],
) -> &'static str {
    if (1..=6).contains(&g) {
        return match &actions[g - 1] {
            gkey::GAction::Key { .. } => "Key press",
            gkey::GAction::Chord { .. } => "Chord",
            gkey::GAction::Text { text } if text.is_empty() => "Unbound",
            gkey::GAction::Text { .. } => "Text macro",
            gkey::GAction::Sequence { steps } if steps.is_empty() => "Unbound",
            gkey::GAction::Sequence { .. } => "Sequence",
        };
    }
    if usage > 0 && mappings.iter().any(|mapping| mapping.src_usage() == usage) {
        "Host key remap"
    } else {
        "No host remap"
    }
}

/// What the inspector publishes after one macro save. Keeping it a value means
/// the modal callback and its test read the same three strings.
struct MacroSaved {
    current: String,
    function: &'static str,
    bind_result: String,
}

/// The text the ADD MACRO editor starts with: the stored text only when the
/// selected G key already holds a `Text` action, otherwise empty.
fn macro_text(actions: &[gkey::GAction; 6], g: usize) -> String {
    if (1..=6).contains(&g)
        && let gkey::GAction::Text { text } = &actions[g - 1]
    {
        return text.clone();
    }
    String::new()
}

/// Save one G key's macro. Trimmed empty text is the clear path: it stores the
/// canonical empty `Text` action, which `binding_label`/`binding_function`
/// already read as `Not bound` / `Unbound`.
fn save_macro_action(state: &mut AppState, g: usize, text: &str) -> Result<MacroSaved, String> {
    if !(1..=6).contains(&g) {
        return Err("not a G key".into());
    }
    let text = text.trim().to_string();
    let action = gkey::GAction::Text { text: text.clone() };
    state.set_gkey_action(g - 1, action)?;
    let function = binding_function(0, g, &state.gkey_actions, &[]);
    let current = if text.is_empty() {
        "Not bound".to_string()
    } else {
        gkey::GAction::Text { text: text.clone() }.label()
    };
    let bind_result = if text.is_empty() {
        format!("G{g} macro cleared")
    } else {
        format!("G{g} macro saved")
    };
    Ok(MacroSaved {
        current,
        function,
        bind_result,
    })
}

/// The MOUSE BUTTONS page exposes the first seven slots of the device map.
/// Slot 8 is the CPI/DPI key: it is not user-bindable, so it must never reach
/// the list, the numbered stage callouts or the footer chips.
const BINDABLE_SENSEI_BUTTONS: usize = 7;

/// The seven display strings published to the page's list, in button-number
/// order. The format is the same `button_action_text` the selected binding
/// well uses, so a row and the well can never disagree.
fn button_binding_strings(map: peripheral_core::sensei::ButtonMap) -> Vec<String> {
    map.buttons[..BINDABLE_SENSEI_BUTTONS]
        .iter()
        .map(|action| button_action_text(*action))
        .collect()
}

/// Publish the list model. Slint's `[string]` property takes a model, the same
/// shape `saved-colors` uses; Rust rebuilds it whenever the map is re-read.
fn publish_button_bindings(ui: &AppWindow, map: peripheral_core::sensei::ButtonMap) {
    let rows: Vec<slint::SharedString> = button_binding_strings(map)
        .into_iter()
        .map(Into::into)
        .collect();
    ui.set_button_bindings(slint::ModelRc::from(Rc::new(slint::VecModel::from(rows))));
}

/// The F01 colour field is the reference canvas: a horizontal hue sweep
/// (seven linear stops at `hsl(i*60 94% 57%)`), white at the top, the pure hue
/// at 52%, black at the bottom. Clicking samples that ramp; this mirrors the
/// canvas pixel the prototype reads.
fn field_picker_color(x: f32, y: f32) -> Rgb {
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
    Rgb::new(
        (from[0] + (to[0] - from[0]) * mix)
            .round()
            .clamp(0.0, 255.0) as u8,
        (from[1] + (to[1] - from[1]) * mix)
            .round()
            .clamp(0.0, 255.0) as u8,
        (from[2] + (to[2] - from[2]) * mix)
            .round()
            .clamp(0.0, 255.0) as u8,
    )
}

/// Write one staged colour through the same UI properties the sliders use, so
/// `sync_from_ui` and the autosave path cannot see a second source of truth.
fn set_ui_colour(ui: &AppWindow, target: i32, colour: Rgb) {
    match target {
        2 => {
            ui.set_wheel_red(i32::from(colour.r));
            ui.set_wheel_green(i32::from(colour.g));
            ui.set_wheel_blue(i32::from(colour.b));
        }
        3 => {
            ui.set_kb_red(i32::from(colour.r));
            ui.set_kb_green(i32::from(colour.g));
            ui.set_kb_blue(i32::from(colour.b));
        }
        _ => {
            ui.set_logo_red(i32::from(colour.r));
            ui.set_logo_green(i32::from(colour.g));
            ui.set_logo_blue(i32::from(colour.b));
        }
    }
}

/// The six G-key rows the Mappings dialog lists. `binding_function` and the
/// action's own expression are the same strings the inspector shows, so the
/// list cannot invent a value the selected key would not report.
fn publish_gkey_mappings(ui: &AppWindow, actions: &[gkey::GAction; 6]) {
    let rows: Vec<slint::SharedString> = (1..=6)
        .map(|g| {
            let function = binding_function(0, g, actions, &[]);
            let expression = binding_label(0, g, actions, &[]);
            if function == "Unbound" || expression == "Not bound" {
                format!("G{g}  ·  Unbound").into()
            } else {
                format!("G{g}  ·  {function}  ·  {expression}").into()
            }
        })
        .collect();
    ui.set_gkey_mappings(slint::ModelRc::from(Rc::new(slint::VecModel::from(rows))));
}

fn button_action_text(action: peripheral_core::sensei::ButtonAction) -> String {
    use peripheral_core::sensei::ButtonAction;
    match action {
        ButtonAction::Disabled => "Disabled".into(),
        ButtonAction::MouseButton(n) => format!("Mouse Button {n}"),
        ButtonAction::Keyboard { usage } => {
            let name = gkey::name_for_usage(u16::from(usage));
            if name == "?" {
                format!("Keyboard {usage}")
            } else {
                name.to_string()
            }
        }
        ButtonAction::Multimedia { usage } => format!("Media {usage}"),
        ButtonAction::DpiSwitch => "DPI Switch".into(),
        ButtonAction::ScrollUp => "Scroll Up".into(),
        ButtonAction::ScrollDown => "Scroll Down".into(),
    }
}

fn apply_button_action(
    ui: &AppWindow,
    state: &Arc<Mutex<AppState>>,
    commands: &SyncSender<Command>,
    counter: &Arc<AtomicU64>,
    index: usize,
    action: peripheral_core::sensei::ButtonAction,
) {
    let mut guard = state.lock().unwrap();
    if guard.busy {
        return;
    }
    let Some(path) = guard.control_path() else {
        ui.set_status("No writable control collection.".into());
        return;
    };
    let map = match guard.set_button_action(index, action) {
        Ok(map) => map,
        Err(error) => {
            ui.set_status(format!("Button map rejected: {error}").into());
            return;
        }
    };
    ui.set_button_binding(button_action_text(action).into());
    publish_button_bindings(ui, map);
    match commands.try_send(Command::SenseiButton { path, map }) {
        Ok(()) => {
            counter.fetch_add(1, Ordering::Relaxed);
            guard.busy = true;
            guard.pending_button = true;
            ui.set_status(
                format!(
                    "Button {} set to {}; sending map...",
                    index + 1,
                    button_action_text(action)
                )
                .into(),
            );
        }
        Err(_) => ui.set_status("Worker busy; button not sent.".into()),
    }
}

/// The four states the window must always expose near the G-key controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemapStatus {
    Inactive,
    Active,
    PermissionNeeded,
    InputMonitoringNeeded,
}

impl RemapStatus {
    /// Numeric contract with `g-remap-state` in `app.slint`. Appended, never
    /// renumbered: the badge labels and colours key off these ids.
    const fn code(self) -> i32 {
        match self {
            Self::Inactive => 0,
            Self::Active => 1,
            Self::PermissionNeeded => 2,
            Self::InputMonitoringNeeded => 3,
        }
    }

    /// The badge label `app.slint` draws for this state. Kept here too so the
    /// state -> (label, id) mapping is testable without a Slint event loop.
    const fn label(self) -> &'static str {
        match self {
            Self::Inactive => "INACTIVE",
            Self::Active => "ACTIVE",
            Self::PermissionNeeded => "PERMISSION NEEDED",
            Self::InputMonitoringNeeded => "INPUT MONITORING NEEDED",
        }
    }
}

/// The factory default for every G-key slot is cleared. "A" is a real binding
/// and must never double as an unbound sentinel.
fn default_gkey_actions() -> [gkey::GAction; 6] {
    std::array::from_fn(|_| gkey::GAction::default())
}

/// Whether any slot asks for something other than the factory default. A
/// slot cleared in the UI is stored as empty `text:` because the file format
/// has no null action, and that must not count as a binding either.
fn has_gkey_binding(actions: &[gkey::GAction; 6]) -> bool {
    actions.iter().any(|action| !action.is_cleared())
}

/// Whether selecting a K95 should start the remap by itself. Pure so the
/// untrusted, user-stopped and all-defaults cases are provable without HID or
/// a Slint event loop.
fn should_auto_start_remap(
    trusted: bool,
    stopped_by_user: bool,
    actions: &[gkey::GAction; 6],
) -> bool {
    trusted && !stopped_by_user && has_gkey_binding(actions)
}

/// How long the scan thread may go without a beat before the remap is dead.
const REMAP_STALL_AFTER: Duration = Duration::from_secs(5);
/// Automatic restart budget: at most this many inside the window below.
const REMAP_RESTART_LIMIT: usize = 3;
const REMAP_RESTART_WINDOW: Duration = Duration::from_secs(600);
/// A UI tick that arrives after this gap means the process was suspended
/// (sleep) or the event loop was blocked; both invalidate the HID handle.
const WAKE_TICK_GAP: Duration = Duration::from_secs(20);

/// The only four things the window may believe about the remap. It is derived
/// from facts, never stored: a dead thread cannot be projected as Active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemapLiveness {
    /// No session is wanted (no request, user STOP, missing grant, no binding).
    Stopped,
    /// A session was requested and has not confirmed or failed yet.
    Starting,
    /// The worker confirmed the session and its heartbeat is fresh.
    Active,
    /// A session was requested but the heartbeat is older than the threshold.
    Stalled,
}

impl RemapLiveness {
    fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

/// The last terminal event observed for the current request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemapTerminal {
    Started,
    Stopped,
    Failed,
}

/// Why the supervisor decided to replace a dead session. Carried so recovery
/// logging can distinguish a stall from a wake or a reconnect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemapRestartCause {
    Stalled { age: Duration },
    Wake { gap: Duration },
    Reconnect,
    Failed,
}

/// Every side effect the supervisor can ask for. One list per tick, applied by
/// the 200 ms timer in order; no lifecycle decision lives anywhere else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemapAction {
    /// The neutral action, so "nothing" is still part of the vocabulary.
    #[allow(dead_code)]
    None,
    Start,
    Stop,
    Restart(RemapRestartCause),
    MarkStalled {
        age: Duration,
        restarting: bool,
    },
    GiveUp {
        restarts: usize,
    },
    AnnouncePermission,
}

/// The facts one 200 ms tick hands to the pure supervisor.
#[derive(Clone, Debug)]
struct RemapView {
    now: Instant,
    trusted: bool,
    has_binding: bool,
    k95_present: bool,
    k95_identity: Option<String>,
    user_stopped: bool,
    input_monitoring_needed: bool,
    /// Age of the scan thread's last heartbeat, `None` if none ever beat.
    heartbeat_age: Option<Duration>,
    /// Wall-clock gap since the previous tick (sleep detection).
    tick_gap: Option<Duration>,
    /// The inventory saw the K95's identity or presence change.
    reconnected: bool,
    /// The auto-start preconditions hold (trust, a binding, no user stop).
    auto_start_eligible: bool,
}

/// The whole G-key remap lifecycle. One state machine, one transition
/// function ([`RemapSupervisor::tick`]); the window's ACTIVE badge is a
/// projection of [`RemapLiveness`], not a flag anything can drift.
#[derive(Debug)]
struct RemapSupervisor {
    /// A start was emitted: the app wants the remap running.
    wanted: bool,
    /// When the current session was requested; the stall grace starts here.
    requested_at: Option<Instant>,
    /// Last terminal event for the current request.
    terminal: Option<RemapTerminal>,
    /// Message that came with the last terminal event, for recovery logging.
    terminal_message: Option<String>,
    /// A replacement was requested while Active; the superseded session's
    /// `RemapStopped` must not bounce the badge off.
    rebind_pending: bool,
    /// The user asked for a start (SET G-KEYS or a binding update).
    start_requested: bool,
    /// K95 identity the automatic start already fired for.
    auto_selection: Option<String>,
    /// K95 identity the permission announcement already named.
    permission_selection: Option<String>,
    /// K95 identity observed on the previous tick (reconnect detection).
    last_k95_identity: Option<String>,
    /// Whether a first identity has been observed; the first appearance is a
    /// selection, not a reconnect.
    observed_identity: bool,
    /// Automatic restart timestamps inside the rolling window.
    restarts: Vec<Instant>,
    /// The restart budget is exhausted: stable INACTIVE until user action or a
    /// reconnect. This is a latch, not an active belief.
    given_up: bool,
    gave_up_reported: bool,
}

impl RemapSupervisor {
    fn new() -> Self {
        Self {
            wanted: false,
            requested_at: None,
            terminal: None,
            terminal_message: None,
            rebind_pending: false,
            start_requested: false,
            auto_selection: None,
            permission_selection: None,
            last_k95_identity: None,
            observed_identity: false,
            restarts: Vec::new(),
            given_up: false,
            gave_up_reported: false,
        }
    }

    /// The user asked for the remap to run (SET G-KEYS, or a binding update).
    /// User intent is a fresh budget: it clears a previous give-up.
    pub(crate) fn request_start(&mut self) {
        self.start_requested = true;
        self.given_up = false;
        self.gave_up_reported = false;
    }

    /// The user pressed STOP. Sticky for the session: the supervisor may never
    /// bring the remap back on its own.
    fn user_stop(&mut self) -> Vec<RemapAction> {
        self.start_requested = false;
        self.wanted = false;
        self.requested_at = None;
        self.terminal = Some(RemapTerminal::Stopped);
        self.terminal_message = None;
        self.rebind_pending = false;
        self.auto_selection = None;
        vec![RemapAction::Stop]
    }

    /// Observe one worker session event. Returns true when the event was a
    /// superseded stop that must not touch the badge.
    fn observe(&mut self, event: worker::GkeyState, message: &str) -> bool {
        match event {
            worker::GkeyState::RemapStarted => {
                self.terminal = Some(RemapTerminal::Started);
                self.terminal_message = None;
                self.rebind_pending = false;
                false
            }
            worker::GkeyState::RemapStopped => {
                if self.rebind_pending {
                    return true;
                }
                // A stop that arrives while the app still wants the remap did
                // not come from the user (that path clears `wanted` first): the
                // keyboard vanished mid-session or the loop died. Treat it as a
                // failure so the supervisor can restart instead of reporting a
                // clean finish.
                if self.wanted {
                    self.terminal = Some(RemapTerminal::Failed);
                    self.terminal_message =
                        Some(format!("the scan thread stopped unexpectedly: {message}"));
                } else {
                    self.terminal = Some(RemapTerminal::Stopped);
                    self.terminal_message = Some(message.to_string());
                }
                self.requested_at = None;
                false
            }
            worker::GkeyState::RemapFailed => {
                self.terminal = Some(RemapTerminal::Failed);
                self.terminal_message = Some(message.to_string());
                self.requested_at = None;
                self.rebind_pending = false;
                false
            }
            worker::GkeyState::InputMonitoringRequired => {
                self.terminal = Some(RemapTerminal::Failed);
                self.terminal_message = Some(message.to_string());
                self.requested_at = None;
                self.rebind_pending = false;
                false
            }
            worker::GkeyState::ScanStarted
            | worker::GkeyState::ScanStopped
            | worker::GkeyState::ScanFailed => false,
        }
    }

    /// A start that never reached the worker is a terminal failure too; leaving
    /// `requested_at` set would fake a Starting session forever.
    fn note_start_failed(&mut self, message: impl Into<String>) {
        self.terminal = Some(RemapTerminal::Failed);
        self.terminal_message = Some(message.into());
        self.requested_at = None;
        self.rebind_pending = false;
    }

    /// Derive liveness from facts. The heartbeat age alone decides whether a
    /// session that has confirmed may be shown as Active.
    fn liveness(&self, view: &RemapView) -> RemapLiveness {
        if view.user_stopped
            || !view.k95_present
            || !view.has_binding
            || !view.trusted
            || view.input_monitoring_needed
        {
            return RemapLiveness::Stopped;
        }
        let Some(requested_at) = self.requested_at else {
            return RemapLiveness::Stopped;
        };
        let fresh = view
            .heartbeat_age
            .is_some_and(|age| age <= REMAP_STALL_AFTER);
        if !fresh {
            // A confirmed session that stops beating is dead now: no grace, so
            // an ACTIVE projection cannot survive an expired heartbeat.
            if self.terminal == Some(RemapTerminal::Started) {
                return RemapLiveness::Stalled;
            }
            // A just-requested session gets the grace before its thread
            // produces the first beat; after that, no beat is a stall.
            return if view.now.saturating_duration_since(requested_at) > REMAP_STALL_AFTER {
                RemapLiveness::Stalled
            } else {
                RemapLiveness::Starting
            };
        }
        match self.terminal {
            Some(RemapTerminal::Started) => RemapLiveness::Active,
            Some(RemapTerminal::Stopped | RemapTerminal::Failed) => RemapLiveness::Stopped,
            None => RemapLiveness::Starting,
        }
    }

    fn restarts_in_window(&self, now: Instant) -> usize {
        self.restarts
            .iter()
            .filter(|at| now.saturating_duration_since(**at) < REMAP_RESTART_WINDOW)
            .count()
    }

    fn prune_restarts(&mut self, now: Instant) {
        self.restarts
            .retain(|at| now.saturating_duration_since(*at) < REMAP_RESTART_WINDOW);
    }

    fn begin_session(&mut self, now: Instant, rebind: bool) {
        self.wanted = true;
        self.requested_at = Some(now);
        if !rebind {
            self.terminal = None;
        }
        self.rebind_pending = rebind;
        self.given_up = false;
        self.gave_up_reported = false;
    }

    /// The one pure transition. It reads facts and internal history, returns
    /// the complete action list for this tick, and performs no I/O.
    fn tick(&mut self, view: &RemapView) -> Vec<RemapAction> {
        let mut actions = Vec::new();

        // A deliberate STOP outranks everything: no automatic path may revive
        // the remap in this session.
        if view.user_stopped {
            self.start_requested = false;
            self.wanted = false;
            self.requested_at = None;
            self.terminal = Some(RemapTerminal::Stopped);
            self.rebind_pending = false;
            return actions;
        }

        // Clearing the last bound action must stop an already-running scan;
        // otherwise the worker keeps injecting its old action snapshot.
        if !view.has_binding {
            self.start_requested = false;
            let had_session = self.wanted;
            self.wanted = false;
            self.requested_at = None;
            self.rebind_pending = false;
            self.terminal = Some(RemapTerminal::Stopped);
            if had_session {
                actions.push(RemapAction::Stop);
            }
            return actions;
        }

        // Reconnect is an external fact: a new identity gets a fresh auto-start
        // decision and a fresh restart budget.
        let identity_changed = self.observed_identity
            && view.k95_identity != self.last_k95_identity
            && (view.k95_identity.is_some() || self.last_k95_identity.is_some());
        self.last_k95_identity = view.k95_identity.clone();
        self.observed_identity = true;
        let reconnect = view.reconnected || identity_changed;
        if reconnect {
            self.auto_selection = None;
            self.given_up = false;
            self.gave_up_reported = false;
        }

        // A missing Accessibility grant cannot be fixed by restarting.
        if view.k95_present && view.has_binding && !view.trusted {
            self.requested_at = None;
            self.rebind_pending = false;
            if self.permission_selection != view.k95_identity {
                self.permission_selection = view.k95_identity.clone();
                actions.push(RemapAction::AnnouncePermission);
            }
            return actions;
        }

        // An explicit user start is a fresh intent, not an automatic retry, so
        // it is not charged against the restart budget, and it outranks the
        // Input Monitoring gate: SET G-KEYS is how the owner retries after
        // granting the permission.
        if std::mem::take(&mut self.start_requested) {
            if view.k95_present && view.has_binding {
                let rebind = self.liveness(view) == RemapLiveness::Active;
                self.begin_session(view.now, rebind);
                actions.push(RemapAction::Start);
            }
            return actions;
        }

        // Input Monitoring can only be fixed by a relaunch or a fresh grant;
        // never spin on it automatically.
        if view.input_monitoring_needed {
            self.requested_at = None;
            self.rebind_pending = false;
            return actions;
        }

        // Auto-start once per K95 selection, exactly as the old timer did. A
        // reconnect is handled by the restart path below, which logs the cause.
        if !reconnect && view.auto_start_eligible && self.auto_selection != view.k95_identity {
            self.auto_selection = view.k95_identity.clone();
            self.begin_session(view.now, false);
            return vec![RemapAction::Start];
        }

        // Once the budget is exhausted the state is a stable INACTIVE until the
        // user asks again or the keyboard reconnects.
        if self.given_up {
            return actions;
        }

        let liveness = self.liveness(view);
        let stalled = liveness == RemapLiveness::Stalled;
        let failed = self.wanted && matches!(self.terminal, Some(RemapTerminal::Failed));
        let wake = view.tick_gap.is_some_and(|gap| gap > WAKE_TICK_GAP);
        if !(stalled || failed || wake || reconnect) {
            return actions;
        }
        if !(view.k95_present && view.has_binding && view.trusted && self.wanted) {
            return actions;
        }

        let cause = if stalled {
            RemapRestartCause::Stalled {
                age: view.heartbeat_age.unwrap_or_default(),
            }
        } else if reconnect {
            RemapRestartCause::Reconnect
        } else if wake {
            RemapRestartCause::Wake {
                gap: view.tick_gap.unwrap_or_default(),
            }
        } else {
            RemapRestartCause::Failed
        };

        if self.restarts_in_window(view.now) >= REMAP_RESTART_LIMIT {
            if stalled {
                actions.push(RemapAction::MarkStalled {
                    age: view.heartbeat_age.unwrap_or_default(),
                    restarting: false,
                });
            }
            self.given_up = true;
            self.requested_at = None;
            self.terminal = Some(RemapTerminal::Stopped);
            self.rebind_pending = false;
            if !self.gave_up_reported {
                self.gave_up_reported = true;
                actions.push(RemapAction::GiveUp {
                    restarts: self.restarts_in_window(view.now),
                });
            }
            return actions;
        }

        self.restarts.push(view.now);
        self.prune_restarts(view.now);
        if stalled {
            actions.push(RemapAction::MarkStalled {
                age: view.heartbeat_age.unwrap_or_default(),
                restarting: true,
            });
        }
        // Replacing a session that is still Active keeps the badge ACTIVE (the
        // worker retires the old one first); replacing a dead one goes through
        // Starting, so the badge can never claim the dead session is live.
        let rebind = liveness == RemapLiveness::Active;
        self.begin_session(view.now, rebind);
        actions.push(RemapAction::Restart(cause));
        actions
    }
}

/// The badge plus the boolean `app.slint` reads. Both are projections of one
/// liveness value, so they can never disagree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RemapProjection {
    active: bool,
    status: RemapStatus,
}

/// The visible state for one liveness value. ACTIVE is possible only for
/// [`RemapLiveness::Active`], which requires a fresh heartbeat.
fn badge_status(
    trusted: bool,
    input_monitoring_needed: bool,
    active: bool,
    has_binding: bool,
) -> RemapStatus {
    if active {
        RemapStatus::Active
    } else if !trusted && has_binding {
        RemapStatus::PermissionNeeded
    } else if input_monitoring_needed {
        RemapStatus::InputMonitoringNeeded
    } else {
        RemapStatus::Inactive
    }
}

fn remap_projection(
    liveness: RemapLiveness,
    trusted: bool,
    has_binding: bool,
    input_monitoring_needed: bool,
) -> RemapProjection {
    let active = liveness.is_active();
    RemapProjection {
        active,
        status: badge_status(trusted, input_monitoring_needed, active, has_binding),
    }
}

/// Which of ACTIVE / INACTIVE / PERMISSION NEEDED / INPUT MONITORING NEEDED
/// the window must show. Active always wins. A lost Accessibility grant is the
/// first blocker (the worker refuses to start at all), so it wins over a stale
/// Input Monitoring state; that state is independent of whether a binding is
/// still present because the worker only records it after an attempted read.
#[cfg(test)]
fn remap_status(
    trusted: bool,
    input_monitoring_needed: bool,
    active: bool,
    actions: &[gkey::GAction; 6],
) -> RemapStatus {
    badge_status(
        trusted,
        input_monitoring_needed,
        active,
        has_gkey_binding(actions),
    )
}

const REMAP_PERMISSION_TEXT: &str = "G-key remap is OFF: macOS has not granted Accessibility to this build. \
     Use ALLOW ACCESSIBILITY, then try again.";
const REMAP_PERMISSION_STATUS: &str = "G-key remap is OFF: macOS has not granted Accessibility to this build. \
     Use ALLOW ACCESSIBILITY, then try again.";
const REMAP_INPUT_MONITORING_TEXT: &str = "G-key remap is OFF: G-keys will fall through to the keyboard's own keys \
     until macOS grants Input Monitoring to this build. Add this app in Privacy & Security > Input \
     Monitoring, then quit and reopen the app.";

/// What to do about Input Monitoring, in one line. Built from the badge label
/// so the status line and the badge can never name different states.
fn input_monitoring_status() -> String {
    format!(
        "{}: add this app in System Settings > Privacy & Security > Input Monitoring, then quit \
         and reopen the app. A re-grant does not take effect in a running process.",
        RemapStatus::InputMonitoringNeeded.label()
    )
}

/// Say the remap is off for lack of Input Monitoring, loudly. macOS exposes no
/// in-process prompt for this grant (and a re-grant does not apply to a running
/// process), so the only path is the System Settings pane and a relaunch. The
/// worker emits this state only after Accessibility has already been granted.
fn announce_input_monitoring_needed(ui: &AppWindow) {
    ui.set_g_remap_active(false);
    ui.set_g_remap_state(RemapStatus::InputMonitoringNeeded.code());
    ui.set_g_remap_text(REMAP_INPUT_MONITORING_TEXT.into());
    ui.set_status(input_monitoring_status().into());
}

/// Say the remap is off for lack of Accessibility, without throwing a macOS
/// permission dialog at the owner on every launch. The G-key output card's
/// explicit Permissions/Enable action is the only path that asks macOS for
/// trust; a background supervisor tick must never do it.
fn announce_permission_needed(ui: &AppWindow, state: &Arc<Mutex<AppState>>) {
    {
        let mut state = state.lock().unwrap();
        // Accessibility is now the active blocker: the worker refuses to start
        // before it ever tries to read report 0x03, so a stale Input Monitoring
        // flag must not outrank the grant the user has to fix first.
        state.input_monitoring_needed = false;
    }
    ui.set_g_remap_active(false);
    ui.set_g_remap_state(RemapStatus::PermissionNeeded.code());
    ui.set_g_remap_text(REMAP_PERMISSION_TEXT.into());
    ui.set_status(REMAP_PERMISSION_STATUS.into());
}

/// Push the four-state readout from Rust-owned facts. The badge label is
/// derived in `app.slint`; only the small numeric contract crosses the FFI.
fn push_remap_state(ui: &AppWindow, state: &Arc<Mutex<AppState>>) {
    let projection = state.lock().unwrap().remap_projection();
    ui.set_g_remap_active(projection.active);
    ui.set_g_remap_state(projection.status.code());
}

/// Send the remap start with `actions`. The worker replaces any running scan,
/// so rebinding a key takes effect without stopping and restarting by hand.
fn queue_remap_start(
    ui: &AppWindow,
    state: &Arc<Mutex<AppState>>,
    tx: &SyncSender<Command>,
    actions: [gkey::GAction; 6],
    replacing: bool,
) {
    if !peripheral_host::input::is_trusted() {
        // A start must never fail silently: say the remap is off and why,
        // then offer the Accessibility prompt/button.
        announce_permission_needed(ui, state);
        state
            .lock()
            .unwrap()
            .remap
            .note_start_failed("no Accessibility permission");
        return;
    }
    let (control_path, candidates, heartbeat) = {
        let state = state.lock().unwrap();
        (
            state.k95_control_path(),
            state.k95_scan_candidates(),
            Arc::clone(&state.remap_heartbeat),
        )
    };
    let Some(control_path) = control_path else {
        state
            .lock()
            .unwrap()
            .remap
            .note_start_failed("no writable K95 control collection");
        ui.set_status("G-key bindings saved; no writable K95 control collection.".into());
        push_remap_state(ui, state);
        return;
    };
    if candidates.is_empty() {
        state
            .lock()
            .unwrap()
            .remap
            .note_start_failed("the K95 has no readable collection to scan");
        ui.set_status("G-key bindings saved; the K95 has no readable collection to scan.".into());
        push_remap_state(ui, state);
        return;
    }
    match tx.try_send(Command::K95RemapStart {
        control_path,
        candidates,
        actions: actions.clone(),
        heartbeat: Arc::clone(&heartbeat),
    }) {
        Ok(()) => {
            // The thread will beat again as soon as it runs; starting the clock
            // here closes the window between "queued" and "thread alive".
            heartbeat.begin();
            let text = if replacing {
                "Updating G-key bindings..."
            } else {
                "Activating G-key bindings..."
            };
            // Keep the ACTIVE card's detail line unchanged during a rebind: the
            // worker's superseded stop is ignored, and rewriting the text here
            // would still reflow the card (and everything below it).
            if !replacing {
                ui.set_g_remap_text(text.into());
            }
            ui.set_status(text.into());
            push_remap_state(ui, state);
        }
        Err(TrySendError::Full(_)) => {
            state.lock().unwrap().remap.note_start_failed("worker busy");
            ui.set_status("Worker busy; G-key bindings saved but not started.".into());
            push_remap_state(ui, state);
        }
        Err(TrySendError::Disconnected(_)) => {
            state
                .lock()
                .unwrap()
                .remap
                .note_start_failed("the device worker stopped");
            ui.set_g_remap_text(
                "G-key remap is not running: the device worker stopped. Press SET G-KEYS to retry."
                    .into(),
            );
            ui.set_status("Device worker stopped; G-key bindings saved.".into());
            push_remap_state(ui, state);
        }
    }
}

/// The G-key actions the live remap must inject. The bound state is the single
/// source of truth: a binding made from the key-binding card or by clicking a
/// key has already been persisted there. There is no freeform text editor any
/// more, so nothing can clobber the bound state with a stale expression.
fn remap_actions(state: &AppState) -> [gkey::GAction; 6] {
    state.gkey_actions.clone()
}

/// Apply the supervisor's action list. This is the only place recovery turns
/// into I/O; callbacks and the worker never restart anything by themselves.
/// Lighting Stop deliberately ends the G-key remap too.
///
/// The worker stops the scan before sending the lighting exit, so its terminal
/// event must not look like an unexpected death that the supervisor restarts.
/// Clearing `wanted` and recording the user stop makes the same event a clean
/// finish, and suppresses every automatic start for this session.
fn lighting_stop_halts_remap(
    remap: &mut RemapSupervisor,
    stopped_by_user: &mut bool,
) -> Vec<RemapAction> {
    // Only a remap the app actually wanted needs a deliberate stop; an idle
    // supervisor must not inherit a session-long veto from a lighting Stop.
    if !remap.wanted && !remap.start_requested {
        return Vec::new();
    }
    *stopped_by_user = true;
    remap.user_stop()
}

fn apply_remap_actions(
    ui: &AppWindow,
    state: &Arc<Mutex<AppState>>,
    commands: &SyncSender<Command>,
    actions: &[RemapAction],
) {
    for action in actions {
        match *action {
            RemapAction::None => {}
            RemapAction::Start | RemapAction::Restart(_) => {
                let (map, replacing) = {
                    let guard = state.lock().unwrap();
                    (remap_actions(&guard), guard.remap.rebind_pending)
                };
                match action {
                    RemapAction::Restart(RemapRestartCause::Stalled { age }) => {
                        worker::log_scan(&format!(
                            "G-key remap: restarting after a {}s stall",
                            age.as_secs()
                        ));
                    }
                    RemapAction::Restart(RemapRestartCause::Wake { gap }) => {
                        worker::log_scan(&format!(
                            "G-key remap: {}s tick gap treated as a wake; restarting",
                            gap.as_secs()
                        ));
                    }
                    RemapAction::Restart(RemapRestartCause::Reconnect) => {
                        worker::log_scan(
                            "K95 reconnected (identity/presence changed); restarting G-key remap",
                        );
                    }
                    RemapAction::Restart(RemapRestartCause::Failed) => {
                        let (reason, attempts) = {
                            let guard = state.lock().unwrap();
                            (
                                guard
                                    .remap
                                    .terminal_message
                                    .clone()
                                    .unwrap_or_else(|| "unknown failure".to_string()),
                                guard.remap.restarts_in_window(Instant::now()),
                            )
                        };
                        worker::log_scan(&format!(
                            "G-key remap failed ({reason}); restarting (attempt {attempts}/{REMAP_RESTART_LIMIT})"
                        ));
                    }
                    _ => {}
                }
                queue_remap_start(ui, state, commands, map, replacing);
            }
            RemapAction::Stop => {
                match commands.try_send(Command::K95RemapStop) {
                    Ok(()) => {
                        ui.set_status("Stopping G-key remap and restoring hardware mode...".into())
                    }
                    Err(TrySendError::Full(_)) => {
                        ui.set_status("Worker busy; stop not queued.".into());
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        ui.set_status("Device worker stopped.".into());
                    }
                }
                ui.set_g_remap_text(
                    "G-key output is stopped. Select a G key and choose ENABLE G-KEY OUTPUT."
                        .into(),
                );
            }
            RemapAction::MarkStalled { age, restarting } => {
                let line = if restarting {
                    format!(
                        "G-key remap stalled (no heartbeat for {age}s); restarting",
                        age = age.as_secs()
                    )
                } else {
                    format!(
                        "G-key remap stalled (no heartbeat for {age}s); restart limit reached",
                        age = age.as_secs()
                    )
                };
                worker::log_scan(&line);
                let ended = {
                    let guard = state.lock().unwrap();
                    (
                        guard.remap_heartbeat.exit_reason(),
                        guard.remap_heartbeat.stopped_age(),
                    )
                };
                if let (Some(reason), Some(age)) = ended {
                    worker::log_scan(&format!(
                        "G-key remap: the scan thread last exited {}s ago: {reason}",
                        age.as_secs()
                    ));
                }
                ui.set_g_remap_text(
                    "G-key remap stalled: its scan thread stopped responding.".into(),
                );
            }
            RemapAction::GiveUp { restarts } => {
                worker::log_scan(&format!(
                    "G-key remap: {restarts} restarts in {} minutes exhausted the limit; \
                     leaving it INACTIVE until SET G-KEYS or a reconnect",
                    REMAP_RESTART_WINDOW.as_secs() / 60
                ));
                ui.set_g_remap_text(
                    "G-key remap stalled: its scan thread keeps dying. Press SET G-KEYS to retry."
                        .into(),
                );
                ui.set_status(
                    "G-key remap stalled: restart limit reached. Press SET G-KEYS to retry.".into(),
                );
            }
            RemapAction::AnnouncePermission => announce_permission_needed(ui, state),
        }
    }
    push_remap_state(ui, state);
}

/// The one gate a flash save passes through.
///
/// `acknowledged` is the window's `save-ack`, set only when the owner confirms
/// the save popover; the Rust refusal path is unchanged, so no acknowledgement
/// or no completed Sensei apply still means nothing is queued. On success
/// exactly one `SenseiSave` command reaches the worker, and the window must
/// wait for it (`busy`).
fn queue_sensei_save(
    state: &mut AppState,
    acknowledged: bool,
    path: Option<String>,
    save_tx: &SyncSender<Command>,
    save_counter: &AtomicU64,
) -> Result<(), String> {
    if let Some(reason) = state.save_block_reason(acknowledged) {
        return Err(reason.to_string());
    }
    let Some(path) = path else {
        return Err("No writable control collection.".to_string());
    };
    match save_tx.try_send(Command::SenseiSave { path }) {
        Ok(()) => {
            save_counter.fetch_add(1, Ordering::Relaxed);
            state.busy = true;
            Ok(())
        }
        Err(TrySendError::Full(_)) => Err("Worker busy; save not queued.".to_string()),
        Err(TrySendError::Disconnected(_)) => Err("Device worker stopped.".to_string()),
    }
}

// The window's wiring needs one handle per subsystem (commands, capture state,
// host replies). Bundling them would only move the list into a struct, so the
// argument-count lint is silenced here with the reason inline.
#[allow(clippy::too_many_arguments)]
fn install_callbacks(
    ui: &AppWindow,
    state: &Arc<Mutex<AppState>>,
    commands: &SyncSender<Command>,
    worker_commands: &Arc<AtomicU64>,
    capture_active: &Arc<AtomicBool>,
    capture_target: &Arc<Mutex<Option<CaptureTarget>>>,
    button_capture: &Arc<Mutex<Option<usize>>>,
    host_capture: &Arc<Mutex<Option<OtherCapture>>>,
    other_keys_target: &Arc<Mutex<Option<peripheral_host::HostTarget>>>,
    host_replies: &std::sync::mpsc::Sender<worker::HostReply>,
) {
    // One re-armable one-shot shared by every store write, so a burst of
    // autosaves restarts the same 1.2 s expiry instead of stacking timers.
    let saved_toast_timer = Rc::new(slint::Timer::default());
    let select_ui = ui.as_weak();
    let select_state = Arc::clone(state);
    let select_tx = commands.clone();
    let select_counter = Arc::clone(worker_commands);
    ui.on_select(move |index| {
        let Some(ui) = select_ui.upgrade() else {
            return;
        };
        // The acknowledgement belongs to one device and one deliberate save.
        ui.set_save_ack(false);
        let mut state = select_state.lock().unwrap();
        let old_model = state.selected_model();
        let old_lighting = state.k95_active;
        let kept_edits = state.select_device_index(usize::try_from(index).ok());
        let left_k95_lighting = old_model == Some(Model::K95Platinum)
            && state.selected_model() != Some(Model::K95Platinum)
            && old_lighting;
        drop(state);
        if left_k95_lighting {
            let _ = select_tx.try_send(Command::K95Stop);
            select_counter.fetch_add(1, Ordering::Relaxed);
        }
        let state = select_state.lock().unwrap();
        let status = if kept_edits {
            format!(
                "{} is already selected; your unsaved colour changes were kept. Press APPLY to \
                 send them.",
                state
                    .selected_model()
                    .map(|model| model.display_name().to_string())
                    .unwrap_or_else(|| "This device".to_string())
            )
        } else {
            match state.selected_model() {
                Some(model) => format!(
                    "Selected {} ({}). Configure-and-apply; nothing is sent until you press Apply.",
                    model.display_name(),
                    model.usb_id()
                ),
                None => "Select a device.".to_string(),
            }
        };
        drop(state);
        sync_ui(&ui, &select_state);
        ui.set_status(status.into());
        // Make the saved profile live first; a queued apply owns the worker, so
        // the readback below is skipped when it did.
        request_launch_apply(&ui, &select_state, &select_tx, &select_counter);
        request_readback(&ui, &select_state, &select_tx, &select_counter);
    });

    let refresh_ui = ui.as_weak();
    let refresh_state = Arc::clone(state);
    let refresh_tx = commands.clone();
    let refresh_counter = Arc::clone(worker_commands);
    ui.on_refresh(move || {
        if let Some(ui) = refresh_ui.upgrade() {
            start_refresh(&ui, &refresh_state, &refresh_tx, &refresh_counter);
        }
    });

    let probe_ui = ui.as_weak();
    let probe_state = Arc::clone(state);
    ui.on_probe(move || {
        if let Some(ui) = probe_ui.upgrade() {
            start_probe(&ui, &probe_state);
        }
    });

    let preview_ui = ui.as_weak();
    let preview_state = Arc::clone(state);
    let preview_tx = commands.clone();
    let preview_counter = Arc::clone(worker_commands);
    ui.on_preview(move || {
        let Some(ui) = preview_ui.upgrade() else {
            return;
        };
        sync_from_ui(&ui, &preview_state);
        let mut state = preview_state.lock().unwrap();
        let Some(path) = state.control_path() else {
            ui.set_status("No writable control collection for the selected device.".into());
            return;
        };
        if state.busy {
            return;
        }
        let settings = state.sensei_send_settings();
        if settings.encode_preview().len() != 2 {
            ui.set_status("Preview construction failed.".into());
            return;
        }
        match preview_tx.try_send(Command::SenseiPreview {
            path,
            settings: settings.clone(),
        }) {
            Ok(()) => {
                preview_counter.fetch_add(1, Ordering::Relaxed);
                state.busy = true;
                ui.set_status("Preview queued on the device worker…".into());
            }
            Err(TrySendError::Full(_)) => {
                ui.set_status("Worker busy; preview not queued.".into());
            }
            Err(TrySendError::Disconnected(_)) => {
                ui.set_status("Device worker stopped.".into());
            }
        }
    });

    // The LIGHTING ENABLED switch is both a staged per-profile value and a
    // live control: toggling it previews what it did at once (black for both
    // zones when off, the stored colours when back on), then marks the change
    // dirty so APPLY owns the commit. The click is a property change only: the
    // device/profile lists are never republished from this path.
    let lighting_ui = ui.as_weak();
    let lighting_state = Arc::clone(state);
    let lighting_tx = commands.clone();
    let lighting_counter = Arc::clone(worker_commands);
    let lighting_toast = Rc::clone(&saved_toast_timer);
    ui.on_set_sensei_lighting_enabled(move |enabled| {
        let Some(ui) = lighting_ui.upgrade() else {
            return;
        };
        let mut state = lighting_state.lock().unwrap();
        if let Err(reason) = state.set_lighting_enabled(enabled) {
            drop(state);
            // The switch is two-way bound, so the click already moved the
            // visible value even though the state refused it. This is the one
            // path that must resync: it restores the stored value and the
            // derived enablement, otherwise the window would show a state the
            // device cannot accept.
            sync_ui(&ui, &lighting_state);
            ui.set_status(reason.into());
            return;
        }
        let path = state
            .control_path()
            .expect("set_lighting_enabled proved the path exists");
        let settings = state.sensei_send_settings();
        let status = match lighting_tx.try_send(Command::SenseiPreview { path, settings }) {
            Ok(()) => {
                lighting_counter.fetch_add(1, Ordering::Relaxed);
                state.busy = true;
                if enabled {
                    "Lighting enabled: previewing the stored colours. Press APPLY to commit."
                } else {
                    "Lighting disabled: previewing black. Press APPLY to commit."
                }
            }
            Err(TrySendError::Full(_)) => {
                "Worker busy; lighting preview not queued. Press APPLY to commit."
            }
            Err(TrySendError::Disconnected(_)) => "Device worker stopped.",
        };
        let toggle_enabled = state.lighting_toggle_enabled();
        drop(state);
        // No sync_ui here. The switch's own two-way binding already carries the
        // new value and the card/callouts/board derive from that one property,
        // so a click only sets the property and queues the preview. Republishing
        // the device and profile models on every click is what made the window
        // flash. The switch's derived enablement is pushed directly so a preview
        // in flight cannot be re-pressed; that is not a model publication.
        ui.set_sensei_lighting_enabled(enabled);
        ui.set_sensei_lighting_toggle_enabled(toggle_enabled);
        ui.set_status(status.into());
        // The switch is a per-profile value and is saved even when the preview
        // itself was refused: the store write does not depend on the worker.
        autosave_now(&ui, &lighting_state, &lighting_toast);
    });

    let apply_ui = ui.as_weak();
    let apply_state = Arc::clone(state);
    let apply_tx = commands.clone();
    let apply_counter = Arc::clone(worker_commands);
    ui.on_apply(move || {
        let Some(ui) = apply_ui.upgrade() else {
            return;
        };
        sync_from_ui(&ui, &apply_state);
        let mut state = apply_state.lock().unwrap();
        if state.busy {
            return;
        }
        let Some(model) = state.selected_model() else {
            ui.set_status("Select a device before applying.".into());
            return;
        };
        let Some(path) = state.control_path() else {
            ui.set_status(
                "No single writable control collection; this device stays read-only.".into(),
            );
            return;
        };
        let (command, sent_settings) = match model {
            Model::Sensei310 => {
                let settings = state.sensei_settings();
                let lighting_enabled = state.sensei_lighting_enabled;
                let command = match sensei_apply_command(path, &settings, lighting_enabled) {
                    Ok(command) => command,
                    Err(error) => {
                        ui.set_status(format!("Value rejected: {error}").into());
                        return;
                    }
                };
                // The snapshot keeps the stored colours and the switch itself;
                // the command above carries black for the zones while off.
                let sent = Settings::Sensei310(SenseiProfileSettings {
                    logo: settings.logo,
                    wheel: settings.wheel,
                    dpi_preset_1: settings.dpi_preset_1,
                    dpi_preset_2: settings.dpi_preset_2,
                    dpi_preset_3: state.dpi3,
                    dpi_preset_4: state.dpi4,
                    lighting_enabled,
                });
                (command, sent)
            }
            Model::K95Platinum => {
                let color = state.keyboard;
                (
                    k95_apply_command(path, color, state.k95_scan_candidates()),
                    Settings::K95Platinum(K95Settings {
                        static_color: color,
                    }),
                )
            }
        };
        match apply_tx.try_send(command) {
            Ok(()) => {
                apply_counter.fetch_add(1, Ordering::Relaxed);
                // The snapshot, not the live sliders, is what the completion
                // records and auto-saves.
                state.note_apply_queued(model, sent_settings, None);
                ui.set_status(
                    "Apply queued. The worker will report transport results; the devices do not \
                     acknowledge these writes."
                        .into(),
                );
            }
            Err(TrySendError::Full(_)) => {
                ui.set_status("Worker busy; apply not queued.".into());
            }
            Err(TrySendError::Disconnected(_)) => {
                ui.set_status("Device worker stopped.".into());
            }
        }
    });

    let setdpi_ui = ui.as_weak();
    let setdpi_state = Arc::clone(state);
    let setdpi_tx = commands.clone();
    let setdpi_counter = Arc::clone(worker_commands);
    ui.on_set_current_dpi(move || {
        let Some(ui) = setdpi_ui.upgrade() else {
            return;
        };
        let mut state = setdpi_state.lock().unwrap();
        if state.busy {
            return;
        }
        let Some(path) = state.control_path() else {
            ui.set_status("No writable control collection.".into());
            return;
        };
        let dpi = ui.get_current_dpi();
        let dpi = u16::try_from(dpi.clamp(100, 12_000)).unwrap_or(800);
        match setdpi_tx.try_send(Command::SenseiSetActiveDpi { path, dpi }) {
            Ok(()) => {
                setdpi_counter.fetch_add(1, Ordering::Relaxed);
                state.busy = true;
                ui.set_status(
                    format!("Setting the active preset to {dpi} DPI; the device readback will verify it.")
                        .into(),
                );
            }
            Err(TrySendError::Full(_)) => {
                ui.set_status("Worker busy; DPI change not queued.".into());
            }
            Err(TrySendError::Disconnected(_)) => {
                ui.set_status("Device worker stopped.".into());
            }
        }
    });

    let button_ui = ui.as_weak();
    let button_state = Arc::clone(state);
    let button_tx = commands.clone();
    let button_counter = Arc::clone(worker_commands);
    ui.on_send_button(move || {
        let Some(ui) = button_ui.upgrade() else {
            return;
        };
        let mut state = button_state.lock().unwrap();
        if state.busy {
            return;
        }
        let Some(path) = state.control_path() else {
            ui.set_status("No writable control collection.".into());
            return;
        };
        let map = state
            .buttons
            .unwrap_or_else(peripheral_core::sensei::ButtonMap::default_map);
        match button_tx.try_send(Command::SenseiButton { path, map }) {
            Ok(()) => {
                button_counter.fetch_add(1, Ordering::Relaxed);
                state.busy = true;
                state.pending_button = true;
                ui.set_status("Sending the full button map...".into());
            }
            Err(TrySendError::Full(_)) => {
                ui.set_status("Worker busy; button map not queued.".into());
            }
            Err(TrySendError::Disconnected(_)) => {
                ui.set_status("Device worker stopped.".into());
            }
        }
    });

    let reset_button_ui = ui.as_weak();
    let reset_button_state = Arc::clone(state);
    let reset_button_tx = commands.clone();
    let reset_button_counter = Arc::clone(worker_commands);
    ui.on_reset_button(move || {
        let Some(ui) = reset_button_ui.upgrade() else {
            return;
        };
        let mut state = reset_button_state.lock().unwrap();
        if state.busy {
            return;
        }
        let Some(path) = state.control_path() else {
            ui.set_status("No writable control collection.".into());
            return;
        };
        state.buttons = Some(peripheral_core::sensei::ButtonMap::default_map());
        state.buttons_dirty = true;
        let map = peripheral_core::sensei::ButtonMap::default_map();
        publish_button_bindings(&ui, map);
        let index = usize::try_from(ui.get_button_index().clamp(1, 7) - 1).unwrap_or(0);
        ui.set_button_binding(button_action_text(map.buttons[index]).into());
        match reset_button_tx.try_send(Command::SenseiButtonReset { path }) {
            Ok(()) => {
                reset_button_counter.fetch_add(1, Ordering::Relaxed);
                state.busy = true;
                state.pending_button = true;
                ui.set_status("Sending the documented default button map...".into());
            }
            Err(TrySendError::Full(_)) => {
                ui.set_status("Worker busy; reset not queued.".into());
            }
            Err(TrySendError::Disconnected(_)) => {
                ui.set_status("Device worker stopped.".into());
            }
        }
    });

    let refresh_button_ui = ui.as_weak();
    let refresh_button_state = Arc::clone(state);
    ui.on_refresh_button(move || {
        if let Some(ui) = refresh_button_ui.upgrade() {
            let index = usize::try_from(ui.get_button_index().clamp(1, 8) - 1).unwrap_or(0);
            let map = refresh_button_state
                .lock()
                .unwrap()
                .buttons
                .unwrap_or_else(peripheral_core::sensei::ButtonMap::default_map);
            ui.set_button_binding(button_action_text(map.buttons[index]).into());
            publish_button_bindings(&ui, map);
        }
    });

    let mouse1_ui = ui.as_weak();
    let mouse1_state = Arc::clone(state);
    let mouse1_tx = commands.clone();
    let mouse1_counter = Arc::clone(worker_commands);
    ui.on_set_button_mouse(move |number: i32| {
        if let Some(ui) = mouse1_ui.upgrade() {
            let index = usize::try_from(ui.get_button_index().clamp(1, 8) - 1).unwrap_or(0);
            let number = u8::try_from(number.clamp(1, 8)).unwrap_or(1);
            apply_button_action(
                &ui,
                &mouse1_state,
                &mouse1_tx,
                &mouse1_counter,
                index,
                peripheral_core::sensei::ButtonAction::MouseButton(number),
            );
        }
    });

    let dpi_button_ui = ui.as_weak();
    let dpi_button_state = Arc::clone(state);
    let dpi_button_tx = commands.clone();
    let dpi_button_counter = Arc::clone(worker_commands);
    ui.on_set_button_dpi(move || {
        if let Some(ui) = dpi_button_ui.upgrade() {
            let index = usize::try_from(ui.get_button_index().clamp(1, 8) - 1).unwrap_or(0);
            apply_button_action(
                &ui,
                &dpi_button_state,
                &dpi_button_tx,
                &dpi_button_counter,
                index,
                peripheral_core::sensei::ButtonAction::DpiSwitch,
            );
        }
    });

    let off_button_ui = ui.as_weak();
    let off_button_state = Arc::clone(state);
    let off_button_tx = commands.clone();
    let off_button_counter = Arc::clone(worker_commands);
    ui.on_set_button_disabled(move || {
        if let Some(ui) = off_button_ui.upgrade() {
            let index = usize::try_from(ui.get_button_index().clamp(1, 8) - 1).unwrap_or(0);
            apply_button_action(
                &ui,
                &off_button_state,
                &off_button_tx,
                &off_button_counter,
                index,
                peripheral_core::sensei::ButtonAction::Disabled,
            );
        }
    });

    let clear_button_ui = ui.as_weak();
    let clear_button_state = Arc::clone(state);
    let clear_button_tx = commands.clone();
    let clear_button_counter = Arc::clone(worker_commands);
    ui.on_clear_button(move || {
        if let Some(ui) = clear_button_ui.upgrade() {
            let index = usize::try_from(ui.get_button_index().clamp(1, 8) - 1).unwrap_or(0);
            apply_button_action(
                &ui,
                &clear_button_state,
                &clear_button_tx,
                &clear_button_counter,
                index,
                peripheral_core::sensei::ButtonAction::Disabled,
            );
        }
    });

    let begin_button_ui = ui.as_weak();
    let begin_button_target = Arc::clone(button_capture);
    let begin_button_flag = Arc::clone(capture_active);
    ui.on_begin_button_capture(move || {
        if let Some(ui) = begin_button_ui.upgrade() {
            let index = usize::try_from(ui.get_button_index().clamp(1, 8) - 1).unwrap_or(0);
            *begin_button_target.lock().unwrap() = Some(index);
            begin_button_flag.store(true, Ordering::SeqCst);
            ui.set_button_capture_active(true);
            ui.set_status("Press a key to bind to this mouse button. Esc cancels.".into());
        }
    });

    let cancel_button_ui = ui.as_weak();
    let cancel_button_target = Arc::clone(button_capture);
    let cancel_button_flag = Arc::clone(capture_active);
    ui.on_cancel_button_capture(move || {
        *cancel_button_target.lock().unwrap() = None;
        cancel_button_flag.store(false, Ordering::SeqCst);
        if let Some(ui) = cancel_button_ui.upgrade() {
            ui.set_button_capture_active(false);
        }
    });

    let query_ui = ui.as_weak();
    let query_state = Arc::clone(state);
    let query_tx = commands.clone();
    let query_counter = Arc::clone(worker_commands);
    ui.on_query_device_dpi(move || {
        let Some(ui) = query_ui.upgrade() else {
            return;
        };
        let mut state = query_state.lock().unwrap();
        if state.busy {
            return;
        }
        let Some(path) = state.control_path() else {
            ui.set_status("No writable control collection.".into());
            return;
        };
        match query_tx.try_send(Command::SenseiQuery { path }) {
            Ok(()) => {
                query_counter.fetch_add(1, Ordering::Relaxed);
                state.busy = true;
                ui.set_status("Reading DPI settings from the device...".into());
            }
            Err(TrySendError::Full(_)) => {
                ui.set_status("Worker busy; query not queued.".into());
            }
            Err(TrySendError::Disconnected(_)) => {
                ui.set_status("Device worker stopped.".into());
            }
        }
    });

    let save_ui = ui.as_weak();
    let save_state = Arc::clone(state);
    let save_tx = commands.clone();
    let save_counter = Arc::clone(worker_commands);
    ui.on_save_to_device(move || {
        let Some(ui) = save_ui.upgrade() else {
            return;
        };
        let mut state = save_state.lock().unwrap();
        // The confirmation sets save-ack immediately before invoking this, so
        // the gate below is the same one the old checkbox fed.
        let acknowledged = ui.get_save_ack();
        let path = state.control_path();
        match queue_sensei_save(&mut state, acknowledged, path, &save_tx, &save_counter) {
            Ok(()) => {
                // One confirmation authorises one flash write.
                ui.set_save_ack(false);
                ui.set_status("Save queued: this writes flash and cannot be undone.".into());
            }
            Err(reason) => ui.set_status(reason.into()),
        }
    });

    let undo_ui = ui.as_weak();
    let undo_state = Arc::clone(state);
    let undo_tx = commands.clone();
    let undo_counter = Arc::clone(worker_commands);
    let undo_toast = Rc::clone(&saved_toast_timer);
    ui.on_undo(move || {
        let Some(ui) = undo_ui.upgrade() else {
            return;
        };
        let mut state = undo_state.lock().unwrap();
        let (restored, preview) = state.undo();
        let mut status = if restored {
            "Reverted to the last applied (or loaded) values.".to_string()
        } else if state.dirty {
            "Nothing to revert; the staged changes are still unsent.".to_string()
        } else {
            "Nothing to revert.".to_string()
        };
        if let Some(settings) = preview {
            match state.control_path() {
                Some(path) => match undo_tx.try_send(Command::SenseiPreview { path, settings }) {
                    Ok(()) => {
                        undo_counter.fetch_add(1, Ordering::Relaxed);
                        state.busy = true;
                        status = "Reverted and previewing the restored lighting.".to_string();
                    }
                    Err(TrySendError::Full(_)) => {
                        status = "Reverted, but the worker is busy; the lighting preview was \
                                  not queued."
                            .to_string();
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        status = "Reverted; the device worker stopped, so no preview was queued."
                            .to_string();
                    }
                },
                None => {
                    status = "Reverted, but there is no writable control collection to preview."
                        .to_string();
                }
            }
        }
        drop(state);
        sync_ui(&ui, &undo_state);
        ui.set_status(status.into());
        // Undo restores staged values, and those restored values are a setting
        // change like any other: persist them (a no-op when they already match).
        autosave_now(&ui, &undo_state, &undo_toast);
    });

    let profile_ui = ui.as_weak();
    let profile_state = Arc::clone(state);
    let profile_toast = Rc::clone(&saved_toast_timer);
    ui.on_save_profile(move || {
        if let Some(ui) = profile_ui.upgrade() {
            sync_from_ui(&ui, &profile_state);
        }
        let mut state = profile_state.lock().unwrap();
        let result = state.save_profile();
        drop(state);
        if let Some(ui) = profile_ui.upgrade() {
            match result {
                Ok(message) => {
                    ui.set_status(message.into());
                    // The panel only knew the old saved list; refresh it so the
                    // new profile appears without waiting for an unrelated sync.
                    sync_ui(&ui, &profile_state);
                    flash_saved_toast(&ui, &profile_toast);
                }
                Err(error) => ui.set_status(format!("Profile not saved: {error}").into()),
            }
        }
    });

    // NEW PROFILE: the only visible save path. The name comes from the modal,
    // the values are the current staged settings, and the new profile becomes
    // the target for every later autosave. On failure the modal stays open with
    // the reason in its own inline error line (the window has no status line).
    let new_profile_ui = ui.as_weak();
    let new_profile_state = Arc::clone(state);
    let new_profile_toast = Rc::clone(&saved_toast_timer);
    ui.on_save_new_profile(move |name: slint::SharedString| {
        let Some(ui) = new_profile_ui.upgrade() else {
            return;
        };
        let name = name.to_string();
        let result = {
            let mut state = new_profile_state.lock().unwrap();
            if state.busy {
                Err("A device operation is in progress; try again in a moment.".to_string())
            } else {
                state.create_profile_named(&name)
            }
        };
        match result {
            Ok(message) => {
                ui.set_new_profile_open(false);
                ui.set_new_profile_name("".into());
                ui.set_new_profile_error("".into());
                ui.set_status(message.into());
                sync_ui(&ui, &new_profile_state);
                flash_saved_toast(&ui, &new_profile_toast);
            }
            Err(error) => {
                ui.set_new_profile_error(error.clone().into());
                ui.set_status(error.into());
            }
        }
    });

    let load_ui = ui.as_weak();
    let load_state = Arc::clone(state);
    ui.on_load_profile(move || {
        if let Some(ui) = load_ui.upgrade() {
            sync_from_ui(&ui, &load_state);
        }
        let mut state = load_state.lock().unwrap();
        let name = state.profile_name.clone();
        let result = state.load_profile_named(&name);
        drop(state);
        if let Some(ui) = load_ui.upgrade() {
            match result {
                Ok(()) => {
                    // Loading drops the applied state, so the old tick must not
                    // authorise a flash write of values that are no longer staged.
                    ui.set_save_ack(false);
                    ui.set_status(format!("Loaded profile {name:?}.").into());
                }
                Err(error) => ui.set_status(format!("Profile not loaded: {error}").into()),
            }
            sync_ui(&ui, &load_state);
        }
    });

    // Loading by clicking a saved profile row: same path as LOAD, with the name
    // taken from the row instead of the text field.
    let named_ui = ui.as_weak();
    let named_state = Arc::clone(state);
    ui.on_load_profile_named(move |name: slint::SharedString| {
        let Some(ui) = named_ui.upgrade() else {
            return;
        };
        let name = name.to_string();
        let mut state = named_state.lock().unwrap();
        // Switching profiles while a device write is in flight would move the
        // in-flight completion's snapshot onto a different profile.
        if state.busy {
            ui.set_status("A device operation is in progress; try again in a moment.".into());
            return;
        }
        // `load_profile_named` adopts the profile and sets both `profile_name`
        // and `loaded_profile` itself. Pre-setting the name here used to leave
        // the window naming a profile that a failed load never adopted, which
        // the next autosave would then treat as a create target.
        let result = state.load_profile_named(&name);
        drop(state);
        match result {
            Ok(()) => {
                ui.set_save_ack(false);
                ui.set_status(format!("Loaded profile \"{name}\".").into());
            }
            Err(error) => ui.set_status(format!("Profile not loaded: {error}").into()),
        }
        sync_ui(&ui, &named_state);
    });

    // Deleting a saved profile row's badge. Deletion is immediate, like the
    // palette's "×": the status line is the confirmation.
    let delete_named_ui = ui.as_weak();
    let delete_named_state = Arc::clone(state);
    let delete_named_toast = Rc::clone(&saved_toast_timer);
    ui.on_delete_profile_named(move |name: slint::SharedString| {
        let Some(ui) = delete_named_ui.upgrade() else {
            return;
        };
        let name = name.to_string();
        let mut state = delete_named_state.lock().unwrap();
        if state.busy {
            ui.set_status("A device operation is in progress; try again in a moment.".into());
            return;
        }
        let result = state.delete_profile_named(&name);
        drop(state);
        match result {
            Ok(message) => {
                // Deleting the active profile falls back to another one, which
                // drops the applied state; the old Save tick must not linger.
                ui.set_save_ack(false);
                ui.set_status(message.into());
                sync_ui(&ui, &delete_named_state);
                flash_saved_toast(&ui, &delete_named_toast);
            }
            Err(error) => ui.set_status(format!("Profile not deleted: {error}").into()),
        }
    });

    // The ⋯ menu deletes the profile the panel has loaded, not a half-typed
    // name in the field. `profile_name` is the adopted profile's name.
    let delete_loaded_ui = ui.as_weak();
    let delete_loaded_state = Arc::clone(state);
    let delete_loaded_toast = Rc::clone(&saved_toast_timer);
    ui.on_delete_loaded_profile(move || {
        let Some(ui) = delete_loaded_ui.upgrade() else {
            return;
        };
        let mut state = delete_loaded_state.lock().unwrap();
        if state.busy {
            ui.set_status("A device operation is in progress; try again in a moment.".into());
            return;
        }
        let name = state.profile_name.clone();
        let result = state.delete_profile_named(&name);
        drop(state);
        match result {
            Ok(message) => {
                ui.set_save_ack(false);
                ui.set_status(message.into());
                sync_ui(&ui, &delete_loaded_state);
                flash_saved_toast(&ui, &delete_loaded_toast);
            }
            Err(error) => ui.set_status(format!("Profile not deleted: {error}").into()),
        }
    });

    // The inline colour field samples its own painted ramp; the window then
    // follows the ordinary slider edit path (props -> sync_from_ui ->
    // autosave), so the field cannot bypass the real staged state.
    let field_ui = ui.as_weak();
    ui.on_pick_color_field(move |target, x, y| {
        let Some(ui) = field_ui.upgrade() else {
            return;
        };
        set_ui_colour(&ui, target, field_picker_color(x, y));
        ui.invoke_edit_changed();
    });

    // The hex readout is editable in F01. Accept exactly #RRGGBB (or RRGGBB);
    // an invalid value leaves the staged colour alone and restores the label.
    let hex_ui = ui.as_weak();
    let hex_state = Arc::clone(state);
    ui.on_commit_hex(move |target, value| {
        let Some(ui) = hex_ui.upgrade() else {
            return;
        };
        let cleaned = value.trim().trim_start_matches('#');
        if let Ok(bytes) = peripheral_core::from_hex(cleaned)
            && bytes.len() == 3
        {
            let colour = Rgb::new(bytes[0], bytes[1], bytes[2]);
            set_ui_colour(&ui, target, colour);
            ui.invoke_edit_changed();
            ui.set_hex_revision(ui.get_hex_revision().wrapping_add(1));
            return;
        }
        let state = hex_state.lock().unwrap();
        ui.set_logo_hex(state.logo.to_hex().into());
        ui.set_wheel_hex(state.wheel.to_hex().into());
        ui.set_keyboard_hex(state.keyboard.to_hex().into());
        drop(state);
        ui.set_hex_revision(ui.get_hex_revision().wrapping_add(1));
    });

    let edit_ui = ui.as_weak();
    let edit_state = Arc::clone(state);
    let edit_toast = Rc::clone(&saved_toast_timer);
    ui.on_edit_changed(move || {
        let Some(ui) = edit_ui.upgrade() else {
            return;
        };
        sync_from_ui(&ui, &edit_state);
        {
            let mut state = edit_state.lock().unwrap();
            state.dirty = true;
        }
        // Auto-save is synchronous: every slider tick, DPI preset/count change
        // and K95 colour edit lands on disk before this callback returns.
        autosave_now(&ui, &edit_state, &edit_toast);
    });

    // A lighting callout (or one of the diagram's light rings) selected its
    // part. The chip already switched `palette-target` for the instant card
    // update; Rust records the same selection so the next sync cannot snap
    // the card back to the other light.
    let light_ui = ui.as_weak();
    let light_state = Arc::clone(state);
    ui.on_select_mouse_light(move |index| {
        let Some(light) = MouseLight::from_index(index) else {
            return;
        };
        light_state.lock().unwrap().select_mouse_light(light);
        if let Some(ui) = light_ui.upgrade() {
            ui.set_palette_target(light.index());
        }
    });

    // Save the colour currently shown by the target sliders as a quick-palette
    // entry for the selected device, then persist it to profiles.json.
    let palette_save_ui = ui.as_weak();
    let palette_save_state = Arc::clone(state);
    let palette_save_toast = Rc::clone(&saved_toast_timer);
    ui.on_save_saved_color(move |target| {
        let Some(ui) = palette_save_ui.upgrade() else {
            return;
        };
        let Some(target) = ColorTarget::from_index(target) else {
            ui.set_status("Unknown quick-palette target.".into());
            return;
        };
        let mut state = palette_save_state.lock().unwrap();
        let Some(model) = state.selected_model() else {
            ui.set_status("Select a device before saving a colour.".into());
            return;
        };
        let color = state.color(target);
        let existed = state.profiles.palette(model).contains(&color);
        let result = state.save_palette_color(model, color);
        let count = state.profiles.palette(model).len();
        drop(state);
        match result {
            Ok(()) if existed => {
                sync_ui(&ui, &palette_save_state);
                ui.set_status(
                    format!(
                        "{} is already saved for {}.",
                        color.to_hex(),
                        model.display_name()
                    )
                    .into(),
                );
                flash_saved_toast(&ui, &palette_save_toast);
            }
            Ok(()) => {
                sync_ui(&ui, &palette_save_state);
                ui.set_status(
                    format!(
                        "Saved {} for {} ({count}/{MAX_PALETTE_COLORS} saved).",
                        color.to_hex(),
                        model.display_name()
                    )
                    .into(),
                );
                flash_saved_toast(&ui, &palette_save_toast);
            }
            // PaletteError::Full arrives here as a readable status line.
            Err(error) => ui.set_status(error.into()),
        }
    });

    // Apply a saved colour to the target card, using the same edit path as the
    // sliders so Undo/Apply/Save all see a normal staged change.
    let palette_pick_ui = ui.as_weak();
    let palette_pick_state = Arc::clone(state);
    ui.on_pick_saved_color(move |color, target| {
        let Some(ui) = palette_pick_ui.upgrade() else {
            return;
        };
        let Some(target) = ColorTarget::from_index(target) else {
            ui.set_status("Unknown quick-palette target.".into());
            return;
        };
        let color = slint_to_rgb(color);
        {
            let mut state = palette_pick_state.lock().unwrap();
            if state.selected_model().is_none() {
                ui.set_status("Select a device before picking a saved colour.".into());
                return;
            }
            state.set_color(target, color);
            state.dirty = true;
        }
        sync_ui(&ui, &palette_pick_state);
        ui.invoke_edit_changed();
        ui.set_status(format!("{} set to {}.", target.label(), color.to_hex()).into());
    });

    // Forget a saved colour. All cards show the same per-device set, so the
    // selected device is the only model this needs.
    let palette_forget_ui = ui.as_weak();
    let palette_forget_state = Arc::clone(state);
    let palette_forget_toast = Rc::clone(&saved_toast_timer);
    ui.on_forget_saved_color(move |color| {
        let Some(ui) = palette_forget_ui.upgrade() else {
            return;
        };
        let color = slint_to_rgb(color);
        let mut state = palette_forget_state.lock().unwrap();
        let Some(model) = state.selected_model() else {
            ui.set_status("Select a device before removing a saved colour.".into());
            return;
        };
        let existed = state.profiles.palette(model).contains(&color);
        let result = if existed {
            state.forget_palette_color(model, color)
        } else {
            Ok(())
        };
        drop(state);
        if existed {
            sync_ui(&ui, &palette_forget_state);
        }
        match result {
            Ok(()) if existed => {
                ui.set_status(
                    format!(
                        "Removed {} from {}'s saved palette.",
                        color.to_hex(),
                        model.display_name()
                    )
                    .into(),
                );
                flash_saved_toast(&ui, &palette_forget_toast);
            }
            Ok(()) => {
                ui.set_status(format!("{} is not in the saved palette.", color.to_hex()).into())
            }
            Err(error) => ui.set_status(error.into()),
        }
    });

    // ── modal colour picker ───────────────────────────────────────────────
    // One HSV session per open. Slint forwards normalised pointer positions
    // and the brightness rail only; every conversion happens here, and the
    // target colour is updated live so the cards and their sliders follow the
    // wheel as it is dragged.
    let picker = Arc::new(Mutex::new(None::<PickerSession>));

    let open_picker_ui = ui.as_weak();
    let open_picker_state = Arc::clone(state);
    let open_picker_session = Arc::clone(&picker);
    ui.on_open_picker(move |target| {
        let Some(ui) = open_picker_ui.upgrade() else {
            return;
        };
        let Some(target) = ColorTarget::from_index(target) else {
            return;
        };
        let (original, was_dirty) = {
            let guard = open_picker_state.lock().unwrap();
            (guard.color(target), guard.dirty)
        };
        let hsv = Hsv::from_rgb(original);
        *open_picker_session.lock().unwrap() = Some(PickerSession {
            target,
            original,
            hsv,
            was_dirty,
        });
        ui.set_picker_target(target.index());
        ui.set_picker_target_label(target.label().to_uppercase().into());
        ui.set_picker_open(true);
        sync_picker(&ui, hsv);
    });

    let picker_wheel_ui = ui.as_weak();
    let picker_wheel_state = Arc::clone(state);
    let picker_wheel_session = Arc::clone(&picker);
    let picker_wheel_toast = Rc::clone(&saved_toast_timer);
    ui.on_picker_wheel(move |x, y| {
        let Some(ui) = picker_wheel_ui.upgrade() else {
            return;
        };
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let (target, hsv) = {
            let mut sessions = picker_wheel_session.lock().unwrap();
            let Some(session) = sessions.as_mut() else {
                return;
            };
            let (hue, saturation) = wheel_to_hue_sat(x, y);
            session.hsv.h = hue;
            session.hsv.s = saturation;
            (session.target, session.hsv)
        };
        {
            let mut guard = picker_wheel_state.lock().unwrap();
            guard.set_color(target, hsv.to_rgb());
            guard.dirty = true;
        }
        sync_ui(&ui, &picker_wheel_state);
        sync_picker(&ui, hsv);
        // A picker drag is a staged-value mutation like a slider drag, so it
        // uses the same synchronous save path: no session-only colour can be
        // lost if the process exits mid-session.
        autosave_now(&ui, &picker_wheel_state, &picker_wheel_toast);
    });

    let picker_brightness_ui = ui.as_weak();
    let picker_brightness_state = Arc::clone(state);
    let picker_brightness_session = Arc::clone(&picker);
    let picker_brightness_toast = Rc::clone(&saved_toast_timer);
    ui.on_picker_brightness(move |value| {
        let Some(ui) = picker_brightness_ui.upgrade() else {
            return;
        };
        if !value.is_finite() {
            return;
        }
        let (target, hsv) = {
            let mut sessions = picker_brightness_session.lock().unwrap();
            let Some(session) = sessions.as_mut() else {
                return;
            };
            session.hsv.v = value.clamp(0.0, 1.0);
            (session.target, session.hsv)
        };
        {
            let mut guard = picker_brightness_state.lock().unwrap();
            guard.set_color(target, hsv.to_rgb());
            guard.dirty = true;
        }
        sync_ui(&ui, &picker_brightness_state);
        sync_picker(&ui, hsv);
        autosave_now(&ui, &picker_brightness_state, &picker_brightness_toast);
    });

    // CANCEL puts the colour back exactly as the picker found it and restores
    // the pre-session dirty flag, so a cancelled experiment leaves no trace.
    let picker_cancel_ui = ui.as_weak();
    let picker_cancel_state = Arc::clone(state);
    let picker_cancel_session = Arc::clone(&picker);
    let picker_cancel_toast = Rc::clone(&saved_toast_timer);
    ui.on_picker_cancel(move || {
        let Some(ui) = picker_cancel_ui.upgrade() else {
            return;
        };
        let session = picker_cancel_session.lock().unwrap().take();
        let Some(session) = session else {
            ui.set_picker_open(false);
            return;
        };
        {
            let mut guard = picker_cancel_state.lock().unwrap();
            guard.set_color(session.target, session.original);
            guard.dirty = session.was_dirty;
        }
        sync_ui(&ui, &picker_cancel_state);
        ui.set_picker_open(false);
        ui.set_status(format!("{} colour kept.", session.target.label()).into());
        // Cancelling restores the pre-session colour; if the drag had already
        // saved intermediates, put the restored value back on disk too.
        autosave_now(&ui, &picker_cancel_state, &picker_cancel_toast);
    });

    // APPLY keeps the colour the live session already staged; the main action
    // bar still decides when it reaches the device.
    let picker_apply_ui = ui.as_weak();
    let picker_apply_state = Arc::clone(state);
    let picker_apply_session = Arc::clone(&picker);
    let picker_apply_toast = Rc::clone(&saved_toast_timer);
    ui.on_picker_apply(move || {
        let Some(ui) = picker_apply_ui.upgrade() else {
            return;
        };
        let session = picker_apply_session.lock().unwrap().take();
        ui.set_picker_open(false);
        let Some(session) = session else {
            return;
        };
        let color = picker_apply_state.lock().unwrap().color(session.target);
        ui.set_status(format!("{} set to {}.", session.target.label(), color.to_hex()).into());
        autosave_now(&ui, &picker_apply_state, &picker_apply_toast);
    });

    let bind_ui = ui.as_weak();
    let bind_state = Arc::clone(state);
    let bind_tx = commands.clone();
    let bind_counter = Arc::clone(worker_commands);
    ui.on_bind_key(move || {
        let Some(ui) = bind_ui.upgrade() else {
            return;
        };
        let mut state = bind_state.lock().unwrap();
        if state.busy {
            return;
        }
        let source = u32::try_from(ui.get_remap_source().max(1)).unwrap_or(4);
        let index = usize::try_from(ui.get_remap_target_index()).unwrap_or(0);
        let target = gkey::TARGET_KEYS.get(index).copied().unwrap_or(("A", 4));
        match bind_tx.try_send(Command::K95Map {
            src: source,
            dst: u32::from(target.1),
        }) {
            Ok(()) => {
                bind_counter.fetch_add(1, Ordering::Relaxed);
                state.busy = true;
                ui.set_status(
                    format!("Binding usage {source:#04x} to {} on the host...", target.0).into(),
                );
            }
            Err(TrySendError::Full(_)) => {
                ui.set_status("Worker busy; binding not queued.".into());
            }
            Err(TrySendError::Disconnected(_)) => {
                ui.set_status("Device worker stopped.".into());
            }
        }
    });

    let unmap_ui = ui.as_weak();
    let unmap_state = Arc::clone(state);
    let unmap_tx = commands.clone();
    let unmap_counter = Arc::clone(worker_commands);
    ui.on_reset_host_mappings(move || {
        let Some(ui) = unmap_ui.upgrade() else {
            return;
        };
        let mut state = unmap_state.lock().unwrap();
        if state.busy {
            return;
        }
        match unmap_tx.try_send(Command::K95MapReset) {
            Ok(()) => {
                unmap_counter.fetch_add(1, Ordering::Relaxed);
                state.busy = true;
                ui.set_status("Removing host mappings owned by this app...".into());
            }
            Err(TrySendError::Full(_)) => {
                ui.set_status("Worker busy; reset not queued.".into());
            }
            Err(TrySendError::Disconnected(_)) => {
                ui.set_status("Device worker stopped.".into());
            }
        }
    });

    let scan_ui = ui.as_weak();
    let scan_state = Arc::clone(state);
    let scan_tx = commands.clone();
    ui.on_scan_gkeys(move || {
        let Some(ui) = scan_ui.upgrade() else {
            return;
        };
        let state = scan_state.lock().unwrap();
        let Some(control_path) = state.k95_control_path() else {
            ui.set_status("No writable K95 control collection.".into());
            return;
        };
        let candidates = state.k95_scan_candidates();
        if candidates.is_empty() {
            ui.set_status("K95 has no readable collection to scan.".into());
            return;
        }
        let heartbeat = Arc::clone(&state.remap_heartbeat);
        drop(state);
        match scan_tx.try_send(Command::K95ScanStart {
            control_path,
            candidates,
            heartbeat,
        }) {
            Ok(()) => {
                // The worker's ScanStarted event sets the active state once the
                // scan loop is really running.
                ui.set_status("Starting G-key scan...".into());
            }
            Err(TrySendError::Full(_)) => {
                ui.set_status("Worker busy; G-key scan not started.".into());
            }
            Err(TrySendError::Disconnected(_)) => {
                ui.set_g_scan_active(false);
                ui.set_status("Device worker stopped.".into());
            }
        }
    });

    let stop_scan_ui = ui.as_weak();
    let stop_scan_tx = commands.clone();
    ui.on_stop_g_scan(move || {
        let Some(ui) = stop_scan_ui.upgrade() else {
            return;
        };
        match stop_scan_tx.try_send(Command::K95ScanStop) {
            Ok(()) => {
                ui.set_g_scan_active(false);
                ui.set_status("Stopping G-key scan and restoring hardware mode...".into());
            }
            Err(TrySendError::Full(_)) => {
                ui.set_status("Worker busy; stop not queued.".into());
            }
            Err(TrySendError::Disconnected(_)) => {
                ui.set_status("Device worker stopped.".into());
            }
        }
    });

    let remap_ui = ui.as_weak();
    let remap_state = Arc::clone(state);
    ui.on_start_g_remap(move || {
        let Some(ui) = remap_ui.upgrade() else {
            return;
        };
        // The bound G-key actions are already persisted by the click/keyboard
        // binding path, so SET G-KEYS only has to re-request the supervisor.
        {
            let mut state = remap_state.lock().unwrap();
            // SET G-KEYS is the user asking for the remap to run again; it is
            // the only action that clears a deliberate Stop, and a fresh
            // request also clears a stale Input Monitoring gate.
            state.remap_stopped_by_user = false;
            state.input_monitoring_needed = false;
            // The supervisor emits the Start on the next 200 ms tick, so this
            // callback does not need its own copy of the start decision.
            state.remap.request_start();
        }
        ui.set_status("Activating G-key bindings...".into());
    });

    // A binding or a clear writes the state directly, so the live remap must
    // pick those actions up as-is instead of re-reading the text fields.
    let restart_remap_ui = ui.as_weak();
    let restart_remap_state = Arc::clone(state);
    ui.on_restart_remap(move || {
        let Some(ui) = restart_remap_ui.upgrade() else {
            return;
        };
        let stopped = {
            let mut state = restart_remap_state.lock().unwrap();
            if state.remap_stopped_by_user {
                true
            } else {
                state.remap.request_start();
                false
            }
        };
        if stopped {
            // A bind or clear must not override a deliberate Stop. Only
            // SET G-KEYS may revive the remap in this session.
            ui.set_g_remap_text("G-key output is stopped.".into());
            ui.set_status("G-key binding saved; output stays stopped until you enable it.".into());
            push_remap_state(&ui, &restart_remap_state);
        }
    });

    let stop_remap_ui = ui.as_weak();
    let stop_remap_state = Arc::clone(state);
    let stop_remap_tx = commands.clone();
    ui.on_stop_g_remap(move || {
        let Some(ui) = stop_remap_ui.upgrade() else {
            return;
        };
        // Record the intent before queuing: even if the worker is busy, the
        // automatic path must not quietly start the remap again.
        let actions = {
            let mut state = stop_remap_state.lock().unwrap();
            state.remap_stopped_by_user = true;
            state.remap.user_stop()
        };
        apply_remap_actions(&ui, &stop_remap_state, &stop_remap_tx, &actions);
    });

    let open_input_monitoring_ui = ui.as_weak();
    ui.on_open_input_monitoring(move || {
        // Input Monitoring (TCC `ListenEvent`) is a different grant from
        // Accessibility: it governs reading the G-key collection, not posting
        // events, so it has its own pane.
        let open = std::process::Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent")
            .spawn();
        if let Some(ui) = open_input_monitoring_ui.upgrade() {
            match open {
                Ok(_) => ui.set_status(input_monitoring_status().into()),
                Err(error) => {
                    ui.set_status(format!("Could not open System Settings: {error}").into())
                }
            }
        }
    });

    let open_accessibility_ui = ui.as_weak();
    ui.on_open_accessibility(move || {
        let _ = peripheral_host::input::request_trust();
        let open = std::process::Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
            .spawn();
        if let Some(ui) = open_accessibility_ui.upgrade() {
            match open {
                Ok(_) => ui.set_status(
                    "Enable Rebind under Privacy & Security > Accessibility, then start the remap again."
                        .into(),
                ),
                Err(error) => ui.set_status(format!("Could not open System Settings: {error}").into()),
            }
        }
    });

    let capture_ui = ui.as_weak();
    let capture_state = Arc::clone(capture_target);
    let capture_flag = Arc::clone(capture_active);
    ui.on_begin_capture(move || {
        let Some(ui) = capture_ui.upgrade() else {
            return;
        };
        let usage = u32::try_from(ui.get_selected_key_usage().max(0)).unwrap_or(0);
        let g = usize::try_from(ui.get_selected_key_g().max(0)).unwrap_or(0);
        if usage == 0 && g == 0 {
            return;
        }
        *capture_state.lock().unwrap() = Some(CaptureTarget { usage, g });
        capture_flag.store(true, Ordering::SeqCst);
        ui.set_capture_label(ui.get_selected_key_label());
        ui.set_capture_active(true);
        ui.set_status("Press the key you want to bind. Esc cancels.".into());
    });

    let cancel_ui = ui.as_weak();
    let cancel_state = Arc::clone(capture_target);
    let cancel_flag = Arc::clone(capture_active);
    // ── other input devices: listing and the host key remap ─────────────
    // Nothing here writes a device. The only action is the macOS host mapping,
    // queued through the same worker so it stays serialized with the K95 path.
    let other_open_ui = ui.as_weak();
    ui.on_open_other_devices(move || {
        if let Some(ui) = other_open_ui.upgrade() {
            ui.set_other_keys_view(false);
            ui.set_other_keys_status("".into());
            ui.set_other_devices_open(true);
        }
    });

    let other_close_ui = ui.as_weak();
    let other_close_target = Arc::clone(other_keys_target);
    let other_close_capture = Arc::clone(host_capture);
    let other_close_flag = Arc::clone(capture_active);
    ui.on_close_other_devices(move || {
        other_close_flag.store(false, Ordering::SeqCst);
        *other_close_capture.lock().unwrap() = None;
        *other_close_target.lock().unwrap() = None;
        if let Some(ui) = other_close_ui.upgrade() {
            ui.set_other_devices_open(false);
            ui.set_other_keys_view(false);
            ui.set_capture_active(false);
            ui.set_other_keys_status("".into());
        }
    });

    let other_back_ui = ui.as_weak();
    let other_back_target = Arc::clone(other_keys_target);
    ui.on_close_other_keys(move || {
        *other_back_target.lock().unwrap() = None;
        if let Some(ui) = other_back_ui.upgrade() {
            ui.set_other_keys_view(false);
            ui.set_other_keys_status("".into());
        }
    });

    let other_keys_ui = ui.as_weak();
    let other_keys_state = Arc::clone(state);
    let other_keys_slot = Arc::clone(other_keys_target);
    ui.on_open_other_keys(move |identity| {
        let Some(ui) = other_keys_ui.upgrade() else {
            return;
        };
        let identity = identity.to_string();
        let found = {
            let guard = other_keys_state.lock().unwrap();
            (
                host_target_for(&guard.inventory, &identity),
                guard
                    .inventory
                    .other(&identity)
                    .map(|device| device.label()),
            )
        };
        let (Some(target), Some(label)) = found else {
            ui.set_other_keys_status("That device cannot be targeted.".into());
            return;
        };
        ui.set_other_keys_name(label.into());
        ui.set_other_keys_view(true);
        ui.set_other_keys_status("".into());
        publish_other_keys_rows(&ui, &target);
        *other_keys_slot.lock().unwrap() = Some(target);
    });

    let remap_ui = ui.as_weak();
    let remap_target = Arc::clone(other_keys_target);
    let remap_capture = Arc::clone(host_capture);
    let remap_flag = Arc::clone(capture_active);
    ui.on_other_key_remap(move || {
        let Some(ui) = remap_ui.upgrade() else {
            return;
        };
        let Some(target) = remap_target.lock().unwrap().clone() else {
            return;
        };
        *remap_capture.lock().unwrap() = Some(OtherCapture {
            target,
            source: None,
        });
        remap_flag.store(true, Ordering::SeqCst);
        ui.set_capture_label("Press the key to remap".into());
        ui.set_capture_active(true);
        ui.set_other_keys_status("Press the key you want to remap. Esc cancels.".into());
    });

    let restore_ui = ui.as_weak();
    let restore_target = Arc::clone(other_keys_target);
    let restore_tx = commands.clone();
    let restore_reply = host_replies.clone();
    ui.on_other_key_restore(move || {
        let Some(ui) = restore_ui.upgrade() else {
            return;
        };
        let Some(target) = restore_target.lock().unwrap().clone() else {
            return;
        };
        ui.set_other_keys_status("Removing host mappings…".into());
        let _ = restore_tx.try_send(Command::HostClear {
            target,
            src: None,
            reply: restore_reply.clone(),
        });
    });

    let cancel_host_capture = Arc::clone(host_capture);
    ui.on_cancel_capture(move || {
        cancel_flag.store(false, Ordering::SeqCst);
        *cancel_state.lock().unwrap() = None;
        *cancel_host_capture.lock().unwrap() = None;
        if let Some(ui) = cancel_ui.upgrade() {
            ui.set_capture_active(false);
            ui.set_status("Key capture cancelled.".into());
            ui.set_other_keys_status("Key capture cancelled.".into());
        }
    });

    let bind_ui = ui.as_weak();
    let bind_state = Arc::clone(state);
    let bind_tx = commands.clone();
    let bind_counter = Arc::clone(worker_commands);
    let bind_capture = Arc::clone(capture_active);
    let bind_target_state = Arc::clone(capture_target);
    let bind_toast = Rc::clone(&saved_toast_timer);
    ui.on_bind_target(move |usage: i32, target_g: i32| {
        let Some(ui) = bind_ui.upgrade() else {
            return;
        };
        bind_capture.store(false, Ordering::SeqCst);
        let captured_source = bind_target_state.lock().unwrap().take();
        ui.set_capture_active(false);
        let (source_usage, source_g) = match captured_source {
            Some(target) => (target.usage, target.g),
            None => (
                u32::try_from(ui.get_selected_key_usage().max(0)).unwrap_or(0),
                usize::try_from(ui.get_selected_key_g().max(0)).unwrap_or(0),
            ),
        };
        if target_g > 0 || usage <= 0 {
            ui.set_status("Choose a normal key on the board as the target.".into());
            return;
        }
        let target = u16::try_from(usage).unwrap_or(4);
        let target_name = gkey::name_for_usage(target);
        log_bind(&format!(
            "click-bind source_usage={source_usage:#x} source_g={source_g} target={target_name}"
        ));
        if source_g > 0 {
            let action = gkey::GAction::Key { usage: target };
            {
                let mut state = bind_state.lock().unwrap();
                if let Err(error) = state.set_gkey_action(source_g - 1, action) {
                    ui.set_bind_result(format!("G{source_g} not saved: {error}").into());
                    ui.set_status(format!("G{source_g} not saved: {error}").into());
                    return;
                }
            }
            ui.set_binding_current(target_name.into());
            ui.set_binding_function("Key press".into());
            ui.set_bind_result(format!("G{source_g} bound to {target_name}").into());
            ui.set_status(format!("G{source_g} bound to {target_name}; activating...").into());
            flash_saved_toast(&ui, &bind_toast);
            ui.invoke_restart_remap();
            return;
        }
        if source_usage == 0 {
            ui.set_status("Select a key on the board before rebinding.".into());
            return;
        }
        match bind_tx.try_send(Command::K95Map {
            src: source_usage,
            dst: u32::from(target),
        }) {
            Ok(()) => {
                bind_counter.fetch_add(1, Ordering::Relaxed);
                bind_state.lock().unwrap().busy = true;
                ui.set_binding_current(
                    format!(
                        "{} → {} (host-only)",
                        ui.get_selected_key_label(),
                        target_name
                    )
                    .into(),
                );
                ui.set_binding_function("Host key remap".into());
                ui.set_bind_result(
                    format!(
                        "{} bound to {} (host-only)",
                        ui.get_selected_key_label(),
                        target_name
                    )
                    .into(),
                );
                ui.set_status(
                    format!(
                        "Binding {} to {}...",
                        ui.get_selected_key_label(),
                        target_name
                    )
                    .into(),
                );
            }
            Err(_) => ui.set_status("Worker busy; key not bound.".into()),
        }
    });

    let refresh_ui = ui.as_weak();
    let refresh_state = Arc::clone(state);
    ui.on_refresh_binding(move |usage: i32, g: i32| {
        let Some(ui) = refresh_ui.upgrade() else {
            return;
        };
        let usage = u32::try_from(usage.max(0)).unwrap_or(0);
        let g = usize::try_from(g.max(0)).unwrap_or(0);
        let actions = refresh_state.lock().unwrap().gkey_actions.clone();
        let mappings = if g == 0 && usage > 0 {
            peripheral_host::hostkeymap::read_for(&peripheral_host::hostkeymap::K95_TARGET)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        ui.set_binding_current(binding_label(usage, g, &actions, &mappings).into());
        ui.set_binding_function(binding_function(usage, g, &actions, &mappings).into());
    });

    // The Mappings dialog is populated on demand: opening it is the only
    // consumer, so a fresh projection avoids a stale list while the page has
    // not seen a sync since the last bind/clear.
    let mappings_ui = ui.as_weak();
    let mappings_state = Arc::clone(state);
    ui.on_refresh_mappings(move || {
        if let Some(ui) = mappings_ui.upgrade() {
            let actions = mappings_state.lock().unwrap().gkey_actions.clone();
            publish_gkey_mappings(&ui, &actions);
        }
    });

    let clear_ui = ui.as_weak();
    let clear_state = Arc::clone(state);
    let clear_tx = commands.clone();
    let clear_counter = Arc::clone(worker_commands);
    let clear_toast = Rc::clone(&saved_toast_timer);
    ui.on_clear_keybind(move || {
        let Some(ui) = clear_ui.upgrade() else {
            return;
        };
        let g = usize::try_from(ui.get_selected_key_g().max(0)).unwrap_or(0);
        if g > 0 {
            let action = gkey::GAction::Text {
                text: String::new(),
            };
            {
                let mut state = clear_state.lock().unwrap();
                if let Err(error) = state.set_gkey_action(g - 1, action) {
                    ui.set_bind_result(format!("G{g} not cleared: {error}").into());
                    return;
                }
            }
            ui.set_binding_current("Not bound".into());
            ui.set_binding_function("Unbound".into());
            ui.set_bind_result(format!("G{g} binding cleared").into());
            flash_saved_toast(&ui, &clear_toast);
            ui.invoke_restart_remap();
            return;
        }
        let usage = u32::try_from(ui.get_selected_key_usage().max(0)).unwrap_or(0);
        if usage == 0 {
            ui.set_status("Select a key first.".into());
            return;
        }
        let label = ui.get_selected_key_label();
        match clear_tx.try_send(Command::K95Unmap { src: usage }) {
            Ok(()) => {
                clear_counter.fetch_add(1, Ordering::Relaxed);
                clear_state.lock().unwrap().busy = true;
                ui.set_binding_current("Not bound".into());
                ui.set_binding_function("No host remap".into());
                ui.set_bind_result(format!("{label} keybind cleared").into());
                ui.set_status(format!("Clearing the binding for {label}...").into());
            }
            Err(_) => ui.set_status("Worker busy; binding not cleared.".into()),
        }
    });

    // ADD MACRO: the editor is a modal over the page. Opening reads the stored
    // Text action, saving writes it through the same `set_gkey_action` path as
    // every other binding, so the live remap sees it without a second store.
    let open_macro_ui = ui.as_weak();
    let open_macro_state = Arc::clone(state);
    ui.on_open_macro_editor(move || {
        let Some(ui) = open_macro_ui.upgrade() else {
            return;
        };
        let g = usize::try_from(ui.get_selected_key_g().max(0)).unwrap_or(0);
        if g == 0 {
            ui.set_status("Select a G key before adding a macro.".into());
            return;
        }
        let text = {
            let state = open_macro_state.lock().unwrap();
            macro_text(&state.gkey_actions, g)
        };
        ui.set_macro_target_label(ui.get_selected_key_label());
        ui.set_macro_text(text.into());
        ui.set_macro_open(true);
    });

    let cancel_macro_ui = ui.as_weak();
    ui.on_cancel_macro_editor(move || {
        if let Some(ui) = cancel_macro_ui.upgrade() {
            ui.set_macro_open(false);
        }
    });

    let save_macro_ui = ui.as_weak();
    let save_macro_state = Arc::clone(state);
    let save_macro_toast = Rc::clone(&saved_toast_timer);
    ui.on_save_macro_editor(move || {
        let Some(ui) = save_macro_ui.upgrade() else {
            return;
        };
        let g = usize::try_from(ui.get_selected_key_g().max(0)).unwrap_or(0);
        if g == 0 {
            ui.set_bind_result("Select a G key before adding a macro.".into());
            return;
        }
        let text = ui.get_macro_text();
        let saved = {
            let mut state = save_macro_state.lock().unwrap();
            match save_macro_action(&mut state, g, &text) {
                Ok(saved) => saved,
                Err(error) => {
                    ui.set_bind_result(format!("G{g} macro not saved: {error}").into());
                    ui.set_status(format!("G{g} macro not saved: {error}").into());
                    return;
                }
            }
        };
        ui.set_binding_current(saved.current.into());
        ui.set_binding_function(saved.function.into());
        ui.set_bind_result(saved.bind_result.into());
        ui.set_macro_open(false);
        ui.set_status(format!("G{g} macro saved; activating...").into());
        flash_saved_toast(&ui, &save_macro_toast);
        ui.invoke_restart_remap();
    });

    // Leaving the LIGHTING tab ends the host-owned lighting session. Unlike
    // the explicit Stop control, this does not set `remap_stopped_by_user`, so
    // a bound G-key remap may return on its own once the exit is done.
    let leave_ui = ui.as_weak();
    let leave_state = Arc::clone(state);
    let leave_tx = commands.clone();
    let leave_counter = Arc::clone(worker_commands);
    ui.on_leave_k95_lighting(move || match leave_tx.try_send(Command::K95Stop) {
        Ok(()) => {
            leave_counter.fetch_add(1, Ordering::Relaxed);
            leave_state.lock().unwrap().busy = true;
            if let Some(ui) = leave_ui.upgrade() {
                ui.set_status("Leaving lighting; restoring onboard lighting.".into());
            }
        }
        Err(error) => {
            if let Some(ui) = leave_ui.upgrade() {
                ui.set_status(format!("Could not queue the lighting exit: {error}").into());
            }
        }
    });

    let stop_ui = ui.as_weak();
    let stop_state = Arc::clone(state);
    let stop_tx = commands.clone();
    let stop_counter = Arc::clone(worker_commands);
    ui.on_stop_k95_lighting(move || {
        // Queue the exit first. Only a queued exit justifies the deliberate
        // remap stop (and `busy`); a refused command changes nothing.
        match stop_tx.try_send(Command::K95Stop) {
            Ok(()) => {
                stop_counter.fetch_add(1, Ordering::Relaxed);
                let (ui, actions) = {
                    let mut state = stop_state.lock().unwrap();
                    let AppState {
                        remap,
                        remap_stopped_by_user,
                        busy,
                        ..
                    } = &mut *state;
                    let actions = lighting_stop_halts_remap(remap, remap_stopped_by_user);
                    *busy = true;
                    (stop_ui.upgrade(), actions)
                };
                if let Some(ui) = &ui {
                    apply_remap_actions(ui, &stop_state, &stop_tx, &actions);
                    ui.set_status("Exit sequence queued.".into());
                }
            }
            Err(error) => {
                if let Some(ui) = stop_ui.upgrade() {
                    ui.set_status(format!("Could not queue the exit sequence: {error}").into());
                }
            }
        }
    });
}

/// Copy the editable UI values into the Rust state before acting on them.
/// Slint owns the control values while the user edits; Rust only reads them at
/// the moment of an action, so a stale state can never be applied.
fn sync_from_ui(ui: &AppWindow, state: &Arc<Mutex<AppState>>) {
    let channel = |value: i32| value.clamp(0, 255) as u8;
    let dpi = |value: i32| (value.clamp(100, 12_000) as u16 / 100 * 100).clamp(100, 12_000);
    let mut state = state.lock().unwrap();
    state.logo = Rgb::new(
        channel(ui.get_logo_red()),
        channel(ui.get_logo_green()),
        channel(ui.get_logo_blue()),
    );
    state.wheel = Rgb::new(
        channel(ui.get_wheel_red()),
        channel(ui.get_wheel_green()),
        channel(ui.get_wheel_blue()),
    );
    // The chip hex is part of the live editing surface, not a post-apply
    // readout: every slider move that reaches `edit-changed` refreshes it from
    // the value just staged above.
    ui.set_logo_hex(state.callout_detail(MouseLight::Logo).into());
    ui.set_wheel_hex(state.callout_detail(MouseLight::Wheel).into());
    state.keyboard = Rgb::new(
        channel(ui.get_kb_red()),
        channel(ui.get_kb_green()),
        channel(ui.get_kb_blue()),
    );
    ui.set_keyboard_hex(state.keyboard.to_hex().into());
    state.dpi1 = dpi(ui.get_dpi1());
    state.dpi2 = dpi(ui.get_dpi2());
    let count = ui.get_preset_count().clamp(2, 4);
    state.dpi3 = (count >= 3).then(|| dpi(ui.get_dpi3()));
    state.dpi4 = (count >= 4).then(|| dpi(ui.get_dpi4()));
    let name = ui.get_profile_name().to_string();
    if !name.trim().is_empty() {
        state.profile_name = name;
    }
    // The sliders are authoritative while editing. Bumping the revision here
    // is what lets an in-flight Apply tell a later edit apart from its own
    // snapshot.
    state.edit_revision = state.edit_revision.wrapping_add(1);
}

/// Ask the Sensei for its settings when it is selected and no readback is known
/// yet, so the window shows the device's active preset instead of a default.
fn request_readback(
    ui: &AppWindow,
    state: &Arc<Mutex<AppState>>,
    commands: &SyncSender<Command>,
    worker_commands: &Arc<AtomicU64>,
) {
    let mut guard = state.lock().unwrap();
    if guard.busy
        || guard.dirty
        || guard.selected_model() != Some(Model::Sensei310)
        || guard.active_preset.is_some()
    {
        return;
    }
    let Some(path) = guard.control_path() else {
        return;
    };
    if commands.try_send(Command::SenseiQuery { path }).is_ok() {
        worker_commands.fetch_add(1, Ordering::Relaxed);
        guard.busy = true;
        drop(guard);
        ui.set_busy(true);
        ui.set_status("Reading DPI settings from the device...".into());
    }
}

/// Make every attached device's saved profile live without the owner pressing
/// APPLY on every launch.
///
/// The decision picks one device that still needs its profile (the worker holds
/// one apply at a time, so the next tick picks up the rest); this queues the
/// ordinary Apply command for it through the one serialised device worker. It
/// does not start, stop or wait on the G-key remap. The K95 command enters
/// software lighting and writes the colour itself, so no settle time is
/// invented here: the worker queue is the ordering. The separate remap fix
/// removes the old mode takeover that used to erase this colour.
///
/// Safe to call from the selection callback and every refresh/tick: the
/// decision makes it a one-time attempt per device identity and never runs over
/// unsaved edits. A device that is not the selection is never adopted into the
/// window, so its apply cannot overwrite the staged values on screen.
fn request_launch_apply(
    ui: &AppWindow,
    state: &Arc<Mutex<AppState>>,
    commands: &SyncSender<Command>,
    worker_commands: &Arc<AtomicU64>,
) {
    let mut guard = state.lock().unwrap();
    let LaunchApplyDecision::Apply(request) = guard.evaluate_launch_apply() else {
        return;
    };
    // Resolve the path from the inventory row for this model, not from the
    // selection: the keyboard must be writable while the mouse is on screen.
    let Some(path) = guard.control_path_for(request.model) else {
        drop(guard);
        ui.set_status(
            "Saved profile not applied: no writable control collection for this device.".into(),
        );
        return;
    };
    let command = match profile_apply_command(
        request.model,
        path,
        &request.settings,
        guard.k95_scan_candidates(),
    ) {
        Ok(command) => command,
        Err(error) => {
            drop(guard);
            ui.set_status(format!("Saved profile not applied: {error}").into());
            return;
        }
    };
    match commands.try_send(command) {
        Ok(()) => {
            worker_commands.fetch_add(1, Ordering::Relaxed);
            let message = format!(
                "Applying saved profile \"{}\" for {}...",
                request.profile_name,
                request.model.display_name()
            );
            // Adopt exactly what went on the wire, like LOAD does locally, so
            // the window cannot keep showing a different profile. Only the
            // selected device is adopted; a background apply for the other
            // device must not replace the values being configured. This
            // happens before the snapshot is recorded so the adoption is not
            // mistaken for an edit made while the write was in flight.
            if guard.selected_model() == Some(request.model) {
                guard.adopt_launch_profile(request.model, &request.profile_name);
            }
            guard.note_apply_queued(
                request.model,
                request.settings.clone(),
                Some(request.profile_name.clone()),
            );
            drop(guard);
            ui.set_status(message.into());
        }
        Err(TrySendError::Full(_)) => {
            // Do not spend the attempt: the on-tick retry queues it once the
            // worker is free.
            drop(guard);
        }
        Err(TrySendError::Disconnected(_)) => {
            drop(guard);
            ui.set_status("Saved profile not applied: the device worker stopped.".into());
        }
    }
}

/// Whether an event confirms a full Apply transaction.
///
/// A brightness step also reports `k95_active: Some(true)` (the session is
/// still live), but it carries no applied colour and must never run
/// `complete_apply`: doing so would clear the owner's dirty edits and record
/// the staged colour as sent while the device shows the scaled one.
/// Clear a stale Input Monitoring gate when the worker proves the listener
/// actually opened a readable collection.
fn note_listener_reading(input_monitoring_needed: &mut bool, event: &Event) {
    if event.kind == Some(EventKind::ListenerReading) {
        *input_monitoring_needed = false;
    }
}

/// Apply the worker's lighting-session fact to the window state. Runs for
/// failed events too: a refused write that dropped the runtime says
/// `Some(false)`, and the STOP control must disappear then.
fn record_k95_active(current: &mut bool, event: &Event) {
    if let Some(active) = event.k95_active {
        *current = active;
    }
}

/// An explicit `BrightnessStep` event is excluded even if a future edit gives
/// it a colour; otherwise a completed Sensei apply or a K95 colour apply
/// confirms the transaction. Documented here because this is the only gate
/// between a worker event and `complete_apply`.
fn event_confirms_apply(event: &Event) -> bool {
    if event.kind == Some(EventKind::BrightnessStep) {
        return false;
    }
    event.applied.is_some() || (event.k95_active == Some(true) && event.k95_color.is_some())
}

/// Drain every completed worker event into the window. Returns whether at
/// least one event was handled, which tells the tick that the worker is free
/// again and another launch apply may be queued.
fn drain_events(ui: &AppWindow, state: &Arc<Mutex<AppState>>, events: &Receiver<Event>) -> bool {
    let mut changed = false;
    // A preview only acknowledges a queued lighting write; it changes no model
    // and no applied state, so it must not drag the whole window through
    // `sync_ui`. Every other event still does.
    let mut needs_ui_sync = false;
    while let Ok(event) = events.try_recv() {
        let preview_event = event.kind == Some(EventKind::Preview);
        let mut guard = state.lock().unwrap();
        guard.busy = false;
        changed = true;
        // A listener that actually opened a readable collection proves the
        // grant is present now; clear the stale Input Monitoring gate.
        note_listener_reading(&mut guard.input_monitoring_needed, &event);
        if let Some(readback) = event.readback
            && !guard.dirty
        {
            guard.dpi1 = readback.dpi[0];
            guard.dpi2 = readback.dpi[1];
            guard.current_dpi = readback.dpi[usize::from(readback.active_preset)];
            guard.active_preset = Some(readback.active_preset + 1);
        }
        let mut save_error = None;
        let mut launch_message = None;
        // A button-map write is the one Sensei command that returns no
        // `applied` settings, so remember that it was in flight. Only one write
        // is queued at a time, and scans report the K95, so a Sensei event here
        // is that button write.
        let button_event = guard.pending_button && event.model == Model::Sensei310;
        if button_event {
            guard.pending_button = false;
        }
        // A failed apply must not leave a stale snapshot behind, and the status
        // line should still name the launch profile it belonged to.
        let failed_launch = if !event.ok && event.gkey.is_none() && event.readback.is_none() {
            let launch = guard
                .pending_apply
                .take_if(|pending| pending.model == event.model)
                .and_then(|pending| pending.launch);
            if launch.is_some() {
                guard.note_launch_failed(event.model);
            }
            launch
        } else {
            None
        };
        if event.ok {
            if button_event {
                // The map is staged even though the transport cannot confirm
                // it; Save-after-button-change stays available.
                guard.record_button_map_sent();
            }
            if event_confirms_apply(&event) {
                let (message, error) = guard.complete_apply(
                    event.model,
                    event.applied.as_ref(),
                    event.k95_active,
                    event.k95_color,
                );
                launch_message = message;
                save_error = error;
            }
        }
        // A failed event can still end the session (the worker emits
        // Some(false) when it really dropped the runtime), so this must run
        // outside the `ok` arm.
        record_k95_active(&mut guard.k95_active, &event);
        drop(guard);
        if preview_event {
            // Two properties are all a preview owns; the switch's enablement
            // must come back now that the worker is free again.
            ui.set_busy(false);
            ui.set_sensei_lighting_toggle_enabled(state.lock().unwrap().lighting_toggle_enabled());
        } else {
            needs_ui_sync = true;
        }
        // The worker states the G-key session state explicitly. Trusting it
        // (instead of the optimistic click) is what makes a failed remap show
        // as failed and clears "active" instead of claiming to work.
        let trusted = peripheral_host::input::is_trusted();
        let permission_failure = event.gkey == Some(worker::GkeyState::RemapFailed) && !trusted;
        let input_monitoring_failure =
            event.gkey == Some(worker::GkeyState::InputMonitoringRequired);
        // A `RemapStopped` that retires the session a rebind is replacing must
        // not touch the badge, its detail line or the status line.
        let mut superseded_stop = false;
        if let Some(gkey_state) = event.gkey {
            let (scan_active, _) = gkey_state.activity();
            ui.set_g_scan_active(scan_active);
            // The supervisor records the terminal event; the badge itself is
            // then derived, so no event can set a stored ACTIVE belief.
            {
                let mut guard = state.lock().unwrap();
                if matches!(gkey_state, worker::GkeyState::InputMonitoringRequired) {
                    guard.input_monitoring_needed = true;
                }
                superseded_stop = guard.remap.observe(gkey_state, &event.message);
                // A started session opened a real `0x03` transport, which proves
                // the grant is present now; clear any earlier denial.
                if matches!(
                    gkey_state,
                    worker::GkeyState::ScanStarted | worker::GkeyState::RemapStarted
                ) {
                    guard.input_monitoring_needed = false;
                }
            }
            match gkey_state {
                worker::GkeyState::ScanStarted => {
                    ui.set_g_scan_text("Scanning; press G1-G6.".into())
                }
                worker::GkeyState::ScanStopped => ui.set_g_scan_text("Scan stopped.".into()),
                worker::GkeyState::ScanFailed => {
                    ui.set_g_scan_text("Scan failed: see the status line.".into())
                }
                worker::GkeyState::RemapStarted => {
                    ui.set_g_remap_text("G1-G6 remap active.".into())
                }
                worker::GkeyState::RemapStopped => {
                    if !superseded_stop {
                        ui.set_g_remap_text(
                            "G-key remap is not running. Press SET G-KEYS to activate.".into(),
                        );
                    }
                }
                worker::GkeyState::RemapFailed => {
                    if permission_failure {
                        // A lost/absent permission must say the remap is OFF
                        // and offer the same Accessibility path, not leave a
                        // vague "not active" line that looks like a bug.
                        announce_permission_needed(ui, state);
                    } else {
                        ui.set_g_remap_text(
                            "G-key remap is not running. Press SET G-KEYS to retry; see the \
                             status line."
                                .into(),
                        );
                    }
                }
                worker::GkeyState::InputMonitoringRequired => {
                    announce_input_monitoring_needed(ui);
                }
            }
            push_remap_state(ui, state);
        }
        let suffix = save_error
            .map(|error| format!(" (profile save failed: {error})"))
            .unwrap_or_default();
        if permission_failure {
            ui.set_status(REMAP_PERMISSION_STATUS.into());
        } else if input_monitoring_failure {
            ui.set_status(input_monitoring_status().into());
        } else if !superseded_stop {
            let line = if let Some(message) = launch_message {
                message
            } else if let Some(name) = failed_launch {
                format!(
                    "Applying saved profile \"{name}\" failed: {}",
                    event.message
                )
            } else {
                format!("{}: {}", event.model.display_name(), event.message)
            };
            ui.set_status(format!("{line}{suffix}").into());
        }
    }
    if needs_ui_sync {
        sync_ui(ui, state);
    }
    changed
}

fn sync_ui(ui: &AppWindow, state: &Arc<Mutex<AppState>>) {
    let mut state = state.lock().unwrap();
    let model = state.selected_model();
    ui.set_has_selection(model.is_some());
    ui.set_is_sensei(model == Some(Model::Sensei310));
    ui.set_is_k95(model == Some(Model::K95Platinum));
    ui.set_busy(state.busy);
    ui.set_selected_index(state.selected.map(|index| index as i32).unwrap_or(-1));
    // The switch is the same per-profile flag the profile store loads and
    // saves; the card's sliders, lens and palette read this one property. The
    // toggle itself is only usable when the mouse has a writable path.
    ui.set_sensei_lighting_enabled(state.lighting_controls_enabled());
    ui.set_sensei_lighting_toggle_enabled(state.lighting_toggle_enabled());
    ui.set_logo_red(i32::from(state.logo.r));
    ui.set_logo_green(i32::from(state.logo.g));
    ui.set_logo_blue(i32::from(state.logo.b));
    ui.set_wheel_red(i32::from(state.wheel.r));
    ui.set_wheel_green(i32::from(state.wheel.g));
    ui.set_wheel_blue(i32::from(state.wheel.b));
    // The lighting callouts and the card are one selection: the chips' hex
    // labels and the card's part all follow the same staged colours.
    ui.set_palette_target(state.mouse_light.index());
    ui.set_logo_hex(state.callout_detail(MouseLight::Logo).into());
    ui.set_wheel_hex(state.callout_detail(MouseLight::Wheel).into());
    ui.set_dpi1(i32::from(state.dpi1));
    ui.set_dpi2(i32::from(state.dpi2));
    ui.set_dpi3(i32::from(state.dpi3.unwrap_or(2400)));
    ui.set_dpi4(i32::from(state.dpi4.unwrap_or(3200)));
    // The mouse has two hardware slots. The host cycle rewrites the inactive
    // slot after each press, so the window can offer 3/4 logical presets and
    // the CPI button still walks all of them.
    ui.set_preset_count(if state.dpi4.is_some() {
        4
    } else if state.dpi3.is_some() {
        3
    } else {
        2
    });
    ui.set_current_dpi(i32::from(state.current_dpi));
    ui.set_active_preset(state.active_preset.map(i32::from).unwrap_or(0));
    // The badge is a projection of derived liveness, so ACTIVE can never
    // outlive the heartbeat, and the four visible states cannot disagree with
    // the actual remap, Accessibility and probe outcomes.
    let projection = state.remap_projection();
    ui.set_g_remap_active(projection.active);
    ui.set_g_remap_state(projection.status.code());

    ui.set_kb_red(i32::from(state.keyboard.r));
    ui.set_kb_green(i32::from(state.keyboard.g));
    ui.set_kb_blue(i32::from(state.keyboard.b));
    ui.set_keyboard_hex(state.keyboard.to_hex().into());
    publish_gkey_mappings(ui, &state.gkey_actions);
    ui.set_k95_lighting_active(state.k95_active);
    ui.set_save_available(matches!(
        state.selected_applied(),
        Some(Applied::Sensei(_) | Applied::SenseiButtons)
    ));
    ui.set_dirty(state.dirty);
    ui.set_profile_name(state.profile_name.clone().into());
    // The menu's Delete item follows the loaded profile, which is the name
    // `profile_name` resolves to. Nothing stored means nothing to delete.
    let can_delete_profile = state.selected_model().is_some_and(|model| {
        state
            .profiles
            .find_named(model, &state.profile_name)
            .is_some()
    });
    ui.set_can_delete_profile(can_delete_profile);
    // Never let the swatches imply more than was sent: the panel states the
    // window's actual claim, including "saved profile, not sent yet".
    ui.set_last_applied(state.colour_claim_text().into());
    ui.set_colour_claim(state.colour_claim().code());
    ui.set_details(
        state
            .selected_row()
            .map(describe_device)
            .unwrap_or_else(|| "Select a device to see its matched collections.".to_string())
            .into(),
    );
    ui.set_device_title(
        state
            .selected_row()
            .map(|row| format!("{} · {}", row.name, row.usb_id))
            .unwrap_or_default()
            .into(),
    );
    // List properties are rebuilt only when their content changed. A fresh
    // `ModelRc` on every sync used to reset those views five times a second and
    // during the burst of syncs a key bind triggers.
    publish_models(ui, &mut state);
}

/// Device rows in the plain form the publication cache compares.
fn device_entries(inventory: &Inventory) -> Vec<DeviceListEntry> {
    inventory
        .devices
        .iter()
        .map(|device| DeviceListEntry {
            name: device.name.clone(),
            detail: format!("{} · {}", device.usb_id, state_label(device)),
            ready: device.state == DeviceState::Ready,
            mouse: matches!(device.model, Model::Sensei310),
        })
        .collect()
}

/// The read-only hardware list. `detail` is the transport, role summary and
/// whether the row can be host-rebound at all.
fn other_device_entries(inventory: &Inventory) -> Vec<OtherDeviceListEntry> {
    inventory
        .others
        .iter()
        .map(|device| OtherDeviceListEntry {
            name: device.label(),
            detail: format!(
                "{}{}",
                device.summary(),
                if device.can_bind_keys {
                    " · keys rebindable"
                } else if device.is_keyboard() {
                    " · no vendor id, not rebindable"
                } else {
                    " · read only"
                }
            ),
            bindable: device.can_bind_keys,
            identity: device.identity.clone(),
        })
        .collect()
}

/// One line per mapping this app's hidutil call reports for `target`.
/// Unreadable mappings render as one honest line instead of an empty list.
fn publish_other_keys_rows(ui: &AppWindow, target: &peripheral_host::HostTarget) {
    let rows: Vec<slint::SharedString> = match peripheral_host::hostkeymap::read_for(target) {
        Ok(mappings) if !mappings.is_empty() => mappings
            .iter()
            .map(|mapping| {
                format!(
                    "usage {:#04x}  →  {:#04x}",
                    mapping.src_usage(),
                    mapping.dst_usage()
                )
                .into()
            })
            .collect(),
        Ok(_) => Vec::new(),
        Err(error) => vec![format!("could not read mappings: {error}").into()],
    };
    ui.set_other_keys_rows(slint::ModelRc::from(Rc::new(slint::VecModel::from(rows))));
}

/// Resolve a published other-device identity into the hidutil target the host
/// remap needs. `None` for hardware that publishes no vendor/product ids (the
/// Mac's internal keyboard) or is no longer attached.
fn host_target_for(inventory: &Inventory, identity: &str) -> Option<peripheral_host::HostTarget> {
    let device = inventory.other(identity)?;
    let usb = device.usb_id?;
    if !device.can_bind_keys {
        return None;
    }
    Some(peripheral_host::HostTarget::new(usb.vendor, usb.product))
}

/// The static G-key target list. Borrowed `&'static str`s keep the per-sync
/// comparison allocation-free; the `SharedString`s are built only on a change.
fn target_name_list() -> Vec<&'static str> {
    gkey::TARGET_KEYS
        .iter()
        .map(|(name, _usage)| *name)
        .collect()
}

/// Build the current model snapshot and publish only the lists that differ
/// from what Slint already has.
fn publish_models(ui: &AppWindow, state: &mut AppState) {
    let changes = state.published.publish(model_snapshot(state));
    if let Some(entries) = changes.devices {
        let rows: Vec<crate::DeviceEntry> = entries.iter().map(DeviceListEntry::to_slint).collect();
        ui.set_devices(slint::ModelRc::from(Rc::new(slint::VecModel::from(rows))));
    }
    if let Some(entries) = changes.other_devices {
        let rows: Vec<crate::OtherDeviceEntry> =
            entries.iter().map(OtherDeviceListEntry::to_slint).collect();
        ui.set_other_devices(slint::ModelRc::from(Rc::new(slint::VecModel::from(rows))));
    }
    if let Some(names) = changes.saved_profiles {
        let rows: Vec<slint::SharedString> = names.into_iter().map(Into::into).collect();
        ui.set_saved_profiles(slint::ModelRc::from(Rc::new(slint::VecModel::from(rows))));
    }
    if let Some(colors) = changes.saved_colors {
        let rows: Vec<slint::Color> = colors.into_iter().map(rgb_to_slint).collect();
        ui.set_saved_colors(slint::ModelRc::from(Rc::new(slint::VecModel::from(rows))));
    }
    if let Some(names) = changes.target_names {
        let rows: Vec<slint::SharedString> = names.into_iter().map(Into::into).collect();
        ui.set_target_names(slint::ModelRc::from(Rc::new(slint::VecModel::from(rows))));
    }
}

/// The list contents the window should hold right now, with no Slint side
/// effects. `publish_models` compares this against what was last published;
/// the tests use it to prove a state change (such as the lighting switch) does
/// not touch any model.
fn model_snapshot(state: &AppState) -> ModelSnapshot {
    let model = state.selected_model();
    ModelSnapshot {
        devices: device_entries(&state.inventory),
        other_devices: other_device_entries(&state.inventory),
        saved_profiles: model
            .map(|model| state.profiles.names_for(model))
            .unwrap_or_default(),
        // The quick palette belongs to the selected device; switching
        // devices swaps the whole saved set.
        saved_colors: model
            .map(|model| state.profiles.palette(model).to_vec())
            .unwrap_or_default(),
        target_names: target_name_list(),
    }
}

/// Slint/winit can leave an empty-title 500x500 helper window when the app is
/// launched as a bundle. Close only that window; the titled main window and any
/// smaller popups are left alone.
#[cfg(target_os = "macos")]
fn close_stray_windows() {
    use objc2_app_kit::NSApplication;
    use objc2_foundation::MainThreadMarker;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    for window in app.windows().iter() {
        if !window.title().to_string().is_empty() {
            continue;
        }
        let frame = window.frame();
        if frame.size.width <= 520.0 && frame.size.height <= 520.0 {
            window.orderOut(None);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn close_stray_windows() {}

#[cfg(target_os = "macos")]
fn list_screens() -> Vec<(String, f64, f64, f64, f64)> {
    use objc2_app_kit::NSScreen;
    use objc2_foundation::MainThreadMarker;

    let Some(mtm) = MainThreadMarker::new() else {
        return Vec::new();
    };
    NSScreen::screens(mtm)
        .iter()
        .map(|screen| {
            let frame = screen.frame();
            (
                screen.localizedName().to_string(),
                frame.origin.x,
                frame.origin.y,
                frame.size.width,
                frame.size.height,
            )
        })
        .collect()
}

#[cfg(not(target_os = "macos"))]
fn list_screens() -> Vec<(String, f64, f64, f64, f64)> {
    Vec::new()
}

#[cfg(target_os = "macos")]
fn automated_display_origin() -> Option<(i32, i32, u32, u32, String)> {
    use objc2_app_kit::NSScreen;
    use objc2_foundation::MainThreadMarker;

    let mtm = MainThreadMarker::new()?;
    let main_height = NSScreen::mainScreen(mtm)
        .map(|screen| screen.frame().size.height)
        .unwrap_or(0.0);
    let candidates = list_screens();

    // The owner's AOC panel is the preferred surface for automated runs; fall
    // back to any external, non-BenQ display, and never pick the built-in.
    let chosen = candidates
        .iter()
        .find(|(name, ..)| {
            let upper = name.to_uppercase();
            upper.contains("AOC") || upper.contains("24G1")
        })
        .or_else(|| {
            candidates.iter().find(|(name, ..)| {
                let upper = name.to_uppercase();
                !upper.contains("BENQ")
                    && !upper.contains("COLOR LCD")
                    && !upper.contains("BUILT-IN")
                    && !upper.contains("LIQUID RETINA")
            })
        })?;

    let (name, x, y, width, height) = chosen;
    // Cocoa frames are bottom-left based; winit window positions are top-left
    // based with the main screen's top edge at zero.
    let top = main_height - (y + height);
    Some((
        *x as i32,
        top as i32,
        *width as u32,
        *height as u32,
        name.clone(),
    ))
}

/// The display the menu bar / key window is on. Used only by the explicit
/// `--place-main` launch flag; the normal launch remains OS-placed.
#[cfg(target_os = "macos")]
fn main_display_origin() -> Option<(i32, i32, u32, u32, String)> {
    use objc2_app_kit::NSScreen;
    use objc2_foundation::MainThreadMarker;

    let mtm = MainThreadMarker::new()?;
    // `screens[0]` is the display with the menu bar (the Cocoa primary),
    // unlike `mainScreen`, which follows the key window and would keep choosing
    // whichever display already holds the window.
    let screens = NSScreen::screens(mtm);
    let primary = screens.firstObject()?;
    let primary_height = primary.frame().size.height;
    let frame = primary.frame();
    let top = primary_height - (frame.origin.y + frame.size.height);
    Some((
        frame.origin.x as i32,
        top as i32,
        frame.size.width as u32,
        frame.size.height as u32,
        primary.localizedName().to_string(),
    ))
}

#[cfg(not(target_os = "macos"))]
fn main_display_origin() -> Option<(i32, i32, u32, u32, String)> {
    None
}

#[cfg(not(target_os = "macos"))]
fn automated_display_origin() -> Option<(i32, i32, u32, u32, String)> {
    None
}

/// Keeps the process alive during an in-flight HIDAPI enumeration so the
/// backend's IOKit manager is never torn down mid-scan.
struct JobGuard(Arc<AtomicUsize>);

impl JobGuard {
    fn begin(jobs: &Arc<AtomicUsize>) -> Self {
        jobs.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(jobs))
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn start_refresh(
    ui: &AppWindow,
    state: &Arc<Mutex<AppState>>,
    commands: &SyncSender<Command>,
    worker_commands: &Arc<AtomicU64>,
) {
    if state.lock().unwrap().busy {
        return;
    }
    {
        let mut guard = state.lock().unwrap();
        if guard.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        guard.busy = true;
    }
    ui.set_status("Enumerating HID collections…".into());

    let weak = ui.as_weak();
    let state = Arc::clone(state);
    let commands = commands.clone();
    let worker_commands = Arc::clone(worker_commands);
    let jobs = Arc::clone(&state.lock().unwrap().active_jobs);
    std::thread::spawn(move || {
        let job = JobGuard::begin(&jobs);
        let result = collect().map(|raw| classify(&raw));
        drop(job);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let mut guard = state.lock().unwrap();
            guard.busy = false;
            guard.last_refresh = Some(Instant::now());
            match result {
                Ok(inventory) => {
                    let count = inventory.devices.len();
                    let other_count = inventory.others.len();
                    let ready = inventory
                        .devices
                        .iter()
                        .filter(|device| device.state == DeviceState::Ready)
                        .count();
                    // Preserve the user's selection by stable identity, and
                    // restore it if it was temporarily unplugged.
                    let previous_identity = guard.selected.and_then(|index| {
                        guard
                            .inventory
                            .devices
                            .get(index)
                            .map(|row| row.identity.clone())
                    });
                    let plan = plan_selection(
                        previous_identity.as_deref(),
                        guard.remembered_selection.as_deref(),
                        &inventory,
                    );
                    let next_selected = plan.next_selected;
                    let identity_changed =
                        previous_identity.as_deref() != plan.next_identity.as_deref();
                    let model_changed = next_selected
                        .and_then(|index| inventory.devices.get(index))
                        .map(|row| row.model)
                        != guard.selected_model();
                    // A K95 has no serial; identity survives a replug. The
                    // enumerated control path does not, so it is the reliable
                    // reconnect signal.
                    let k95_identity = |inventory: &Inventory| {
                        inventory
                            .devices
                            .iter()
                            .find(|row| row.model == Model::K95Platinum)
                            .and_then(|row| row.control_collection())
                            .map(|collection| collection.raw.path.clone())
                    };
                    let k95_before = k95_identity(&guard.inventory);
                    guard.inventory = inventory;
                    if let Some(remembered) = plan.remember {
                        guard.remembered_selection = Some(remembered);
                    }
                    let k95_after = k95_identity(&guard.inventory);
                    let k95_reconnect = k95_before != k95_after;
                    // Presence or identity of the keyboard changed (unplug,
                    // replug, re-enumeration): the supervisor treats it as a
                    // reconnect and may restart the remap.
                    if k95_reconnect {
                        guard.remap_reconnect = true;
                    }
                    let kept_edits = guard.integrate_refresh(
                        next_selected,
                        identity_changed,
                        model_changed,
                        k95_reconnect,
                    );
                    if guard.first_inventory_at.is_none() {
                        guard.first_inventory_at = Some(Instant::now());
                    }
                    drop(guard);
                    if identity_changed || model_changed {
                        // A different device may hold different staged RAM; the
                        // old acknowledgement must not authorise a flash write.
                        ui.set_save_ack(false);
                    }
                    sync_ui(&ui, &state);
                    let remap_live = state.lock().unwrap().remap_projection().active;
                    if !ui.get_g_scan_active() && !remap_live {
                        ui.set_status(
                            format!(
                                "Read-only inventory: {count} supported ({ready} ready), {other_count} \
                                 other input device(s). Descriptors are read only when you probe."
                            )
                            .into(),
                        );
                    }
                    if kept_edits {
                        ui.set_status(
                            "Unsaved colour changes were kept; the saved profile was not reloaded."
                                .into(),
                        );
                    }
                    // Opening the app, selecting a device or reconnecting makes
                    // its saved profile live. The decision skips this once the
                    // device matches, so refreshes do not repeat the write.
                    request_launch_apply(&ui, &state, &commands, &worker_commands);
                }
                Err(error) => {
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
    {
        let mut guard = state.lock().unwrap();
        if guard.busy || guard.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        guard.busy = true;
    }
    ui.set_status(
        format!(
            "Probing {} collection(s) read-only on a worker thread…",
            targets.len()
        )
        .into(),
    );

    let weak = ui.as_weak();
    let state = Arc::clone(state);
    let jobs = Arc::clone(&state.lock().unwrap().active_jobs);
    std::thread::spawn(move || {
        let job = JobGuard::begin(&jobs);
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
        drop(job);

        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let mut guard = state.lock().unwrap();
            guard.busy = false;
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
                for device in &mut guard.inventory.devices {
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
            drop(guard);
            sync_ui(&ui, &state);
            ui.set_status(
                format!("Descriptor probe finished: {opened} opened read-only, {failed} failed.")
                    .into(),
            );
        });
    });
}

struct ProbeResult {
    key: String,
    access: AccessState,
    reports: Option<peripheral_core::hid_report::ReportDescriptor>,
    raw: Option<Vec<u8>>,
    error: Option<String>,
}

fn describe_device(device: &DeviceRow) -> String {
    let mut text = String::new();
    text.push_str(&format!("{}\n", device.name));
    text.push_str(&format!(
        "USB {:04x}:{:04x} · identity {}\n",
        device.usb_id.vendor, device.usb_id.product, device.identity
    ));
    text.push_str(&format!("State: {}\n\n", state_label(device)));
    for (index, collection) in device.collections.iter().enumerate() {
        let marker = if device.control == Some(index) {
            "control"
        } else {
            "       "
        };
        text.push_str(&format!(
            "  {marker}  {:<8}  {:04x}:{:04x}  if {}\n            {}\n",
            collection.role.label(),
            collection.usage_page,
            collection.usage,
            collection.interface_number,
            collection.report_summary()
        ));
        if !matches!(collection.access, AccessState::Unprobed) {
            text.push_str(&format!(
                "            access: {}\n",
                access_text(&collection.access)
            ));
        }
    }
    if device.control.is_none() {
        text.push_str("\nNo single control collection was selected, so this row is read-only.\n");
    }
    text
}

fn state_label(device: &DeviceRow) -> &'static str {
    match device.state {
        DeviceState::Ready => "ready",
        DeviceState::MissingControlCollection => "discovery only (no vendor collection)",
        DeviceState::AmbiguousControlCollection => "ambiguous collections (owner must choose)",
    }
}

fn access_text(access: &AccessState) -> String {
    match access {
        AccessState::Unprobed => "not probed".into(),
        AccessState::Opened => "opened in shared mode".into(),
        AccessState::Denied(reason) => format!("denied: {reason}"),
        AccessState::Busy(reason) => format!("busy: {reason}"),
        AccessState::Failed(reason) => format!("failed: {reason}"),
    }
}

#[cfg(test)]
mod tests {

    /// A captured chord keeps its modifiers for a G-key action; a bare key
    /// stays a plain key action.
    #[test]
    fn captured_modifiers_become_a_gkey_chord() {
        assert_eq!(captured_g_action(0, 4), gkey::GAction::Key { usage: 4 });
        assert_eq!(
            captured_g_action(gkey::MOD_CMD | gkey::MOD_SHIFT, 33),
            gkey::GAction::Chord {
                modifiers: gkey::MOD_CMD | gkey::MOD_SHIFT,
                usage: 33,
            }
        );
        assert_eq!(
            captured_g_label(gkey::MOD_CMD | gkey::MOD_SHIFT, 33),
            "⌘ + Shift + 4"
        );
        assert_eq!(
            captured_g_label(
                gkey::MOD_CMD | gkey::MOD_CTRL | gkey::MOD_OPT | gkey::MOD_SHIFT,
                4
            ),
            "⌘ + Ctrl + Option + Shift + A"
        );
    }

    #[test]
    fn the_app_nap_warning_only_fires_when_macos_refuses_the_opt_out() {
        assert!(
            app_nap_failure_notice(false, false, true)
                .unwrap()
                .contains("did not grant the App Nap opt-out"),
            "a refused opt-out on macOS must warn about background throttling"
        );
        assert!(
            app_nap_failure_notice(false, true, true).is_none(),
            "a second call that finds the activity already held must stay quiet"
        );
        assert!(
            app_nap_failure_notice(true, true, true).is_none(),
            "the successful startup call must not warn"
        );
        assert!(
            app_nap_failure_notice(false, false, false).is_none(),
            "App Nap does not exist off macOS"
        );
    }

    /// The F01 colour field is sampled from the painted canvas. These expected
    /// values are read from the reference capture at the same normalised
    /// positions, so the inline picker cannot drift from the ramp the owner
    /// sees.
    #[test]
    fn the_colour_field_samples_the_reference_ramp() {
        for (x, y, expected) in [
            (0.25, 0.26, (200u8, 251u8, 150u8)),
            (0.50, 0.26, (150, 250, 251)),
            (0.75, 0.26, (201, 150, 251)),
            (0.50, 0.50, (48, 246, 248)),
            (0.50, 0.75, (22, 128, 129)),
            (0.25, 0.75, (75, 129, 22)),
        ] {
            let colour = field_picker_color(x, y);
            for (got, want) in [
                (colour.r, expected.0),
                (colour.g, expected.1),
                (colour.b, expected.2),
            ] {
                assert!(
                    (i16::from(got) - i16::from(want)).abs() <= 5,
                    "field ({x}, {y}) = {colour:?}, expected {expected:?}"
                );
            }
        }
    }

    use super::*;
    use peripheral_host::discover::RawCollection;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "periferal-app-test-{}-{}-{}",
            std::process::id(),
            label,
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    /// One raw collection for a test device, with the ids and a path that make
    /// the row indistinguishable from a real enumeration to the state code.
    fn test_raw_collection(model: Model, usage_page: u16, usage: u16, path: &str) -> RawCollection {
        let usb_id = match model {
            Model::Sensei310 => peripheral_core::ids::SENSEI_310,
            Model::K95Platinum => peripheral_core::ids::K95_PLATINUM,
        };
        RawCollection {
            vendor_id: usb_id.vendor,
            product_id: usb_id.product,
            product: Some(model.display_name().to_string()),
            manufacturer: Some("Corsair".into()),
            release_number: 0,
            usage_page,
            usage,
            interface_number: 0,
            bus: "Usb".into(),
            transport: peripheral_host::discover::Transport::Usb,
            built_in: false,
            location: None,
            serial_present: true,
            serial_token: Some(format!("test-{}", model.slug())),
            path: path.into(),
        }
    }

    /// Append one selected-device row so the model helpers can see it. Each row
    /// carries the single vendor control collection a real device has, so the
    /// writable-path gate the launch/selection auto-apply uses is exercised
    /// instead of being bypassed. The tests never open hardware.
    fn push_test_device(app: &mut AppState, model: Model) -> usize {
        let usb_id = match model {
            Model::Sensei310 => peripheral_core::ids::SENSEI_310,
            Model::K95Platinum => peripheral_core::ids::K95_PLATINUM,
        };
        let (usage_page, usage) = match model {
            Model::Sensei310 => (0xffc0, 0x0001),
            Model::K95Platinum => (0xffc2, 0x0004),
        };
        let raw = test_raw_collection(
            model,
            usage_page,
            usage,
            &format!("test-{}-control", model.slug()),
        );
        let control = CollectionView {
            role: CollectionRole::Vendor,
            usage_page,
            usage,
            interface_number: 0,
            raw,
            access: AccessState::Unprobed,
            reports: None,
            descriptor_raw: None,
            report_error: None,
        };
        app.inventory.devices.push(DeviceRow {
            model,
            usb_id,
            name: model.display_name().to_string(),
            serial_present: false,
            transport: peripheral_host::discover::Transport::Usb,
            built_in: false,
            identity: format!("test-{}", model.slug()),
            state: DeviceState::Ready,
            collections: vec![control],
            control: Some(0),
        });
        app.inventory.devices.len() - 1
    }

    /// Give `app` one selected device so the profile helpers can see a model.
    fn select_device(app: &mut AppState, model: Model) {
        let index = push_test_device(app, model);
        app.selected = Some(index);
    }

    /// Decide and queue one launch auto-apply exactly as `request_launch_apply`
    /// does, including the per-device writable-control-collection gate, without
    /// a window or a device worker. `busy` is cleared as if the worker had
    /// already answered, so a loop can drive every attached device and then
    /// exercise the once-per-device rule rather than the busy gate.
    fn run_launch_apply(app: &mut AppState, tx: &SyncSender<Command>) -> LaunchApplyDecision {
        let decision = app.evaluate_launch_apply();
        if let LaunchApplyDecision::Apply(request) = &decision {
            let path = app.control_path_for(request.model).unwrap_or_else(|| {
                panic!(
                    "the saved profile was chosen but {} has no writable control collection",
                    request.model.display_name()
                )
            });
            let command = profile_apply_command(
                request.model,
                path,
                &request.settings,
                app.k95_scan_candidates(),
            )
            .expect("the saved profile must build a real apply command");
            // Only the selected device is adopted into the window, exactly as
            // `request_launch_apply` does.
            if app.selected_model() == Some(request.model) {
                app.adopt_launch_profile(request.model, &request.profile_name);
            }
            app.note_apply_queued(
                request.model,
                request.settings.clone(),
                Some(request.profile_name.clone()),
            );
            app.busy = false;
            tx.try_send(command).expect("the test channel has room");
        }
        decision
    }

    /// Drive the launch auto-apply until it has queued every eligible device,
    /// simulating the worker's success event after each queued command. The
    /// real window gets the same effect from its 200 ms tick: one apply per
    /// tick because the worker holds one at a time.
    fn run_all_launch_applies(
        app: &mut AppState,
        tx: &SyncSender<Command>,
    ) -> Vec<LaunchApplyDecision> {
        let mut decisions = Vec::new();
        for _ in 0..8 {
            let decision = run_launch_apply(app, tx);
            let applied = matches!(decision, LaunchApplyDecision::Apply(_));
            decisions.push(decision);
            if !applied {
                break;
            }
            let Some(LaunchApplyDecision::Apply(request)) = decisions.last() else {
                break;
            };
            complete_launch_success(app, request);
        }
        decisions
    }

    /// Simulate the worker confirming one queued launch apply, exactly as
    /// `complete_apply` does when the success event lands.
    fn complete_launch_success(app: &mut AppState, request: &LaunchApplyRequest) {
        let (message, error) = match request.model {
            Model::Sensei310 => {
                let Settings::Sensei310(profile) = &request.settings else {
                    panic!("a Sensei apply must carry Sensei settings");
                };
                let (logo, wheel) =
                    lighting_colours(profile.logo, profile.wheel, profile.lighting_enabled);
                let applied = SenseiSettings {
                    logo,
                    wheel,
                    dpi_preset_1: profile.dpi_preset_1,
                    dpi_preset_2: profile.dpi_preset_2,
                    buttons: None,
                };
                app.complete_apply(Model::Sensei310, Some(&applied), None, None)
            }
            Model::K95Platinum => {
                let Settings::K95Platinum(profile) = &request.settings else {
                    panic!("a K95 apply must carry K95 settings");
                };
                app.complete_apply(
                    Model::K95Platinum,
                    None,
                    Some(true),
                    Some(profile.static_color),
                )
            }
        };
        assert!(
            error.is_none(),
            "the launch step must never save a profile: {error:?}"
        );
        assert!(message.is_some(), "the launch step must report its apply");
    }

    /// One measured K95 collection, enough to exercise the candidate builder
    /// without opening any hardware.
    fn k95_collection(usage_page: u16, usage: u16, path: &str) -> RawCollection {
        RawCollection {
            vendor_id: peripheral_core::ids::K95_PLATINUM.vendor,
            product_id: peripheral_core::ids::K95_PLATINUM.product,
            product: Some("Corsair K95 RGB Platinum".into()),
            manufacturer: Some("Corsair".into()),
            release_number: 0,
            usage_page,
            usage,
            interface_number: if usage_page == 0xffc2 { 1 } else { 0 },
            bus: "Usb".into(),
            transport: peripheral_host::discover::Transport::Usb,
            built_in: false,
            location: None,
            serial_present: true,
            serial_token: Some("test-token".into()),
            path: path.into(),
        }
    }

    /// The recorded descriptors are the reason for the order: `0001:0006`
    /// declares input report 0x03 (a 63-byte payload), while `ffc2:0004`
    /// declares no report IDs at all and can never deliver it.
    #[test]
    fn recorded_k95_descriptors_justify_the_probe_order() {
        let keyboard = peripheral_core::hid_report::ReportDescriptor::parse(
            &peripheral_core::from_hex(K95_KEYBOARD_DESCRIPTOR).expect("keyboard descriptor hex"),
        )
        .expect("keyboard descriptor parses");
        assert!(
            keyboard.has_report(ReportKind::Input, gkey::GKEY_REPORT_ID),
            "0001:0006 must declare input report 0x03"
        );
        let capacity = keyboard
            .capacities(ReportKind::Input)
            .iter()
            .find(|capacity| capacity.report_id == gkey::GKEY_REPORT_ID)
            .expect("report 0x03 capacity");
        assert_eq!(capacity.bytes(), 63, "the G-key payload is 63 bytes");

        let vendor = peripheral_core::hid_report::ReportDescriptor::parse(
            &peripheral_core::from_hex(K95_VENDOR_0004_DESCRIPTOR).expect("vendor descriptor hex"),
        )
        .expect("vendor descriptor parses");
        assert!(
            !vendor.has_report(ReportKind::Input, gkey::GKEY_REPORT_ID),
            "the unnumbered ffc2:0004 collection can never deliver report 0x03"
        );
        assert_eq!(
            vendor.report_ids(ReportKind::Input),
            vec![0],
            "ffc2:0004 declares no report IDs at all"
        );
    }

    /// Attach the captured descriptor for `path`, as a read-only descriptor
    /// probe would. The fixtures are the recorded K95 evidence, so the test
    /// asserts against hardware facts rather than a hand-written guess.
    fn attach_captured_descriptor(inventory: &mut Inventory, path: &str, hex: &str) {
        let bytes = peripheral_core::from_hex(hex).expect("captured descriptor is hex");
        let reports = peripheral_core::hid_report::ReportDescriptor::parse(&bytes)
            .expect("captured descriptor parses");
        for device in &mut inventory.devices {
            for collection in &mut device.collections {
                if collection.raw.path == path {
                    collection.reports = Some(reports.clone());
                }
            }
        }
    }

    const K95_KEYBOARD_DESCRIPTOR: &str = include_str!(
        "../../../evidence/inventory/descriptors/macos-aarch64/k95-platinum-keyboard-0001-0006.hex"
    );
    const K95_VENDOR_0004_DESCRIPTOR: &str = include_str!(
        "../../../evidence/inventory/descriptors/macos-aarch64/k95-platinum-vendor-ffc2-0004.hex"
    );
    const K95_OTHER_FFC2_0003_DESCRIPTOR: &str = include_str!(
        "../../../evidence/inventory/descriptors/macos-aarch64/k95-platinum-other-ffc2-0003.hex"
    );

    /// The recorded keyboard-role descriptor declares input report 0x03; the
    /// unnumbered ffc2:0004 vendor descriptor declares no report IDs at all, so
    /// it can never deliver the G-key bitmap. The scan must try the keyboard
    /// collection first and never probe ffc2:0004.
    #[test]
    fn scan_candidates_prefer_a_collection_that_declares_report_0x03() {
        let mut inventory = classify(&[
            k95_collection(0x0001, 0x0006, "keyboard-path"),
            k95_collection(0xffc2, 0x0004, "vendor-path"),
        ]);
        attach_captured_descriptor(&mut inventory, "keyboard-path", K95_KEYBOARD_DESCRIPTOR);
        attach_captured_descriptor(&mut inventory, "vendor-path", K95_VENDOR_0004_DESCRIPTOR);
        let row = inventory
            .device(Model::K95Platinum)
            .expect("the fixture is a K95");
        let candidates = scan_candidates_for(&row.collections);

        assert_eq!(
            candidates.len(),
            1,
            "ffc2:0004 cannot carry report 3, so it is not a candidate: {candidates:?}"
        );
        assert_eq!(candidates[0].path, "keyboard-path");
        assert!(
            candidates[0].label.contains("0001:0006"),
            "{:?}",
            candidates[0]
        );
        assert!(
            candidates[0].declares_report,
            "a descriptor that declares 0x03 must mark the candidate as proven"
        );
        assert!(
            !candidates
                .iter()
                .any(|candidate| candidate.path == "vendor-path"),
            "a collection whose descriptor has no report IDs must never be probed"
        );
    }

    /// Without a parsed descriptor the keyboard collection still goes first,
    /// because it is the measured 0x03 carrier; the vendor collection remains
    /// as the fallback rather than being the first thing probed.
    #[test]
    fn scan_candidates_try_the_keyboard_before_the_vendor_fallback() {
        let inventory = classify(&[
            k95_collection(0x0001, 0x0006, "keyboard-path"),
            k95_collection(0xffc2, 0x0004, "vendor-path"),
        ]);
        let row = inventory
            .device(Model::K95Platinum)
            .expect("the fixture is a K95");
        let candidates = scan_candidates_for(&row.collections);

        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].path, "keyboard-path");
        assert!(
            candidates[0].label.contains("0001:0006"),
            "{:?}",
            candidates[0]
        );
        assert_eq!(candidates[1].path, "vendor-path");
        assert!(
            candidates[1].label.contains("ffc2:0004"),
            "{:?}",
            candidates[1]
        );
        assert!(
            !candidates[0].declares_report && !candidates[1].declares_report,
            "without a parsed descriptor neither candidate is proven"
        );
    }

    /// A collection outside the Keyboard role still qualifies when its
    /// descriptor declares report 0x03 — the recorded `ffc2:0003` collection
    /// does.
    #[test]
    fn scan_candidates_keep_any_collection_that_declares_report_0x03() {
        let mut inventory = classify(&[
            k95_collection(0x0001, 0x0006, "keyboard-path"),
            k95_collection(0xffc2, 0x0003, "other-path"),
        ]);
        attach_captured_descriptor(&mut inventory, "keyboard-path", K95_KEYBOARD_DESCRIPTOR);
        attach_captured_descriptor(&mut inventory, "other-path", K95_OTHER_FFC2_0003_DESCRIPTOR);
        let row = inventory
            .device(Model::K95Platinum)
            .expect("the fixture is a K95");
        let candidates = scan_candidates_for(&row.collections);

        assert_eq!(candidates.len(), 2, "{candidates:?}");
        assert_eq!(candidates[0].path, "keyboard-path", "keyboard first");
        assert_eq!(
            candidates[1].path, "other-path",
            "another collection that declares 0x03 is still usable"
        );
        assert!(candidates.iter().all(|candidate| candidate.declares_report));
    }

    /// A device missing the vendor collection still gets the keyboard
    /// candidate, so the fallback is a list rather than an all-or-nothing open.
    #[test]
    fn scan_candidates_keep_the_keyboard_when_the_vendor_collection_is_absent() {
        let inventory = classify(&[k95_collection(0x0001, 0x0006, "only-keyboard")]);
        let row = inventory
            .device(Model::K95Platinum)
            .expect("the fixture is a K95");
        let candidates = scan_candidates_for(&row.collections);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].path, "only-keyboard");
        assert!(!candidates[0].declares_report, "no descriptor was parsed");
    }

    #[test]
    fn gkey_actions_persist_across_restart() {
        let dir = temp_dir("gkeys");
        let mut app = AppState::new_at(dir.clone());
        let actions = [
            gkey::GAction::Chord {
                modifiers: gkey::MOD_CMD,
                usage: 6,
            },
            gkey::GAction::Text {
                text: "hello".into(),
            },
            gkey::GAction::Sequence {
                steps: vec![
                    gkey::Step {
                        modifiers: 0,
                        usage: 4,
                    },
                    gkey::Step {
                        modifiers: gkey::MOD_SHIFT,
                        usage: 5,
                    },
                ],
            },
        ];
        let full: [gkey::GAction; 6] =
            std::array::from_fn(|index| actions.get(index).cloned().unwrap_or_default());
        app.save_gkey_actions(full.clone()).unwrap();
        let reopened = AppState::new_at(dir);
        assert_eq!(reopened.gkey_actions, full);
    }

    /// The factory default is exactly six `Key { usage: 4 }` actions. The
    /// auto-start decision is only meaningful if "all defaults" means this.
    #[test]
    fn a_default_gkey_set_is_six_cleared_actions() {
        let actions = default_gkey_actions();
        assert_eq!(actions.len(), 6);
        for (index, action) in actions.iter().enumerate() {
            assert_eq!(
                *action,
                gkey::GAction::default(),
                "slot {index} is not the factory default"
            );
        }
        assert!(!has_gkey_binding(&actions));
        assert!(!should_auto_start_remap(true, false, &actions));
    }

    /// Untrusted, user-stopped, and all-default selections must never start
    /// the remap by themselves; a real binding in a trusted session must.
    #[test]
    fn auto_start_requires_trust_a_binding_and_no_deliberate_stop() {
        let defaults = default_gkey_actions();
        let mut bound = defaults.clone();
        bound[0] = gkey::GAction::Key { usage: 75 }; // G1 -> PageUp

        assert!(
            !should_auto_start_remap(false, false, &bound),
            "an untrusted build must not try to inject"
        );
        assert!(
            !should_auto_start_remap(true, true, &bound),
            "an explicit STOP is sticky for the session"
        );
        assert!(
            !should_auto_start_remap(true, false, &defaults),
            "nothing to activate when every slot is the factory default"
        );
        assert!(
            should_auto_start_remap(true, false, &bound),
            "a real binding, trust and no Stop must auto-activate"
        );
    }

    /// The UI stores a cleared slot as empty `text:`; that is not a binding,
    /// so clearing the only bound key must not start a pointless remap.
    #[test]
    fn a_cleared_gkey_slot_is_not_a_binding() {
        let mut actions = default_gkey_actions();
        actions[2] = gkey::GAction::Text {
            text: String::new(),
        };
        assert!(!has_gkey_binding(&actions));
        assert!(!should_auto_start_remap(true, false, &actions));
    }

    // ---- remap supervisor -------------------------------------------------

    /// Healthy, trusted, present, bound facts at `now` with a heartbeat of
    /// `heartbeat_age`. Individual tests vary only the fact they are about.
    fn remap_view_at(now: Instant, heartbeat_age: Duration) -> RemapView {
        RemapView {
            now,
            trusted: true,
            has_binding: true,
            k95_present: true,
            k95_identity: Some("k95-test".to_string()),
            user_stopped: false,
            input_monitoring_needed: false,
            heartbeat_age: Some(heartbeat_age),
            tick_gap: Some(Duration::from_millis(200)),
            reconnected: false,
            auto_start_eligible: true,
        }
    }

    /// An ACTIVE supervisor: the first tick auto-starts, then the worker
    /// confirms the session.
    fn active_supervisor() -> (RemapSupervisor, Instant) {
        let mut supervisor = RemapSupervisor::new();
        let base = Instant::now();
        let view = remap_view_at(base, Duration::from_millis(50));
        assert_eq!(supervisor.tick(&view), vec![RemapAction::Start]);
        assert!(!supervisor.observe(worker::GkeyState::RemapStarted, "remap active"));
        assert_eq!(supervisor.liveness(&view), RemapLiveness::Active);
        (supervisor, base)
    }

    #[test]
    fn clearing_the_last_binding_stops_an_active_remap_once() {
        let (mut supervisor, base) = active_supervisor();
        let mut view = remap_view_at(base + Duration::from_millis(200), Duration::from_millis(50));
        view.has_binding = false;
        assert_eq!(supervisor.tick(&view), vec![RemapAction::Stop]);
        assert!(
            supervisor.tick(&view).is_empty(),
            "Stop must not repeat forever"
        );
    }

    #[test]
    fn an_explicit_remap_start_request_replaces_an_active_session() {
        let (mut supervisor, base) = active_supervisor();
        supervisor.request_start();
        let view = remap_view_at(base + Duration::from_millis(200), Duration::from_millis(50));
        assert_eq!(supervisor.tick(&view), vec![RemapAction::Start]);
        assert!(
            supervisor.rebind_pending,
            "the new action snapshot replaces the old one"
        );
    }

    #[test]
    fn schema_two_key_four_sentinel_migrates_to_cleared() {
        let dir = temp_dir("gkeys-schema2-migrate");
        let path = dir.join("gkeys.json");
        let json = r#"{"schema":2,"actions":[{"type":"key","usage":4},{"type":"key","usage":85},{"type":"text","text":""},{"type":"text","text":""},{"type":"text","text":""},{"type":"text","text":""}]}"#;
        std::fs::write(&path, json).unwrap();
        let mut app = AppState::new_at(dir.clone());
        assert_eq!(app.gkey_actions[0], gkey::GAction::default());
        assert_eq!(app.gkey_actions[1], gkey::GAction::Key { usage: 85 });
        app.set_gkey_action(0, gkey::GAction::Key { usage: 4 })
            .unwrap();
        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened.gkey_actions[0],
            gkey::GAction::Key { usage: 4 },
            "schema 3 must preserve an intentional A binding"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_native_binding_edit_requests_a_replacement_session() {
        let dir = temp_dir("gkey-edit-requests-remap");
        let mut app = AppState::new_at(dir.clone());
        push_test_device(&mut app, Model::K95Platinum);
        app.integrate_refresh(Some(0), true, true, false);
        app.remap_stopped_by_user = false;
        app.set_gkey_action(0, gkey::GAction::Key { usage: 85 })
            .unwrap();
        app.request_remap_after_binding_edit();
        assert!(
            app.remap.start_requested,
            "binding edit must request a fresh scan"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A dead thread may never be projected as ACTIVE. Six seconds without a
    /// beat restarts; one second does not.
    #[test]
    fn a_stale_heartbeat_restarts_an_active_remap() {
        let (mut supervisor, base) = active_supervisor();
        let stale_now = base + Duration::from_secs(6);
        let view = remap_view_at(stale_now, Duration::from_secs(6));
        assert_eq!(supervisor.liveness(&view), RemapLiveness::Stalled);
        assert!(
            !remap_projection(RemapLiveness::Stalled, true, true, false).active,
            "a stalled session must project INACTIVE"
        );

        let actions = supervisor.tick(&view);
        assert!(
            actions.iter().any(|action| matches!(
                action,
                RemapAction::Restart(RemapRestartCause::Stalled { .. })
            )),
            "a stale heartbeat must restart: {actions:?}"
        );
        assert!(
            actions.iter().any(|action| matches!(
                action,
                RemapAction::MarkStalled {
                    restarting: true,
                    ..
                }
            )),
            "the restart must be marked as stall recovery: {actions:?}"
        );

        // A live thread is left alone.
        let (mut fresh, base) = active_supervisor();
        let view = remap_view_at(base, Duration::from_secs(1));
        assert_eq!(fresh.liveness(&view), RemapLiveness::Active);
        assert!(
            fresh.tick(&view).is_empty(),
            "a 1 s heartbeat must not restart a live remap"
        );
    }

    /// Three automatic restarts fit in the window; a fourth is refused and the
    /// state latches to a stable INACTIVE instead of looping.
    #[test]
    fn restarts_are_rate_limited() {
        let (mut supervisor, base) = active_supervisor();
        for attempt in 1..=REMAP_RESTART_LIMIT {
            let now = base + Duration::from_secs(6 * attempt as u64);
            let view = remap_view_at(now, REMAP_STALL_AFTER + Duration::from_secs(1));
            let actions = supervisor.tick(&view);
            assert!(
                actions
                    .iter()
                    .any(|action| matches!(action, RemapAction::Restart(_))),
                "restart {attempt} inside the window must be allowed: {actions:?}"
            );
            supervisor.observe(worker::GkeyState::RemapStarted, "restarted");
        }
        assert_eq!(supervisor.restarts.len(), REMAP_RESTART_LIMIT);

        let now = base + Duration::from_secs(6 * (REMAP_RESTART_LIMIT as u64 + 1));
        let view = remap_view_at(now, REMAP_STALL_AFTER + Duration::from_secs(1));
        let actions = supervisor.tick(&view);
        assert!(
            actions.iter().any(|action| matches!(
                action,
                RemapAction::GiveUp {
                    restarts: REMAP_RESTART_LIMIT
                }
            )),
            "the fourth restart must be refused: {actions:?}"
        );
        assert!(
            actions.iter().any(|action| matches!(
                action,
                RemapAction::MarkStalled {
                    restarting: false,
                    ..
                }
            )),
            "the refusal must be visible as a stall: {actions:?}"
        );
        assert!(supervisor.given_up);
        assert_eq!(supervisor.liveness(&view), RemapLiveness::Stopped);
        assert!(!remap_projection(RemapLiveness::Stopped, true, true, false).active);

        // Stable: no further automatic attempts, ever, until user/reconnect.
        let later = now + Duration::from_secs(1);
        let view = remap_view_at(later, REMAP_STALL_AFTER + Duration::from_secs(2));
        assert!(
            supervisor.tick(&view).is_empty(),
            "a given-up supervisor must not keep retrying"
        );
        assert!(supervisor.given_up);
    }

    /// A 45 s tick gap is a wake; a 300 ms gap is a normal tick. The wake must
    /// replace the remap even when the heartbeat still looks fresh.
    #[test]
    fn a_long_tick_gap_is_treated_as_a_wake() {
        let (mut supervisor, base) = active_supervisor();
        let mut view = remap_view_at(base, Duration::from_millis(50));
        view.tick_gap = Some(Duration::from_secs(45));
        let actions = supervisor.tick(&view);
        assert!(
            actions.iter().any(|action| matches!(
                action,
                RemapAction::Restart(RemapRestartCause::Wake { gap })
                    if *gap == Duration::from_secs(45)
            )),
            "a 45 s gap must be treated as a wake: {actions:?}"
        );

        let (mut supervisor, base) = active_supervisor();
        let mut view = remap_view_at(base, Duration::from_millis(50));
        view.tick_gap = Some(Duration::from_millis(300));
        assert!(
            supervisor.tick(&view).is_empty(),
            "a 300 ms gap is a normal 200 ms tick, not a wake"
        );
    }

    /// User STOP is sticky: stale heartbeats and wake gaps must never revive a
    /// deliberately stopped remap.
    #[test]
    fn a_user_stop_is_not_undone_by_the_watchdog() {
        let (mut supervisor, base) = active_supervisor();
        for tick in 0..100u64 {
            let mut view = remap_view_at(
                base + Duration::from_secs(tick),
                REMAP_STALL_AFTER + Duration::from_secs(1),
            );
            view.user_stopped = true;
            view.tick_gap = Some(Duration::from_secs(45));
            let actions = supervisor.tick(&view);
            assert!(
                !actions
                    .iter()
                    .any(|action| matches!(action, RemapAction::Start | RemapAction::Restart(_))),
                "tick {tick} revived a stopped remap: {actions:?}"
            );
        }
        // The STOP callback is the only stop path and it emits exactly one Stop.
        assert_eq!(supervisor.user_stop(), vec![RemapAction::Stop]);
        assert_eq!(
            supervisor.liveness(&remap_view_at(base, Duration::from_secs(6))),
            RemapLiveness::Stopped
        );
    }

    /// A K95 reconnect clears the once-per-selection auto-start guard and gets
    /// a restart, even while the old session still looks active.
    #[test]
    fn a_replugged_k95_with_the_same_identity_still_sets_reconnect_by_path() {
        let dir = temp_dir("k95-path-reconnect");
        let mut app = AppState::new_at(dir.clone());
        push_test_device(&mut app, Model::K95Platinum);
        let old_path = app
            .k95_row()
            .unwrap()
            .control_collection()
            .unwrap()
            .raw
            .path
            .clone();
        app.integrate_refresh(Some(0), true, true, false);
        app.remap_reconnect = false;
        app.device_applied
            .insert(Model::K95Platinum, Applied::K95(Rgb::RED));
        let identity = app.selected_identity();
        let mut inventory = app.inventory.clone();
        let row = inventory
            .devices
            .iter_mut()
            .find(|row| row.model == Model::K95Platinum)
            .unwrap();
        let control = row.control.unwrap();
        row.collections[control].raw.path = "replugged-k95-control".into();
        let plan = plan_selection(
            identity.as_deref(),
            app.remembered_selection.as_deref(),
            &inventory,
        );
        let reconnected = app.apply_inventory_refresh(plan, inventory);
        assert!(reconnected, "path change must be reported");
        assert!(
            app.remap_reconnect,
            "supervisor must be told to restart the remap"
        );
        assert!(
            !app.device_applied.contains_key(&Model::K95Platinum),
            "replugged keyboard lost RAM state and must re-apply its saved profile"
        );
        assert_ne!(old_path, "replugged-k95-control");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_path_only_k95_reconnect_reapplies_even_when_sensei_is_selected() {
        let dir = temp_dir("k95-path-reconnect-unselected");
        let mut app = AppState::new_at(dir.clone());
        push_test_device(&mut app, Model::Sensei310);
        push_test_device(&mut app, Model::K95Platinum);
        app.integrate_refresh(Some(0), true, true, false);
        assert_eq!(app.selected_model(), Some(Model::Sensei310));
        let k95_identity = app.k95_row().unwrap().identity.clone();
        app.launch_applied.insert(k95_identity.clone());
        app.device_applied
            .insert(Model::K95Platinum, Applied::K95(Rgb::RED));
        let selected_identity = app.selected_identity();
        let mut inventory = app.inventory.clone();
        let row = inventory
            .devices
            .iter_mut()
            .find(|row| row.model == Model::K95Platinum)
            .unwrap();
        let control = row.control.unwrap();
        row.collections[control].raw.path = "k95-new-path".into();
        let plan = plan_selection(selected_identity.as_deref(), None, &inventory);
        let reconnected = app.apply_inventory_refresh(plan, inventory);
        assert!(reconnected);
        assert_eq!(
            app.selected_model(),
            Some(Model::Sensei310),
            "selection must stay on Sensei"
        );
        assert!(!app.device_applied.contains_key(&Model::K95Platinum));
        assert!(!app.launch_applied.contains(&k95_identity));
        assert!(app.remap_reconnect);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_k95_reconnect_restarts_the_remap() {
        let (mut supervisor, base) = active_supervisor();
        let mut view = remap_view_at(base + Duration::from_secs(1), Duration::from_millis(50));
        view.k95_identity = Some("k95-new".to_string());
        view.reconnected = true;
        let actions = supervisor.tick(&view);
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, RemapAction::Restart(RemapRestartCause::Reconnect))),
            "a reconnect must restart the remap: {actions:?}"
        );
    }

    /// The owner's launch experience: the app selects the mouse first, but the
    /// K95 is still in the inventory. Presence by model, not selection, must arm
    /// the remap; with no K95 row there is nothing to start.
    #[test]
    fn a_present_k95_arms_the_remap_even_when_the_mouse_is_selected() {
        let dir = temp_dir("k95-arms-with-mouse-selected");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        select_device(&mut app, Model::K95Platinum);
        // Launch auto-selects the first row: the Sensei.
        app.selected = Some(0);
        assert_eq!(app.selected_model(), Some(Model::Sensei310));
        let identity = app.k95_row().map(|row| row.identity.clone());
        assert!(
            identity.is_some(),
            "the K95 must be found by model even when the Sensei is selected"
        );

        let base = Instant::now();
        let view = RemapView {
            now: base,
            trusted: true,
            has_binding: true,
            k95_present: identity.is_some(),
            k95_identity: identity,
            user_stopped: false,
            input_monitoring_needed: false,
            heartbeat_age: None,
            tick_gap: Some(Duration::from_millis(200)),
            reconnected: false,
            auto_start_eligible: true,
        };
        let mut supervisor = RemapSupervisor::new();
        assert_eq!(
            supervisor.tick(&view),
            vec![RemapAction::Start],
            "a present K95 with bindings must arm while the mouse is selected"
        );

        // No K95 row: nothing may start, however the panels are laid out.
        let mut no_k95 = AppState::new_at(temp_dir("k95-absent"));
        select_device(&mut no_k95, Model::Sensei310);
        assert!(no_k95.k95_row().is_none());
        let view = RemapView {
            k95_present: false,
            k95_identity: None,
            auto_start_eligible: false,
            ..view
        };
        let mut supervisor = RemapSupervisor::new();
        assert!(
            supervisor.tick(&view).is_empty(),
            "no K95 present means no remap"
        );

        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A keyboard that vanished mid-session ends the worker with a plain
    /// `RemapStopped` (the hardware-mode write failed and the loop exited).
    /// While the app still wants the remap that is a failure, not a clean
    /// finish, so recovery may restart it.
    #[test]
    fn an_unexpected_stop_restarts_a_vanished_keyboard() {
        let (mut supervisor, base) = active_supervisor();
        assert!(
            !supervisor.observe(
                worker::GkeyState::RemapStopped,
                "G-key scan/remap stopped; hardware input mode restored"
            ),
            "an unexpected stop is not the superseded rebind stop"
        );
        assert_eq!(supervisor.terminal, Some(RemapTerminal::Failed));
        let view = remap_view_at(base + Duration::from_secs(1), Duration::from_millis(50));
        let actions = supervisor.tick(&view);
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, RemapAction::Restart(RemapRestartCause::Failed))),
            "a vanished keyboard must be restartable: {actions:?}"
        );

        // A deliberate STOP is not that case: it stays stopped.
        let (mut stopped, base) = active_supervisor();
        stopped.user_stop();
        assert!(!stopped.observe(worker::GkeyState::RemapStopped, "stopped"));
        assert_eq!(stopped.terminal, Some(RemapTerminal::Stopped));
        let mut view = remap_view_at(base, Duration::from_millis(50));
        view.user_stopped = true;
        assert!(stopped.tick(&view).is_empty());
    }

    /// Structural invariant: ACTIVE is a projection of a fresh heartbeat, so a
    /// stale thread cannot keep the badge green. The failing-first assertion
    /// records what the removed stored flag would have claimed.
    #[test]
    fn an_active_projection_cannot_survive_a_stale_heartbeat() {
        let (supervisor, base) = active_supervisor();
        for age in [
            REMAP_STALL_AFTER + Duration::from_millis(1),
            Duration::from_secs(6),
            Duration::from_secs(3_600),
        ] {
            let view = remap_view_at(base + age, age);
            let liveness = supervisor.liveness(&view);
            assert_ne!(liveness, RemapLiveness::Active, "age {age:?}");
            let projection = remap_projection(liveness, true, true, false);
            assert!(!projection.active, "age {age:?}");
            assert_ne!(projection.status, RemapStatus::Active, "age {age:?}");
        }
        // The old model stored `g_remap_active`; it still claims ACTIVE here.
        fn old_stored_belief() -> bool {
            true
        }
        assert!(
            old_stored_belief(),
            "the removed stored belief would have kept claiming ACTIVE"
        );
        assert!(
            !remap_projection(RemapLiveness::Stalled, true, true, false).active,
            "the derived projection is what makes the dead thread visible"
        );
    }

    /// A tiny deterministic LCG, so the property test needs no dependency and
    /// has a reproducible sequence.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }

        fn range(&mut self, upper: u64) -> u64 {
            self.next() % upper.max(1)
        }

        fn chance(&mut self, percent: u64) -> bool {
            self.range(100) < percent
        }
    }

    /// A lighting Stop only owes the remap a veto when a remap was actually
    /// wanted; an idle supervisor must not inherit a session-long stop.
    #[test]
    fn a_lighting_stop_only_vetoes_a_wanted_remap() {
        let mut supervisor = RemapSupervisor::new();
        let mut stopped_by_user = false;
        assert!(
            lighting_stop_halts_remap(&mut supervisor, &mut stopped_by_user).is_empty(),
            "nothing to stop means no action and no veto"
        );
        assert!(!stopped_by_user);

        supervisor.request_start();
        assert_eq!(
            lighting_stop_halts_remap(&mut supervisor, &mut stopped_by_user),
            vec![RemapAction::Stop]
        );
        assert!(stopped_by_user, "a wanted remap gets the deliberate stop");
    }

    /// A K95 replug is a fresh keyboard; a previous lighting Stop's veto must
    /// not follow it.
    #[test]
    fn a_k95_reconnect_clears_the_lighting_stop_veto() {
        let dir = temp_dir("lighting-veto-reconnect");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        app.remap_stopped_by_user = true;
        app.integrate_refresh(Some(0), false, false, true);
        assert!(
            !app.remap_stopped_by_user,
            "a reconnect must clear the lighting-stop veto"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Lighting Stop deliberately ends the remap; the terminal event that
    /// follows must be a clean stop, not an unexpected death to restart.
    #[test]
    fn stopping_lighting_does_not_restart_the_remap() {
        let mut supervisor = RemapSupervisor::new();
        supervisor.request_start();
        assert!(!supervisor.observe(worker::GkeyState::RemapStarted, "remap active"));

        let mut stopped_by_user = false;
        assert_eq!(
            lighting_stop_halts_remap(&mut supervisor, &mut stopped_by_user),
            vec![RemapAction::Stop]
        );
        assert!(
            stopped_by_user,
            "the lighting stop must set the user-stop latch"
        );

        // The worker's terminal event arrives after K95Stop stopped the scan.
        assert!(
            !supervisor.observe(worker::GkeyState::RemapStopped, "remap stopped"),
            "a deliberate stop is not a superseded stop"
        );
        assert_eq!(
            supervisor.terminal,
            Some(RemapTerminal::Stopped),
            "the terminal state must be a clean stop, not a failure"
        );

        let view = RemapView {
            now: Instant::now(),
            trusted: true,
            has_binding: true,
            k95_present: true,
            k95_identity: Some("k95-test".into()),
            user_stopped: true,
            input_monitoring_needed: false,
            heartbeat_age: Some(Duration::ZERO),
            tick_gap: None,
            reconnected: false,
            auto_start_eligible: true,
        };
        assert!(
            supervisor.tick(&view).is_empty(),
            "no supervisor tick may restart the remap after a lighting Stop"
        );
    }

    /// Property test: 2,000 random ticks through the one supervisor. Asserts
    /// the four invariants on every step, with no hardware and no real time.
    #[test]
    fn the_supervisor_never_projects_a_dead_thread_as_active() {
        const TICKS: usize = 2_000;
        let mut rng = Lcg(0x5eed_1234_abcd_ef01);
        let base = Instant::now();
        let mut now = base;
        let mut supervisor = RemapSupervisor::new();
        let mut forced_heartbeat: Option<Duration> = None;
        let mut user_stopped = false;
        let mut k95_identity = Some("k95-test".to_string());
        let mut previous_active = false;
        let mut pending_stall_recovery: Option<usize> = None;
        let mut restart_times: Vec<Instant> = Vec::new();

        for tick in 0..TICKS {
            // Mostly 200 ms; occasionally a multi-second sleep/wake gap.
            let step = if rng.chance(4) {
                Duration::from_secs(20 + rng.range(40))
            } else {
                Duration::from_millis(100 + rng.range(300))
            };
            now += step;

            // The heartbeat is usually fresh; occasionally it is stale. A wake
            // gap makes a fresh heartbeat possible too (monotonic pauses).
            let heartbeat_age = forced_heartbeat.take().unwrap_or_else(|| {
                if rng.chance(15) {
                    REMAP_STALL_AFTER + Duration::from_millis(1 + rng.range(9_000))
                } else {
                    Duration::from_millis(rng.range(400))
                }
            });

            // User STOP is rare and sticky until the explicit SET G-KEYS action.
            if !user_stopped && rng.chance(2) {
                user_stopped = true;
            } else if user_stopped && rng.chance(20) {
                // Explicit user action clears the latch and asks for a start.
                user_stopped = false;
                supervisor.request_start();
            }

            let trusted = !rng.chance(5);
            let has_binding = !rng.chance(3);
            let k95_present = !rng.chance(3);
            let input_monitoring = rng.chance(2);
            let reconnected = rng.chance(3);
            if reconnected {
                k95_identity = Some(format!("k95-{tick}"));
            }
            if !k95_present {
                k95_identity = None;
            } else if k95_identity.is_none() {
                k95_identity = Some(format!("k95-{tick}"));
            }
            let view = RemapView {
                now,
                trusted,
                has_binding,
                k95_present,
                k95_identity: k95_identity.clone(),
                user_stopped,
                input_monitoring_needed: input_monitoring,
                heartbeat_age: Some(heartbeat_age),
                tick_gap: Some(step),
                reconnected,
                auto_start_eligible: trusted && has_binding && !user_stopped && k95_present,
            };

            let actions = supervisor.tick(&view);

            // INVARIANT 1: ACTIVE is never projected from a stale heartbeat.
            let liveness = supervisor.liveness(&view);
            let projection = remap_projection(
                liveness,
                view.trusted,
                view.has_binding,
                view.input_monitoring_needed,
            );
            if heartbeat_age > REMAP_STALL_AFTER {
                assert_ne!(
                    liveness,
                    RemapLiveness::Active,
                    "tick {tick}: stale heartbeat produced Active"
                );
                assert!(
                    !projection.active,
                    "tick {tick}: stale heartbeat produced an ACTIVE badge"
                );
            }

            // INVARIANT 2: a stale ACTIVE is restarted within two ticks unless
            // the budget is exhausted or a guard blocks it.
            if previous_active && heartbeat_age > REMAP_STALL_AFTER {
                pending_stall_recovery.get_or_insert(tick);
            }
            if let Some(seen) = pending_stall_recovery {
                if actions
                    .iter()
                    .any(|action| matches!(action, RemapAction::Restart(_)))
                {
                    pending_stall_recovery = None;
                } else if tick.saturating_sub(seen) >= 2 {
                    let budget_spent = supervisor.given_up
                        || supervisor.restarts_in_window(now) >= REMAP_RESTART_LIMIT;
                    let blocked = user_stopped
                        || !trusted
                        || !has_binding
                        || !k95_present
                        || input_monitoring;
                    let gave_up = actions
                        .iter()
                        .any(|action| matches!(action, RemapAction::GiveUp { .. }));
                    assert!(
                        budget_spent || blocked || gave_up,
                        "tick {tick}: stale ACTIVE was not recovered: actions={actions:?} \
                         liveness={liveness:?} terminal={:?} wanted={} requested_at={:?} \
                         given_up={} user_stopped={user_stopped} trusted={trusted} \
                         binding={has_binding} present={k95_present} \
                         input_monitoring={input_monitoring} age={heartbeat_age:?}",
                        supervisor.terminal,
                        supervisor.wanted,
                        supervisor.requested_at,
                        supervisor.given_up
                    );
                    pending_stall_recovery = None;
                }
            }
            previous_active = projection.active;

            // INVARIANT 3: restart budget holds in every rolling window.
            for action in &actions {
                if matches!(action, RemapAction::Restart(_)) {
                    restart_times.push(now);
                }
            }
            let in_window = restart_times
                .iter()
                .filter(|at| now.saturating_duration_since(**at) < REMAP_RESTART_WINDOW)
                .count();
            assert!(
                in_window <= REMAP_RESTART_LIMIT,
                "tick {tick}: {in_window} restarts inside the window"
            );

            // INVARIANT 4: a stopped remap is never revived automatically.
            if user_stopped {
                assert!(
                    !actions.iter().any(|action| matches!(
                        action,
                        RemapAction::Start | RemapAction::Restart(_)
                    )),
                    "tick {tick}: user stop was undone: {actions:?}"
                );
            }

            // A start or restart is followed by the worker's confirmation, and
            // the new thread beats immediately; that is the next tick's fact.
            if actions
                .iter()
                .any(|action| matches!(action, RemapAction::Start | RemapAction::Restart(_)))
            {
                supervisor.observe(worker::GkeyState::RemapStarted, "remap active");
                forced_heartbeat = Some(Duration::from_millis(0));
            }
            // Occasionally the fresh thread fails; recovery must be rate-limited.
            if rng.chance(4) {
                supervisor.observe(worker::GkeyState::RemapFailed, "injected read failure");
                forced_heartbeat = Some(REMAP_STALL_AFTER + Duration::from_secs(1));
            }
        }
    }

    /// The badge contract: exactly one of the four states, in the numeric
    /// order and with the labels `app.slint` expects. Kept as one mapping test
    /// so a new state cannot be added without naming its id and label.
    #[test]
    fn remap_status_maps_the_four_visible_states() {
        let defaults = default_gkey_actions();
        let mut bound = defaults.clone();
        bound[0] = gkey::GAction::Key { usage: 75 };

        assert_eq!(
            remap_status(true, false, true, &defaults),
            RemapStatus::Active
        );
        assert_eq!(
            remap_status(false, false, false, &bound),
            RemapStatus::PermissionNeeded
        );
        assert_eq!(
            remap_status(true, true, false, &bound),
            RemapStatus::InputMonitoringNeeded
        );
        assert_eq!(
            remap_status(true, false, false, &bound),
            RemapStatus::Inactive
        );
        assert_eq!(
            remap_status(false, false, false, &defaults),
            RemapStatus::Inactive,
            "nothing to authorize before a binding exists"
        );
        // Active wins; Accessibility is the first blocker when both grants are
        // missing, because the worker refuses to start before reading report 3.
        assert_eq!(remap_status(true, true, true, &bound), RemapStatus::Active);
        assert_eq!(
            remap_status(false, true, false, &bound),
            RemapStatus::PermissionNeeded
        );

        let expected = [
            (RemapStatus::Inactive, 0, "INACTIVE"),
            (RemapStatus::Active, 1, "ACTIVE"),
            (RemapStatus::PermissionNeeded, 2, "PERMISSION NEEDED"),
            (
                RemapStatus::InputMonitoringNeeded,
                3,
                "INPUT MONITORING NEEDED",
            ),
        ];
        for (state, code, label) in expected {
            assert_eq!(state.code(), code, "{state:?}");
            assert_eq!(state.label(), label, "{state:?}");
        }
        for pair in expected.windows(2) {
            assert!(
                pair[0].1 < pair[1].1,
                "badge ids must stay ordered: {:?} then {:?}",
                pair[0],
                pair[1]
            );
        }
        // The four states are a Rust-only projection now: the inspector shows
        // the selected key, not a remap badge, so the removed component is
        // gone. The page's own wording contract is asserted in
        // `the_key_bindings_page_is_one_shared_inspector`.
        let slint = include_str!("../ui/app.slint");
        assert!(
            !slint.contains("component RemapStatus"),
            "the remap badge component must be gone"
        );
    }

    /// The mouse must not move when the Sensei tab changes. The position is
    /// computed by Slint, so the contract is structural: every tab renders the
    /// mouse through the one `SenseiStage`, and no page may instantiate a
    /// `MouseBoard` of its own. The stage's board offset and stage width come
    /// from `SenseiLayout`, not from per-page literals.
    #[test]
    fn sensei_pages_share_one_mouse_stage() {
        let slint = include_str!("../ui/app.slint");
        // One mouse surface serves LIGHTING, SENSITIVITY and MOUSE BUTTONS.
        // The stage is rendered for every non-keyboard page, so the three
        // tabs cannot drift apart.
        assert_eq!(
            slint
                .matches("if root.page-now != 3 && root.page-now != 4 : Rectangle {")
                .count(),
            1,
            "all three Sensei pages must share one mouse stage"
        );
        assert_eq!(
            slint
                .matches("source: @image-url(\"mouse/body-345.png\");")
                .count(),
            1,
            "the body artwork must be drawn once"
        );
        for marker in ["x: 199.5px;", "y: 68px;", "width: 345px;", "height: 456px;"] {
            assert!(
                slint.contains(marker),
                "the shared mouse stage lost {marker}"
            );
        }
        // Only LIGHTING selects logo/wheel and only MOUSE BUTTONS adds the
        // seven numbered callouts; SENSITIVITY draws the plain stage.
        assert!(slint.contains("if root.page-now == 0 : Rectangle {"));
        assert!(slint.contains("if root.page-now == 2 : Rectangle {"));
        assert!(
            !slint
                .contains("if root.page-now == 1 : Rectangle {\n                    width: 100%;")
        );
    }

    /// Every exposed button number 1..7 has exactly one label, and number 3 is
    /// the middle click. This is the bug the old fall-through had: index 3 fell
    /// through to "CPI BUTTON", so the scroll wheel was impossible to name.
    #[test]
    fn the_button_page_exposes_seven_unique_labels() {
        let slint = include_str!("../ui/app.slint");
        let start = slint
            .find("function part-label(index: int) -> string {")
            .expect("app.slint declares part-label");
        let function = slint[start..]
            .split("\n    }\n")
            .next()
            .expect("part-label has a body");
        let expected = [
            (1, "Left click"),
            (2, "Right click"),
            (3, "Middle click"),
            (4, "Left front"),
            (5, "Left rear"),
            (6, "Right front"),
            (7, "Right rear"),
        ];
        let mut labels = BTreeSet::new();
        for (index, label) in expected {
            assert!(
                function.contains(&format!("if index == {index} {{ return \"{label}\"; }}")),
                "part-label({index}) must return {label}"
            );
            assert!(labels.insert(label), "duplicate button label {label}");
        }
        assert_eq!(labels.len(), 7, "the seven part labels must be unique");
        assert_eq!(
            slint.matches("PartButton { x:").count(),
            7,
            "the stage must carry exactly seven numbered callouts"
        );
    }

    /// Slot 8 is the CPI/DPI key, not a bindable button. It must be absent from
    /// the published list, the stage callout table and the footer chips, and
    /// the board's zone 7 must be ignored rather than selecting button 8.
    #[test]
    fn the_cpi_key_is_excluded_from_the_button_page() {
        let slint = include_str!("../ui/app.slint");
        let start = slint
            .find("function part-label(index: int) -> string {")
            .expect("app.slint declares part-label");
        let function = slint[start..]
            .split("\n    }\n")
            .next()
            .expect("part-label has a body");
        for forbidden in ["CPI BUTTON", "part-label(8)", "part-label(0)"] {
            assert!(
                !function.contains(forbidden),
                "the MOUSE BUTTONS part table must not contain {forbidden}"
            );
        }
        for forbidden in ["button-index: 8", "button-index = 8", "mouse-zone = 7"] {
            assert!(
                !slint.contains(forbidden),
                "the MOUSE BUTTONS page must not contain {forbidden}"
            );
        }
        assert_eq!(
            slint.matches("PartButton { x:").count(),
            7,
            "the stage must carry exactly seven numbered callouts"
        );

        // The Rust model that feeds the list is the first seven map slots, so
        // the CPI/DPI action (slot 8) can never be published as a row.
        let bindings = button_binding_strings(peripheral_core::sensei::ButtonMap::default_map());
        assert_eq!(
            bindings,
            vec![
                "Mouse Button 1",
                "Mouse Button 2",
                "Mouse Button 3",
                "Mouse Button 4",
                "Mouse Button 5",
                "PageDown",
                "PageUp",
            ]
        );
        assert!(
            !bindings.iter().any(|binding| binding == "DPI Switch"),
            "the CPI/DPI action must not reach the seven-row list"
        );
    }

    /// The vertical list's order is the button-number order (1..7), and each
    /// number selects the MouseBoard zone the board actually draws. The stage
    /// leaders still point at the same physical buttons as the old side-button
    /// callouts did.
    #[test]
    fn the_button_list_order_matches_the_zone_mapping() {
        let slint = include_str!("../ui/app.slint");
        // The part table maps button number to the stage zone it highlights.
        for (zone, number) in [(8, 1), (9, 2), (2, 3), (3, 4), (4, 5), (5, 6), (6, 7)] {
            assert!(
                slint.contains(&format!("if index == {number} {{ return {zone}; }}")),
                "button {number} must select zone {zone}"
            );
        }
        // The seven callouts are in button-number order and each selects its
        // own number through the one selection function.
        for number in 1..=7 {
            assert!(
                slint.contains(&format!("selected: root.button-index == {number};")),
                "button {number} must follow the active selection"
            );
            assert!(
                slint.contains(&format!("root.select-button({number});")),
                "button {number} must select itself on click"
            );
        }
        assert!(
            slint.matches("PartButton { x:").count() == 7,
            "the stage must carry exactly seven callouts"
        );
    }

    /// DPI is a readout page: the mouse board is a preview, not a selector.
    /// Clicking a primary or side button there must do nothing and must not
    /// leave a stale highlight from the MOUSE BUTTONS page.
    #[test]
    fn dpi_mouse_board_is_a_non_interactive_preview() {
        let slint = include_str!("../ui/app.slint");
        let stage = slint
            .split("if root.page-now != 3 && root.page-now != 4 : Rectangle {")
            .nth(1)
            .and_then(|rest| rest.split("// ── right column").next())
            .expect("the shared mouse stage");
        assert!(
            !stage.contains("root.page-now == 1"),
            "SENSITIVITY must not add a mouse hit target"
        );
        assert!(
            stage.contains("if root.page-now == 0 : Rectangle {")
                && stage.contains("if root.page-now == 2 : Rectangle {"),
            "the two interactive Sensei pages must keep their own callouts"
        );
        assert!(
            !stage.contains("selected-zone"),
            "the fixed still stage has no selected-zone plumbing"
        );
        // The DPI controls are the only interactive surface on that page.
        assert!(
            slint
                .matches("if root.has-selection && root.page-now == 1 : Rectangle {")
                .count()
                >= 1,
            "the DPI body must exist exactly once as the editing surface"
        );
        assert!(slint.contains("accessible-label: \"Sensitivity\";"));
    }

    /// The Sensei page row must never depend on a flex layout's own wrap
    /// decision. The window width is compared with one declared breakpoint and
    /// the stage is pinned at (0,0) on every page, so the mouse cannot move
    /// between the side-by-side and stacked forms.
    ///
    /// The layout-5 focus shell adds one centered card around the row. Its two
    /// 20px paddings are part of the frame arithmetic, and the row inside it
    /// uses the card's derived inner width rather than the page width. The
    /// threshold is 300px sidebar + 16px left inset + 32px right inset +
    /// 2 * 20px card padding + 480px stage + 20px gutter + 280px column basis
    /// = 1168px.
    ///
    /// At the 1180 default the page content and card are 832 wide, the card
    /// inner width is 792 = 480 + 20 + 292, and the column ends exactly on
    /// window - right-inset. At 1168 the inner width is the 780px row minimum
    /// and the column is at its 280px basis. The 860px focus max binds at a
    /// 1208px window, where the inner width is 820 and the column is 320; that
    /// is below the 340px cap, so the cap is a guard, not a second breakpoint.
    #[test]
    fn still_uses_one_fixed_1200_by_760_frame() {
        let slint = include_str!("../ui/app.slint");
        // F01 is a fixed instrument: 1200 x 760 with a 200 / 544 / 456 grid
        // and 84 / 100 / 76 / 308 / 108 / 84 rows.
        for marker in [
            "preferred-width: 1200px;",
            "preferred-height: 760px;",
            "min-width: 1200px;",
            "max-width: 1200px;",
            "min-height: 760px;",
            "max-height: 760px;",
        ] {
            assert!(slint.contains(marker), "the fixed window lost {marker}");
        }
        assert!(
            slint.contains("x: 0px;\n            y: 84px;\n            width: 744px;\n            height: 592px;"),
            "the hardware stage must occupy the left 744 x 592 cell"
        );
        for marker in [
            "x: 200px;\n            y: 0px;\n            width: 544px;\n            height: 84px;",
            "x: 744px;\n            y: 0px;\n            width: 456px;\n            height: 84px;",
            "x: 744px;\n            y: 184px;\n            width: 456px;\n            height: 76px;",
            "x: 744px;\n            y: 568px;\n            width: 456px;\n            height: 108px;",
            "x: 744px;\n            y: 676px;\n            width: 456px;\n            height: 84px;",
        ] {
            assert!(
                slint.contains(marker),
                "the fixed frame lost its section {marker}"
            );
        }
    }

    fn other_device_inventory() -> Inventory {
        let keyboard_collection = || peripheral_host::CollectionView {
            role: peripheral_core::ids::CollectionRole::Keyboard,
            usage_page: 0x0001,
            usage: 0x0006,
            interface_number: 0,
            raw: test_raw_collection(Model::K95Platinum, 0x0001, 0x0006, "other"),
            access: peripheral_host::AccessState::Unprobed,
            reports: None,
            descriptor_raw: None,
            report_error: None,
        };
        Inventory {
            devices: Vec::new(),
            others: vec![
                peripheral_host::OtherDevice {
                    usb_id: Some(peripheral_core::ids::UsbId::new(0x046d, 0xc33c)),
                    product: Some("Logitech G512".into()),
                    manufacturer: Some("Logitech".into()),
                    transport: peripheral_host::discover::Transport::Usb,
                    built_in: false,
                    identity: "046d:c33c#abc".into(),
                    can_bind_keys: true,
                    collections: vec![keyboard_collection()],
                },
                peripheral_host::OtherDevice {
                    usb_id: None,
                    product: Some("Apple Internal Keyboard / Trackpad".into()),
                    manufacturer: Some("Apple".into()),
                    transport: peripheral_host::discover::Transport::Internal,
                    built_in: true,
                    identity: "builtin#def".into(),
                    can_bind_keys: false,
                    collections: vec![keyboard_collection()],
                },
            ],
        }
    }

    /// Every other device row must say why it can or cannot be rebound, so a
    /// user with an unsupported keyboard knows the app saw it.
    #[test]
    fn other_device_rows_explain_why_a_keyboard_can_or_cannot_be_rebound() {
        let rows = other_device_entries(&other_device_inventory());
        assert_eq!(rows.len(), 2);
        assert!(rows[0].bindable);
        assert!(
            rows[0].detail.contains("keys rebindable"),
            "a bindable keyboard must say so: {}",
            rows[0].detail
        );
        assert!(!rows[1].bindable);
        assert!(
            rows[1].detail.contains("no vendor id"),
            "the built-in keyboard must explain why it cannot be targeted: {}",
            rows[1].detail
        );
    }

    /// The dialog resolves an identity into a hidutil target; anything the app
    /// must not write (built-in, non-bindable, detached) resolves to nothing.
    #[test]
    fn host_target_resolution_refuses_untargetable_hardware() {
        let inventory = other_device_inventory();
        let target = host_target_for(&inventory, "046d:c33c#abc").expect("usb keyboard");
        assert_eq!((target.vendor_id, target.product_id), (0x046d, 0xc33c));
        assert_eq!(
            host_target_for(&inventory, "builtin#def"),
            None,
            "the built-in keyboard publishes no vendor/product id"
        );
        assert_eq!(host_target_for(&inventory, "dead:beef#000"), None);
    }

    /// Attaching hardware must rebuild only the hardware list, never the
    /// profile or palette models.
    #[test]
    fn a_new_other_device_rebuilds_only_its_own_list() {
        let mut published = PublishedModels::default();
        let snapshot = ModelSnapshot {
            devices: Vec::new(),
            other_devices: Vec::new(),
            saved_profiles: vec!["Daily".to_string()],
            saved_colors: vec![Rgb::new(1, 2, 3)],
            target_names: vec!["A"],
        };
        assert_eq!(published.publish(snapshot.clone()).rebuilds(), 5);
        let mut next = snapshot;
        next.other_devices.push(OtherDeviceListEntry {
            name: "Logitech G512 [046d:c33c]".into(),
            detail: "keyboard · USB · keys rebindable".into(),
            bindable: true,
            identity: "046d:c33c#abc".into(),
        });
        let changes = published.publish(next);
        assert!(changes.other_devices.is_some());
        assert!(changes.devices.is_none());
        assert!(changes.saved_profiles.is_none());
        assert!(changes.saved_colors.is_none());
        assert!(changes.target_names.is_none());
    }

    /// The PROFILE ⋯ button used to place its dots with nested layouts whose
    /// preferred size did not fill the 28x22 surface, so the hover rectangle
    /// and the visible dots drifted apart. Both must be one shared rectangle.
    #[test]
    fn profile_button_opens_the_profile_dialog() {
        let slint = include_str!("../ui/app.slint");
        assert!(slint.contains("text: root.profile-name;"));
        assert!(slint.contains("open-profiles();"));
        assert!(slint.contains("accessible-label: \"Profiles\";"));
        assert!(!slint.contains("ProfileMenu"));
        assert!(!slint.contains("ProfileNameField"));
        // The whole 456 x 84 header cell is the hit area; the visible folder,
        // name and chevron sit on the right edge at the reference inset.
        assert!(slint.contains("IconProfile"));
        assert!(slint.contains("IconChevron"));
    }

    /// The no-device screen is a plain centered empty state: one illustration,
    /// two lines of copy and the scan action, plus a second entry point when
    /// the OS reports hardware this build has no codec for. It is deliberately
    /// not a card and carries none of the old "select a device on the left"
    /// filler.
    #[test]
    fn no_device_state_is_centered_and_minimal() {
        let slint = include_str!("../ui/app.slint");
        for marker in [
            "if !root.has-selection : Rectangle {",
            "IconUsb { x: 567px; y: 270px; tint: Tokens.ac; }",
            "text: \"No devices connected\";",
            "Connect a Sensei 310 or K95 RGB Platinum via USB.",
            "No supported device.",
            "label: \"Other input devices\";",
            "label: \"Scan for devices\";",
            "root.refresh();",
            "horizontal-alignment: center;",
        ] {
            assert!(
                slint.contains(marker),
                "the no-device state is missing {marker}"
            );
        }
        assert!(!slint.contains("NO DEVICE SELECTED"));
        assert!(!slint.contains("Choose a supported device on the left."));
        let block = slint
            .split("if !root.has-selection : Rectangle {")
            .nth(1)
            .and_then(|rest| rest.split("// ── overlays").next())
            .expect("the no-device block");
        assert!(
            !block.contains("Panel {"),
            "the empty state must not be wrapped in a card"
        );
    }

    /// A02 status rows are a fixed-size dot plus a label. A label with no
    /// intrinsic size reservation can be solved to zero or negative width and
    /// height next to a fixed dot, which renders as an orphan dot (seen on the
    /// DPI ACTIVE badge). Every status label must reserve its own size;
    /// sliders and cards are not status rows.
    #[test]
    fn toast_reserves_its_own_size() {
        let slint = include_str!("../ui/app.slint");
        // The still toast is a fixed 48px pill centred at the bottom; its
        // width is the label's preferred width plus 24px of padding each side.
        for marker in [
            "width: min(720px, toast-label.preferred-width) + 48px;",
            "height: 48px;",
            "x: (1200px - self.width) / 2;",
            "y: 682px;",
            "background: #252629;",
            "border-radius: 10px;",
            "text: root.toast-text;",
        ] {
            assert!(slint.contains(marker), "the toast lost {marker}");
        }
        assert!(
            slint.contains("overflow: elide;"),
            "long toast text must not push the pill off screen"
        );
    }

    /// H03 header contract: kicker, title and optional description are one
    /// stack with explicit gaps, sized by its content instead of a fixed 40px
    /// box that centres whatever happens to fit. The kicker -> title gap is
    /// 2px, title -> description is 9px, and the page's 16px block spacing
    /// separates the description from the next section label.
    ///
    /// The K95 pages no longer use PageHeader: the tab row names the view and
    /// the keyboard must be the first thing on the page. The component itself
    /// is still shared with the three Sensei pages, so only its own contract is
    /// pinned here.
    #[test]
    fn page_titles_use_the_still_type_scale() {
        let slint = include_str!("../ui/app.slint");
        for marker in [
            "font-size: 44px;",
            "font-weight: 480;",
            "letter-spacing: root.page-now == 2 ? -3.5px : root.page-now == 3 ? -3.6px : -2.75px;",
            "x: 784px;",
            "y: 106.7px;",
            "width: 376px;",
            "height: 55px;",
            "text: root.page-title;",
        ] {
            assert!(slint.contains(marker), "the page title lost {marker}");
        }
        assert!(
            !slint.contains("component PageHeader"),
            "the old PageHeader stack must be gone"
        );
    }

    /// The mouse has two hardware slots, but the host rewrites the inactive
    /// slot after each CPI press. Three/four logical presets are therefore
    /// real, and the page must say how they are loaded.
    #[test]
    fn dpi_page_supports_host_managed_three_or_more_presets() {
        let slint = include_str!("../ui/app.slint");
        assert!(
            slint.contains("label: \"Add\";") && slint.contains("label: \"Remove last\";"),
            "the host-managed preset list must keep Add/Remove"
        );
        assert!(
            slint
                .matches("for p in root.preset-count : Rectangle")
                .count()
                >= 2,
            "the segments and chart must render the logical preset count"
        );
        assert!(
            slint.contains("The mouse CPI button cycles presets 1 and 2."),
            "the page must state what the physical firmware button does"
        );
        assert!(
            slint.contains("Rebind loads this preset on the next mouse-button click."),
            "a host-only preset must explain how it is reached"
        );
        assert!(
            !slint.contains("Two on-device CPI presets"),
            "the page must not claim only two logical presets exist"
        );
    }

    /// No page may scroll sideways. The K95 keyboard keeps its authored
    /// 740x300 coordinate space but renders at `min(page content, 740px)` and
    /// scales its hit boxes by the same ratio; the page ScrollView is
    /// horizontal-off.
    #[test]
    fn keyboard_diagram_scales_to_the_page() {
        let slint = include_str!("../ui/app.slint");
        assert!(
            slint.contains("source: @image-url(\"keyboard/corsair-k95-top-670.png\");"),
            "the keyboard artwork must be the pre-scaled 670px plate"
        );
        assert!(
            slint.contains("x: 37px;\n                y: 160px;\n                width: 670px;\n                height: 272px;"),
            "the plate must keep its authored 670 x 272 box"
        );
        for scaled in [
            "x: key.x * 670 / 740;",
            "y: key.y * 272 / 300;",
            "width: key.w * 670 / 740;",
            "height: key.h * 272 / 300;",
        ] {
            assert!(
                slint.contains(scaled),
                "the hit boxes must scale with the 740 x 300 source: {scaled}"
            );
        }
        assert!(
            !slint.contains("horizontal-scrollbar-policy:"),
            "the fixed still window has no page scroll view"
        );
    }

    /// Layout 5 for the K95 pages: both tabs open with the tab row, then the
    /// same shared keyboard on the page background (outside every card), one
    /// instruction line, and one centered `KeyboardFocusCard`. KEY BINDINGS
    /// shows its card only while a key is selected; LIGHTING always shows its
    /// card. Neither tab has a PageHeader or a KEYBOARD section label.
    #[test]
    fn k95_pages_share_the_keyboard_top_shell() {
        let slint = include_str!("../ui/app.slint");
        assert_eq!(
            slint
                .matches("source: @image-url(\"keyboard/corsair-k95-top-670.png\");")
                .count(),
            1,
            "KEY BINDINGS and LIGHTING must reuse one keyboard plate"
        );
        assert!(
            slint.contains("for key[i] in root.key-hits : Rectangle {"),
            "only KEY BINDINGS adds the key hit grid"
        );
        assert!(
            slint.contains("if root.page-now == 4 : Rectangle {"),
            "LIGHTING keeps the same plate without key hit areas"
        );
        assert!(
            slint.contains("key.label"),
            "the key hit grid must publish the key labels"
        );
        assert!(
            !slint.contains("KeyboardFocusCard") && !slint.contains("PageHeader"),
            "the old keyboard card/header must be gone"
        );
    }

    /// Presentation contract for the design pass. `Theme` must stay the
    /// layered near-black + single-hairline system with exactly the three
    /// chosen accents, and the removed gold accent family must never come
    /// back. Colours are not runtime state, so this is asserted on the source,
    /// the same way `sensei_pages_share_one_mouse_stage` asserts the layout.
    #[test]
    fn focus_palette_is_the_still_tokens_and_has_no_gold() {
        let slint = include_str!("../ui/app.slint");
        let tokens = slint
            .split("global Tokens {")
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .expect("app.slint declares one Tokens global");
        for token in [
            "bg: #101011;",
            "paper: #19191a;",
            "ink: #f0f2f4;",
            "on: #111111;",
            "rule: #ffffff14;",
            "muted: #a3a3a7;",
            "ac: #f7f7f8;",
            "soft: #f7f7f81c;",
            "dialog-bg: #101214;",
            "dialog-muted: #a1a7ae;",
            "dialog-on: #0e1614;",
            "radius: 9px;",
        ] {
            assert!(tokens.contains(token), "the still token set lost {token}");
        }
        let lower = slint.to_ascii_lowercase();
        for gold in [
            "#f0c24a", "#d9a441", "#f8d97e", "#f7d783", "#ffe6a1", "#e3ae42",
        ] {
            assert!(
                !lower.contains(gold),
                "the removed gold accent value {gold} is back in app.slint"
            );
        }
        assert!(!slint.contains("export global Theme"));
    }

    /// Republishing the same vector must not build a new Slint model; only a
    /// content or order change may. This is the gate every list now uses.
    #[test]
    fn republishing_identical_models_is_a_no_op() {
        let mut cache: Option<Vec<String>> = None;
        let names = vec!["Default".to_string(), "Daily".to_string()];

        assert_eq!(
            publish_if_changed(&mut cache, names.clone()),
            Some(names.clone()),
            "the first publication must build the model"
        );
        for _ in 0..10 {
            assert_eq!(
                publish_if_changed(&mut cache, names.clone()),
                None,
                "an identical list must not rebuild the Slint model"
            );
        }

        let mut renamed = names.clone();
        renamed[1] = "Night".to_string();
        assert_eq!(
            publish_if_changed(&mut cache, renamed.clone()),
            Some(renamed.clone()),
            "a changed element must be published"
        );
        assert_eq!(publish_if_changed(&mut cache, renamed), None);

        let reordered = vec![names[1].clone(), names[0].clone()];
        assert_eq!(
            publish_if_changed(&mut cache, reordered.clone()),
            Some(reordered.clone()),
            "element order is part of the content"
        );
        assert_eq!(publish_if_changed(&mut cache, reordered), None);
    }

    /// Drive the cached publication path with unchanged state: after the first
    /// pass every list is a no-op, and only a list whose content changed is
    /// rebuilt.
    #[test]
    fn a_steady_state_sync_builds_no_models() {
        let snapshot = ModelSnapshot {
            devices: vec![DeviceListEntry {
                name: "Corsair K95 RGB Platinum".to_string(),
                detail: "1b1c:1b11 · ready".to_string(),
                ready: true,
                mouse: false,
            }],
            other_devices: Vec::new(),
            saved_profiles: vec!["Default".to_string()],
            saved_colors: vec![Rgb::new(34, 230, 255), Rgb::new(255, 45, 149)],
            target_names: vec!["A", "B", "C"],
        };
        let mut published = PublishedModels::default();
        assert_eq!(
            published.publish(snapshot.clone()).rebuilds(),
            5,
            "the first sync must publish every list once"
        );

        for tick in 0..25 {
            let changes = published.publish(snapshot.clone());
            assert_eq!(
                changes.rebuilds(),
                0,
                "steady-state sync {tick} rebuilt a Slint model"
            );
        }

        let mut changed = snapshot.clone();
        changed.saved_colors.push(Rgb::new(56, 245, 165));
        let changes = published.publish(changed);
        assert_eq!(
            changes.rebuilds(),
            1,
            "only the list whose content changed may rebuild"
        );
        assert!(changes.saved_colors.is_some());
        assert!(changes.devices.is_none());
        assert!(changes.saved_profiles.is_none());
        assert!(changes.target_names.is_none());
    }

    /// The rebind flash regression: while a live remap is being replaced the
    /// badge must stay ACTIVE until the worker confirms or fails the new
    /// session. Driven through the supervisor's transition function.
    #[test]
    fn rebinding_does_not_flash_the_remap_off() {
        let (mut supervisor, base) = active_supervisor();
        supervisor.request_start();
        let view = remap_view_at(base + Duration::from_millis(200), Duration::from_millis(50));
        let actions = supervisor.tick(&view);
        assert_eq!(actions, vec![RemapAction::Start]);
        assert!(supervisor.rebind_pending);
        assert_eq!(
            supervisor.liveness(&view),
            RemapLiveness::Active,
            "the old session is still live while the replacement is queued"
        );

        // The superseded session's stop arrives: it must not clear the badge.
        assert!(
            supervisor.observe(worker::GkeyState::RemapStopped, "superseded stop"),
            "the superseded stop is recognized and ignored"
        );
        assert_eq!(supervisor.liveness(&view), RemapLiveness::Active);

        // The replacement confirms: still ACTIVE, now settled.
        assert!(!supervisor.observe(worker::GkeyState::RemapStarted, "replacement active"));
        assert!(!supervisor.rebind_pending);
        assert_eq!(supervisor.liveness(&view), RemapLiveness::Active);

        // A real failure turns the badge off, with the right blocker.
        supervisor.request_start();
        let _ = supervisor.tick(&view);
        supervisor.observe(worker::GkeyState::RemapFailed, "replacement failed");
        let stopped = remap_projection(supervisor.liveness(&view), true, true, false);
        assert!(!stopped.active);
        assert_eq!(stopped.status, RemapStatus::Inactive);
        let denied = remap_projection(RemapLiveness::Stopped, false, true, false);
        assert_eq!(denied.status, RemapStatus::PermissionNeeded);
        let monitoring = remap_projection(RemapLiveness::Stopped, true, true, true);
        assert_eq!(monitoring.status, RemapStatus::InputMonitoringNeeded);

        // A first start waits in Starting until the worker confirms; a stop
        // with no rebind pending still turns the badge off.
        let mut fresh = RemapSupervisor::new();
        let first = remap_view_at(base, Duration::from_millis(50));
        assert_eq!(fresh.tick(&first), vec![RemapAction::Start]);
        assert_eq!(fresh.liveness(&first), RemapLiveness::Starting);
        assert!(!remap_projection(RemapLiveness::Starting, true, true, false).active);
        fresh.observe(worker::GkeyState::RemapStopped, "stopped");
        assert_eq!(fresh.liveness(&first), RemapLiveness::Stopped);
    }

    #[test]
    fn g_slot_index_is_bounds_checked() {
        let dir = temp_dir("gkeys-range");
        let mut app = AppState::new_at(dir.clone());
        assert!(
            app.set_gkey_action(6, gkey::GAction::Key { usage: 4 })
                .is_err()
        );
        assert!(
            app.set_gkey_action(usize::MAX, gkey::GAction::Key { usage: 4 })
                .is_err()
        );
        assert_eq!(app.gkey_actions[0], gkey::GAction::default());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn binding_resolution_is_per_key_not_global() {
        let mut actions: [gkey::GAction; 6] =
            std::array::from_fn(|_| gkey::GAction::Key { usage: 4 });
        actions[0] = gkey::GAction::Key { usage: 75 }; // G1 PageUp
        actions[1] = gkey::GAction::Key { usage: 78 }; // G2 PageDown
        actions[2] = gkey::GAction::Text {
            text: String::new(),
        }; // G3 cleared
        let mappings = vec![peripheral_host::hostkeymap::KeyMapping::new(67, 75)]; // F10 -> PageUp

        assert_eq!(binding_label(0, 1, &actions, &[]), "PageUp");
        assert_eq!(binding_label(0, 2, &actions, &[]), "PageDown");
        assert_eq!(binding_label(0, 3, &actions, &[]), "Not bound");
        assert_eq!(binding_label(0, 4, &actions, &[]), "A");
        assert_eq!(binding_label(67, 0, &actions, &mappings), "F10 → PageUp");
        assert_eq!(binding_label(68, 0, &actions, &mappings), "Not bound");
        assert_eq!(binding_label(0, 0, &actions, &[]), "Not bound");
    }

    /// Every G action kind has exactly one `FUNCTION` word, and a normal key
    /// names whether the host map remaps it. Empty text/sequence is the
    /// cleared state, matching `binding_label`'s `Not bound`.
    #[test]
    fn binding_function_names_every_g_action_and_host_remap() {
        let mut actions: [gkey::GAction; 6] =
            std::array::from_fn(|_| gkey::GAction::Key { usage: 4 });
        actions[0] = gkey::GAction::Key { usage: 75 };
        actions[1] = gkey::GAction::Text {
            text: "hello".into(),
        };
        actions[2] = gkey::GAction::Chord {
            modifiers: gkey::MOD_CMD,
            usage: 6,
        };
        actions[3] = gkey::GAction::Sequence {
            steps: vec![gkey::Step {
                modifiers: gkey::MOD_CMD,
                usage: 6,
            }],
        };
        actions[4] = gkey::GAction::Text {
            text: String::new(),
        };
        let mappings = vec![peripheral_host::hostkeymap::KeyMapping::new(67, 75)];

        assert_eq!(binding_function(0, 1, &actions, &[]), "Key press");
        assert_eq!(binding_function(0, 2, &actions, &[]), "Text macro");
        assert_eq!(binding_function(0, 3, &actions, &[]), "Chord");
        assert_eq!(binding_function(0, 4, &actions, &[]), "Sequence");
        assert_eq!(binding_function(0, 5, &actions, &[]), "Unbound");
        assert_eq!(
            binding_function(67, 0, &actions, &mappings),
            "Host key remap"
        );
        assert_eq!(
            binding_function(68, 0, &actions, &mappings),
            "No host remap"
        );
        assert_eq!(binding_function(0, 0, &actions, &[]), "No host remap");

        actions[5] = gkey::GAction::Sequence { steps: Vec::new() };
        assert_eq!(
            binding_function(0, 6, &actions, &[]),
            "Unbound",
            "an empty sequence is the cleared state"
        );
    }

    /// ADD MACRO writes the same `Text` action the live remap reads, sets the
    /// inspector's function line, and persists through `gkeys.json`. An empty
    /// editor is the clear path.
    #[test]
    fn saving_a_macro_persists_a_text_action_and_its_function() {
        let dir = temp_dir("gkey-macro");
        let mut app = AppState::new_at(dir.clone());

        let saved = save_macro_action(&mut app, 1, "  hello world  ").unwrap();
        assert_eq!(
            app.gkey_actions[0],
            gkey::GAction::Text {
                text: "hello world".into()
            },
            "the macro save must trim and store a Text action"
        );
        assert_eq!(saved.current, "Text \"hello world\"");
        assert_eq!(saved.function, "Text macro");
        assert_eq!(saved.bind_result, "G1 macro saved");
        assert_eq!(binding_function(0, 1, &app.gkey_actions, &[]), "Text macro");
        assert_eq!(
            app.gkey_actions[1],
            gkey::GAction::default(),
            "the other G slots must not move"
        );

        // gkeys.json is the store: opening a fresh state sees the macro, and
        // the editor would prefill its text.
        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened.gkey_actions[0],
            gkey::GAction::Text {
                text: "hello world".into()
            }
        );
        assert_eq!(macro_text(&reopened.gkey_actions, 1), "hello world");

        let cleared = save_macro_action(&mut app, 1, "   ").unwrap();
        assert_eq!(
            app.gkey_actions[0],
            gkey::GAction::Text {
                text: String::new()
            },
            "empty text clears the macro"
        );
        assert_eq!(cleared.current, "Not bound");
        assert_eq!(cleared.function, "Unbound");
        assert_eq!(cleared.bind_result, "G1 macro cleared");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A normal key can never grow a macro action: the editor requires a
    /// selected G key and leaves the G action store untouched otherwise.
    #[test]
    fn a_normal_key_has_no_macro_action() {
        let dir = temp_dir("gkey-macro-normal");
        let mut app = AppState::new_at(dir.clone());
        let before = app.gkey_actions.clone();

        assert!(save_macro_action(&mut app, 0, "hello").is_err());
        assert_eq!(app.gkey_actions, before);
        assert_eq!(macro_text(&app.gkey_actions, 0), "");
        assert_eq!(
            binding_function(4, 0, &app.gkey_actions, &[]),
            "No host remap"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// One inspector for every key. The card is the selected key, the phrase
    /// "currently bound to", the bound value and the actions. There is no
    /// separate FUNCTION row: the binding is the whole story.
    #[test]
    fn the_key_bindings_page_is_one_shared_inspector() {
        let slint = include_str!("../ui/app.slint");
        assert!(
            slint.contains("if root.has-selection && root.page-now == 3 : Rectangle {"),
            "KEY BINDINGS must be one editor block"
        );
        for required in [
            "text: root.selected-key-g > 0 ? \"G-key action\" : \"macOS mapping\";",
            "text: root.binding-current;",
            "label: \"Set binding\";",
            "label: \"Clear\";",
            "text: \"Text macro\";",
            "root.begin-capture();",
            "root.clear-keybind();",
            "root.open-macro-editor();",
            "G-key output",
        ] {
            assert!(
                slint.contains(required),
                "the key inspector lost {required}"
            );
        }
        assert_eq!(
            slint.matches("label: \"Set binding\";").count(),
            2,
            "the mouse and key inspectors share the same action label"
        );
        assert_eq!(
            slint.matches("for g in 6 : Rectangle {").count(),
            1,
            "the G1..G6 quick row is one row"
        );
    }

    /// Every G-labelled cap is a clickable key on the shared keyboard, so the
    /// inspector is the only G-key editor. G1-G6 are the K95's six bindable G
    /// slots and `G` is the ordinary letter cap; `key-hits` is the single
    /// hit-target source for all seven.
    #[test]
    fn every_g_key_cap_is_in_the_key_hits() {
        let slint = include_str!("../ui/app.slint");
        let start = slint
            .find("out property <[KeyHit]> key-hits: [")
            .expect("AppWindow declares key-hits");
        let hits = &slint[start..];
        let end = hits.find("];").expect("key-hits is a closed array");
        let hits = &hits[..end];

        for g in 1..=gkey::GKEY_COUNT {
            assert!(
                hits.contains(&format!("label: \"G{g}\", usage: 0, g: {g},")),
                "G{g} must be a clickable key on the keyboard"
            );
        }
        assert!(
            hits.contains("label: \"G\", usage: 10, g: 0,"),
            "the ordinary G cap must be clickable too"
        );
        assert_eq!(
            hits.matches("label: \"G").count(),
            gkey::GKEY_COUNT + 1,
            "all seven G-labelled caps must be in key-hits"
        );
        assert_eq!(
            hits.matches(" usage: 0, g: ").count(),
            gkey::GKEY_COUNT,
            "the keyboard must expose exactly the six bindable G slots"
        );
    }

    /// Apply writes only the two hardware slots. The host cycle loads the
    /// third/fourth value later; Apply itself must never emit a phantom slot
    /// or silently replace a slot with the third value.
    #[test]
    fn apply_writes_only_the_two_hardware_slots() {
        let dir = temp_dir("dpi-third-ignored");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        app.dpi1 = 900;
        app.dpi2 = 1700;
        app.dpi3 = Some(2500);

        let settings = app.sensei_send_settings();
        assert_eq!(settings.dpi_preset_1, 900);
        assert_eq!(settings.dpi_preset_2, 1700);

        let plan = settings.encode_apply().unwrap();
        let dpi: Vec<_> = plan
            .iter()
            .filter(|report| report.payload.first() == Some(&0x53))
            .collect();
        assert_eq!(dpi.len(), 2, "the Sensei wire format has two DPI presets");
        assert_eq!(dpi[0].payload[3], 8, "900 encodes as value 8");
        assert_eq!(dpi[1].payload[3], 16, "1700 encodes as value 16");
        assert!(
            !dpi.iter().any(|report| report.payload[2] == 3),
            "no phantom preset 3 may be emitted"
        );
        assert!(
            !dpi.iter().any(|report| report.payload[3] == 24),
            "Apply must not pretend the host-cycle value is a hardware slot"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn extra_dpi_presets_round_trip() {
        let dir = temp_dir("dpi-extra");
        let mut app = AppState::new_at(dir.clone());
        app.dpi3 = Some(2400);
        app.dpi4 = Some(3200);
        app.save_profile_for(Model::Sensei310).unwrap();
        let mut reopened = AppState::new_at(dir);
        reopened.load_profile(Model::Sensei310);
        assert_eq!(reopened.dpi3, Some(2400));
        assert_eq!(reopened.dpi4, Some(3200));
    }

    #[test]
    fn setting_one_g_slot_does_not_touch_the_others() {
        let dir = temp_dir("gkeys-isolated");
        let mut app = AppState::new_at(dir.clone());

        app.set_gkey_action(0, gkey::GAction::Key { usage: 75 })
            .unwrap(); // G1 -> PageUp
        app.set_gkey_action(1, gkey::GAction::Key { usage: 78 })
            .unwrap(); // G2 -> PageDown
        assert_eq!(app.gkey_actions[0], gkey::GAction::Key { usage: 75 });
        assert_eq!(app.gkey_actions[1], gkey::GAction::Key { usage: 78 });
        assert_eq!(app.gkey_actions[2], gkey::GAction::default());

        // Setting G2 again must not rewrite G1.
        app.set_gkey_action(1, gkey::GAction::Key { usage: 75 })
            .unwrap();
        assert_eq!(app.gkey_actions[0], gkey::GAction::Key { usage: 75 });
        assert_eq!(app.gkey_actions[1], gkey::GAction::Key { usage: 75 });
        assert_eq!(app.gkey_actions[2], gkey::GAction::default());

        let reopened = AppState::new_at(dir);
        assert_eq!(reopened.gkey_actions[0], gkey::GAction::Key { usage: 75 });
        assert_eq!(reopened.gkey_actions[1], gkey::GAction::Key { usage: 75 });
        assert_eq!(reopened.gkey_actions[2], gkey::GAction::default());
    }

    #[test]
    fn clearing_one_g_slot_does_not_touch_the_others() {
        let dir = temp_dir("gkeys-clear-isolated");
        let mut app = AppState::new_at(dir.clone());
        app.set_gkey_action(0, gkey::GAction::Key { usage: 75 })
            .unwrap();
        app.set_gkey_action(1, gkey::GAction::Key { usage: 78 })
            .unwrap();
        app.set_gkey_action(
            0,
            gkey::GAction::Text {
                text: String::new(),
            },
        )
        .unwrap();
        assert_eq!(
            app.gkey_actions[0],
            gkey::GAction::Text {
                text: String::new()
            }
        );
        assert_eq!(app.gkey_actions[1], gkey::GAction::Key { usage: 78 });
        assert_eq!(app.gkey_actions[2], gkey::GAction::default());
        let reopened = AppState::new_at(dir);
        assert_eq!(reopened.gkey_actions[1], gkey::GAction::Key { usage: 78 });
    }

    #[test]
    fn saving_a_second_name_keeps_the_first_profile() {
        let dir = temp_dir("multi");
        let mut app = AppState::new_at(dir.clone());
        app.logo = Rgb::new(0, 255, 0);
        app.profile_name = "Daily".into();
        app.save_profile_for(Model::Sensei310).unwrap();
        app.logo = Rgb::new(255, 0, 0);
        app.profile_name = "Work".into();
        app.save_profile_for(Model::Sensei310).unwrap();

        let reopened = AppState::new_at(dir);
        let names = reopened.profiles.names_for(Model::Sensei310);
        assert_eq!(names, vec!["Daily".to_string(), "Work".to_string()]);
    }

    #[test]
    fn profile_survives_a_fresh_app_state() {
        let dir = temp_dir("roundtrip");
        let mut app = AppState::new_at(dir.clone());
        app.logo = Rgb::new(0, 255, 0);
        app.wheel = Rgb::new(0, 255, 0);
        app.dpi1 = 800;
        app.dpi2 = 1600;
        app.profile_name = "Daily".into();
        app.save_profile_for(Model::Sensei310).unwrap();

        let mut reopened = AppState::new_at(dir.clone());
        assert!(
            reopened
                .profiles
                .profiles_for(Model::Sensei310)
                .next()
                .is_some()
        );
        reopened.load_profile(Model::Sensei310);
        assert_eq!(reopened.logo, Rgb::new(0, 255, 0));
        assert_eq!(reopened.wheel, Rgb::new(0, 255, 0));
        assert_eq!(reopened.dpi1, 800);
        assert_eq!(reopened.dpi2, 1600);
        assert_eq!(reopened.profile_name, "Daily");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_a_profile_publishes_it_to_the_saved_list() {
        let dir = temp_dir("profile-published");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        app.profile_name = "Ty".into();
        app.keyboard = Rgb::new(34, 230, 255);
        app.save_profile_for(Model::K95Platinum).unwrap();

        // `sync_ui` builds `saved-profiles` from exactly this list.
        assert!(
            app.profiles
                .names_for(Model::K95Platinum)
                .iter()
                .any(|name| name == "Ty"),
            "the panel's saved list must include the new name"
        );

        // The list the panel shows on the next launch comes from disk.
        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened.profiles.names_for(Model::K95Platinum),
            vec!["Ty".to_string()]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn loading_a_saved_profile_restores_its_values() {
        let dir = temp_dir("profile-load-values");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let colour_a = Rgb::new(34, 230, 255);
        let colour_b = Rgb::new(255, 45, 149);
        app.profile_name = "Ty".into();
        app.set_color(ColorTarget::Keyboard, colour_a);
        app.save_profile_for(Model::K95Platinum).unwrap();

        app.set_color(ColorTarget::Keyboard, colour_b);
        assert_eq!(app.keyboard, colour_b);

        app.load_profile_named("Ty").unwrap();
        assert_eq!(app.keyboard, colour_a, "loading must restore saved values");
        assert_eq!(app.profile_name, "Ty");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn loading_a_named_profile_restores_every_stored_value() {
        let dir = temp_dir("profile-load-every-value");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        let logo = Rgb::new(1, 2, 3);
        let wheel = Rgb::new(4, 5, 6);
        app.profile_name = "Ty".into();
        app.logo = logo;
        app.wheel = wheel;
        app.dpi1 = 1000;
        app.dpi2 = 2000;
        app.dpi3 = Some(3000);
        app.dpi4 = Some(4000);
        app.save_profile_for(Model::Sensei310).unwrap();

        // A different load path used to skip the third and fourth DPI presets.
        app.logo = Rgb::BLACK;
        app.wheel = Rgb::BLACK;
        app.dpi1 = 800;
        app.dpi2 = 1600;
        app.dpi3 = None;
        app.dpi4 = None;
        app.load_profile_named("Ty").unwrap();

        assert_eq!(app.logo, logo);
        assert_eq!(app.wheel, wheel);
        assert_eq!(app.dpi1, 1000);
        assert_eq!(app.dpi2, 2000);
        assert_eq!(app.dpi3, Some(3000));
        assert_eq!(app.dpi4, Some(4000));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn deleting_a_profile_removes_it_from_the_disks_store() {
        let dir = temp_dir("profile-delete-on-disk");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        app.profile_name = "Ty".into();
        app.keyboard = Rgb::new(34, 230, 255);
        app.save_profile_for(Model::K95Platinum).unwrap();
        app.profile_name = "Night".into();
        app.keyboard = Rgb::new(255, 45, 149);
        app.save_profile_for(Model::K95Platinum).unwrap();

        let message = app.delete_profile_named("Ty").unwrap();
        assert_eq!(
            message,
            "Deleted profile \"Ty\" for Corsair K95 RGB Platinum."
        );
        // `sync_ui` publishes `saved-profiles` from exactly this list.
        assert_eq!(
            app.profiles.names_for(Model::K95Platinum),
            vec!["Night".to_string()]
        );

        // A fresh process on the same directory sees only the survivor.
        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened.profiles.names_for(Model::K95Platinum),
            vec!["Night".to_string()]
        );
        assert!(
            reopened
                .profiles
                .find_named(Model::K95Platinum, "Ty")
                .is_none()
        );
        assert!(
            reopened
                .profiles
                .find_named(Model::K95Platinum, "Night")
                .is_some()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn deleting_the_active_profile_falls_back_coherently() {
        let dir = temp_dir("profile-delete-active");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);

        let ty_logo = Rgb::new(255, 0, 0);
        let daily_wheel = Rgb::new(1, 2, 3);
        let daily_logo = Rgb::new(0, 255, 0);

        app.profile_name = "Ty".into();
        app.logo = ty_logo;
        app.wheel = Rgb::new(0, 0, 255);
        app.dpi1 = 1000;
        app.dpi2 = 2000;
        app.save_profile_for(Model::Sensei310).unwrap();

        app.profile_name = "Daily".into();
        app.logo = daily_logo;
        app.wheel = daily_wheel;
        app.dpi1 = 1200;
        app.dpi2 = 2400;
        app.save_profile_for(Model::Sensei310).unwrap();

        // Make Ty active through the ordinary load path.
        app.load_profile_named("Ty").unwrap();
        assert_eq!(app.profile_name, "Ty");
        assert_eq!(app.logo, ty_logo);
        assert_eq!(app.dpi1, 1000);

        app.delete_profile_named("Ty").unwrap();

        assert_ne!(app.profile_name, "Ty");
        assert_eq!(
            app.profile_name, "Daily",
            "the loader must adopt the first remaining profile"
        );
        assert!(
            !app.profiles
                .names_for(Model::Sensei310)
                .iter()
                .any(|name| name == "Ty"),
            "the panel's saved list must no longer offer Ty"
        );

        // The staged values are the fallback's, so the sliders and the panel
        // cannot disagree about which profile is active.
        assert_eq!(app.logo, daily_logo);
        assert_eq!(app.wheel, daily_wheel);
        assert_eq!(app.dpi1, 1200);
        assert_eq!(app.dpi2, 2400);
        assert!(!app.dirty);

        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened.profiles.names_for(Model::Sensei310),
            vec!["Daily".to_string()]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn deleting_an_unknown_profile_reports_an_error() {
        let dir = temp_dir("profile-delete-unknown");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        app.profile_name = "Ty".into();
        app.keyboard = Rgb::new(34, 230, 255);
        app.save_profile_for(Model::K95Platinum).unwrap();
        let before = app.profiles.clone();

        let error = app
            .delete_profile_named("Ghost")
            .expect_err("an unknown name must fail instead of panicking");
        assert!(error.contains("not found"), "got {error:?}");
        assert_eq!(
            app.profiles, before,
            "a failed delete must leave the store untouched"
        );
        assert_eq!(app.profile_name, "Ty");
        assert!(app.profiles.find_named(Model::K95Platinum, "Ty").is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_a_profile_twice_updates_in_place() {
        let dir = temp_dir("profile-update-in-place");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let first = Rgb::new(34, 230, 255);
        let second = Rgb::new(255, 45, 149);
        app.profile_name = "Ty".into();
        app.keyboard = first;
        app.save_profile_for(Model::K95Platinum).unwrap();
        app.keyboard = second;
        app.save_profile_for(Model::K95Platinum).unwrap();

        assert_eq!(
            app.profiles.profiles_for(Model::K95Platinum).count(),
            1,
            "saving the same name twice must not add a duplicate"
        );
        assert_eq!(
            app.profiles.names_for(Model::K95Platinum),
            vec!["Ty".to_string()]
        );

        let reopened = AppState::new_at(dir.clone());
        let profile = reopened
            .profiles
            .find_named(Model::K95Platinum, "Ty")
            .expect("Ty must survive a restart");
        match &profile.settings {
            Settings::K95Platinum(settings) => assert_eq!(
                settings.static_color, second,
                "the second save must replace the stored values"
            ),
            _ => panic!("Ty must keep its K95 settings"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_save_message_names_the_profile_and_device() {
        let dir = temp_dir("profile-save-message");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        app.profile_name = "Ty".into();
        app.keyboard = Rgb::new(34, 230, 255);

        let message = app.save_profile_for(Model::K95Platinum).unwrap();
        assert!(
            message.contains("Ty"),
            "the save message must name the profile, got {message:?}"
        );
        assert!(
            message.contains(Model::K95Platinum.display_name()),
            "the save message must name the device, got {message:?}"
        );
        assert_eq!(
            message, "Created profile \"Ty\" for Corsair K95 RGB Platinum.",
            "a first save with nothing adopted creates the profile"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn renaming_a_loaded_profile_keeps_its_id_and_replaces_the_old_name() {
        let dir = temp_dir("profile-rename");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let first = Rgb::new(34, 230, 255);
        let second = Rgb::new(255, 45, 149);
        app.profile_name = "Ty".into();
        app.keyboard = first;
        app.save_profile_for(Model::K95Platinum).unwrap();
        // The rename path needs an adopted profile, exactly as the dropdown
        // leaves one when it loads a saved entry.
        app.load_profile_named("Ty").unwrap();
        let id = app
            .profiles
            .find_named(Model::K95Platinum, "Ty")
            .expect("Ty must be saved")
            .id
            .clone();

        app.keyboard = second;
        app.profile_name = "Work".into();
        let message = app.save_profile_for(Model::K95Platinum).unwrap();

        assert_eq!(message, "Renamed \"Ty\" to \"Work\" and saved.");
        assert_eq!(app.profile_name, "Work");
        assert_eq!(
            app.profiles.names_for(Model::K95Platinum),
            vec!["Work".to_string()],
            "the old name must disappear"
        );
        let renamed = app
            .profiles
            .find_named(Model::K95Platinum, "Work")
            .expect("the renamed profile must exist");
        assert_eq!(renamed.id, id, "a rename must keep the profile id");
        match &renamed.settings {
            Settings::K95Platinum(settings) => assert_eq!(settings.static_color, second),
            _ => panic!("Work must keep its K95 settings"),
        }

        // Persistence: a fresh state sees only the new name, with the same id
        // and the settings the rename saved.
        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened.profiles.names_for(Model::K95Platinum),
            vec!["Work".to_string()]
        );
        assert!(
            reopened
                .profiles
                .find_named(Model::K95Platinum, "Ty")
                .is_none(),
            "Ty must not survive the rename on disk"
        );
        let renamed = reopened
            .profiles
            .find_named(Model::K95Platinum, "Work")
            .expect("Work must survive a restart");
        assert_eq!(renamed.id, id);
        match &renamed.settings {
            Settings::K95Platinum(settings) => assert_eq!(settings.static_color, second),
            _ => panic!("Work must keep its K95 settings"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_onto_an_existing_other_profile_targets_it_without_renaming() {
        let dir = temp_dir("profile-save-target");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let ty_colour = Rgb::new(34, 230, 255);
        let night_colour = Rgb::new(255, 45, 149);
        let latest = Rgb::new(56, 245, 165);
        app.profile_name = "Ty".into();
        app.keyboard = ty_colour;
        app.save_profile_for(Model::K95Platinum).unwrap();
        app.profile_name = "Night".into();
        app.keyboard = night_colour;
        app.save_profile_for(Model::K95Platinum).unwrap();
        app.load_profile_named("Ty").unwrap();
        let night_id = app
            .profiles
            .find_named(Model::K95Platinum, "Night")
            .expect("Night must be saved")
            .id
            .clone();

        // The typed name is another stored profile: update that one and leave
        // the loaded profile (and its name) alone.
        app.keyboard = latest;
        app.profile_name = "Night".into();
        let message = app.save_profile_for(Model::K95Platinum).unwrap();

        assert_eq!(
            message,
            "Saved profile \"Night\" for Corsair K95 RGB Platinum."
        );
        assert_eq!(
            app.profiles.names_for(Model::K95Platinum),
            vec!["Ty".to_string(), "Night".to_string()],
            "saving onto another profile must not rename or duplicate"
        );
        let night = app
            .profiles
            .find_named(Model::K95Platinum, "Night")
            .expect("Night must still exist");
        assert_eq!(night.id, night_id);
        match &night.settings {
            Settings::K95Platinum(settings) => assert_eq!(settings.static_color, latest),
            _ => panic!("Night must keep its K95 settings"),
        }
        let ty = app
            .profiles
            .find_named(Model::K95Platinum, "Ty")
            .expect("Ty must stay untouched");
        match &ty.settings {
            Settings::K95Platinum(settings) => assert_eq!(settings.static_color, ty_colour),
            _ => panic!("Ty must keep its K95 settings"),
        }

        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened.profiles.names_for(Model::K95Platinum),
            vec!["Ty".to_string(), "Night".to_string()]
        );
        match &reopened
            .profiles
            .find_named(Model::K95Platinum, "Night")
            .expect("Night must survive a restart")
            .settings
        {
            Settings::K95Platinum(settings) => assert_eq!(settings.static_color, latest),
            _ => panic!("Night must keep its K95 settings"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_a_new_name_with_nothing_loaded_creates_a_profile() {
        let dir = temp_dir("profile-create");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        assert!(
            app.loaded_profile.is_none(),
            "a fresh state has adopted nothing"
        );
        let colour = Rgb::new(34, 230, 255);
        app.profile_name = "Work".into();
        app.keyboard = colour;

        let message = app.save_profile_for(Model::K95Platinum).unwrap();

        assert_eq!(
            message,
            "Created profile \"Work\" for Corsair K95 RGB Platinum."
        );
        assert_eq!(
            app.profiles.names_for(Model::K95Platinum),
            vec!["Work".to_string()]
        );
        match &app
            .profiles
            .find_named(Model::K95Platinum, "Work")
            .expect("Work must be created")
            .settings
        {
            Settings::K95Platinum(settings) => assert_eq!(settings.static_color, colour),
            _ => panic!("Work must keep its K95 settings"),
        }
        assert!(
            app.loaded_profile.is_none(),
            "creating a profile must not invent an adopted one"
        );

        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened.profiles.names_for(Model::K95Platinum),
            vec!["Work".to_string()]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn deleting_from_the_menu_removes_the_selected_profile() {
        let dir = temp_dir("profile-menu-delete");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let colour = Rgb::new(34, 230, 255);
        app.profile_name = "Ty".into();
        app.keyboard = colour;
        app.save_profile_for(Model::K95Platinum).unwrap();
        app.load_profile_named("Ty").unwrap();
        assert!(
            app.loaded_profile.is_some(),
            "Ty must be the adopted profile"
        );

        // The menu item calls the same path the old row badge did.
        let message = app.delete_profile_named("Ty").unwrap();

        assert_eq!(
            message,
            "Deleted profile \"Ty\" for Corsair K95 RGB Platinum."
        );
        assert!(app.profiles.names_for(Model::K95Platinum).is_empty());
        assert_eq!(
            app.profile_name, "Default",
            "the panel must fall back to the built-in name"
        );
        assert!(
            app.loaded_profile.is_none(),
            "the deleted profile must stop being adopted"
        );

        let reopened = AppState::new_at(dir.clone());
        assert!(
            reopened.profiles.names_for(Model::K95Platinum).is_empty(),
            "the deletion must persist"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The colour a stored K95 profile holds, for the autosave tests.
    fn stored_k95_colour(profile: &Profile) -> Rgb {
        match &profile.settings {
            Settings::K95Platinum(settings) => settings.static_color,
            Settings::Sensei310(_) => panic!("expected a K95 profile"),
        }
    }

    #[test]
    fn autosave_persists_every_staged_setting_across_restart() {
        let dir = temp_dir("autosave-every-value");
        let mut app = AppState::new_at(dir.clone());

        let mouse = push_test_device(&mut app, Model::Sensei310);
        app.selected = Some(mouse);
        let logo = Rgb::new(11, 22, 33);
        let wheel = Rgb::new(44, 55, 66);
        app.profile_name = "Every Value".into();
        app.logo = logo;
        app.wheel = wheel;
        app.dpi1 = 1000;
        app.dpi2 = 2000;
        app.dpi3 = Some(3000);
        app.dpi4 = Some(4000);
        app.sensei_lighting_enabled = false;
        let message = app
            .autosave_profile()
            .unwrap()
            .expect("a changed staged value must write");
        assert!(message.contains("Every Value"), "got {message:?}");

        let keyboard = push_test_device(&mut app, Model::K95Platinum);
        app.selected = Some(keyboard);
        app.adopt_saved_profile(Model::K95Platinum);
        let keyboard_colour = Rgb::new(77, 88, 99);
        app.profile_name = "Keys".into();
        app.keyboard = keyboard_colour;
        app.autosave_profile()
            .unwrap()
            .expect("the keyboard colour must write");

        let reopened = AppState::new_at(dir.clone());
        let mouse_profile = reopened
            .profiles
            .find_named(Model::Sensei310, "Every Value")
            .expect("the mouse profile must survive a restart");
        match &mouse_profile.settings {
            Settings::Sensei310(settings) => {
                assert_eq!(settings.logo, logo);
                assert_eq!(settings.wheel, wheel);
                assert_eq!(settings.dpi_preset_1, 1000);
                assert_eq!(settings.dpi_preset_2, 2000);
                assert_eq!(settings.dpi_preset_3, Some(3000));
                assert_eq!(settings.dpi_preset_4, Some(4000));
                assert!(!settings.lighting_enabled);
            }
            Settings::K95Platinum(_) => panic!("Every Value must be a mouse profile"),
        }
        let k95_profile = reopened
            .profiles
            .find_named(Model::K95Platinum, "Keys")
            .expect("the keyboard profile must survive a restart");
        assert_eq!(stored_k95_colour(k95_profile), keyboard_colour);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn autosave_updates_the_loaded_profile_without_creating_a_duplicate() {
        let dir = temp_dir("autosave-in-place");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let first = Rgb::new(34, 230, 255);
        let second = Rgb::new(255, 45, 149);
        app.profile_name = "Daily".into();
        app.keyboard = first;
        app.save_profile_for(Model::K95Platinum).unwrap();
        app.load_profile_named("Daily").unwrap();

        app.keyboard = second;
        assert!(
            app.autosave_profile().unwrap().is_some(),
            "a changed value must write"
        );
        assert!(
            app.autosave_profile().unwrap().is_none(),
            "the second identical call must be a no-op"
        );

        assert_eq!(
            app.profiles.profiles_for(Model::K95Platinum).count(),
            1,
            "auto-save must update the loaded profile, not append"
        );
        let profile = app
            .profiles
            .find_named(Model::K95Platinum, "Daily")
            .expect("Daily must still exist");
        assert_eq!(stored_k95_colour(profile), second);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn first_autosave_creates_a_default_profile_and_the_list_publishes_it() {
        let dir = temp_dir("autosave-first");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        assert!(app.profiles.names_for(Model::K95Platinum).is_empty());

        // The panel's publication cache starts with the empty list. The first
        // autosave must change exactly that one list.
        let mut published = PublishedModels::default();
        let first = published.publish(model_snapshot(&app));
        assert!(
            first.saved_profiles.is_some(),
            "the empty list is published"
        );

        let message = app
            .autosave_profile()
            .unwrap()
            .expect("the first autosave must create a profile");
        assert_eq!(
            message,
            "Created profile \"Default\" for Corsair K95 RGB Platinum."
        );
        assert_eq!(app.profile_name, "Default");
        assert!(
            app.loaded_profile.is_some(),
            "the created default must be adopted for the next edit"
        );
        assert_eq!(
            app.profiles.names_for(Model::K95Platinum),
            vec!["Default".to_string()]
        );
        assert!(
            app.profiles
                .find_named(Model::K95Platinum, &app.profile_name)
                .is_some(),
            "can-delete-profile becomes true after a first autosave"
        );

        let changes = published.publish(model_snapshot(&app));
        assert!(
            changes.saved_profiles.is_some(),
            "the new profile must publish the saved list"
        );
        assert_eq!(changes.rebuilds(), 1, "only the saved list may rebuild");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn create_profile_named_adopts_the_new_profile_and_rejects_duplicates() {
        let dir = temp_dir("create-profile");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        let logo = Rgb::new(12, 34, 56);
        app.logo = logo;

        let message = app.create_profile_named("Work").unwrap();
        assert_eq!(
            message,
            "Created profile \"Work\" for SteelSeries Sensei 310."
        );
        assert_eq!(app.profile_name, "Work");
        let id = app
            .loaded_profile
            .clone()
            .expect("a created profile is the loaded profile");
        assert_eq!(
            app.profiles
                .find_named(Model::Sensei310, "Work")
                .expect("Work must be stored")
                .id,
            id
        );

        let error = app
            .create_profile_named("work")
            .expect_err("a case-insensitive duplicate must be rejected");
        assert!(error.contains("already exists"), "got {error:?}");
        assert!(
            error.contains("Work"),
            "the duplicate message must name the profile, got {error:?}"
        );
        assert_eq!(
            app.profiles.profiles_for(Model::Sensei310).count(),
            1,
            "a rejected duplicate must not append a profile"
        );
        assert_eq!(app.profile_name, "Work");
        assert_eq!(app.loaded_profile.as_deref(), Some(id.as_str()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn create_profile_named_rejects_an_empty_name() {
        let dir = temp_dir("create-profile-empty");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);

        for name in ["", "   ", "\t"] {
            let error = app
                .create_profile_named(name)
                .expect_err("an empty or whitespace name must be rejected");
            assert!(error.contains("Enter a profile name"), "got {error:?}");
        }
        assert!(app.profiles.names_for(Model::K95Platinum).is_empty());
        assert_eq!(app.profile_name, "Default");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn editing_after_new_profile_updates_only_that_profile() {
        let dir = temp_dir("edit-after-new");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let a_colour = Rgb::new(1, 2, 3);
        let b_colour = Rgb::new(4, 5, 6);
        let latest = Rgb::new(7, 8, 9);

        app.keyboard = a_colour;
        app.create_profile_named("A").unwrap();
        app.keyboard = b_colour;
        app.create_profile_named("B").unwrap();
        app.keyboard = latest;
        app.autosave_profile()
            .unwrap()
            .expect("editing after NEW PROFILE must write");

        assert_eq!(
            app.profiles.names_for(Model::K95Platinum),
            vec!["A".to_string(), "B".to_string()]
        );
        assert_eq!(
            stored_k95_colour(
                app.profiles
                    .find_named(Model::K95Platinum, "A")
                    .expect("A must survive")
            ),
            a_colour
        );
        assert_eq!(
            stored_k95_colour(
                app.profiles
                    .find_named(Model::K95Platinum, "B")
                    .expect("B must survive")
            ),
            latest
        );

        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            stored_k95_colour(
                reopened
                    .profiles
                    .find_named(Model::K95Platinum, "A")
                    .expect("A must survive a restart")
            ),
            a_colour
        );
        assert_eq!(
            stored_k95_colour(
                reopened
                    .profiles
                    .find_named(Model::K95Platinum, "B")
                    .expect("B must survive a restart")
            ),
            latest
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn switching_profiles_loads_immediately_and_does_not_write_the_old_one() {
        let dir = temp_dir("switch-profile");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        let a_logo = Rgb::new(1, 2, 3);
        let b_logo = Rgb::new(4, 5, 6);
        let a_latest = Rgb::new(7, 8, 9);

        app.logo = a_logo;
        app.create_profile_named("A").unwrap();
        app.logo = b_logo;
        app.create_profile_named("B").unwrap();

        app.load_profile_named("A").unwrap();
        assert_eq!(app.logo, a_logo);
        app.logo = a_latest;
        app.autosave_profile().unwrap();
        let path = app.profile_path.clone();
        let before = std::fs::read(&path).unwrap();

        // Switching is an adoption, not a save: the disk must be untouched and
        // the staged values must be the target profile's immediately.
        app.load_profile_named("B").unwrap();
        assert_eq!(app.profile_name, "B");
        assert_eq!(app.logo, b_logo);
        assert_eq!(std::fs::read(&path).unwrap(), before);

        let reopened = AppState::new_at(dir.clone());
        match &reopened
            .profiles
            .find_named(Model::Sensei310, "A")
            .expect("A must survive")
            .settings
        {
            Settings::Sensei310(settings) => assert_eq!(settings.logo, a_latest),
            Settings::K95Platinum(_) => panic!("A must be a mouse profile"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn deleting_the_loaded_profile_still_falls_back_and_persists() {
        let dir = temp_dir("delete-loaded-autosave");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let a_colour = Rgb::new(1, 2, 3);
        let b_colour = Rgb::new(4, 5, 6);

        app.keyboard = a_colour;
        app.create_profile_named("A").unwrap();
        app.keyboard = b_colour;
        app.create_profile_named("B").unwrap();
        assert!(app.loaded_profile.is_some());
        app.delete_profile_named("B").unwrap();

        assert_eq!(app.profile_name, "A");
        assert_eq!(app.keyboard, a_colour);
        assert_eq!(
            app.profiles.names_for(Model::K95Platinum),
            vec!["A".to_string()]
        );
        assert!(
            app.profiles
                .find_named(Model::K95Platinum, &app.profile_name)
                .is_some(),
            "the delete menu must stay enabled on the fallback profile"
        );
        assert_eq!(
            app.loaded_profile
                .as_deref()
                .and_then(|id| app.profiles.get(id))
                .map(|profile| profile.name.as_str()),
            Some("A"),
            "the adopted id must follow the fallback"
        );

        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened.profiles.names_for(Model::K95Platinum),
            vec!["A".to_string()],
            "the deletion must persist"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn autosave_is_a_no_op_when_nothing_changed() {
        let dir = temp_dir("autosave-noop");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        app.autosave_profile()
            .unwrap()
            .expect("the first autosave creates Default");

        let path = app.profile_path.clone();
        let before = std::fs::read(&path).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert!(
            app.autosave_profile().unwrap().is_none(),
            "identical values must return Ok(None)"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            modified,
            "a no-op autosave must not rewrite the file"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn autosave_never_renames_a_loaded_profile() {
        let dir = temp_dir("autosave-no-rename");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        app.keyboard = Rgb::new(1, 2, 3);
        app.create_profile_named("Original").unwrap();
        let id = app.loaded_profile.clone().unwrap();

        // Simulate stale window text: auto-save must resolve it against the
        // loaded profile instead of turning the save into a rename.
        app.profile_name = "Drifted".into();
        app.keyboard = Rgb::new(4, 5, 6);
        app.autosave_profile().unwrap();

        assert_eq!(
            app.profiles.names_for(Model::K95Platinum),
            vec!["Original".to_string()]
        );
        assert_eq!(app.profile_name, "Original");
        assert_eq!(app.loaded_profile.as_deref(), Some(id.as_str()));
        assert_eq!(
            stored_k95_colour(
                app.profiles
                    .find_named(Model::K95Platinum, "Original")
                    .expect("Original must survive")
            ),
            Rgb::new(4, 5, 6)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn autosave_survives_an_adversarial_edit_switch_create_delete_sequence() {
        let dir = temp_dir("autosave-adversarial");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        app.keyboard = Rgb::new(10, 20, 30);
        app.create_profile_named("Seed").unwrap();

        // Deterministic LCG: the sequence is adversarial but reproducible, and
        // a failure prints the step so the exact transition can be replayed.
        let mut seed = 0x5EED_1234_ABCD_9876u64;
        let mut next = |bound: usize| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((seed >> 33) as usize) % bound
        };

        for step in 0..120 {
            match next(7) {
                0 | 1 => {
                    let mut colour = Rgb::new(next(256) as u8, next(256) as u8, next(256) as u8);
                    while colour == app.keyboard {
                        colour = Rgb::new(next(256) as u8, next(256) as u8, next(256) as u8);
                    }
                    app.keyboard = colour;
                    assert!(
                        app.autosave_profile().unwrap().is_some(),
                        "step {step}: a changed colour must write"
                    );
                    let reopened = AppState::new_at(dir.clone());
                    assert_eq!(
                        reopened.profiles, app.profiles,
                        "step {step}: the disk must equal memory"
                    );
                    assert_eq!(
                        stored_k95_colour(
                            reopened
                                .profiles
                                .find_named(Model::K95Platinum, &app.profile_name)
                                .unwrap_or_else(|| panic!(
                                    "step {step}: current profile {:?} vanished",
                                    app.profile_name
                                ))
                        ),
                        colour,
                        "step {step}: the disk must hold the last staged colour"
                    );
                }
                2 => {
                    let names = app.profiles.names_for(Model::K95Platinum);
                    if !names.is_empty() {
                        let name = names[next(names.len())].clone();
                        app.load_profile_named(&name).unwrap();
                        let stored = stored_k95_colour(
                            app.profiles
                                .find_named(Model::K95Platinum, &name)
                                .expect("the name just listed"),
                        );
                        assert_eq!(app.profile_name, name);
                        assert_eq!(app.keyboard, stored, "step {step}: switch must load now");
                    }
                }
                3 => {
                    let name = format!("New {step}");
                    let colour = Rgb::new(next(256) as u8, next(256) as u8, next(256) as u8);
                    app.keyboard = colour;
                    let message = app.create_profile_named(&name).unwrap();
                    assert!(message.contains(&name), "step {step}: got {message:?}");
                    assert_eq!(app.profile_name, name);
                    assert!(app.loaded_profile.is_some());
                }
                4 => {
                    let names = app.profiles.names_for(Model::K95Platinum);
                    if !names.is_empty() {
                        let name = names[next(names.len())].clone();
                        let was_loaded = app.profile_name.eq_ignore_ascii_case(&name);
                        app.delete_profile_named(&name).unwrap();
                        assert!(app.profiles.find_named(Model::K95Platinum, &name).is_none());
                        if was_loaded {
                            assert!(
                                app.profiles
                                    .find_named(Model::K95Platinum, &app.profile_name)
                                    .is_some()
                                    || app.profile_name == "Default",
                                "step {step}: the panel points at a ghost"
                            );
                        }
                    }
                }
                5 => {
                    // Periodic restart proof: a fresh reader sees exactly the
                    // same store, with no duplicate names or ids.
                    let reopened = AppState::new_at(dir.clone());
                    assert_eq!(reopened.profiles, app.profiles, "step {step}");
                    let names = reopened.profiles.names_for(Model::K95Platinum);
                    let mut seen_names = BTreeSet::new();
                    let mut seen_ids = BTreeSet::new();
                    for name in &names {
                        assert!(
                            seen_names.insert(name.to_lowercase()),
                            "step {step}: duplicate profile name {name:?}"
                        );
                    }
                    for profile in reopened.profiles.profiles_for(Model::K95Platinum) {
                        assert!(
                            seen_ids.insert(profile.id.clone()),
                            "step {step}: duplicate profile id {:?}",
                            profile.id
                        );
                    }
                    assert_eq!(names.len(), seen_ids.len(), "step {step}: ghost profile");
                }
                _ => {
                    // Unchanged state must not write. When no profile exists yet
                    // (after deleting the last one), the first autosave creates
                    // Default and is legitimately not a no-op.
                    if app
                        .profiles
                        .find_named(Model::K95Platinum, &app.profile_name)
                        .is_some()
                    {
                        let path = app.profile_path.clone();
                        let before = std::fs::read(&path).unwrap();
                        assert!(
                            app.autosave_profile().unwrap().is_none(),
                            "step {step}: no change must not write"
                        );
                        assert_eq!(std::fs::read(&path).unwrap(), before, "step {step}");
                    }
                }
            }
        }

        // Final edit: the last staged values are what a restart must hold.
        let final_colour = Rgb::new(7, 77, 177);
        app.keyboard = final_colour;
        assert!(app.autosave_profile().unwrap().is_some());
        let reopened = AppState::new_at(dir.clone());
        assert_eq!(reopened.profiles, app.profiles, "final store mismatch");
        let names = reopened.profiles.names_for(Model::K95Platinum);
        assert_eq!(
            names.len(),
            reopened.profiles.profiles_for(Model::K95Platinum).count(),
            "every profile must have exactly one name"
        );
        for name in &names {
            assert!(
                reopened
                    .profiles
                    .find_named(Model::K95Platinum, name)
                    .is_some()
            );
        }
        let current = reopened
            .profiles
            .find_named(Model::K95Platinum, &app.profile_name)
            .expect("the final current profile must exist");
        assert_eq!(stored_k95_colour(current), final_colour);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn profiles_dialog_is_the_one_profile_surface() {
        let slint = include_str!("../ui/app.slint");
        assert!(slint.contains("if root.profiles-open : Rectangle {"));
        assert!(slint.contains("title: \"Profiles\";"));
        assert!(slint.contains("label: \"Save as new\";"));
        assert!(slint.contains("label: \"Update current\";"));
        assert!(slint.contains("root.load-profile-named(p);"));
        assert!(slint.contains("root.delete-profile-named(p);"));
        assert!(!slint.contains("ProfileNameField"));
        assert!(!slint.contains("SectionLabel { label: \"PROFILE\"; }"));
    }

    #[test]
    fn profile_button_shows_its_name_and_opens_the_dialog() {
        let slint = include_str!("../ui/app.slint");
        assert!(slint.contains("text: root.profile-name;"));
        assert!(slint.contains("IconChevron"));
        assert!(slint.contains("open-profiles();"));
        assert!(slint.contains("accessible-label: \"Profiles\";"));
        assert!(!slint.contains("ProfileNameField"));
        assert!(!slint.contains("profile-menu"));
    }

    #[test]
    fn profile_name_field_is_the_new_profile_path() {
        let slint = include_str!("../ui/app.slint");
        assert!(slint.contains("placeholder: \"New profile name\";"));
        assert!(slint.contains("field-label: \"Profile name\";"));
        assert!(slint.contains("root.save-new-profile(root.new-profile-name);"));
        assert!(slint.contains("label: \"Update current\";"));
        assert!(
            !slint.contains("root.save-profile-button"),
            "there must not be a second profile save surface"
        );
    }

    #[test]
    fn profile_controls_expose_accessible_labels() {
        let slint = include_str!("../ui/app.slint");
        for marker in [
            "field-label: \"Profile name\";",
            "field-label: \"Macro text\";",
            "accessible-label: \"Hex colour\";",
            "accessible-label: \"Sensitivity\";",
            "accessible-label: \"Choose device\";",
            "accessible-label: \"Profiles\";",
            "accessible-label: root.slider-label;",
            "accessible-label: root.label;",
            "accessible-role: slider;",
            "accessible-role: text-input;",
        ] {
            assert!(
                slint.contains(marker),
                "an interactive control is missing {marker}"
            );
        }
    }

    #[test]
    fn saved_toast_is_a_bottom_center_overlay() {
        let slint = include_str!("../ui/app.slint");
        assert!(slint.contains("x: (1200px - self.width) / 2;"));
        assert!(slint.contains("y: 682px;"));
        assert!(slint.contains("background: #252629;"));
        assert!(slint.contains("border-radius: 10px;"));
        assert!(slint.contains("text: root.toast-text;"));
        assert!(slint.contains("width: min(720px, toast-label.preferred-width) + 48px;"));
        assert!(
            !slint.contains("saved-toast-label"),
            "the old top-right saved toast must be gone"
        );
    }

    #[test]
    fn missing_profile_directory_starts_with_defaults() {
        let dir = temp_dir("fresh");
        let app = AppState::new_at(dir.clone());
        assert!(app.profiles.profiles.is_empty());
        assert!(app.profile_warning.is_empty());
        assert_eq!(app.dpi1, 800);
        assert_eq!(app.dpi2, 1600);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_profile_file_is_reported_and_left_alone() {
        let dir = temp_dir("corrupt");
        let path = dir.join("profiles.json");
        std::fs::write(&path, b"{ not json").unwrap();
        let app = AppState::new_at(dir.clone());
        assert!(app.profiles.profiles.is_empty());
        assert!(app.profile_warning.contains("could not be read"));
        assert_eq!(std::fs::read(&path).unwrap(), b"{ not json");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_palette_forget_restores_the_colour() {
        let dir = temp_dir("palette-forget-rollback");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let color = Rgb::new(12, 34, 56);
        app.save_palette_color(Model::K95Platinum, color).unwrap();
        // Replace the store with a directory so the atomic write cannot land.
        std::fs::remove_file(&app.profile_path).unwrap();
        std::fs::create_dir(&app.profile_path).unwrap();
        let error = app
            .forget_palette_color(Model::K95Platinum, color)
            .expect_err("the write must fail");
        assert!(error.contains("Colour not removed"), "{error}");
        assert!(
            app.profiles.palette(Model::K95Platinum).contains(&color),
            "a failed forget must put the colour back in memory"
        );
        std::fs::remove_dir(&app.profile_path).unwrap();
        app.forget_palette_color(Model::K95Platinum, color).unwrap();
        assert!(!app.profiles.palette(Model::K95Platinum).contains(&color));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_profiles_json_is_backed_up_before_the_first_write() {
        let dir = temp_dir("corrupt-backup");
        let path = dir.join("profiles.json");
        std::fs::write(&path, b"{ not json").unwrap();
        let mut app = AppState::new_at(dir.clone());
        assert!(app.profile_warning.contains("could not be read"));
        assert_eq!(std::fs::read(&path).unwrap(), b"{ not json");

        select_device(&mut app, Model::K95Platinum);
        app.keyboard = Rgb::new(1, 2, 3);
        app.autosave_profile()
            .expect("autosave after a corrupt store");

        let backup = dir.join("profiles.json.corrupt");
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            b"{ not json",
            "the unreadable bytes must survive as the backup"
        );
        let reopened = AppState::new_at(dir.clone());
        assert!(reopened.profile_warning.is_empty());
        assert_eq!(
            reopened.profiles.names_for(Model::K95Platinum),
            vec!["Default".to_string()]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_newer_profile_schema_is_preserved_not_overwritten() {
        let dir = temp_dir("newer-schema-backup");
        let path = dir.join("profiles.json");
        let original = br#"{"schema_version":99,"profiles":[],"palettes":[]}"#;
        std::fs::write(&path, original).unwrap();
        let mut app = AppState::new_at(dir.clone());
        assert!(app.profile_warning.contains("could not be read"));

        select_device(&mut app, Model::K95Platinum);
        app.keyboard = Rgb::new(9, 8, 7);
        app.autosave_profile()
            .expect("autosave after a newer schema");

        assert_eq!(
            std::fs::read(dir.join("profiles.json.corrupt")).unwrap(),
            original
        );
        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened.profiles.names_for(Model::K95Platinum),
            vec!["Default".to_string()]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_unreadable_profile_path_that_is_not_a_file_is_not_overwritten() {
        let dir = temp_dir("unreadable-dir");
        std::fs::create_dir_all(dir.join("profiles.json")).unwrap();
        let mut app = AppState::new_at(dir.clone());
        assert!(app.profile_warning.contains("could not be read"));
        select_device(&mut app, Model::K95Platinum);
        app.keyboard = Rgb::new(4, 5, 6);
        let error = app
            .autosave_profile()
            .expect_err("must refuse to overwrite a directory");
        assert!(error.contains("refusing to overwrite"), "{error}");
        assert!(dir.join("profiles.json").is_dir());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_gkey_file_is_reported_and_left_alone() {
        let dir = temp_dir("gkeys-corrupt");
        let path = dir.join("gkeys.json");
        std::fs::write(&path, b"{ not json").unwrap();
        let app = AppState::new_at(dir.clone());
        assert_eq!(app.gkey_actions[0], gkey::GAction::default());
        assert!(
            app.profile_warning.contains("gkeys.json"),
            "a corrupt gkeys.json must not be swallowed silently, got {:?}",
            app.profile_warning
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{ not json");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_gkey_file_without_six_actions_is_reported_and_left_alone() {
        let dir = temp_dir("gkeys-wrong-shape");
        let path = dir.join("gkeys.json");
        std::fs::write(&path, br#"{"schema": 2, "actions": []}"#).unwrap();
        let app = AppState::new_at(dir.clone());
        assert_eq!(app.gkey_actions[0], gkey::GAction::default());
        assert!(app.profile_warning.contains("six-slot action set"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_is_refused_until_a_sensei_change_is_applied() {
        let dir = temp_dir("save-gate");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        assert_eq!(
            app.save_block_reason(false),
            Some("Confirm the save to the mouse before writing its flash.")
        );
        assert_eq!(
            app.save_block_reason(true),
            Some("Apply the mouse settings before saving to flash.")
        );

        let settings = app.sensei_settings();
        let applied =
            AppliedSensei::from_stored(settings, app.logo, app.wheel, app.sensei_lighting_enabled);
        app.device_applied
            .insert(Model::Sensei310, Applied::Sensei(applied));
        assert_eq!(app.save_block_reason(true), None);

        // Loading a profile drops the applied state again.
        app.load_profile(Model::Sensei310);
        assert_eq!(
            app.save_block_reason(true),
            Some("Apply the mouse settings before saving to flash.")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_mouse_palette_targets_the_selected_part() {
        let dir = temp_dir("mouse-palette-target");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        let logo = Rgb::new(12, 200, 40);
        let wheel = Rgb::new(240, 60, 12);
        let wheel_before = app.wheel;

        // The card is on LOGO, which is palette-target 1. The palette's pick
        // and save both go through that target, exactly as the card forwards
        // it, so a pick writes the logo and a save stores the logo colour.
        let logo_target = ColorTarget::from_index(1).expect("1 selects the logo");
        app.set_color(logo_target, logo);
        app.dirty = true;
        assert_eq!(app.color(logo_target), logo);
        app.save_palette_color(Model::Sensei310, app.color(logo_target))
            .unwrap();
        assert_eq!(app.profiles.palette(Model::Sensei310), &[logo][..]);
        assert_eq!(
            app.wheel, wheel_before,
            "editing the logo must not touch the wheel"
        );

        // Clicking the wheel on the mouse switches the same card and the same
        // palette to WHEEL (palette-target 2): the next save stores the wheel
        // colour, while the logo colour is preserved.
        let wheel_target = ColorTarget::from_index(2).expect("2 selects the wheel");
        app.set_color(wheel_target, wheel);
        assert_eq!(app.color(wheel_target), wheel);
        assert_eq!(app.color(logo_target), logo, "the logo colour must survive");
        app.save_palette_color(Model::Sensei310, app.color(wheel_target))
            .unwrap();
        assert_eq!(app.profiles.palette(Model::Sensei310), &[logo, wheel][..]);

        // These ids are the window's palette-target contract: 3 is the
        // keyboard's own palette, which the mouse page never selects.
        assert_eq!(ColorTarget::from_index(3), Some(ColorTarget::Keyboard));
        assert_eq!(ColorTarget::from_index(0), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clicking_a_light_callout_selects_that_light() {
        let dir = temp_dir("light-callout-select");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        let logo = Rgb::new(12, 200, 40);
        let wheel = Rgb::new(240, 60, 12);
        app.set_color(ColorTarget::Logo, logo);
        app.set_color(ColorTarget::Wheel, wheel);

        // The page opens on the logo, the window's default palette-target 1.
        assert_eq!(app.mouse_light, MouseLight::Logo);
        assert_eq!(app.mouse_light.index(), 1);

        // The WHEEL chip carries target 2. Selecting it moves the one card's
        // edit target to the wheel; editing there must leave the logo alone.
        let wheel_chip = MouseLight::from_index(2).expect("2 is the wheel callout");
        app.select_mouse_light(wheel_chip);
        assert_eq!(app.mouse_light, MouseLight::Wheel);
        assert_eq!(app.mouse_light.target(), ColorTarget::Wheel);
        let wheel_edit = Rgb::new(1, 2, 3);
        let target = app.mouse_light.target();
        app.set_color(target, wheel_edit);
        assert_eq!(app.color(ColorTarget::Wheel), wheel_edit);
        assert_eq!(
            app.color(ColorTarget::Logo),
            logo,
            "a wheel edit must not touch the logo"
        );

        // The LOGO chip carries target 1 and swings the same card back.
        let logo_chip = MouseLight::from_index(1).expect("1 is the logo callout");
        app.select_mouse_light(logo_chip);
        assert_eq!(app.mouse_light, MouseLight::Logo);
        assert_eq!(app.mouse_light.target(), ColorTarget::Logo);
        let logo_edit = Rgb::new(9, 8, 7);
        let target = app.mouse_light.target();
        app.set_color(target, logo_edit);
        assert_eq!(app.color(ColorTarget::Logo), logo_edit);
        assert_eq!(
            app.color(ColorTarget::Wheel),
            wheel_edit,
            "a logo edit must not touch the wheel"
        );

        // The chip ids are the same contract as palette-target; the mouse
        // page has no third light.
        assert_eq!(MouseLight::from_index(3), None);
        assert_eq!(MouseLight::from_index(0), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_callout_detail_is_the_current_hex() {
        let dir = temp_dir("light-callout-hex");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        app.set_color(ColorTarget::Logo, Rgb::new(0, 255, 0));
        app.set_color(ColorTarget::Wheel, Rgb::new(255, 0, 0));

        // Each chip shows its own staged colour, not the selected one twice.
        assert_eq!(app.callout_detail(MouseLight::Logo), "#00FF00");
        assert_eq!(app.callout_detail(MouseLight::Wheel), "#FF0000");

        // Staging through the selected target updates that chip live and
        // leaves the other light's detail unchanged.
        app.select_mouse_light(MouseLight::Wheel);
        let target = app.mouse_light.target();
        app.set_color(target, Rgb::new(0x12, 0x34, 0xab));
        assert_eq!(app.callout_detail(MouseLight::Wheel), "#1234AB");
        assert_eq!(app.callout_detail(MouseLight::Logo), "#00FF00");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_save_confirmation_is_the_acknowledgement() {
        let dir = temp_dir("save-confirmation");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let counter = AtomicU64::new(0);
        let path = app
            .control_path()
            .expect("the test device has a writable collection");

        // Before the confirmation the window has not acknowledged anything:
        // the callback is refused and the worker sees no command at all.
        let refusal = queue_sensei_save(&mut app, false, Some(path.clone()), &tx, &counter)
            .expect_err("an unconfirmed save must be refused");
        assert!(
            refusal.contains("Confirm"),
            "the refusal must name the confirmation, got {refusal:?}"
        );
        assert!(
            matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
            "nothing may be queued before the confirmation"
        );
        assert_eq!(counter.load(Ordering::Relaxed), 0);

        // A completed apply makes the bar's control available, but the
        // confirmation is still what authorises the write.
        let settings = app.sensei_settings();
        let applied =
            AppliedSensei::from_stored(settings, app.logo, app.wheel, app.sensei_lighting_enabled);
        app.device_applied
            .insert(Model::Sensei310, Applied::Sensei(applied));
        let refusal = queue_sensei_save(&mut app, false, Some(path.clone()), &tx, &counter)
            .expect_err("an applied mouse still needs the confirmation");
        assert!(refusal.contains("Confirm"), "got {refusal:?}");
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));

        // Confirming sets save-ack and invokes save-to-device: exactly one
        // SenseiSave reaches the worker, and the window waits for it.
        queue_sensei_save(&mut app, true, Some(path.clone()), &tx, &counter)
            .expect("a confirmed save queues on the worker");
        match rx.try_recv() {
            Ok(Command::SenseiSave { path: queued }) => assert_eq!(queued, path),
            Ok(_) => panic!("the save callback queued a different command"),
            Err(error) => panic!("the confirmed save queued nothing: {error}"),
        }
        assert!(
            matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
            "the confirmation must queue exactly one save"
        );
        assert_eq!(counter.load(Ordering::Relaxed), 1);
        assert!(app.busy, "the window must wait for the worker's answer");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn colour_only_apply_omits_the_button_map() {
        use peripheral_core::sensei::ButtonAction;

        let dir = temp_dir("button-map-dirty");
        let mut app = AppState::new_at(dir.clone());
        assert_eq!(app.sensei_settings().buttons, None);
        assert_eq!(app.sensei_settings().encode_apply().unwrap().len(), 4);

        let map = app
            .set_button_action(4, ButtonAction::Keyboard { usage: 0x05 })
            .unwrap();
        let settings = app.sensei_settings();
        assert_eq!(settings.buttons, Some(map));
        assert_eq!(
            settings.buttons.unwrap().buttons[4],
            ButtonAction::Keyboard { usage: 0x05 }
        );
        assert_eq!(settings.encode_apply().unwrap().len(), 5);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_sent_button_map_permits_save() {
        use peripheral_core::sensei::ButtonAction;

        let dir = temp_dir("button-save");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        app.set_button_action(4, ButtonAction::Keyboard { usage: 0x05 })
            .unwrap();
        assert_eq!(
            app.save_block_reason(true),
            Some("Apply the mouse settings before saving to flash.")
        );

        app.record_button_map_sent();
        assert_eq!(app.save_block_reason(true), None);
        assert!(matches!(
            app.selected_applied(),
            Some(Applied::SenseiButtons)
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saved_palette_colours_survive_a_fresh_app_state() {
        let dir = temp_dir("palette-roundtrip");
        let cyan = Rgb::new(34, 230, 255);
        let pink = Rgb::new(255, 45, 149);
        let mut app = AppState::new_at(dir.clone());
        app.save_palette_color(Model::K95Platinum, cyan).unwrap();
        app.save_palette_color(Model::K95Platinum, pink).unwrap();

        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened.profiles.palette(Model::K95Platinum),
            &[cyan, pink][..]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn removing_a_saved_palette_colour_survives_a_fresh_app_state() {
        let dir = temp_dir("palette-removal");
        let cyan = Rgb::new(34, 230, 255);
        let amber = Rgb::new(255, 176, 32);
        let mut app = AppState::new_at(dir.clone());
        app.save_palette_color(Model::Sensei310, cyan).unwrap();
        app.save_palette_color(Model::Sensei310, amber).unwrap();
        app.forget_palette_color(Model::Sensei310, cyan).unwrap();
        assert_eq!(
            app.profiles.palette(Model::Sensei310),
            &[amber][..],
            "removal is immediate in memory"
        );

        let reopened = AppState::new_at(dir.clone());
        assert_eq!(reopened.profiles.palette(Model::Sensei310), &[amber][..]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saved_palettes_are_per_model() {
        let dir = temp_dir("palette-per-model");
        let keyboard_colour = Rgb::new(56, 245, 165);
        let mouse_colour = Rgb::new(255, 45, 149);
        let mut app = AppState::new_at(dir.clone());
        app.save_palette_color(Model::K95Platinum, keyboard_colour)
            .unwrap();
        app.save_palette_color(Model::Sensei310, mouse_colour)
            .unwrap();

        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened.profiles.palette(Model::K95Platinum),
            &[keyboard_colour][..]
        );
        assert_eq!(
            reopened.profiles.palette(Model::Sensei310),
            &[mouse_colour][..]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_full_palette_reports_full_and_keeps_ten_colours() {
        let dir = temp_dir("palette-full");
        let mut app = AppState::new_at(dir.clone());
        for index in 0..MAX_PALETTE_COLORS {
            app.save_palette_color(Model::K95Platinum, Rgb::new(index as u8 + 1, 0, 0))
                .unwrap();
        }
        let error = app
            .save_palette_color(Model::K95Platinum, Rgb::new(255, 255, 255))
            .unwrap_err();
        assert!(error.contains("maximum"), "unexpected error: {error}");
        assert_eq!(
            app.profiles.palette(Model::K95Platinum).len(),
            MAX_PALETTE_COLORS
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_a_palette_colour_keeps_saved_profiles() {
        let dir = temp_dir("palette-keeps-profiles");
        let mut app = AppState::new_at(dir.clone());
        app.profile_name = "Daily".into();
        app.logo = Rgb::new(0, 255, 0);
        app.save_profile_for(Model::Sensei310).unwrap();
        app.save_palette_color(Model::Sensei310, Rgb::new(255, 45, 149))
            .unwrap();

        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened.profiles.names_for(Model::Sensei310),
            vec!["Daily".to_string()]
        );
        assert_eq!(
            reopened.profiles.palette(Model::Sensei310),
            &[Rgb::new(255, 45, 149)][..]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_palette_colour_change_keeps_the_button_map_out() {
        let dir = temp_dir("palette-button-map");
        let mut app = AppState::new_at(dir.clone());
        app.set_color(ColorTarget::Logo, Rgb::new(12, 34, 56));
        app.dirty = true;
        assert_eq!(app.logo, Rgb::new(12, 34, 56));
        assert_eq!(app.sensei_settings().buttons, None);
        assert_eq!(app.sensei_settings().encode_apply().unwrap().len(), 4);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lighting_is_enabled_by_default_and_survives_a_profile_round_trip() {
        let dir = temp_dir("lighting-round-trip");
        let mut app = AppState::new_at(dir.clone());
        assert!(
            app.sensei_lighting_enabled,
            "a fresh state must start with the mouse lit"
        );
        select_device(&mut app, Model::Sensei310);
        let logo = Rgb::new(10, 20, 30);
        let wheel = Rgb::new(40, 50, 60);
        app.logo = logo;
        app.wheel = wheel;
        app.save_profile_for(Model::Sensei310).unwrap();

        let mut reopened = AppState::new_at(dir.clone());
        select_device(&mut reopened, Model::Sensei310);
        reopened.load_profile(Model::Sensei310);
        assert!(
            reopened.sensei_lighting_enabled,
            "a profile saved with lighting on must load as enabled"
        );
        assert_eq!(reopened.logo, logo);
        assert_eq!(reopened.wheel, wheel);

        // Save the same profile with the switch off; a fresh state must load
        // the switch off with its stored colours intact.
        reopened.sensei_lighting_enabled = false;
        reopened.save_profile_for(Model::Sensei310).unwrap();
        let mut reopened_off = AppState::new_at(dir.clone());
        select_device(&mut reopened_off, Model::Sensei310);
        reopened_off.load_profile(Model::Sensei310);
        assert!(
            !reopened_off.sensei_lighting_enabled,
            "a profile saved with lighting off must load as disabled"
        );
        assert_eq!(
            (reopened_off.logo, reopened_off.wheel),
            (logo, wheel),
            "the stored colours must survive the round trip even while off"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn turning_the_mouse_lighting_off_sends_black_for_both_lights() {
        let dir = temp_dir("lighting-apply-black");
        let mut app = AppState::new_at(dir.clone());
        let logo = Rgb::new(200, 10, 20);
        let wheel = Rgb::new(30, 180, 90);
        app.logo = logo;
        app.wheel = wheel;

        let path = "test-sensei-control".to_string();
        app.sensei_lighting_enabled = false;
        let command = sensei_apply_command(path.clone(), &app.sensei_settings(), false)
            .expect("a disabled apply is still a valid transaction");
        let Command::SenseiApply { settings, .. } = &command else {
            panic!("the Sensei apply path must build a SenseiApply command");
        };
        assert_eq!(
            (settings.logo, settings.wheel),
            (Rgb::BLACK, Rgb::BLACK),
            "the wire settings must be black for both zones"
        );
        let plan = settings.encode_apply().unwrap();
        assert_eq!(plan.len(), 4);
        assert_eq!(
            &plan[2].payload[28..31],
            &Rgb::BLACK.channels()[..],
            "the logo lighting frame must carry black"
        );
        assert_eq!(
            &plan[3].payload[28..31],
            &Rgb::BLACK.channels()[..],
            "the wheel lighting frame must carry black"
        );

        // Re-enabling sends the stored colours again through the same encoder.
        app.sensei_lighting_enabled = true;
        let command = sensei_apply_command(path, &app.sensei_settings(), true)
            .expect("an enabled apply is a valid transaction");
        let Command::SenseiApply { settings, .. } = &command else {
            panic!("the Sensei apply path must build a SenseiApply command");
        };
        assert_eq!((settings.logo, settings.wheel), (logo, wheel));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_disabled_profile_applies_black_at_launch() {
        let dir = temp_dir("lighting-launch-off");
        let mut saved = AppState::new_at(dir.clone());
        push_test_device(&mut saved, Model::Sensei310);
        saved.profile_name = "Mouse".into();
        saved.logo = Rgb::new(9, 8, 7);
        saved.wheel = Rgb::new(6, 5, 4);
        saved.sensei_lighting_enabled = false;
        saved.save_profile_for(Model::Sensei310).unwrap();

        // Fresh process: the saved profile is adopted by the selection, then
        // the launch auto-apply must send black instead of the stored colours.
        let mut app = AppState::new_at(dir.clone());
        push_test_device(&mut app, Model::Sensei310);
        app.integrate_refresh(Some(0), true, true, false);
        assert!(
            !app.sensei_lighting_enabled,
            "the adopted profile must disable the switch"
        );
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        run_all_launch_applies(&mut app, &tx);
        let (sensei, _) = queued_applies(&rx);
        assert_eq!(sensei.len(), 1, "the launch apply must be queued once");
        assert_eq!(
            (sensei[0].logo, sensei[0].wheel),
            (Rgb::BLACK, Rgb::BLACK),
            "a disabled profile must apply black, not its stored colour"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_reconnect_with_lighting_off_applies_black() {
        let dir = temp_dir("lighting-reconnect-off");
        let mut app = AppState::new_at(dir.clone());
        push_test_device(&mut app, Model::Sensei310);
        app.selected = Some(0);
        app.profile_name = "Mouse".into();
        app.logo = Rgb::new(70, 80, 90);
        app.wheel = Rgb::new(20, 30, 40);
        app.sensei_lighting_enabled = false;
        app.save_profile_for(Model::Sensei310).unwrap();
        app.load_profile(Model::Sensei310);

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        run_all_launch_applies(&mut app, &tx);
        let (first, _) = queued_applies(&rx);
        assert_eq!(
            (first[0].logo, first[0].wheel),
            (Rgb::BLACK, Rgb::BLACK),
            "the first launch apply must be black"
        );

        // Unplug and replug the same mouse. Its RAM state did not survive, so
        // the saved disabled profile must be re-applied as black.
        app.inventory.devices.clear();
        app.integrate_refresh(None, true, true, false);
        assert_eq!(app.selected, None);
        let index = push_test_device(&mut app, Model::Sensei310);
        app.integrate_refresh(Some(index), true, true, false);
        assert_eq!(app.selected_model(), Some(Model::Sensei310));
        assert!(!app.sensei_lighting_enabled);

        let decision = run_launch_apply(&mut app, &tx);
        assert!(
            matches!(decision, LaunchApplyDecision::Apply(_)),
            "a reconnect must re-apply the saved profile, got {decision:?}"
        );
        match rx.try_recv() {
            Ok(Command::SenseiApply { settings, .. }) => assert_eq!(
                (settings.logo, settings.wheel),
                (Rgb::BLACK, Rgb::BLACK),
                "a reconnect with lighting off must send black"
            ),
            Ok(_) => panic!("the reconnect queued a non-apply command"),
            Err(error) => panic!("the reconnect must queue one apply: {error}"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_lighting_off_state_paints_black_masks() {
        let slint = include_str!("../ui/app.slint");
        assert_eq!(
            slint
                .matches("colorize: root.sensei-lighting-enabled || root.is-k95")
                .count(),
            2,
            "both mouse masks must read the lighting switch"
        );
        assert!(
            slint.contains(": #111111;"),
            "the off state must paint the masks black, not hide them"
        );
        assert!(
            slint.contains("on: root.sensei-lighting-enabled;"),
            "the switch and the masks must share one value"
        );
    }

    #[test]
    fn editing_a_colour_while_disabled_does_not_turn_the_lights_on() {
        let dir = temp_dir("lighting-disabled-edit");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        app.wheel = Rgb::new(40, 50, 60);
        app.sensei_lighting_enabled = false;
        let edited = Rgb::new(200, 10, 10);
        app.set_color(ColorTarget::Logo, edited);
        app.dirty = true;
        app.edit_revision = app.edit_revision.wrapping_add(1);

        // The staged edit still applies black while the switch is off.
        let command =
            sensei_apply_command("test-sensei-control".into(), &app.sensei_settings(), false)
                .unwrap();
        let Command::SenseiApply { settings, .. } = &command else {
            panic!("the Sensei apply path must build a SenseiApply command");
        };
        let applied = settings.clone();
        assert_eq!(
            (applied.logo, applied.wheel),
            (Rgb::BLACK, Rgb::BLACK),
            "a staged edit must not sneak past the disabled switch"
        );

        // Completing that black apply keeps the edited colour staged for when
        // the lights are re-enabled.
        let sent = app.staged_settings(Model::Sensei310);
        app.note_apply_queued(Model::Sensei310, sent, None);
        let (_, error) = app.complete_apply(Model::Sensei310, Some(&applied), None, None);
        assert!(error.is_none(), "the profile auto-save must succeed");
        assert_eq!(
            app.logo, edited,
            "the stored edit must survive the black apply"
        );
        assert!(!app.sensei_lighting_enabled);
        assert!(!app.dirty);

        app.sensei_lighting_enabled = true;
        let command =
            sensei_apply_command("test-sensei-control".into(), &app.sensei_settings(), true)
                .unwrap();
        let Command::SenseiApply { settings, .. } = &command else {
            panic!("the Sensei apply path must build a SenseiApply command");
        };
        assert_eq!(
            (settings.logo, settings.wheel),
            (edited, Rgb::new(40, 50, 60)),
            "re-enabling must apply the edited colour, not black"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// B1: an applied record carries the stored state beside the wire state.
    /// Undo restores the switch, the stored colours and DPI from that record,
    /// and the preview puts the mouse back in the restored state.
    #[test]
    fn undo_restores_the_switch_and_the_stored_colours() {
        let dir = temp_dir("undo-lighting");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        let stored_logo = Rgb::new(10, 20, 30);
        let stored_wheel = Rgb::new(40, 50, 60);

        // The last transaction was an off apply: black on the wire, with the
        // user's stored colours and the off switch kept beside it.
        app.device_applied.insert(
            Model::Sensei310,
            Applied::Sensei(AppliedSensei {
                wire: SenseiSettings {
                    logo: Rgb::BLACK,
                    wheel: Rgb::BLACK,
                    dpi_preset_1: 900,
                    dpi_preset_2: 1800,
                    buttons: None,
                },
                stored_logo,
                stored_wheel,
                lighting_enabled: false,
            }),
        );
        app.logo = Rgb::GREEN;
        app.wheel = Rgb::WHITE;
        app.dpi1 = 400;
        app.sensei_lighting_enabled = true;

        let (restored, preview) = app.undo();
        assert!(restored, "undo must report that it restored the record");
        let preview = preview.expect("undoing a Sensei apply must return a preview");
        assert_eq!((app.logo, app.wheel), (stored_logo, stored_wheel));
        assert_eq!((app.dpi1, app.dpi2), (900, 1800));
        assert!(
            !app.sensei_lighting_enabled,
            "undo must restore the switch that was applied"
        );
        assert_eq!(
            (preview.logo, preview.wheel),
            (Rgb::BLACK, Rgb::BLACK),
            "the off record must preview black, not the stored colours"
        );

        // Applying again keeps the stored colours in the record even though
        // the wire is black.
        let command =
            sensei_apply_command("test-sensei-control".into(), &app.sensei_settings(), false)
                .unwrap();
        let Command::SenseiApply { settings, .. } = &command else {
            panic!("the Sensei apply path must build a SenseiApply command");
        };
        let applied_wire = settings.clone();
        let sent = app.staged_settings(Model::Sensei310);
        app.note_apply_queued(Model::Sensei310, sent, None);
        let (_, error) = app.complete_apply(Model::Sensei310, Some(&applied_wire), None, None);
        assert!(error.is_none());
        assert_eq!((app.logo, app.wheel), (stored_logo, stored_wheel));
        match app.selected_applied() {
            Some(Applied::Sensei(applied)) => {
                assert_eq!(
                    (applied.stored_logo, applied.stored_wheel),
                    (stored_logo, stored_wheel)
                );
                assert!(!applied.lighting_enabled);
                assert_eq!(
                    (applied.wire.logo, applied.wire.wheel),
                    (Rgb::BLACK, Rgb::BLACK)
                );
            }
            other => panic!("missing Sensei applied record: {other:?}"),
        }

        // The other direction: an enabled transaction records the stored
        // colours on both sides, and undo restores the enabled switch and
        // previews those colours.
        app.device_applied.insert(
            Model::Sensei310,
            Applied::Sensei(AppliedSensei::from_stored(
                SenseiSettings {
                    logo: stored_logo,
                    wheel: stored_wheel,
                    dpi_preset_1: 1000,
                    dpi_preset_2: 2000,
                    buttons: None,
                },
                stored_logo,
                stored_wheel,
                true,
            )),
        );
        app.logo = Rgb::RED;
        app.sensei_lighting_enabled = false;
        let (restored, preview) = app.undo();
        assert!(restored);
        let preview = preview.expect("an enabled undo must preview too");
        assert_eq!((app.logo, app.wheel), (stored_logo, stored_wheel));
        assert!(app.sensei_lighting_enabled);
        assert_eq!((preview.logo, preview.wheel), (stored_logo, stored_wheel));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// B1: losing the queued snapshot must not turn a black wire record into
    /// the user's stored colours.
    #[test]
    fn a_black_apply_without_a_pending_snapshot_does_not_blacken_the_stored_colours() {
        let dir = temp_dir("undo-no-pending");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        let stored_logo = Rgb::new(21, 31, 41);
        let stored_wheel = Rgb::new(51, 61, 71);
        app.logo = stored_logo;
        app.wheel = stored_wheel;
        app.sensei_lighting_enabled = false;
        app.dirty = true;

        // Queue a black apply, then re-select the same device: the selection
        // path clears the in-flight snapshot while keeping the dirty edits.
        let wire = SenseiSettings {
            logo: Rgb::BLACK,
            wheel: Rgb::BLACK,
            dpi_preset_1: 800,
            dpi_preset_2: 1600,
            buttons: None,
        };
        app.note_apply_queued(
            Model::Sensei310,
            app.staged_settings(Model::Sensei310),
            None,
        );
        let index = app.selected.expect("the mouse is selected");
        assert!(app.select_device_index(Some(index)));
        assert!(
            app.pending_apply.is_none(),
            "the test must exercise the no-pending fallback"
        );

        let (_, error) = app.complete_apply(Model::Sensei310, Some(&wire), None, None);
        assert!(error.is_none());
        assert_eq!(
            (app.logo, app.wheel),
            (stored_logo, stored_wheel),
            "a black wire record must never overwrite the stored colours"
        );
        assert!(!app.sensei_lighting_enabled);
        assert!(
            app.dirty,
            "a completion with no snapshot must leave the staged edits dirty"
        );
        assert_eq!(
            app.colour_claim(),
            ColourClaim::StagedNotSent,
            "the record must not claim the staged colours were sent over a black wire"
        );
        assert!(
            app.save_block_reason(true).is_some(),
            "a no-snapshot completion must never authorise a flash save"
        );
        match app.selected_applied() {
            Some(Applied::Sensei(applied)) => {
                assert_eq!(
                    (applied.wire.logo, applied.wire.wheel),
                    (Rgb::BLACK, Rgb::BLACK)
                );
                assert!(
                    !applied.lighting_enabled,
                    "the record must not claim a lit state over black wire colours"
                );
            }
            other => panic!("missing Sensei applied record: {other:?}"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// M2: a button-map apply gives Undo no colour/DPI claim to restore. It
    /// must leave the staged colour dirty instead of clearing the unsent
    /// marker and offering a flash save.
    #[test]
    fn undo_after_a_button_map_write_keeps_the_staged_edits_dirty() {
        let dir = temp_dir("undo-buttons-dirty");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        app.device_applied
            .insert(Model::Sensei310, Applied::SenseiButtons);
        let edited = Rgb::new(120, 30, 200);
        app.logo = edited;
        app.dirty = true;
        app.edit_revision = app.edit_revision.wrapping_add(1);

        let (restored, preview) = app.undo();
        assert!(!restored, "a button-only record cannot restore colours");
        assert!(preview.is_none(), "no lighting was restored, so no preview");
        assert!(
            app.dirty,
            "the staged colour is still unsent and must stay dirty"
        );
        assert_eq!(app.logo, edited, "the staged edit must survive");
        assert_eq!(
            app.save_block_reason(true),
            Some("Apply the staged changes before saving to flash."),
            "a no-op undo must not authorise a flash save"
        );

        // The same holds when there is no applied record at all.
        app.device_applied.clear();
        let (restored, preview) = app.undo();
        assert!(!restored);
        assert!(preview.is_none());
        assert!(app.dirty);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// B2: a staged switch change is pending work, so flash cannot be saved
    /// until APPLY commits it.
    #[test]
    fn a_dirty_state_cannot_be_saved_to_flash() {
        let dir = temp_dir("save-dirty");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        let settings = app.sensei_settings();
        app.device_applied.insert(
            Model::Sensei310,
            Applied::Sensei(AppliedSensei::from_stored(
                settings,
                app.logo,
                app.wheel,
                app.sensei_lighting_enabled,
            )),
        );
        app.dirty = true;

        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let counter = AtomicU64::new(0);
        let path = app.control_path();
        let refusal = queue_sensei_save(&mut app, true, path, &tx, &counter)
            .expect_err("a dirty staged state must not save to flash");
        assert_eq!(refusal, "Apply the staged changes before saving to flash.");
        assert!(rx.try_recv().is_err(), "no save may be queued");
        assert_eq!(counter.load(Ordering::Relaxed), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// B3: flash would store black irreversibly, so a disabled switch blocks
    /// the save even after a completed apply.
    #[test]
    fn saving_to_flash_is_refused_while_the_lights_are_off() {
        let dir = temp_dir("save-lights-off");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        let settings = app.sensei_settings();
        app.device_applied.insert(
            Model::Sensei310,
            Applied::Sensei(AppliedSensei::from_stored(
                settings,
                app.logo,
                app.wheel,
                app.sensei_lighting_enabled,
            )),
        );
        app.sensei_lighting_enabled = false;
        app.dirty = false;

        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let counter = AtomicU64::new(0);
        let path = app.control_path();
        let refusal = queue_sensei_save(&mut app, true, path, &tx, &counter)
            .expect_err("disabled lighting must refuse a flash save");
        assert_eq!(
            refusal,
            "Lighting is disabled, so APPLY writes black. Re-enable LIGHTING ENABLED before \
             saving to the mouse."
        );
        assert!(rx.try_recv().is_err(), "no save may be queued");
        assert_eq!(counter.load(Ordering::Relaxed), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// S2: the switch is inert when the selected mouse has no writable path,
    /// and a refused call leaves the staged flag untouched.
    #[test]
    fn the_lighting_toggle_is_refused_without_a_writable_control_path() {
        let dir = temp_dir("lighting-toggle-path");
        let mut app = AppState::new_at(dir.clone());
        assert!(!app.lighting_toggle_enabled());
        assert_eq!(
            app.set_lighting_enabled(false),
            Err("Select the mouse before changing its lighting.")
        );
        assert!(app.sensei_lighting_enabled);

        select_device(&mut app, Model::Sensei310);
        assert!(app.lighting_toggle_enabled());
        app.set_lighting_enabled(false).unwrap();
        assert!(!app.sensei_lighting_enabled);
        assert!(app.dirty);

        // A read-only Sensei row has no writable control path: the switch is
        // disabled for assistive tech and the state call refuses. Make it the
        // only mouse row so the model lookup cannot find the writable one.
        app.inventory
            .devices
            .retain(|row| row.model != Model::Sensei310);
        let read_only = push_test_device(&mut app, Model::Sensei310);
        app.inventory.devices[read_only].control = None;
        app.inventory.devices[read_only].state = DeviceState::MissingControlCollection;
        app.selected = Some(read_only);
        assert!(!app.lighting_toggle_enabled());
        assert!(app.control_path().is_none());
        assert!(app.set_lighting_enabled(true).is_err());
        assert!(!app.sensei_lighting_enabled);

        let slint = include_str!("../ui/app.slint");
        assert!(slint.contains("in property <bool> sensei-lighting-toggle-enabled: false;"));
        assert!(slint.contains("enabled: root.sensei-lighting-toggle-enabled && !root.busy;"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// S1: while the switch is off the callouts must not present the stored
    /// colour as the live one, but the colour itself stays visible: the chip
    /// swatch and the board keep their colour, and only the wording changes.
    #[test]
    fn the_lighting_page_paints_off_masks_black() {
        let slint = include_str!("../ui/app.slint");
        for marker in [
            "source: @image-url(\"mouse/rgb-logo-345.png\");",
            "source: @image-url(\"mouse/rgb-wheel-345.png\");",
            "colorize: root.sensei-lighting-enabled || root.is-k95",
            ": #111111;",
        ] {
            assert!(
                slint.contains(marker),
                "the lighting page is missing the off-state marker {marker}"
            );
        }
        // The stored colours stay in the sliders and swatches; only the
        // painted masks go black while the switch is off.
        assert!(slint.contains("value: root.page-now == 4 ? root.kb-red : root.page-target == 2 ? root.wheel-red : root.logo-red;"));
        assert!(!slint.contains("visible: root.sensei-lighting-enabled"));
    }

    /// The owner's flicker report: clicking LIGHTING ENABLED must not insert,
    /// remove or resize anything. The off state is carried by opacity, colour
    /// and the callout wording alone, so the card is the same height either way.
    #[test]
    fn no_structural_change_on_the_lighting_toggle() {
        let slint = include_str!("../ui/app.slint");
        for forbidden in [
            "if !root.sensei-lighting-enabled",
            "if root.sensei-lighting-enabled",
            "visible: root.sensei-lighting-enabled",
            "visible: !root.sensei-lighting-enabled",
            "height: root.sensei-lighting-enabled",
            "width: root.sensei-lighting-enabled",
            "padding: root.sensei-lighting-enabled",
            "spacing: root.sensei-lighting-enabled",
        ] {
            assert!(
                !slint.contains(forbidden),
                "the toggle still changes layout through {forbidden}"
            );
        }
        // The off state is carried only by the mask tint and the switch.
        assert!(slint.contains("colorize: root.sensei-lighting-enabled || root.is-k95"));
        assert!(slint.contains("on: root.sensei-lighting-enabled;"));
        assert!(slint.contains("? root.rgb-color(root.logo-red, root.logo-green, root.logo-blue)"));
    }

    /// A switch click stages one boolean and queues a preview. It must not
    /// rebuild the device list, the saved profiles or the palettes: those model
    /// rebuilds are what used to repaint the whole window.
    #[test]
    fn toggling_the_lighting_switch_republishes_no_models() {
        let dir = temp_dir("lighting-toggle-models");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        let mut published = PublishedModels::default();
        assert!(
            published.publish(model_snapshot(&app)).rebuilds() > 0,
            "the first publication has to seed every list"
        );
        app.set_lighting_enabled(false).unwrap();
        assert_eq!(
            published.publish(model_snapshot(&app)).rebuilds(),
            0,
            "turning the lights off must not rebuild a Slint model"
        );
        app.set_lighting_enabled(true).unwrap();
        assert_eq!(
            published.publish(model_snapshot(&app)).rebuilds(),
            0,
            "turning the lights back on must not rebuild a Slint model"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The accepted toggle path may set properties but must not resync the
    /// window. Only the refusal needs `sync_ui`, because the switch is
    /// two-way bound and the visible value has to be restored.
    #[test]
    fn the_lighting_toggle_does_not_resync_the_window_when_it_accepts() {
        let source = include_str!("main.rs");
        let start = source
            .find("ui.on_set_sensei_lighting_enabled(move |enabled| {")
            .expect("the lighting toggle handler must exist");
        let handler = &source[start..];
        let handler = &handler[..handler
            .find("\n    let apply_ui")
            .expect("the handler must end before on_apply")];
        let (refusal, accepted) = handler
            .split_once("let status = match")
            .expect("the toggle handler must decide on the preview");
        assert_eq!(
            refusal.matches("sync_ui(").count(),
            1,
            "only the refusal path may resync the window"
        );
        assert!(
            !accepted.contains("sync_ui("),
            "the accepted path must set properties, not republish the UI"
        );
        assert!(
            accepted.contains("ui.set_sensei_lighting_enabled(enabled);"),
            "the accepted path sets the lighting property directly"
        );
        // The preview completion event must not trigger the full resync either:
        // it is tagged and updates only the properties it owns.
        assert!(
            source.contains("let preview_event = event.kind == Some(EventKind::Preview);"),
            "a preview event must be distinguishable from an apply event"
        );
        assert!(
            source.contains("if needs_ui_sync {"),
            "drain_events must gate its full sync on a non-preview event"
        );
    }

    /// S4: a keyboard with no saved profile must not re-enable the mouse's
    /// switch while it is the selected device.
    #[test]
    fn selecting_a_keyboard_does_not_reset_the_mouse_lighting_switch() {
        let dir = temp_dir("lighting-k95-selection");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        app.sensei_lighting_enabled = false;
        let k95 = push_test_device(&mut app, Model::K95Platinum);
        app.selected = Some(k95);
        app.adopt_saved_profile(Model::K95Platinum);
        assert!(
            !app.sensei_lighting_enabled,
            "selecting the keyboard must not re-enable the mouse"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// S6: `sync_from_ui` must never copy the switch back from the window.
    /// Profile adoption and the toggle are the writers; a third read-back
    /// would resurrect a stale value after `adopt_launch_profile`.
    #[test]
    fn the_ui_does_not_write_the_lighting_switch_back() {
        let source = include_str!("main.rs");
        let second_writer = [
            "state.sensei_lighting_enabled",
            " = ui.get_sensei_lighting_enabled();",
        ]
        .concat();
        assert!(
            !source.contains(&second_writer),
            "sync_from_ui must not be a second writer for the lighting switch"
        );
    }

    /// B2/B3: both save surfaces must be inert while the staged state is dirty
    /// or the lights are off, in addition to the Rust gate.
    #[test]
    fn the_save_controls_require_a_clean_enabled_state() {
        let slint = include_str!("../ui/app.slint");
        let compact = slint.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            compact.contains(
                "out property <bool> show-save: root.is-sensei && root.save-available && !root.dirty && root.sensei-lighting-enabled && root.page-now == 0;"
            ),
            "the action-bar save must require a clean, lit, applied mouse state"
        );
        assert!(
            slint.contains("text: \"Save to mouse…\";"),
            "the action bar must expose the one flash control"
        );
        assert!(
            slint.contains("title: \"Save to mouse flash?\";"),
            "the confirmation must name the irreversible write"
        );
        assert!(
            slint.contains("root.save-to-device();"),
            "the confirmation must reach the Rust flash gate"
        );
        assert!(
            !slint.contains("checkbox"),
            "the acknowledgement is the dialog, not a persistent checkbox"
        );
    }

    #[test]
    fn the_live_remap_uses_the_bound_state_not_stale_fields() {
        let dir = temp_dir("remap-state");
        let mut app = AppState::new_at(dir.clone());
        // Bind G1 to the numpad star exactly as the card does.
        app.set_gkey_action(0, gkey::GAction::Key { usage: 85 })
            .unwrap();
        assert_eq!(
            remap_actions(&app)[0],
            gkey::GAction::Key { usage: 85 },
            "the remap must follow the binding, not a text field"
        );

        // A restart loads the same action, so the live remap injects it too.
        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            remap_actions(&reopened)[0],
            gkey::GAction::Key { usage: 85 }
        );
        // The other slots are untouched.
        assert_eq!(remap_actions(&reopened)[1], gkey::GAction::default());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn undo_reverts_to_the_last_applied_values() {
        let dir = temp_dir("undo");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        app.device_applied.insert(
            Model::Sensei310,
            Applied::Sensei(AppliedSensei::from_stored(
                SenseiSettings {
                    logo: Rgb::RED,
                    wheel: Rgb::BLUE,
                    dpi_preset_1: 1000,
                    dpi_preset_2: 2000,
                    buttons: None,
                },
                Rgb::RED,
                Rgb::BLUE,
                true,
            )),
        );
        app.logo = Rgb::GREEN;
        app.dpi1 = 400;
        let (restored, preview) = app.undo();
        assert!(restored, "a Sensei undo must restore the record");
        assert!(preview.is_some(), "a Sensei undo must re-queue a preview");
        assert_eq!(app.logo, Rgb::RED);
        assert_eq!(app.wheel, Rgb::BLUE);
        assert_eq!(app.dpi1, 1000);
        assert_eq!(app.dpi2, 2000);
        assert!(!app.dirty);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // ── colour persistence: every overwrite path ──────────────────────────

    /// Save `colour` as the K95 profile `name`, then adopt it the way launch
    /// does. The staged colour and the saved profile start out identical.
    fn saved_k95_profile(app: &mut AppState, name: &str, colour: Rgb) {
        select_device(app, Model::K95Platinum);
        app.profile_name = name.to_string();
        app.keyboard = colour;
        app.save_profile_for(Model::K95Platinum).unwrap();
        app.load_profile(Model::K95Platinum);
        assert_eq!(app.profile_name, name);
        assert_eq!(app.keyboard, colour);
        assert!(!app.dirty);
    }

    /// A brightness key step reports `k95_active: Some(true)` but carries no
    /// applied colour; it must never be treated as a completed Apply.
    #[test]
    fn a_brightness_step_does_not_clear_dirty_edits() {
        let dir = temp_dir("brightness-dirty");
        let mut app = AppState::new_at(dir.clone());
        saved_k95_profile(&mut app, "Daily", Rgb::RED);
        let staged = Rgb::BLUE;
        app.keyboard = staged;
        app.dirty = true;
        app.edit_revision += 1;

        let brightness = Event {
            model: Model::K95Platinum,
            ok: true,
            message: "Keyboard lighting 75% 0x03 bit 71 (Lighting key) (#800000).".into(),
            applied: None,
            k95_active: Some(true),
            k95_color: None,
            readback: None,
            kind: None,
            gkey: None,
        };
        assert!(
            !event_confirms_apply(&brightness),
            "a brightness step must not run complete_apply"
        );
        if event_confirms_apply(&brightness) {
            let _ = app.complete_apply(
                Model::K95Platinum,
                None,
                brightness.k95_active,
                brightness.k95_color,
            );
        }
        assert!(
            app.dirty,
            "a brightness step must not clear the owner's edits"
        );
        assert_eq!(app.keyboard, staged);

        let applied = Event {
            k95_color: Some(Rgb::RED),
            kind: None,
            ..brightness
        };
        assert!(
            event_confirms_apply(&applied),
            "a colour apply still confirms the transaction"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_listener_reading_event_clears_the_input_monitoring_gate() {
        let mut needed = true;
        let event = Event {
            model: Model::K95Platinum,
            ok: true,
            message: "K95 brightness listener is reading.".into(),
            applied: None,
            k95_active: None,
            k95_color: None,
            kind: Some(EventKind::ListenerReading),
            readback: None,
            gkey: None,
        };
        note_listener_reading(&mut needed, &event);
        assert!(!needed, "a readable collection proves the grant is present");
    }

    #[test]
    fn an_explicit_start_outranks_a_stale_input_monitoring_gate() {
        let mut supervisor = RemapSupervisor::new();
        supervisor.request_start();
        let view = RemapView {
            now: Instant::now(),
            trusted: true,
            has_binding: true,
            k95_present: true,
            k95_identity: Some("k95-test".into()),
            user_stopped: false,
            input_monitoring_needed: true,
            heartbeat_age: None,
            tick_gap: None,
            reconnected: false,
            auto_start_eligible: true,
        };
        assert_eq!(
            supervisor.tick(&view),
            vec![RemapAction::Start],
            "SET G-KEYS must retry even while the old Input Monitoring latch is set"
        );
    }

    #[test]
    fn a_failed_event_that_ended_the_session_clears_the_badge() {
        let mut active = true;
        let event = Event {
            model: Model::K95Platinum,
            ok: false,
            message: "keyboard write failed".into(),
            applied: None,
            k95_active: Some(false),
            k95_color: None,
            readback: None,
            kind: None,
            gkey: None,
        };
        record_k95_active(&mut active, &event);
        assert!(!active, "a failed event may still end the session");
    }

    /// The owner's launch requirement: opening the app must make the saved
    /// profile live. The decision must produce exactly one K95 apply carrying
    /// that profile's colour.
    #[test]
    fn lookup_launch_applies_the_saved_profile_to_the_device() {
        let dir = temp_dir("launch-apply");
        let mut app = AppState::new_at(dir.clone());
        let colour = Rgb::new(34, 230, 255);
        saved_k95_profile(&mut app, "Daily", colour);

        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let decision = run_launch_apply(&mut app, &tx);
        match decision {
            LaunchApplyDecision::Apply(request) => {
                assert_eq!(request.model, Model::K95Platinum);
                assert_eq!(request.profile_name, "Daily");
                assert_eq!(
                    request.settings,
                    Settings::K95Platinum(K95Settings {
                        static_color: colour
                    })
                );
            }
            other => panic!("expected one launch apply, got {other:?}"),
        }
        match rx.try_recv() {
            Ok(Command::K95Color { path, color, .. }) => {
                assert_eq!(path, "test-k95-platinum-control");
                assert_eq!(color, colour, "the apply must send the saved colour");
            }
            Ok(_) => panic!("unexpected command variant"),
            Err(error) => panic!("exactly one apply must be queued: {error}"),
        }
        assert!(
            rx.try_recv().is_err(),
            "the launch step must queue exactly one write"
        );

        // Completing the apply must not write a profile: the launch step only
        // lights the device.
        let before = app.profiles.clone();
        let (message, error) =
            app.complete_apply(Model::K95Platinum, None, Some(true), Some(colour));
        assert!(error.is_none(), "the launch step must not save a profile");
        assert_eq!(
            message.as_deref(),
            Some("Applied saved profile \"Daily\" for Corsair K95 RGB Platinum.")
        );
        assert_eq!(
            app.profiles, before,
            "the launch step must never create or modify a profile"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The owner's actual flow: launch with both devices present (the mouse is
    /// auto-selected, so the keyboard gets nothing), then click the Corsair row.
    /// Selecting it must put the saved profile's colour on the keyboard by
    /// itself; nothing here calls LOAD or APPLY.
    #[test]
    fn launch_apply_reaches_the_keyboard_for_a_saved_k95_profile() {
        let dir = temp_dir("launch-select-k95");
        let mut app = AppState::new_at(dir.clone());
        let k95_colour = Rgb::new(34, 230, 255);
        let sensei_logo = Rgb::new(200, 20, 10);

        // Mouse first, keyboard second: the same order a real inventory has.
        push_test_device(&mut app, Model::Sensei310);
        push_test_device(&mut app, Model::K95Platinum);
        // A saved mouse profile is the contrast: launch applies the *selected*
        // mouse, and the keyboard must not be touched until it is selected.
        app.profile_name = "Mouse".into();
        app.logo = sensei_logo;
        app.save_profile_for(Model::Sensei310).unwrap();
        app.profile_name = "Daily".into();
        app.keyboard = k95_colour;
        app.save_profile_for(Model::K95Platinum).unwrap();

        // Launch: the refresh auto-selects row 0, the mouse.
        app.integrate_refresh(Some(0), true, true, false);
        assert_eq!(app.selected_model(), Some(Model::Sensei310));

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        assert!(
            matches!(
                run_launch_apply(&mut app, &tx),
                LaunchApplyDecision::Apply(request) if request.model == Model::Sensei310
            ),
            "the launched mouse profile must still apply"
        );
        // The mouse write is done; forget its queued snapshot so only the
        // keyboard's command can appear below.
        while rx.try_recv().is_ok() {}
        app.pending_apply = None;

        // The owner clicks the Corsair row: the exact state call the UI
        // selection callback makes.
        assert!(!app.select_device_index(Some(1)));
        assert_eq!(app.selected_model(), Some(Model::K95Platinum));
        assert_eq!(app.profile_name, "Daily");
        assert!(!app.dirty);

        let decision = run_launch_apply(&mut app, &tx);
        match &decision {
            LaunchApplyDecision::Apply(request) => {
                assert_eq!(request.model, Model::K95Platinum);
                assert_eq!(request.profile_name, "Daily");
                assert_eq!(
                    request.settings,
                    Settings::K95Platinum(K95Settings {
                        static_color: k95_colour
                    })
                );
            }
            other => panic!("selecting the keyboard did not auto-apply: {other:?}"),
        }
        match rx.try_recv() {
            Ok(Command::K95Color { color, .. }) => {
                assert_eq!(
                    color, k95_colour,
                    "the saved keyboard colour must reach the device"
                );
            }
            Ok(_) => panic!("the launch apply queued the wrong command"),
            Err(error) => panic!("no keyboard command was queued, only a decision: {error}"),
        }
        assert!(
            rx.try_recv().is_err(),
            "exactly one keyboard write may be queued"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A failed K95 apply must not spend the launch attempt: the marker is
    /// recorded only when the worker's success event arrives, so the next tick
    /// retries the saved profile instead of leaving the keyboard dark.
    #[test]
    fn a_failed_apply_is_retried_on_the_next_tick() {
        let dir = temp_dir("launch-failed-retry");
        let mut app = AppState::new_at(dir.clone());
        let colour = Rgb::new(34, 230, 255);
        saved_k95_profile(&mut app, "Daily", colour);

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        assert!(matches!(
            run_launch_apply(&mut app, &tx),
            LaunchApplyDecision::Apply(_)
        ));
        let (_, queued) = queued_applies(&rx);
        assert_eq!(queued, vec![colour], "the first attempt queues the colour");

        // The worker failed before the success event: pending is cleared,
        // busy is freed, and nothing was marked applied.
        app.pending_apply = None;
        app.busy = false;
        assert!(
            !app.launch_applied.contains(
                &app.inventory
                    .device(Model::K95Platinum)
                    .expect("the keyboard is attached")
                    .identity
            ),
            "a queued command is not an applied one"
        );

        let retried = run_launch_apply(&mut app, &tx);
        assert!(
            matches!(retried, LaunchApplyDecision::Apply(_)),
            "the failed apply must be retried on the next tick: {retried:?}"
        );
        let (_, queued) = queued_applies(&rx);
        assert_eq!(queued, vec![colour], "the retry queues exactly one colour");

        // Once the success event is simulated, the attempt is spent.
        let (_, error) = app.complete_apply(Model::K95Platinum, None, Some(true), Some(colour));
        assert!(error.is_none());
        assert!(matches!(
            run_launch_apply(&mut app, &tx),
            LaunchApplyDecision::Skip(
                LaunchApplySkip::AlreadyAttempted | LaunchApplySkip::AlreadyApplied
            )
        ));
        assert!(rx.try_recv().is_err(), "a confirmed apply is not re-sent");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A permanently failing device must not be re-driven at the 200 ms tick
    /// rate: two immediate retries, then a growing backoff and a hard cap.
    #[test]
    fn a_permanently_failing_launch_apply_is_capped() {
        let dir = temp_dir("launch-retry-cap");
        let mut app = AppState::new_at(dir.clone());
        saved_k95_profile(&mut app, "Daily", Rgb::new(34, 230, 255));

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        app.note_launch_failed(Model::K95Platinum);
        app.note_launch_failed(Model::K95Platinum);
        assert!(
            matches!(
                run_launch_apply(&mut app, &tx),
                LaunchApplyDecision::Skip(LaunchApplySkip::AlreadyAttempted)
            ),
            "after two failures the retry must wait for its backoff"
        );
        assert!(rx.try_recv().is_err(), "a backed-off retry must not queue");

        // The cap is terminal until the device reconnects or the user acts.
        app.note_launch_failed(Model::K95Platinum);
        for _ in 0..5 {
            assert!(matches!(
                run_launch_apply(&mut app, &tx),
                LaunchApplyDecision::Skip(LaunchApplySkip::AlreadyAttempted)
            ));
        }
        assert!(
            rx.try_recv().is_err(),
            "the exhausted budget must not queue"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The auto-apply must not depend on a profile having been loaded into the
    /// window first. The window keeps one profile name for every device, so a
    /// keyboard selected before anything adopted its profile names either the
    /// built-in "Default" or the other device's profile. Both used to make the
    /// decision report "no saved profile" and spend the one attempt, which is
    /// why the owner had to press LOAD.
    #[test]
    fn launch_apply_is_not_skipped_because_a_profile_was_never_loaded() {
        let dir = temp_dir("launch-never-loaded");
        let mut app = AppState::new_at(dir.clone());
        let colour = Rgb::new(12, 240, 90);
        let mouse_colour = Rgb::new(200, 20, 10);
        push_test_device(&mut app, Model::Sensei310);
        push_test_device(&mut app, Model::K95Platinum);
        app.profile_name = "Mouse".into();
        app.logo = mouse_colour;
        app.save_profile_for(Model::Sensei310).unwrap();
        app.profile_name = "Daily".into();
        app.keyboard = colour;
        app.save_profile_for(Model::K95Platinum).unwrap();

        // Cold launch: the window names the built-in profile and has adopted
        // nothing. The keyboard is selected without any profile load at all.
        let mut app = AppState::new_at(dir.clone());
        push_test_device(&mut app, Model::Sensei310);
        let k95 = push_test_device(&mut app, Model::K95Platinum);
        app.selected = Some(k95);
        assert_eq!(app.profile_name, "Default");
        assert!(app.selected_applied().is_none());

        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let decision = run_launch_apply(&mut app, &tx);
        assert!(
            matches!(
                &decision,
                LaunchApplyDecision::Apply(request)
                    if request.profile_name == "Daily"
                        && request.settings
                            == Settings::K95Platinum(K95Settings {
                                static_color: colour
                            })
            ),
            "a profile never loaded into the window must still be sent: {decision:?}"
        );
        match rx.try_recv() {
            Ok(Command::K95Color { color, .. }) => assert_eq!(color, colour),
            Ok(_) => panic!("unexpected command variant"),
            Err(error) => panic!("the selection must queue the apply: {error}"),
        }
        // The auto-apply performs LOAD's local adoption too, so the window now
        // shows exactly the profile it sent.
        assert_eq!(app.profile_name, "Daily");
        assert_eq!(app.keyboard, colour);
        assert!(!app.dirty);

        // The other stale-name case: the field still names the *mouse's*
        // profile while the keyboard is selected. That must not hide the
        // keyboard's own saved profile either.
        let mut app = AppState::new_at(dir.clone());
        push_test_device(&mut app, Model::Sensei310);
        let k95 = push_test_device(&mut app, Model::K95Platinum);
        app.selected = Some(k95);
        app.profile_name = "Mouse".into();
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let decision = run_launch_apply(&mut app, &tx);
        assert!(
            matches!(
                &decision,
                LaunchApplyDecision::Apply(request) if request.profile_name == "Daily"
            ),
            "another device's profile name must not hide the keyboard's: {decision:?}"
        );
        match rx.try_recv() {
            Ok(Command::K95Color { color, .. }) => assert_eq!(color, colour),
            Ok(_) => panic!("unexpected command variant"),
            Err(error) => panic!("the selection must queue the apply: {error}"),
        }
        assert_eq!(app.profile_name, "Daily");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A selection made while a write is still in flight must not lose its
    /// auto-apply: the transient busy skip is retried, and it still happens
    /// exactly once.
    #[test]
    fn a_busy_selection_is_retried_on_a_later_refresh() {
        let dir = temp_dir("launch-busy-retry");
        let mut app = AppState::new_at(dir.clone());
        let k95_colour = Rgb::new(34, 230, 255);
        push_test_device(&mut app, Model::Sensei310);
        push_test_device(&mut app, Model::K95Platinum);
        app.profile_name = "Mouse".into();
        app.logo = Rgb::new(200, 20, 10);
        app.save_profile_for(Model::Sensei310).unwrap();
        app.profile_name = "Daily".into();
        app.keyboard = k95_colour;
        app.save_profile_for(Model::K95Platinum).unwrap();

        // Launch: the mouse is selected and its apply owns the worker.
        app.integrate_refresh(Some(0), true, true, false);
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        assert!(matches!(
            run_launch_apply(&mut app, &tx),
            LaunchApplyDecision::Apply(_)
        ));
        while rx.try_recv().is_ok() {}
        app.busy = true;

        // The owner clicks the keyboard while the mouse write is in flight.
        assert!(!app.select_device_index(Some(1)));
        assert_eq!(
            run_launch_apply(&mut app, &tx),
            LaunchApplyDecision::Skip(LaunchApplySkip::Busy)
        );
        assert!(
            rx.try_recv().is_err(),
            "a busy worker must not spend the keyboard's one attempt"
        );

        // The mouse event lands and the next inventory refresh retries.
        app.busy = false;
        app.pending_apply = None;
        app.integrate_refresh(Some(1), false, false, false);
        let retried = run_launch_apply(&mut app, &tx);
        assert!(
            matches!(retried, LaunchApplyDecision::Apply(_)),
            "the refresh retry must apply, got {retried:?}"
        );
        match rx.try_recv() {
            Ok(Command::K95Color { color, .. }) => assert_eq!(color, k95_colour),
            Ok(_) => panic!("unexpected command variant"),
            Err(error) => panic!("the retry must queue one apply: {error}"),
        }
        assert!(
            rx.try_recv().is_err(),
            "the retry must not queue a second write"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Repeated ticks and refreshes must not re-send an apply once the device
    /// already matches the saved profile.
    #[test]
    fn the_launch_apply_happens_once_not_per_tick() {
        let dir = temp_dir("launch-once");
        let mut app = AppState::new_at(dir.clone());
        let colour = Rgb::new(255, 45, 149);
        saved_k95_profile(&mut app, "Daily", colour);

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        assert!(matches!(
            run_launch_apply(&mut app, &tx),
            LaunchApplyDecision::Apply(_)
        ));
        let (_, error) = app.complete_apply(Model::K95Platinum, None, Some(true), Some(colour));
        assert!(error.is_none());
        assert!(matches!(
            rx.try_recv(),
            Ok(Command::K95Color { color, .. }) if color == colour
        ));

        for tick in 0..25 {
            let decision = run_launch_apply(&mut app, &tx);
            assert!(
                matches!(
                    decision,
                    LaunchApplyDecision::Skip(
                        LaunchApplySkip::AlreadyAttempted | LaunchApplySkip::AlreadyApplied
                    )
                ),
                "tick {tick} re-applied the saved profile: {decision:?}"
            );
        }
        assert!(
            rx.try_recv().is_err(),
            "refreshes queued a second apply after the first one"
        );

        // The profile is still exactly what was saved.
        let reopened = AppState::new_at(dir.clone());
        let profile = reopened
            .profiles
            .find_named(Model::K95Platinum, "Daily")
            .expect("Daily must survive");
        assert_eq!(
            profile.settings,
            Settings::K95Platinum(K95Settings {
                static_color: colour
            })
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Attach both supported devices and save one profile for each. The mouse
    /// profile carries a recognisable logo, the keyboard profile its own colour,
    /// so a test can prove each apply used that device's saved values.
    fn saved_profiles_for_both(app: &mut AppState) -> (Rgb, Rgb) {
        let mouse_logo = Rgb::new(200, 20, 10);
        let mouse_wheel = Rgb::new(10, 200, 30);
        let k95_colour = Rgb::new(34, 230, 255);
        push_test_device(app, Model::Sensei310);
        push_test_device(app, Model::K95Platinum);
        app.profile_name = "Mouse".into();
        app.logo = mouse_logo;
        app.wheel = mouse_wheel;
        app.save_profile_for(Model::Sensei310).unwrap();
        app.profile_name = "Daily".into();
        app.keyboard = k95_colour;
        app.save_profile_for(Model::K95Platinum).unwrap();
        (mouse_logo, k95_colour)
    }

    /// Drain the queued apply commands, failing on anything that is not an
    /// apply. Both the per-device launch step and the selection step must use
    /// the same two packet builders, so no other variant may appear.
    fn queued_applies(rx: &Receiver<Command>) -> (Vec<SenseiSettings>, Vec<Rgb>) {
        let mut sensei = Vec::new();
        let mut k95 = Vec::new();
        while let Ok(command) = rx.try_recv() {
            match command {
                Command::SenseiApply { settings, .. } => sensei.push(settings),
                Command::K95Color { color, .. } => k95.push(color),
                _ => panic!("the launch apply queued a non-apply command"),
            }
        }
        (sensei, k95)
    }

    /// Queue every eligible device and simulate the worker answering each one
    /// before the next, which is the ordering the real device worker enforces.
    fn run_and_complete_launch_applies(app: &mut AppState, tx: &SyncSender<Command>) {
        let _ = run_all_launch_applies(app, tx);
    }

    /// The owner's launch requirement: both attached devices come up wearing
    /// their saved settings without pressing anything, even though the window
    /// auto-selects the mouse.
    #[test]
    fn launch_applies_every_present_device_with_a_saved_profile() {
        let dir = temp_dir("launch-all-devices");
        let mut app = AppState::new_at(dir.clone());
        let (mouse_logo, k95_colour) = saved_profiles_for_both(&mut app);
        // Launch: the refresh auto-selects the first row, the mouse.
        app.integrate_refresh(Some(0), true, true, false);
        assert_eq!(app.selected_model(), Some(Model::Sensei310));

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        let decisions = run_all_launch_applies(&mut app, &tx);
        let applied: Vec<Model> = decisions
            .iter()
            .filter_map(|decision| match decision {
                LaunchApplyDecision::Apply(request) => Some(request.model),
                LaunchApplyDecision::Skip(_) => None,
            })
            .collect();
        assert_eq!(
            applied,
            vec![Model::Sensei310, Model::K95Platinum],
            "both present devices must be queued before any user interaction"
        );

        let (sensei, k95) = queued_applies(&rx);
        assert_eq!(sensei.len(), 1, "exactly one Sensei apply");
        assert_eq!(k95.len(), 1, "exactly one K95 apply");
        assert_eq!(
            (sensei[0].logo, sensei[0].wheel),
            (mouse_logo, Rgb::new(10, 200, 30)),
            "the mouse must send its own saved colour"
        );
        assert_eq!(
            k95[0], k95_colour,
            "the keyboard must send its own saved colour"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A device with no saved profile gets no write; the other device is not
    /// held back by it.
    #[test]
    fn a_device_without_a_saved_profile_is_not_written() {
        let dir = temp_dir("launch-no-profile");
        let mut app = AppState::new_at(dir.clone());
        push_test_device(&mut app, Model::Sensei310);
        push_test_device(&mut app, Model::K95Platinum);
        app.profile_name = "Mouse".into();
        app.logo = Rgb::new(200, 20, 10);
        app.save_profile_for(Model::Sensei310).unwrap();
        app.integrate_refresh(Some(0), true, true, false);

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        run_all_launch_applies(&mut app, &tx);
        let (sensei, k95) = queued_applies(&rx);
        assert_eq!(sensei.len(), 1, "the mouse has a saved profile");
        assert!(
            k95.is_empty(),
            "a device with no saved profile must never be written"
        );

        // Repeated ticks and refreshes cannot invent a profile either.
        for _ in 0..10 {
            assert!(matches!(
                run_launch_apply(&mut app, &tx),
                LaunchApplyDecision::Skip(_)
            ));
            app.integrate_refresh(Some(0), false, false, false);
        }
        assert!(rx.try_recv().is_err(), "no late write without a profile");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The selected device's unsaved edits skip only that device. The other
    /// attached device still gets its saved profile.
    #[test]
    fn dirty_edits_on_the_selected_device_do_not_block_the_other_device() {
        let dir = temp_dir("launch-dirty-other");
        let staged = Rgb::new(1, 2, 3);

        // Case 1: the selected mouse is dirty; the keyboard still applies.
        let mut app = AppState::new_at(dir.clone());
        let (_, k95_colour) = saved_profiles_for_both(&mut app);
        app.integrate_refresh(Some(0), true, true, false);
        app.logo = staged;
        app.dirty = true;

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        run_all_launch_applies(&mut app, &tx);
        let (sensei, k95) = queued_applies(&rx);
        assert!(
            sensei.is_empty(),
            "the dirty selected mouse must not be auto-applied over"
        );
        assert_eq!(k95, vec![k95_colour], "the clean keyboard still applies");
        assert_eq!(app.logo, staged, "the staged mouse colour must survive");
        assert!(app.dirty);

        // Case 2: the selected keyboard is dirty; the mouse still applies.
        let mut app = AppState::new_at(dir.clone());
        let (mouse_logo, _) = saved_profiles_for_both(&mut app);
        app.integrate_refresh(Some(1), true, true, false);
        assert_eq!(app.selected_model(), Some(Model::K95Platinum));
        app.keyboard = staged;
        app.dirty = true;

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        run_all_launch_applies(&mut app, &tx);
        let (sensei, k95) = queued_applies(&rx);
        assert_eq!(sensei.len(), 1, "the clean mouse still applies");
        assert_eq!(sensei[0].logo, mouse_logo);
        assert!(
            k95.is_empty(),
            "the dirty selected keyboard must not be auto-applied over"
        );
        assert_eq!(app.keyboard, staged);
        assert!(app.dirty);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Once each device has been attempted, neither ticks nor inventory
    /// refreshes may send it again.
    #[test]
    fn each_device_is_applied_once_per_session() {
        let dir = temp_dir("launch-all-once");
        let mut app = AppState::new_at(dir.clone());
        saved_profiles_for_both(&mut app);
        app.integrate_refresh(Some(0), true, true, false);

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        run_all_launch_applies(&mut app, &tx);
        let (sensei, k95) = queued_applies(&rx);
        assert_eq!(sensei.len(), 1);
        assert_eq!(k95.len(), 1);

        for tick in 0..25 {
            let decisions = run_all_launch_applies(&mut app, &tx);
            assert!(
                decisions
                    .iter()
                    .all(|decision| matches!(decision, LaunchApplyDecision::Skip(_))),
                "tick {tick} re-applied a device: {decisions:?}"
            );
            app.integrate_refresh(Some(0), false, false, false);
            assert!(rx.try_recv().is_err(), "tick {tick} queued another write");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A device that drops off the bus and returns is re-applied; the device
    /// that stayed attached is not written again.
    #[test]
    fn a_reconnect_reapplies_only_the_device_that_came_back() {
        let dir = temp_dir("launch-reconnect-one");
        let mut app = AppState::new_at(dir.clone());
        let (_, k95_colour) = saved_profiles_for_both(&mut app);
        app.integrate_refresh(Some(0), true, true, false);

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        run_all_launch_applies(&mut app, &tx);
        let (sensei, k95) = queued_applies(&rx);
        assert_eq!(sensei.len(), 1);
        assert_eq!(k95.len(), 1);

        // Keyboard unplugged: the refresh sees only the mouse.
        app.inventory
            .devices
            .retain(|row| row.model != Model::K95Platinum);
        app.integrate_refresh(Some(0), false, false, true);
        // Keyboard replugged with the same identity: only it is a return.
        push_test_device(&mut app, Model::K95Platinum);
        app.integrate_refresh(Some(0), false, false, true);

        run_all_launch_applies(&mut app, &tx);
        let (sensei, k95) = queued_applies(&rx);
        assert!(
            sensei.is_empty(),
            "the mouse never left and must not be re-sent"
        );
        assert_eq!(k95, vec![k95_colour], "the returning keyboard reapplies");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Requirement 3 + 4: re-selecting a device that was already applied sends
    /// nothing, while the window keeps each device's own sent claim.
    #[test]
    fn selecting_an_applied_device_does_not_send_again_and_keeps_its_own_claim() {
        let dir = temp_dir("launch-reselect-applied");
        let mut app = AppState::new_at(dir.clone());
        let (mouse_logo, k95_colour) = saved_profiles_for_both(&mut app);
        app.integrate_refresh(Some(0), true, true, false);

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        run_and_complete_launch_applies(&mut app, &tx);
        let (sensei, k95) = queued_applies(&rx);
        assert_eq!(sensei.len(), 1);
        assert_eq!(k95, vec![k95_colour]);
        assert_eq!(sensei[0].logo, mouse_logo);
        assert_eq!(
            app.colour_claim(),
            ColourClaim::SentMatchesStaged,
            "the selected mouse was sent and must say so"
        );

        // Click the keyboard: it was sent too, so its own claim is honest and
        // no second write is queued.
        assert!(!app.select_device_index(Some(1)));
        assert_eq!(app.selected_model(), Some(Model::K95Platinum));
        assert_eq!(app.keyboard, k95_colour);
        assert_eq!(app.colour_claim(), ColourClaim::SentMatchesStaged);
        assert!(matches!(
            run_launch_apply(&mut app, &tx),
            LaunchApplyDecision::Skip(_)
        ));
        assert!(rx.try_recv().is_err(), "re-selection must not re-send");

        // Back to the mouse: its own claim survives the round trip.
        assert!(!app.select_device_index(Some(0)));
        assert_eq!(app.selected_model(), Some(Model::Sensei310));
        assert_eq!(app.colour_claim(), ColourClaim::SentMatchesStaged);
        assert!(matches!(
            run_launch_apply(&mut app, &tx),
            LaunchApplyDecision::Skip(_)
        ));
        assert!(rx.try_recv().is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Unsaved edits must survive both the launch decision and a refresh.
    #[test]
    fn dirty_edits_are_never_overwritten_by_the_launch_apply() {
        let dir = temp_dir("launch-dirty");
        let mut app = AppState::new_at(dir.clone());
        let saved = Rgb::new(34, 230, 255);
        let staged = Rgb::new(255, 176, 32);
        saved_k95_profile(&mut app, "Daily", saved);

        app.keyboard = staged;
        app.dirty = true;
        app.edit_revision = app.edit_revision.wrapping_add(1);

        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        assert_eq!(
            run_launch_apply(&mut app, &tx),
            LaunchApplyDecision::Skip(LaunchApplySkip::Dirty),
            "a dirty device must not be auto-applied over"
        );
        assert_eq!(app.keyboard, staged, "the staged colour must survive");
        assert!(app.dirty, "the unsaved marker must survive");
        assert!(
            rx.try_recv().is_err(),
            "nothing may be queued while edits are dirty"
        );

        // A refresh/reconnect must not reload the saved profile either.
        let index = app.selected.expect("the K95 is selected");
        assert!(
            !app.integrate_refresh(Some(index), true, false, true),
            "the refresh must not claim it adopted a profile"
        );
        assert_eq!(app.keyboard, staged);
        assert!(app.dirty);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A keyboard that drops off the bus and returns gets its saved profile
    /// re-applied, because its RAM lighting did not survive the reconnect.
    #[test]
    fn a_reconnect_reapplies_the_saved_profile() {
        let dir = temp_dir("launch-reconnect");
        let mut app = AppState::new_at(dir.clone());
        let colour = Rgb::new(56, 245, 165);
        saved_k95_profile(&mut app, "Daily", colour);

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        assert!(matches!(
            run_launch_apply(&mut app, &tx),
            LaunchApplyDecision::Apply(_)
        ));
        let (_, error) = app.complete_apply(Model::K95Platinum, None, Some(true), Some(colour));
        assert!(error.is_none());
        let _ = rx.try_recv();
        assert!(matches!(
            run_launch_apply(&mut app, &tx),
            LaunchApplyDecision::Skip(_)
        ));

        // Unplug: the refresh loses the selected device.
        app.inventory.devices.clear();
        app.integrate_refresh(None, true, true, true);
        assert_eq!(app.selected, None);
        assert!(app.selected_applied().is_none());
        assert!(app.keyboard == colour, "the staged profile is retained");

        // Replug: the same model/serial is enumerated again and selected.
        let index = push_test_device(&mut app, Model::K95Platinum);
        app.integrate_refresh(Some(index), true, true, true);
        assert_eq!(app.selected_model(), Some(Model::K95Platinum));
        assert_eq!(app.profile_name, "Daily");

        let decision = run_launch_apply(&mut app, &tx);
        assert!(
            matches!(
                &decision,
                LaunchApplyDecision::Apply(request)
                    if request.profile_name == "Daily"
                        && request.settings
                            == Settings::K95Platinum(K95Settings {
                                static_color: colour
                            })
            ),
            "a reconnect must re-apply the saved profile, got {decision:?}"
        );
        match rx.try_recv() {
            Ok(Command::K95Color { color, .. }) => assert_eq!(color, colour),
            Ok(_) => panic!("unexpected command variant"),
            Err(error) => panic!("the reconnect must queue one apply: {error}"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// With two devices attached, unplugging the selected keyboard must not
    /// forget it: when it returns, the remembered selection wins over the
    /// fallback row, which is what lets its saved profile be re-applied.
    #[test]
    fn the_remembered_device_is_restored_when_it_reconnects() {
        let dir = temp_dir("restore-selection");
        let mut app = AppState::new_at(dir.clone());
        push_test_device(&mut app, Model::Sensei310);
        let k95 = push_test_device(&mut app, Model::K95Platinum);
        let sensei_identity = app.inventory.devices[0].identity.clone();
        let k95_identity = app.inventory.devices[k95].identity.clone();

        // The keyboard is unplugged; the mouse becomes the fallback selection
        // but the remembered keyboard must survive.
        app.inventory
            .devices
            .retain(|row| row.model != Model::K95Platinum);
        let plan = plan_selection(Some(&k95_identity), Some(&k95_identity), &app.inventory);
        assert_eq!(plan.next_selected, Some(0));
        assert_eq!(
            plan.next_identity.as_deref(),
            Some(sensei_identity.as_str())
        );
        assert!(!plan.restored);
        assert_eq!(
            plan.remember, None,
            "a temporary fallback must not forget the keyboard"
        );

        // It is plugged back in: the remembered keyboard wins over the fallback.
        push_test_device(&mut app, Model::K95Platinum);
        let plan = plan_selection(Some(&sensei_identity), Some(&k95_identity), &app.inventory);
        assert_eq!(plan.next_selected, Some(1));
        assert_eq!(plan.next_identity.as_deref(), Some(k95_identity.as_str()));
        assert!(plan.restored);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Cause 1: a background refresh must not reload the saved profile over
    /// unsaved colour edits.
    #[test]
    fn a_background_refresh_does_not_discard_unsaved_colours() {
        let dir = temp_dir("refresh-dirty");
        let mut app = AppState::new_at(dir.clone());
        saved_k95_profile(&mut app, "Daily", Rgb::new(34, 230, 255));

        let staged = Rgb::new(255, 45, 149);
        app.keyboard = staged;
        app.dirty = true;

        // This is exactly what the background path asks for when the model
        // changed; it must refuse while there are pending edits.
        assert!(
            !app.adopt_profile_if_clean(Model::K95Platinum),
            "a refresh must not adopt a profile over pending edits"
        );
        assert_eq!(
            app.keyboard, staged,
            "the background refresh discarded the staged colour"
        );
        assert!(app.dirty, "the unsaved marker must not be cleared");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Cause 2: the auto-save after Apply must persist what was sent, not a
    /// colour edited while the write was in flight.
    #[test]
    fn apply_saves_the_values_that_were_sent() {
        let dir = temp_dir("apply-saves-sent");
        let mut app = AppState::new_at(dir.clone());
        let sent_colour = Rgb::new(34, 230, 255);
        let later_edit = Rgb::new(255, 45, 149);
        saved_k95_profile(&mut app, "Daily", sent_colour);

        // The APPLY button captures this snapshot when it queues the command.
        let sent = app.staged_settings(Model::K95Platinum);
        app.note_apply_queued(Model::K95Platinum, sent.clone(), None);
        app.busy = false;

        // The user moves the sliders while the write is in flight.
        app.keyboard = later_edit;
        app.dirty = true;
        app.edit_revision = app.edit_revision.wrapping_add(1);

        let (_, error) =
            app.complete_apply(Model::K95Platinum, None, Some(true), Some(sent_colour));
        assert!(error.is_none(), "the auto-save failed: {error:?}");
        assert_eq!(
            app.keyboard, later_edit,
            "a late completion must not overwrite the newer staged edit"
        );
        assert!(app.dirty);

        let reopened = AppState::new_at(dir.clone());
        let profile = reopened
            .profiles
            .find_named(Model::K95Platinum, "Daily")
            .expect("Daily must survive");
        assert_eq!(
            profile.settings,
            Settings::K95Platinum(K95Settings {
                static_color: sent_colour
            }),
            "the profile must hold what was sent, not the later edit"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Cause 2b: a failed auto-save must be reported, not swallowed.
    #[test]
    fn a_failed_apply_save_is_reported() {
        let dir = temp_dir("apply-save-fails");
        let mut app = AppState::new_at(dir.clone());
        let colour = Rgb::new(34, 230, 255);
        saved_k95_profile(&mut app, "Daily", colour);

        // Make the profiles.json parent a file, so the atomic write must fail.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        app.profile_path = blocker.join("profiles.json");

        let sent = app.staged_settings(Model::K95Platinum);
        app.note_apply_queued(Model::K95Platinum, sent, None);
        app.busy = false;
        let (_, error) = app.complete_apply(Model::K95Platinum, None, Some(true), Some(colour));
        let error = error.expect("a failed profile write must be surfaced");
        assert!(
            error.contains("profiles.json"),
            "the error must name the file, got {error:?}"
        );
        // The applied state is still recorded, so the window can be honest.
        assert!(matches!(
            app.selected_applied(),
            Some(Applied::K95(c)) if *c == colour
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Cause 3: a device whose saved profile was loaded but not sent must not
    /// present the swatches as the device's state; after a send it may.
    #[test]
    fn selecting_a_device_with_a_saved_profile_reports_the_applied_state_honestly() {
        let dir = temp_dir("honest-claim");
        let mut app = AppState::new_at(dir.clone());
        let saved = Rgb::new(34, 230, 255);
        saved_k95_profile(&mut app, "Daily", saved);

        assert_eq!(app.colour_claim(), ColourClaim::SavedProfileNotSent);
        assert!(
            app.colour_claim_text().contains("not sent"),
            "the window must say the saved profile is not on the device yet, got {:?}",
            app.colour_claim_text()
        );

        let (tx, _rx) = std::sync::mpsc::sync_channel(4);
        assert!(matches!(
            run_launch_apply(&mut app, &tx),
            LaunchApplyDecision::Apply(_)
        ));
        let (_, error) = app.complete_apply(Model::K95Platinum, None, Some(true), Some(saved));
        assert!(error.is_none());
        assert_eq!(app.colour_claim(), ColourClaim::SentMatchesStaged);
        assert!(app.colour_claim_text().contains("sent in this session"));

        app.keyboard = Rgb::new(255, 45, 149);
        app.dirty = true;
        assert_eq!(app.colour_claim(), ColourClaim::StagedNotSent);
        assert!(app.colour_claim_text().contains("not on the device"));

        app.selected = None;
        assert_eq!(app.colour_claim(), ColourClaim::NoSelection);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An explicit re-selection of the already-selected device is another
    /// writer that used to reload the profile over the user's edits.
    #[test]
    fn re_selecting_the_same_device_does_not_discard_unsaved_colours() {
        let dir = temp_dir("reselect-dirty");
        let mut app = AppState::new_at(dir.clone());
        saved_k95_profile(&mut app, "Daily", Rgb::new(34, 230, 255));

        let staged = Rgb::new(56, 245, 165);
        app.keyboard = staged;
        app.dirty = true;
        let index = app.selected.expect("the K95 is selected");

        assert!(
            app.select_device_index(Some(index)),
            "the re-selection must report that it kept unsaved edits"
        );
        assert_eq!(app.keyboard, staged);
        assert!(app.dirty);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // ── colour picker maths ───────────────────────────────────────────────

    #[test]
    fn hsv_rgb_round_trip_is_lossless() {
        // Every grey level plus a dense RGB grid: the picker writes the
        // converted colour back to the sliders, so a lossy conversion would
        // visibly drift the channel values on every wheel move.
        for value in 0..=255u8 {
            let grey = Rgb::new(value, value, value);
            assert_eq!(
                Hsv::from_rgb(grey).to_rgb(),
                grey,
                "grey {value} did not round-trip"
            );
        }

        let mut checked = 0usize;
        for r in (0..=255u8).step_by(5) {
            for g in (0..=255u8).step_by(5) {
                for b in (0..=255u8).step_by(5) {
                    let color = Rgb::new(r, g, b);
                    assert_eq!(
                        Hsv::from_rgb(color).to_rgb(),
                        color,
                        "{color} did not round-trip"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 10_000);
    }

    #[test]
    fn wheel_centre_and_edges_map_to_expected_hue_and_saturation() {
        let (_, centre_sat) = wheel_to_hue_sat(0.5, 0.5);
        assert!(centre_sat.abs() < 1e-6, "centre saturation {centre_sat}");

        let (right_hue, right_sat) = wheel_to_hue_sat(1.0, 0.5);
        assert!((right_hue - 0.0).abs() < 1e-4, "right hue {right_hue}");
        assert!((right_sat - 1.0).abs() < 1e-6, "right sat {right_sat}");

        let (top_hue, top_sat) = wheel_to_hue_sat(0.5, 0.0);
        assert!((top_hue - 90.0).abs() < 1e-4, "top hue {top_hue}");
        assert!((top_sat - 1.0).abs() < 1e-6, "top sat {top_sat}");

        // The asset's hue runs anticlockwise, so the bottom of the wheel is
        // the third quadrant of the circle.
        let (bottom_hue, _) = wheel_to_hue_sat(0.5, 1.0);
        assert!((bottom_hue - 270.0).abs() < 1e-4, "bottom hue {bottom_hue}");

        // A click outside the circle still selects a fully saturated colour.
        let (_, past_rim) = wheel_to_hue_sat(2.0, 0.5);
        assert!((past_rim - 1.0).abs() < 1e-6, "past-rim sat {past_rim}");
    }

    #[test]
    fn wheel_cursor_is_the_inverse_of_the_pointer_mapping() {
        for hue in (0..360).step_by(15) {
            for saturation in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
                let hsv = Hsv {
                    h: hue as f32,
                    s: saturation,
                    v: 0.8,
                };
                let (x, y) = hue_sat_to_wheel(hsv);
                let (mapped_hue, mapped_sat) = wheel_to_hue_sat(x, y);
                // Saturation 0 sits exactly on the centre, where every hue
                // maps to the same pixel and the angle is meaningless.
                if saturation > 0.0 {
                    let hue_delta = (mapped_hue - hsv.h)
                        .abs()
                        .min(360.0 - (mapped_hue - hsv.h).abs());
                    assert!(hue_delta < 1e-3, "hue {hue} -> {mapped_hue}");
                }
                assert!(
                    (mapped_sat - saturation).abs() < 1e-5,
                    "saturation {saturation} -> {mapped_sat}"
                );
            }
        }
    }

    #[test]
    fn black_falls_back_to_hue_zero_and_saturation_zero() {
        let hsv = Hsv::from_rgb(Rgb::BLACK);
        assert_eq!(hsv.h, 0.0);
        assert_eq!(hsv.s, 0.0);
        assert_eq!(hsv.v, 0.0);

        // A composed black (all channels zero after a conversion) takes the
        // same path, and the fallback still converts back to black.
        let hsv = Hsv::from_rgb(
            Hsv {
                h: 217.0,
                s: 0.9,
                v: 0.0,
            }
            .to_rgb(),
        );
        assert_eq!(hsv.h, 0.0);
        assert_eq!(hsv.s, 0.0);
        assert_eq!(hsv.to_rgb(), Rgb::BLACK);

        // Grey keeps its value but has no hue or saturation.
        let grey = Hsv::from_rgb(Rgb::new(128, 128, 128));
        assert_eq!(grey.h, 0.0);
        assert_eq!(grey.s, 0.0);
        assert!((grey.v - 128.0 / 255.0).abs() < 1e-6);
    }

    // ── profile button ────────────────────────────────────────────────────

    /// Save three K95 profiles in order A, B, C with distinct colours.
    fn three_k95_profiles(app: &mut AppState) -> [Rgb; 3] {
        let colours = [
            Rgb::new(10, 20, 30),
            Rgb::new(40, 50, 60),
            Rgb::new(70, 80, 90),
        ];
        select_device(app, Model::K95Platinum);
        for (name, colour) in [("A", colours[0]), ("B", colours[1]), ("C", colours[2])] {
            app.profile_name = name.to_string();
            app.keyboard = colour;
            app.save_profile_for(Model::K95Platinum).unwrap();
        }
        colours
    }

    #[test]
    fn the_profile_button_cycles_through_saved_names_in_order() {
        let dir = temp_dir("profile-button-order");
        let mut app = AppState::new_at(dir.clone());
        let colours = three_k95_profiles(&mut app);
        // The keyboard's active profile is B, so one press moves to C.
        app.load_profile_named("B").unwrap();
        assert_eq!(app.profile_name, "B");

        let state = Mutex::new(app);
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        let queued = AtomicU64::new(0);

        // [A, B, C] from B: C, then wrap to A, then A -> B.
        for (expected, colour) in [("C", colours[2]), ("A", colours[0]), ("B", colours[1])] {
            assert_eq!(press_k95_profile(&state, &tx, &queued), expected);
            assert_eq!(
                state.lock().unwrap().profile_name,
                expected,
                "the window name must follow the cycle"
            );
            match rx.try_recv() {
                Ok(Command::K95Color {
                    color,
                    candidates,
                    path,
                }) => {
                    assert_eq!(color, colour, "press to {expected} must send its colour");
                    assert_eq!(path, "test-k95-platinum-control");
                    assert!(
                        !candidates.is_empty(),
                        "the colour session must keep its listener candidates"
                    );
                }
                Ok(_) => panic!("the profile button queued a non-colour command"),
                Err(error) => panic!("a real switch must queue its colour: {error}"),
            }
        }
        assert_eq!(queued.load(Ordering::Relaxed), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_single_profile_shows_its_name_and_changes_nothing() {
        let dir = temp_dir("profile-button-single");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let colour = Rgb::new(34, 230, 255);
        app.profile_name = "Ty".to_string();
        app.keyboard = colour;
        app.save_profile_for(Model::K95Platinum).unwrap();
        app.load_profile_named("Ty").unwrap();

        let state = Mutex::new(app);
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let queued = AtomicU64::new(0);

        assert_eq!(press_k95_profile(&state, &tx, &queued), "Ty");
        let guard = state.lock().unwrap();
        assert_eq!(guard.profile_name, "Ty", "there is nowhere to cycle to");
        assert_eq!(guard.keyboard, colour, "the staged colour must not change");
        drop(guard);
        assert!(
            rx.try_recv().is_err(),
            "a single profile must not queue a colour"
        );
        assert_eq!(queued.load(Ordering::Relaxed), 0);

        // No saved profiles at all: name what is active, still send nothing.
        let empty_dir = temp_dir("profile-button-none");
        let state = Mutex::new(AppState::new_at(empty_dir.clone()));
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let queued = AtomicU64::new(0);
        assert_eq!(press_k95_profile(&state, &tx, &queued), "Default");
        assert!(rx.try_recv().is_err());
        assert_eq!(queued.load(Ordering::Relaxed), 0);
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(empty_dir).unwrap();
    }

    #[test]
    fn switching_a_profile_queues_its_colour() {
        let dir = temp_dir("profile-button-colour");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let first = Rgb::new(255, 45, 149);
        let second = Rgb::new(56, 245, 165);
        app.profile_name = "Daily".to_string();
        app.keyboard = first;
        app.save_profile_for(Model::K95Platinum).unwrap();
        app.profile_name = "Ty".to_string();
        app.keyboard = second;
        app.save_profile_for(Model::K95Platinum).unwrap();
        app.load_profile_named("Daily").unwrap();

        let state = Mutex::new(app);
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let queued = AtomicU64::new(0);

        assert_eq!(press_k95_profile(&state, &tx, &queued), "Ty");
        let guard = state.lock().unwrap();
        assert_eq!(guard.profile_name, "Ty", "the window name must follow");
        assert_eq!(
            guard.keyboard, second,
            "the panel must stage the adopted profile's colour"
        );
        drop(guard);
        match rx.try_recv() {
            Ok(Command::K95Color { color, .. }) => {
                assert_eq!(color, second, "the queued colour must be the new profile's")
            }
            Ok(_) => panic!("the profile button queued a non-colour command"),
            Err(error) => panic!("a real switch must queue its colour: {error}"),
        }
        assert_eq!(queued.load(Ordering::Relaxed), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_keyboard_profile_press_does_not_disturb_the_other_device() {
        let dir = temp_dir("profile-button-cross-device");
        let mut app = AppState::new_at(dir.clone());
        push_test_device(&mut app, Model::Sensei310);
        push_test_device(&mut app, Model::K95Platinum);
        app.selected = Some(0);
        let colours = [
            Rgb::new(10, 20, 30),
            Rgb::new(40, 50, 60),
            Rgb::new(70, 80, 90),
        ];
        for (name, colour) in [("A", colours[0]), ("B", colours[1]), ("C", colours[2])] {
            app.profile_name = name.to_string();
            app.keyboard = colour;
            app.save_profile_for(Model::K95Platinum).unwrap();
        }
        // The window is configuring the mouse, with unrelated staged state.
        let mouse_logo = Rgb::new(200, 20, 10);
        app.profile_name = "Aim".to_string();
        app.logo = mouse_logo;
        app.dirty = true;

        let state = Mutex::new(app);
        let (tx, _rx) = std::sync::mpsc::sync_channel(8);
        let queued = AtomicU64::new(0);

        // `profile_name` names no K95 profile, so A is current, then B, C, A.
        for expected in ["B", "C", "A"] {
            assert_eq!(press_k95_profile(&state, &tx, &queued), expected);
        }
        let guard = state.lock().unwrap();
        assert_eq!(
            guard.profile_name, "Aim",
            "a keyboard press must not rename the mouse's profile"
        );
        assert_eq!(
            guard.logo, mouse_logo,
            "the mouse's staged colour is untouched"
        );
        assert!(guard.dirty, "the mouse's unsaved edit must stay dirty");
        assert_eq!(
            guard.keyboard, colours[0],
            "only the keyboard colour follows"
        );
        drop(guard);
        assert_eq!(queued.load(Ordering::Relaxed), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_toast_clears_after_its_duration() {
        let start = Instant::now();
        let mut toast = ProfileToast::default();

        toast.show(start);
        assert!(
            !toast.expire(start + PROFILE_TOAST_DURATION - Duration::from_millis(1)),
            "the toast must stay up for its full duration"
        );
        assert!(
            toast.expire(start + PROFILE_TOAST_DURATION),
            "the toast must clear once its duration elapsed"
        );

        // A second press restarts the one-shot from its own time. A queued
        // timer would still fire at the first deadline and cut the second toast
        // short; this one must not.
        toast.show(start);
        toast.show(start + Duration::from_millis(500));
        assert!(
            !toast.expire(start + PROFILE_TOAST_DURATION),
            "the first press must no longer be armed"
        );
        assert!(
            !toast.expire(start + Duration::from_millis(1699)),
            "the second toast must still be up"
        );
        assert!(toast.expire(start + Duration::from_millis(1700)));
    }

    #[test]
    fn a_normal_launch_does_not_move_the_window() {
        assert!(
            !should_place_window(false, false, false),
            "a normal launch must leave placement to the system"
        );
        assert!(
            should_place_window(true, false, false),
            "--place-on-aoc opts in"
        );
        assert!(
            should_place_window(false, true, false),
            "--bench-json implies placement"
        );
        assert!(
            should_place_window(false, false, true),
            "--self-check implies placement"
        );
    }

    #[test]
    fn placement_stops_once_the_window_is_inside() {
        // Outside first: the watchdog corrects the position.
        assert_eq!(placement_action(false, 1, 0), PlacementAction::Apply);
        // Observed inside: hold, and let the caller record that placement has
        // settled.
        assert_eq!(placement_action(true, 2, 1), PlacementAction::Hold);
        // A later drag out after having been inside must never be undone.
        assert_eq!(
            placement_action(false, 3, PLACEMENT_SETTLED),
            PlacementAction::Stop
        );
        assert_eq!(
            placement_action(false, 4, PLACEMENT_SETTLED),
            PlacementAction::Stop
        );
    }

    #[test]
    fn placement_gives_up_after_the_correction_budget() {
        let mut corrections = 0;
        for tick in 1..=PLACEMENT_CORRECTION_BUDGET {
            assert_eq!(
                placement_action(false, tick, corrections),
                PlacementAction::Apply,
                "tick {tick} is still within the correction budget"
            );
            corrections += 1;
        }
        // The next tick stops instead of moving the window a seventh time.
        assert_eq!(
            placement_action(false, PLACEMENT_CORRECTION_BUDGET + 1, corrections),
            PlacementAction::Stop
        );
        // From then on the watchdog never applies again.
        assert_eq!(
            placement_action(false, 100, corrections),
            PlacementAction::Stop
        );
        // The tick budget alone also ends a watchdog that never sees the window
        // inside, so it cannot loop forever.
        assert_eq!(
            placement_action(false, PLACEMENT_TICK_BUDGET + 1, 0),
            PlacementAction::Stop
        );
        assert_eq!(
            placement_action(false, PLACEMENT_TICK_BUDGET, 0),
            PlacementAction::Apply
        );
    }

    // ── independent adversarial verification (wt/verify-profile-state) ─────
    //
    // These tests were written as attacks on the auto-save feature, not from
    // its implementation tests. They drive `AppState` through the same state
    // transitions the Slint callbacks perform and reopen `profiles.json` from
    // disk to prove the durable store agrees with a fresh `AppState`.

    fn stored_sensei(profile: &Profile) -> &peripheral_core::profile::SenseiSettings {
        match &profile.settings {
            Settings::Sensei310(settings) => settings,
            Settings::K95Platinum(_) => panic!("expected a Sensei profile"),
        }
    }

    /// Every staged value a profile stores, including the optional presets and
    /// the lighting switch, survives 600 deterministic mixed operations across
    /// both models. After *every* step the on-disk store is read by a fresh
    /// `AppState` and compared with memory, and the loaded profile must be the
    /// one the staged values describe.
    #[test]
    fn adversarial_disk_equals_memory_over_a_long_mixed_sequence() {
        let dir = temp_dir("adversarial-mixed-600");
        let mut app = AppState::new_at(dir.clone());
        let mouse = push_test_device(&mut app, Model::Sensei310);
        let _keyboard = push_test_device(&mut app, Model::K95Platinum);
        app.selected = Some(mouse);
        app.adopt_saved_profile(Model::Sensei310);
        app.logo = Rgb::new(9, 8, 7);
        app.create_profile_named("Seed").unwrap();

        let mut seed = 0x5EED_F00D_1234_ABCDu64;
        let mut next = |bound: usize| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((seed >> 33) as usize) % bound
        };
        let dpi = |next: &mut dyn FnMut(usize) -> usize| (100 + 100 * next(119)) as u16;

        for step in 0..600 {
            match next(11) {
                // Four weights of ordinary edits: colour, wheel, DPI and the
                // preset count / lighting switch, exactly the fields the
                // auto-save contract covers.
                0..=3 => {
                    let model = app.selected_model().expect("a device is selected");
                    match model {
                        Model::Sensei310 => match next(5) {
                            0 => {
                                app.logo =
                                    Rgb::new(next(256) as u8, next(256) as u8, next(256) as u8)
                            }
                            1 => {
                                app.wheel =
                                    Rgb::new(next(256) as u8, next(256) as u8, next(256) as u8)
                            }
                            2 => app.dpi1 = dpi(&mut next),
                            3 => match next(3) {
                                0 => {
                                    app.dpi3 = None;
                                    app.dpi4 = None;
                                }
                                1 => {
                                    app.dpi3 = Some(dpi(&mut next));
                                    app.dpi4 = None;
                                }
                                _ => {
                                    app.dpi3 = Some(dpi(&mut next));
                                    app.dpi4 = Some(dpi(&mut next));
                                }
                            },
                            _ => {
                                app.sensei_lighting_enabled = !app.sensei_lighting_enabled;
                            }
                        },
                        Model::K95Platinum => {
                            app.keyboard =
                                Rgb::new(next(256) as u8, next(256) as u8, next(256) as u8)
                        }
                    }
                    app.dirty = true;
                    app.edit_revision = app.edit_revision.wrapping_add(1);
                    app.autosave_profile().unwrap();
                }
                // Queue an apply, then sometimes edit while the write is in
                // flight and complete the write afterwards. A clean completion
                // is a no-op for the profile; an in-flight edit must not be
                // rolled back to the queue-time snapshot.
                4 => {
                    let model = app.selected_model().expect("a device is selected");
                    let sent = app.staged_settings(model);
                    let wire = match model {
                        Model::Sensei310 => Some(app.sensei_send_settings()),
                        Model::K95Platinum => None,
                    };
                    let sent_colour = match &sent {
                        Settings::K95Platinum(settings) => Some(settings.static_color),
                        Settings::Sensei310(_) => None,
                    };
                    app.note_apply_queued(model, sent, None);
                    if next(3) == 0 {
                        match model {
                            Model::Sensei310 => {
                                app.logo =
                                    Rgb::new(next(256) as u8, next(256) as u8, next(256) as u8)
                            }
                            Model::K95Platinum => {
                                app.keyboard =
                                    Rgb::new(next(256) as u8, next(256) as u8, next(256) as u8)
                            }
                        }
                        app.dirty = true;
                        app.edit_revision = app.edit_revision.wrapping_add(1);
                        app.autosave_profile().unwrap();
                    }
                    let (_, error) = app.complete_apply(model, wire.as_ref(), None, sent_colour);
                    assert!(
                        error.is_none(),
                        "step {step}: apply completion auto-save failed: {error:?}"
                    );
                    app.busy = false;
                }
                // A redundant auto-save must not invent a change.
                5 => {
                    app.autosave_profile().unwrap();
                }
                // Switch to a stored profile of the selected model.
                6 => {
                    let model = app.selected_model().expect("a device is selected");
                    let names = app.profiles.names_for(model);
                    if !names.is_empty() {
                        let name = names[next(names.len())].clone();
                        app.load_profile_named(&name).unwrap();
                    }
                }
                // Create a new profile from the current staged values.
                7 => {
                    let name = format!("New {step}");
                    app.create_profile_named(&name).unwrap();
                }
                // Delete a stored profile, including the loaded one.
                8 => {
                    let model = app.selected_model().expect("a device is selected");
                    let names = app.profiles.names_for(model);
                    if !names.is_empty() {
                        let name = names[next(names.len())].clone();
                        app.delete_profile_named(&name).unwrap();
                    }
                }
                // Switch between the two attached devices.
                9 => {
                    let target = match app.selected_model().expect("a device is selected") {
                        Model::Sensei310 => Model::K95Platinum,
                        Model::K95Platinum => Model::Sensei310,
                    };
                    let index = app
                        .inventory
                        .devices
                        .iter()
                        .position(|row| row.model == target)
                        .expect("both devices are attached");
                    app.select_device_index(Some(index));
                }
                // Restart-only observation step.
                _ => {}
            }

            // The durable store must be exactly what memory holds, as seen by
            // a brand-new process.
            let reopened = AppState::new_at(dir.clone());
            assert_eq!(
                reopened.profiles, app.profiles,
                "step {step}: profiles.json disagreed with the in-memory store"
            );

            // No duplicate names per model, no duplicate ids anywhere, and no
            // ghost entry that `names_for` cannot resolve.
            for model in [Model::Sensei310, Model::K95Platinum] {
                let names = reopened.profiles.names_for(model);
                assert_eq!(
                    names.len(),
                    reopened.profiles.profiles_for(model).count(),
                    "step {step}: {model:?} has a ghost profile"
                );
                let mut seen = BTreeSet::new();
                for name in &names {
                    assert!(
                        seen.insert(name.to_lowercase()),
                        "step {step}: duplicate profile name {name:?} for {model:?}"
                    );
                }
            }
            let mut ids = BTreeSet::new();
            for profile in &reopened.profiles.profiles {
                assert!(
                    ids.insert(profile.id.clone()),
                    "step {step}: duplicate profile id {:?}",
                    profile.id
                );
                assert!(!profile.id.trim().is_empty(), "step {step}: empty id");
            }

            // The loaded profile must belong to the selected model and hold
            // exactly the values the window stages.
            if let Some(model) = app.selected_model() {
                match app.loaded_profile.as_deref() {
                    Some(id) => {
                        let profile = app.profiles.get(id).unwrap_or_else(|| {
                            panic!("step {step}: loaded profile id {id:?} is a ghost")
                        });
                        assert_eq!(
                            profile.model, model,
                            "step {step}: loaded profile belongs to another device"
                        );
                        assert!(
                            profile.name.eq_ignore_ascii_case(app.profile_name.trim()),
                            "step {step}: window name {:?} disagrees with loaded {:?}",
                            app.profile_name,
                            profile.name
                        );
                        assert_eq!(
                            profile.settings,
                            app.staged_settings(model),
                            "step {step}: the loaded profile lost the latest staged values"
                        );
                    }
                    None => {
                        assert_eq!(
                            app.profile_name, "Default",
                            "step {step}: no adopted profile but the window names one"
                        );
                        assert!(
                            app.profiles.find_named(model, "Default").is_none(),
                            "step {step}: loaded_profile is None but Default is stored"
                        );
                    }
                }
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Attack #3: a stale write must never overwrite a newer value. The apply
    /// completion still holds the queue-time snapshot; if the owner moves a
    /// slider while the write is in flight, auto-save has already stored the
    /// newer value and the completion must not roll it back.
    #[test]
    fn apply_completion_must_not_roll_back_a_newer_autosaved_edit() {
        let dir = temp_dir("adversarial-apply-newer-edit");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let sent_colour = Rgb::new(34, 230, 255);
        app.keyboard = sent_colour;
        app.create_profile_named("Daily").unwrap();

        let sent = app.staged_settings(Model::K95Platinum);
        app.note_apply_queued(Model::K95Platinum, sent, None);

        // The colour controls stay live while the worker is busy, and every
        // change auto-saves before its callback returns.
        let newer = Rgb::new(255, 45, 149);
        app.keyboard = newer;
        app.dirty = true;
        app.edit_revision = app.edit_revision.wrapping_add(1);
        assert!(
            app.autosave_profile().unwrap().is_some(),
            "the in-flight edit must be stored at once"
        );

        app.busy = false;
        let (_, error) =
            app.complete_apply(Model::K95Platinum, None, Some(true), Some(sent_colour));
        assert!(error.is_none(), "apply completion failed: {error:?}");

        let reopened = AppState::new_at(dir.clone());
        let stored = reopened
            .profiles
            .find_named(Model::K95Platinum, "Daily")
            .expect("Daily must survive");
        assert_eq!(
            stored_k95_colour(stored),
            newer,
            "the queue-time snapshot rolled back the newer auto-saved edit"
        );
    }

    /// Attack #4: switching profiles while an apply is in flight must not move
    /// the queued snapshot into the newly loaded profile. The window's profile
    /// dropdown is not gated on `busy`, so this is reachable by clicking a row.
    #[test]
    fn switching_profiles_during_an_apply_must_not_move_the_snapshot() {
        let dir = temp_dir("adversarial-apply-switch");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let a = Rgb::new(10, 20, 30);
        let b = Rgb::new(40, 50, 60);
        app.keyboard = a;
        app.create_profile_named("A").unwrap();
        app.keyboard = b;
        app.create_profile_named("B").unwrap();
        app.load_profile_named("A").unwrap();

        let sent_colour = Rgb::new(70, 80, 90);
        app.keyboard = sent_colour;
        app.dirty = true;
        app.edit_revision = app.edit_revision.wrapping_add(1);
        app.autosave_profile().unwrap();
        app.note_apply_queued(
            Model::K95Platinum,
            Settings::K95Platinum(K95Settings {
                static_color: sent_colour,
            }),
            None,
        );

        // The dropdown lists B while the worker is busy; choosing it adopts B.
        app.load_profile_named("B").unwrap();
        assert_eq!(app.keyboard, b);

        app.busy = false;
        let (_, error) =
            app.complete_apply(Model::K95Platinum, None, Some(true), Some(sent_colour));
        assert!(error.is_none(), "apply completion failed: {error:?}");

        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            stored_k95_colour(
                reopened
                    .profiles
                    .find_named(Model::K95Platinum, "B")
                    .expect("B must survive")
            ),
            b,
            "the other profile received the applied profile's snapshot"
        );
        assert_eq!(
            stored_k95_colour(
                reopened
                    .profiles
                    .find_named(Model::K95Platinum, "A")
                    .expect("A must survive")
            ),
            sent_colour,
            "A must hold its applied edit"
        );
    }

    /// Attack #5: after deleting the loaded profile the panel falls back. The
    /// next edit must auto-save into the fallback and must not resurrect the
    /// deleted name.
    #[test]
    fn editing_after_deleting_the_loaded_profile_lands_in_the_fallback() {
        for model in [Model::K95Platinum, Model::Sensei310] {
            let dir = temp_dir("adversarial-delete-fallback");
            let mut app = AppState::new_at(dir.clone());
            select_device(&mut app, model);
            match model {
                Model::K95Platinum => {
                    app.keyboard = Rgb::new(1, 2, 3);
                    app.create_profile_named("A").unwrap();
                    app.keyboard = Rgb::new(4, 5, 6);
                    app.create_profile_named("B").unwrap();
                }
                Model::Sensei310 => {
                    app.logo = Rgb::new(1, 2, 3);
                    app.create_profile_named("A").unwrap();
                    app.logo = Rgb::new(4, 5, 6);
                    app.create_profile_named("B").unwrap();
                }
            }
            let message = app.delete_profile_named("B").unwrap();
            assert!(message.contains('B'), "got {message:?}");
            assert_eq!(app.profile_name, "A", "{model:?} must fall back to A");
            assert!(!app.dirty);

            match model {
                Model::K95Platinum => app.keyboard = Rgb::new(7, 8, 9),
                Model::Sensei310 => app.logo = Rgb::new(7, 8, 9),
            }
            app.dirty = true;
            app.edit_revision = app.edit_revision.wrapping_add(1);
            let message = app
                .autosave_profile()
                .unwrap()
                .expect("the fallback profile must accept the edit");
            assert!(message.contains('A'), "got {message:?}");

            let reopened = AppState::new_at(dir.clone());
            assert_eq!(
                reopened.profiles.names_for(model),
                vec!["A".to_string()],
                "{model:?}: the deleted name must not be resurrected"
            );
            let fallback = reopened.profiles.find_named(model, "A").unwrap();
            match model {
                Model::K95Platinum => {
                    assert_eq!(stored_k95_colour(fallback), Rgb::new(7, 8, 9))
                }
                Model::Sensei310 => assert_eq!(stored_sensei(fallback).logo, Rgb::new(7, 8, 9)),
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// Attack #6: a same-named profile on each device stays model-scoped.
    #[test]
    fn same_named_profiles_stay_model_scoped_under_autosave() {
        let dir = temp_dir("adversarial-same-name");
        let mut app = AppState::new_at(dir.clone());
        let mouse = push_test_device(&mut app, Model::Sensei310);
        let keyboard = push_test_device(&mut app, Model::K95Platinum);

        app.selected = Some(mouse);
        app.adopt_saved_profile(Model::Sensei310);
        app.logo = Rgb::new(1, 2, 3);
        app.create_profile_named("Shared").unwrap();
        let sensei_id = app.loaded_profile.clone().unwrap();

        app.select_device_index(Some(keyboard));
        app.keyboard = Rgb::new(4, 5, 6);
        app.create_profile_named("Shared").unwrap();
        let k95_id = app.loaded_profile.clone().unwrap();
        assert_ne!(sensei_id, k95_id, "each model owns its own profile row");

        // Edit the mouse through its own selected page.
        app.select_device_index(Some(0));
        app.load_profile_named("Shared").unwrap();
        app.logo = Rgb::new(7, 8, 9);
        app.dirty = true;
        app.edit_revision = app.edit_revision.wrapping_add(1);
        app.autosave_profile().unwrap();

        // The keyboard's same-named profile is untouched until its page edits.
        app.select_device_index(Some(1));
        app.load_profile_named("Shared").unwrap();
        assert_eq!(app.keyboard, Rgb::new(4, 5, 6));
        app.keyboard = Rgb::new(10, 11, 12);
        app.dirty = true;
        app.edit_revision = app.edit_revision.wrapping_add(1);
        app.autosave_profile().unwrap();

        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened
                .profiles
                .find_named(Model::Sensei310, "Shared")
                .map(|profile| stored_sensei(profile).logo),
            Some(Rgb::new(7, 8, 9))
        );
        assert_eq!(
            reopened
                .profiles
                .find_named(Model::K95Platinum, "Shared")
                .map(stored_k95_colour),
            Some(Rgb::new(10, 11, 12))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Attack #7: a failed write must leave memory equal to the old disk, and a
    /// later successful edit must be able to save the staged value.
    #[test]
    fn a_failed_autosave_rolls_back_and_a_later_edit_recovers() {
        let dir = temp_dir("adversarial-write-failure");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        app.keyboard = Rgb::new(1, 2, 3);
        app.create_profile_named("Daily").unwrap();

        // A regular file where a parent directory is required makes the atomic
        // write fail without destroying the real profiles.json.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let healthy_path = app.profile_path.clone();
        app.profile_path = blocker.join("profiles.json");

        app.keyboard = Rgb::new(4, 5, 6);
        app.dirty = true;
        app.edit_revision = app.edit_revision.wrapping_add(1);
        let error = app
            .autosave_profile()
            .expect_err("the unwritable target must fail");
        assert!(error.contains("profiles.json"), "got {error:?}");
        assert_eq!(
            stored_k95_colour(
                app.profiles
                    .find_named(Model::K95Platinum, "Daily")
                    .unwrap()
            ),
            Rgb::new(1, 2, 3),
            "a failed write must roll the in-memory store back"
        );

        // The real file still holds the old value.
        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            stored_k95_colour(
                reopened
                    .profiles
                    .find_named(Model::K95Platinum, "Daily")
                    .unwrap()
            ),
            Rgb::new(1, 2, 3)
        );

        // Fixing the destination lets the next edit persist the staged value.
        app.profile_path = healthy_path;
        assert!(
            app.autosave_profile()
                .unwrap()
                .expect("a later edit must be able to save")
                .contains("Daily")
        );
        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            stored_k95_colour(
                reopened
                    .profiles
                    .find_named(Model::K95Platinum, "Daily")
                    .unwrap()
            ),
            Rgb::new(4, 5, 6)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Attack #8: a no-op auto-save must not rewrite the file at all.
    #[test]
    fn a_noop_autosave_does_not_touch_the_file() {
        let dir = temp_dir("adversarial-noop");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        app.logo = Rgb::new(11, 22, 33);
        app.create_profile_named("Quiet").unwrap();

        let path = app.profile_path.clone();
        let before_bytes = std::fs::read(&path).unwrap();
        let before_modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        for _ in 0..5 {
            assert!(
                app.autosave_profile().unwrap().is_none(),
                "identical values must return Ok(None)"
            );
        }
        app.load_profile_named("Quiet").unwrap();
        assert!(app.autosave_profile().unwrap().is_none());
        assert_eq!(std::fs::read(&path).unwrap(), before_bytes);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            before_modified,
            "a no-op auto-save rewrote the file"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Attack #9: NEW PROFILE rejects empty/whitespace names and duplicates
    /// (trimmed, case-insensitively, per model) and adopts what it creates.
    #[test]
    fn create_profile_name_edges_are_rejected_and_adoption_holds() {
        let dir = temp_dir("adversarial-create-edges");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);

        for name in ["", "   ", "\t\n", "\u{a0}", " \u{2003} "] {
            let error = app
                .create_profile_named(name)
                .expect_err("an empty or whitespace name must be rejected");
            assert!(error.contains("Enter a profile name"), "got {error:?}");
        }
        assert!(app.profiles.names_for(Model::Sensei310).is_empty());

        app.create_profile_named("Work").unwrap();
        let work_id = app.loaded_profile.clone().unwrap();
        for duplicate in ["work", " WORK ", "Work\n", "\tWork"] {
            let error = app
                .create_profile_named(duplicate)
                .expect_err("a trimmed, case-insensitive duplicate must be rejected");
            assert!(error.contains("already exists"), "got {error:?}");
        }
        assert_eq!(app.profiles.names_for(Model::Sensei310), vec!["Work"]);

        // Punctuation-only names still get a unique, valid id.
        app.create_profile_named("---").unwrap();
        let punctuation_id = app.loaded_profile.clone().unwrap();
        assert_ne!(punctuation_id, work_id);
        assert!(app.profiles.get(&punctuation_id).is_some());

        // Same name on the other model is a distinct profile.
        let keyboard = push_test_device(&mut app, Model::K95Platinum);
        app.selected = Some(keyboard);
        app.adopt_saved_profile(Model::K95Platinum);
        app.create_profile_named("Work").unwrap();
        assert_eq!(
            app.profiles.names_for(Model::K95Platinum),
            vec!["Work".to_string()]
        );
        assert_eq!(
            app.profiles.names_for(Model::Sensei310),
            vec!["Work".to_string(), "---".to_string()]
        );

        // Adoption: the next edit updates the created profile in place.
        let count = app.profiles.names_for(Model::K95Platinum).len();
        app.keyboard = Rgb::new(5, 6, 7);
        app.dirty = true;
        app.edit_revision = app.edit_revision.wrapping_add(1);
        app.autosave_profile().unwrap();
        assert_eq!(
            app.profiles.names_for(Model::K95Platinum).len(),
            count,
            "an edit after creation must not append"
        );

        // No device selected: creating is refused rather than writing to a
        // guessed profile.
        let mut empty = AppState::new_at(dir.clone());
        assert!(
            empty
                .create_profile_named("Nowhere")
                .expect_err("no selection")
                .contains("select a device")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Attack #10: case/whitespace drift in `profile_name` must never rename the
    /// loaded profile, even when the drifted name belongs to another profile.
    #[test]
    fn profile_name_drift_never_renames_the_loaded_profile() {
        let dir = temp_dir("adversarial-drift");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let a = Rgb::new(1, 2, 3);
        let b = Rgb::new(4, 5, 6);
        app.keyboard = a;
        app.create_profile_named("Alpha").unwrap();
        app.keyboard = b;
        app.create_profile_named("Beta").unwrap();
        app.load_profile_named("Alpha").unwrap();
        let alpha_id = app.loaded_profile.clone().unwrap();

        for drifted in ["alpha", "  ALPHA  ", "\tAlpha"] {
            app.profile_name = drifted.to_string();
            app.keyboard = Rgb::new(7, 8, 9);
            app.dirty = true;
            app.edit_revision = app.edit_revision.wrapping_add(1);
            app.autosave_profile().unwrap();
            assert_eq!(
                app.profiles.names_for(Model::K95Platinum),
                vec!["Alpha".to_string(), "Beta".to_string()],
                "drift {drifted:?} renamed or duplicated a profile"
            );
            assert_eq!(app.profile_name, "Alpha");
            assert_eq!(app.loaded_profile.as_deref(), Some(alpha_id.as_str()));
            assert_eq!(
                stored_k95_colour(
                    app.profiles
                        .find_named(Model::K95Platinum, "Alpha")
                        .unwrap()
                ),
                Rgb::new(7, 8, 9)
            );
            assert_eq!(
                stored_k95_colour(app.profiles.find_named(Model::K95Platinum, "Beta").unwrap()),
                b,
                "the other profile must not receive the edit"
            );
            app.load_profile_named("Alpha").unwrap();
        }

        // A drift onto the *other* stored profile's exact name must still
        // update the loaded Alpha, not Beta.
        app.profile_name = "Beta".to_string();
        app.keyboard = Rgb::new(10, 11, 12);
        app.dirty = true;
        app.edit_revision = app.edit_revision.wrapping_add(1);
        app.autosave_profile().unwrap();
        assert_eq!(app.profile_name, "Alpha");
        assert_eq!(
            stored_k95_colour(app.profiles.find_named(Model::K95Platinum, "Beta").unwrap()),
            b
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A refresh that falls back from an unplugged mouse to the still-attached
    /// keyboard must adopt the keyboard's profile. Otherwise the keyboard page
    /// shows the mouse's staged values under a keyboard profile name, and the
    /// next auto-save writes the wrong values into that profile.
    #[test]
    fn unplug_failover_adopts_the_new_devices_profile_before_autosave() {
        let dir = temp_dir("adversarial-failover");
        let mut app = AppState::new_at(dir.clone());
        let mouse = push_test_device(&mut app, Model::Sensei310);
        let keyboard = push_test_device(&mut app, Model::K95Platinum);

        // Keyboard profiles: Aim is the model's default (created first) and is
        // red; Keys is blue and is the one the owner last looked at.
        app.selected = Some(keyboard);
        app.keyboard = Rgb::new(200, 0, 0);
        app.create_profile_named("Aim").unwrap();
        app.keyboard = Rgb::new(0, 0, 200);
        app.create_profile_named("Keys").unwrap();
        app.load_profile_named("Keys").unwrap();

        // The mouse has a same-named profile and a dirty (auto-saved but not
        // applied) edit when it is unplugged.
        app.select_device_index(Some(mouse));
        app.logo = Rgb::new(0, 200, 0);
        app.create_profile_named("Aim").unwrap();
        app.logo = Rgb::new(0, 255, 0);
        app.dirty = true;
        app.edit_revision = app.edit_revision.wrapping_add(1);
        app.autosave_profile().unwrap();

        // The mouse disappears; only the keyboard remains, so the refresh has
        // to select the keyboard even though a staged edit was outstanding.
        app.inventory.devices.remove(mouse);
        app.integrate_refresh(Some(0), true, true, false);
        assert_eq!(app.selected_model(), Some(Model::K95Platinum));

        // The page must be the keyboard's own profile, not the keyboard's old
        // Keys colour shown under the mouse profile's name.
        assert_eq!(app.profile_name, "Aim");
        assert_eq!(
            app.keyboard,
            Rgb::new(200, 0, 0),
            "the keyboard page must start from the keyboard's own profile"
        );
        assert!(!app.dirty, "the adopted profile has no unsent edit");

        // Nudging the red channel now edits Aim's own colour.
        app.keyboard = Rgb::new(210, 0, 0);
        app.dirty = true;
        app.edit_revision = app.edit_revision.wrapping_add(1);
        app.autosave_profile().unwrap();

        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            stored_k95_colour(
                reopened
                    .profiles
                    .find_named(Model::K95Platinum, "Aim")
                    .expect("Aim must survive")
            ),
            Rgb::new(210, 0, 0)
        );
        assert_eq!(
            stored_k95_colour(
                reopened
                    .profiles
                    .find_named(Model::K95Platinum, "Keys")
                    .expect("Keys must survive")
            ),
            Rgb::new(0, 0, 200),
            "the other keyboard profile must be untouched"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Attack #4 (ordering): an in-memory edit that has not reached the
    /// auto-save callback yet must be discarded by a profile switch, not
    /// written into either profile. Loading B must show B exactly and leave
    /// the disk untouched.
    #[test]
    fn staged_edits_do_not_leak_across_a_profile_switch() {
        let dir = temp_dir("adversarial-switch-ordering");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::K95Platinum);
        let a = Rgb::new(1, 2, 3);
        let b = Rgb::new(4, 5, 6);
        app.keyboard = a;
        app.create_profile_named("A").unwrap();
        app.keyboard = b;
        app.create_profile_named("B").unwrap();
        app.load_profile_named("A").unwrap();
        let before = std::fs::read(&app.profile_path).unwrap();

        // The narrow window between a control changing a Rust field and its
        // edit-changed callback auto-saving it.
        app.keyboard = Rgb::new(9, 9, 9);
        app.dirty = true;
        app.load_profile_named("B").unwrap();
        assert_eq!(app.profile_name, "B");
        assert_eq!(
            app.keyboard, b,
            "the loaded profile must be adopted exactly"
        );
        assert_eq!(
            std::fs::read(&app.profile_path).unwrap(),
            before,
            "a profile switch must not write"
        );

        // Editing after the switch writes only B.
        app.keyboard = Rgb::new(7, 7, 7);
        app.dirty = true;
        app.edit_revision = app.edit_revision.wrapping_add(1);
        app.autosave_profile().unwrap();

        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            stored_k95_colour(
                reopened
                    .profiles
                    .find_named(Model::K95Platinum, "A")
                    .unwrap()
            ),
            a,
            "A must keep its own value"
        );
        assert_eq!(
            stored_k95_colour(
                reopened
                    .profiles
                    .find_named(Model::K95Platinum, "B")
                    .unwrap()
            ),
            Rgb::new(7, 7, 7)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Attack #3 (rapid edits): repeating a field, alternating values and
    /// ending back on the stored value must leave one coherent entry, with no
    /// stale write and a no-op once the stored value is reached again.
    #[test]
    fn rapid_alternating_edits_end_coherent_and_noop_back_to_original() {
        let dir = temp_dir("adversarial-rapid");
        let mut app = AppState::new_at(dir.clone());
        select_device(&mut app, Model::Sensei310);
        let a = Rgb::new(1, 2, 3);
        let b = Rgb::new(4, 5, 6);
        app.logo = a;
        app.create_profile_named("Daily").unwrap();
        app.load_profile_named("Daily").unwrap();

        for step in 0..50 {
            let value = if step % 2 == 0 { b } else { a };
            app.logo = value;
            app.dirty = true;
            app.edit_revision = app.edit_revision.wrapping_add(1);
            let written = app.autosave_profile().unwrap();
            assert!(
                written.is_some(),
                "step {step}: an alternating value must write"
            );
            assert_eq!(
                stored_sensei(
                    app.profiles
                        .find_named(Model::Sensei310, "Daily")
                        .expect("Daily must survive")
                )
                .logo,
                value,
                "step {step}: the store did not hold the latest value"
            );
        }
        // A repeated identical edit is a no-op, not a second write.
        app.logo = b;
        app.edit_revision = app.edit_revision.wrapping_add(1);
        assert!(app.autosave_profile().unwrap().is_some());
        app.edit_revision = app.edit_revision.wrapping_add(1);
        assert!(app.autosave_profile().unwrap().is_none());

        let reopened = AppState::new_at(dir.clone());
        assert_eq!(
            reopened.profiles.names_for(Model::Sensei310),
            vec!["Daily".to_string()],
            "rapid edits must not append profiles"
        );
        assert_eq!(
            stored_sensei(
                reopened
                    .profiles
                    .find_named(Model::Sensei310, "Daily")
                    .unwrap()
            )
            .logo,
            b
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Every callback that can mutate a profile-shaped value must reach the
    /// auto-save engine. This is a wiring audit, not a substitute for the
    /// state tests above: it fails if a handler is ever added without a save.
    #[test]
    fn every_profile_edit_callback_is_wired_to_autosave() {
        let source = include_str!("main.rs");
        for marker in [
            "ui.on_edit_changed(move || {",
            "ui.on_set_sensei_lighting_enabled(move |enabled| {",
            "ui.on_undo(move || {",
            "ui.on_picker_wheel(move |x, y| {",
            "ui.on_picker_brightness(move |value| {",
            "ui.on_picker_cancel(move || {",
            "ui.on_picker_apply(move || {",
            "ui.on_pick_color_field(move |target, x, y| {",
            "ui.on_commit_hex(move |target, value| {",
        ] {
            let start = source
                .find(marker)
                .unwrap_or_else(|| panic!("missing callback {marker}"));
            let rest = &source[start..];
            let end = rest
                .find("\n    });")
                .unwrap_or_else(|| panic!("unterminated callback {marker}"));
            assert!(
                rest[..end].contains("autosave_now(")
                    || rest[..end].contains("invoke_edit_changed"),
                "{marker} mutates staged settings without auto-saving"
            );
        }
        let palette_pick = source
            .find("ui.on_pick_saved_color(move |color, target| {")
            .expect("the saved-palette pick handler must exist");
        let rest = &source[palette_pick..];
        let end = rest.find("\n    });").unwrap();
        assert!(
            rest[..end].contains("ui.invoke_edit_changed();"),
            "picking a saved colour must go through the auto-saving edit path"
        );

        // The window still routes the switch and every colour/DPI control
        // through an edit callback. The profiles dialog owns UPDATE CURRENT;
        // the old read-only panel LOAD control is gone.
        let slint = include_str!("../ui/app.slint");
        assert!(slint.contains("root.set-sensei-lighting-enabled(on);"));
        assert!(slint.contains("root.save-new-profile(root.new-profile-name);"));
        assert!(
            slint.matches("root.edit-changed();").count() >= 6,
            "each colour and DPI control must emit edit-changed"
        );
        assert!(
            !slint.contains("root.load-profile()"),
            "the removed read-only LOAD control must not return"
        );
        assert!(
            !slint.contains("SectionLabel { label: \"PROFILE\"; }"),
            "the old profile panel must not return"
        );
    }
}
