# AGENTS.md

This is the Rust workspace for **Rebind**: one native Core Animation desktop
window on macOS (`periferal-ui`, Slint F01 fallback; Slint on Windows/Linux)
that configures a wired SteelSeries Sensei 310 and/or
Corsair K95 RGB Platinum, plus a `periferal` CLI for read-only inventory,
diagnostics and explicit reversible hardware writes. macOS Apple Silicon is the
release target; the shared code is built and tested on macOS, Windows and Linux.

Execution starts at one of these:

- **GUI**: `cargo run -p configurator` → `crates/configurator/src/main.rs` `main()`.
  On macOS the default is the native Core Animation UI in
  `crates/configurator/src/native_ui.rs` (1200 × 760 layer tree, with the shared
  `AppState` and single device worker); Windows/Linux always use Slint.
  `--slint-ui` runs the F01 Slint fallback (`app.slint`/`AppWindow`);
  `--native-render` paints all native pages and key dialogs offscreen to
  `target/native-render/` with no window or HID; `--self-check`, `--bench-*`,
  `--list-displays` and the design/layout labs stay on the Slint path.
- **CLI**: `cargo run -p periferal-cli -- <command>` → `crates/periferal-cli/src/main.rs`
  dispatch; hardware commands live in `crates/periferal-cli/src/hw.rs`.
- **Tests**: `cargo test --workspace --locked` (all tests are module tests; there
  is no `tests/` directory).

There is no daemon, login agent or helper process. K95 software lighting is
host-owned RAM state; the worker ends it with the documented exit sequence on
`K95Stop` or shutdown, and a killed process needs `k95-leave` or a replug.

## Map of the parts

| Part | Owns | Start here | Boundary that matters |
|---|---|---|---|
| `peripheral-core` | Platform-independent model/protocol logic: USB IDs, capabilities and collection hints; HID report-descriptor parsing; Sensei/K95 byte codecs and ordered plans; the one-writer `Session` queue; `FakeTransport`; versioned portable profiles and palettes. | [`crates/peripheral-core/src/lib.rs`](crates/peripheral-core/src/lib.rs) | No OS calls, HID handles, window or permissions. If a behavior depends on an OS, it belongs in `peripheral-host` or the configurator worker. |
| `peripheral-host` | OS integration: HIDAPI enumeration and read-only IORegistry enrichment, generic input-device rows, native device-change notifications, atomic per-user JSON storage, macOS key posting and the host-only per-device `UserKeyMapping` remap. | [`crates/peripheral-host/src/lib.rs`](crates/peripheral-host/src/lib.rs) | Every HIDAPI enumeration/open is serialized through one global context in `hid.rs`; devices open shared on macOS (`macos-shared-device`), never seizing ordinary input. `hid::device_meta` only *reads* IORegistry properties, keyed by the `DevSrvsID:` path HIDAPI already exposes — no second HID context, no open. `hostkeymap.rs` shells out to `/usr/bin/hidutil`, targets one [`HostTarget`](crates/peripheral-host/src/hostkeymap.rs) (VID/PID + optional serial) and records ownership per device; it is macOS-only and other platforms compile a clear `unsupported` error. |
| `configurator` (`periferal-ui`) | The app: `AppState`, native Core Animation UI (`native_ui.rs`), Slint fallback callback wiring, inventory refresh/probe, profile and palette persistence, launch/selection auto-apply, save-to-flash gating, the single device worker, G-key action parsing and the remap lifecycle. | [`crates/configurator/src/main.rs`](crates/configurator/src/main.rs), [`crates/configurator/src/native_ui.rs`](crates/configurator/src/native_ui.rs), [`crates/configurator/src/worker.rs`](crates/configurator/src/worker.rs) | The UI decides what should happen and owns user-facing claims; `worker.rs` owns every device write. `gkey.rs` only parses/decodes actions and reads the Corsair `0x03` bitmap. The default `native_ui.rs` is a fixed 1200 × 760 CALayer tree; `app.slint` is the retained **F01 "Still"** fallback; `legacy.slint` is a frozen pre-F01 snapshot kept only as the source of `Theme`/`MouseBoard` for `--layout-lab`; `design_lab.slint` is a separate HID-free gallery compiled by `build.rs`. |
| `periferal-cli` (`periferal`) | Command-line inventory/diagnostics and explicit hardware commands. Shares the same core codecs and host transport, but does not use the GUI worker. | [`crates/periferal-cli/src/main.rs`](crates/periferal-cli/src/main.rs), [`crates/periferal-cli/src/hw.rs`](crates/periferal-cli/src/hw.rs) | Commands that change a device setting require `--yes`; `--dry-run` prints the exact reports without opening the transport. Diagnostics (`inventory --probe`, `fw`, `k95-debug`, `k95-gkeys`) may still read or send read-only identity queries, so inspect the command. Local `profile-save` writes JSON, not a device. |
| Scripts and CI | Local build helper, full release verification, macOS packaging, install/update behavior, guarded Developer ID notarization. | [`scripts/verify.sh`](scripts/verify.sh), [`scripts/package-macos.sh`](scripts/package-macos.sh), [`scripts/install-macos.sh`](scripts/install-macos.sh), [`scripts/notarize-macos.sh`](scripts/notarize-macos.sh), [`.github/workflows/ci.yml`](.github/workflows/ci.yml) | CI runs fmt, clippy all targets, workspace tests and a release build on macOS/Windows/Linux; macOS also packages and verifies the bundle. Platform modules must keep compiling with their non-macOS fallbacks. |
| Release evidence | The distinction between fixture, accepted USB transfer and physically observed behavior; protocol source pins; capability/transport table; gap list. | [`evidence/acceptance-matrix.md`](evidence/acceptance-matrix.md), [`evidence/sources.md`](evidence/sources.md), [`evidence/capability-transport-table.md`](evidence/capability-transport-table.md), [`GAPS.md`](GAPS.md) | A passing test or accepted write is not a physical release claim. The matrix is the release record; verify a stale-looking row against code and evidence because the README/STATUS prose can lag the current UI. |

Supporting docs: [`README.md`](README.md) for build/run and user-visible
behavior, [`BUILD.md`](BUILD.md) for the short build/install path,
[`IMPLEMENTATION-PLAN.md`](IMPLEMENTATION-PLAN.md) for the contracts and card
history, and [`STATUS.md`](STATUS.md) for the last recorded checkpoint.

## Routes for common requests

Start with the first owner/symbol, then follow the boundary clue. The focused
check is deliberately small; run it from the repository root after
`source scripts/env.sh` only if the shell has no `cargo` (the helper is for the
sandbox and normal machines do not need it).

| Request in maintainer/product words | First owner and symbol | Follow across the boundary | Focused check |
|---|---|---|---|
| “Apply sends the wrong colours/DPI, or unexpectedly replaces the mouse button map.” | [`main.rs`](crates/configurator/src/main.rs) `ui.on_apply`, `AppState::sensei_settings`, `sensei_apply_command` / `k95_apply_command` | The command is handled in [`worker.rs`](crates/configurator/src/worker.rs) `run` → `sensei_apply` / `apply_k95`; wire encoders are in [`sensei.rs`](crates/peripheral-core/src/sensei.rs) and [`k95.rs`](crates/peripheral-core/src/k95.rs). | `cargo test -p configurator --locked sensei_apply_writes_dpi_then_lighting_in_order`; `cargo test -p configurator --locked colour_only_apply_omits_the_button_map`; `cargo test -p peripheral-core --locked sensei::tests::apply_plan_is_ordered_and_preview_is_lighting_only` |
| “The keyboard stays lit after quit / software lighting is not restored / Stop duplicates the exit.” | [`worker.rs`](crates/configurator/src/worker.rs) `Command::K95Color`, `apply_k95`, `Command::K95Stop`, `leave_k95`, worker shutdown | [`k95.rs`](crates/peripheral-core/src/k95.rs) `encode_enter_software_mode`, `encode_leave_software_mode`; the worker keeps the handle while host-owned lighting is active. | `cargo test -p configurator --locked k95_colour_writes_the_plan_and_shutdown_sends_the_exit`; `cargo test -p configurator --locked k95_stop_sends_the_exit_once_and_shutdown_does_not_repeat_it`; `cargo test -p peripheral-core --locked k95::tests::exit_restores_lighting_then_sends_two_hardware_mode_packets` |
| “A saved profile is missing at launch, loads the wrong one, or Save/rename/delete changes the wrong entry.” | [`main.rs`](crates/configurator/src/main.rs) `AppState::profile_for_selection`, `load_profile_named`, `save_profile_settings_for`, `delete_profile_named`, `persist_profiles` | [`store.rs`](crates/peripheral-host/src/store.rs) `config_root` / `write_atomic`; portable model in [`profile.rs`](crates/peripheral-core/src/profile.rs). | `cargo test -p configurator --locked profile_survives_a_fresh_app_state`; `cargo test -p configurator --locked renaming_a_loaded_profile_keeps_its_id_and_replaces_the_old_name`; `cargo test -p configurator --locked deleting_a_profile_removes_it_from_the_disks_store` |
| “Save to mouse flash is refused, or offered when it should not be.” | [`main.rs`](crates/configurator/src/main.rs) `AppState::save_block_reason`, `queue_sensei_save`, `Applied` / `device_applied` | The actual flash write is `Command::SenseiSave` → `worker::sensei_save` → `sensei::encode_save`. The profile panel's `SAVE` writes host JSON; the action bar's `SAVE TO MOUSE…` writes mouse flash. Do not conflate them. | `cargo test -p configurator --locked save_is_refused_until_a_sensei_change_is_applied`; `cargo test -p configurator --locked the_save_confirmation_is_the_acknowledgement`; `cargo test -p configurator --locked a_sent_button_map_permits_save` |
| “A device is missing, duplicated, read-only, or assigned the wrong collection after replug.” | [`discover.rs`](crates/peripheral-host/src/discover.rs) `collect` and pure `classify`; `DeviceRow.state` / `control_collection`; `Inventory.others` for hardware without a codec | [`hid.rs`](crates/peripheral-host/src/hid.rs) `device_meta` (transport/built-in/location); [`notify.rs`](crates/peripheral-host/src/notify.rs) `DeviceWatcher` matches `IOHIDDevice` so Bluetooth arrival wakes the app too; [`main.rs`](crates/configurator/src/main.rs) `start_refresh`, `plan_selection`, `integrate_refresh` preserve or restore selection. | `cargo test -p peripheral-host --locked two_devices_produce_two_ready_rows_with_distinct_roles`; `cargo test -p peripheral-host --locked identical_devices_without_serials_are_ambiguous_not_guessed`; `cargo test -p peripheral-host --locked captured_fixture_records_serial_absence_as_absence`; `cargo test -p peripheral-host --locked a_mouse_keyboard_collection_pair_is_one_other_device`; `cargo test -p configurator --locked a_reconnect_reapplies_the_saved_profile` |
| “The user has a keyboard we have no codec for and wants to rebind it.” | [`hostkeymap.rs`](crates/peripheral-host/src/hostkeymap.rs) `HostTarget`, `apply_for`, `remove_source_for`, `read_for`; `Inventory.others[].can_bind_keys`; [`main.rs`](crates/configurator/src/main.rs) `host_target_for`, the `on_open_other_keys` / `on_other_key_remap` / `on_other_key_restore` callbacks and the two-step `OtherCapture` in the key timer | Two surfaces: the window's "Other input devices" dialog (`ui/app.slint` `other-devices`; captures `still-modal-other-devices` / `still-modal-other-keys`) and [`periferal-cli/src/hw.rs`](crates/periferal-cli/src/hw.rs) `keymap_target` / `k95_keymap` (`--device VID:PID`). Both queue through the worker (`Command::HostMap` / `HostClear`) and answer on the `HostReply` channel, so no device `Event` is invented. Ownership is per device in `host-keymap.json` (schema 2; a schema-1 record migrates to the K95). | `cargo test -p peripheral-host --locked hostkeymap::tests::schema_one_ownership_migrates_to_the_k95`; `cargo test -p peripheral-host --locked hostkeymap::tests::ownership_is_recorded_per_device`; `cargo run -p periferal-cli -- keymap --device 1b1c:1b2d --list` |
| “A K95 key binding is wrong, will not clear, or steals another key.” | [`main.rs`](crates/configurator/src/main.rs) `ui.on_refresh_binding`, `binding_label`, `ui.on_bind_target`, `ui.on_clear_keybind` | `Command::K95Map` / `K95Unmap` → [`hostkeymap.rs`](crates/peripheral-host/src/hostkeymap.rs) `apply_for` / `remove_source_for` (`K95_TARGET`); `on_refresh_binding` reads `read_for`. This is a host mapping, not firmware. | `cargo test -p configurator --locked binding_resolution_is_per_key_not_global`; `cargo test -p peripheral-host --locked hostkeymap::tests::merge_refuses_to_shadow_a_foreign_mapping`; `cargo test -p peripheral-host --locked hostkeymap::tests::restore_removes_only_owned_entries` |
| “A G-key types the wrong key, or the remap badge says active when it is not.” | [`gkey.rs`](crates/configurator/src/gkey.rs) `decode_report` and `GAction`; [`worker.rs`](crates/configurator/src/worker.rs) `scan_gkeys`; [`main.rs`](crates/configurator/src/main.rs) `RemapSupervisor`, `remap_view`, `remap_projection` | The scan reads the Corsair `0x03` report and posts through [`input.rs`](crates/peripheral-host/src/input.rs). Liveness comes from `RemapHeartbeat`, not a stored “active” flag. Accessibility (`AXIsProcessTrusted`) governs posting; Input Monitoring governs reading `0x03`. | `cargo test -p configurator --locked g1_press_posts_the_bound_keypad_star`; `cargo test -p configurator --locked a_chord_press_keeps_its_modifiers`; `cargo test -p configurator --locked the_supervisor_never_projects_a_dead_thread_as_active` |
| “A G-key binding disappears after restart.” | [`main.rs`](crates/configurator/src/main.rs) `AppState::set_gkey_action`, `save_gkey_actions`, `GKeyFile` | Actions persist to `gkeys.json` next to `profiles.json`; they are not part of `ProfileStore`. | `cargo test -p configurator --locked gkey_actions_persist_across_restart`; `cargo test -p configurator --locked setting_one_g_slot_does_not_touch_the_others`; `cargo test -p configurator --locked clearing_one_g_slot_does_not_touch_the_others` |
| “Dragging the colour picker/preview overwrites an applied value.” | [`worker.rs`](crates/configurator/src/worker.rs) `Command::SenseiPreview` → `sensei_preview` | [`session.rs`](crates/peripheral-core/src/session.rs) coalesces `Purpose::Preview` and keeps Apply/Save FIFO; a new apply discards a pending preview. | `cargo test -p peripheral-core --locked session::tests::previews_coalesce_to_the_newest`; `cargo test -p peripheral-core --locked session::tests::a_queued_apply_discards_a_pending_preview`; `cargo test -p peripheral-core --locked session::tests::preview_does_not_overtake_a_queued_apply` |
| “The lighting callout or palette edits the other light.” | [`main.rs`](crates/configurator/src/main.rs) `MouseLight`, `ColorTarget`, `AppState::select_mouse_light`, `ui.on_select_mouse_light`, `sync_ui` | [`app.slint`](crates/configurator/ui/app.slint) `palette-target` and the callout handlers; `AppState::color` / `set_color` map target → logo/wheel/keyboard. | `cargo test -p configurator --locked the_mouse_palette_targets_the_selected_part`; `cargo test -p configurator --locked clicking_a_light_callout_selects_that_light`; `cargo test -p configurator --locked the_callout_detail_is_the_current_hex` |
| “The CLI wrote something when it should only have shown it, or printed the wrong bytes.” | [`crates/periferal-cli/src/main.rs`](crates/periferal-cli/src/main.rs) `Options::parse` and the command match | [`hw.rs`](crates/periferal-cli/src/hw.rs) setting-changing commands check `dry_run` first and `--yes` before opening a transport; read-only diagnostics are separate. Encoders are shared with the GUI. | `cargo run -p periferal-cli -- k95-color --color '#0000ff' --dry-run` (prints the packet plan; sends nothing); `cargo run -p periferal-cli -- sensei-apply --logo '#00ff00' --dry-run` |
| “The window, design gallery, display list or benchmark is behaving oddly.” | [`main.rs`](crates/configurator/src/main.rs) `main()` argument handling, [`bench.rs`](crates/configurator/src/bench.rs), [`lab.rs`](crates/configurator/src/lab.rs), [`layout_lab.rs`](crates/configurator/src/layout_lab.rs) | Design lab is a separate generated module from [`design_lab.slint`](crates/configurator/ui/design_lab.slint); the layout lab compiles [`layout_lab.slint`](crates/configurator/ui/layout_lab.slint), which imports the frozen [`legacy.slint`](crates/configurator/ui/legacy.slint). Neither may initialize HID or `AppState`. `--self-check` and `--bench-json` do open a real window. | `cargo run -p configurator -- --list-displays`; `cargo run -p configurator -- --self-check`; `cargo run -p configurator -- --design-lab --lab-section=cards` |
| “The window does not match the F01 “Still” design / a page, dialog or colour field is off.” | [`app.slint`](crates/configurator/ui/app.slint) (`Tokens`, the fixed section coordinates, `page-now`, `show-save`, the dialog `if` blocks), `main.rs` `field_picker_color`, `set_ui_colour`, `on_pick_color_field`, `on_commit_hex`, `publish_gkey_mappings` | The reference is `Aperture-Focus.html#11-0` (study F01, page 0). The old compositor/theme is gone from the shipping window; the design lab and layout lab are separate. | `cargo test -p configurator --locked still_`; `cargo test -p configurator --locked the_colour_field_samples_the_reference_ramp`; `cargo test -p configurator --locked render_still_pages -- --ignored --test-threads=1`; compare `target/ui-render-still/` against [evidence/ui-f01-still.md](evidence/ui-f01-still.md) |
| “Is this feature actually verified, or only fixture-tested?” | [`evidence/acceptance-matrix.md`](evidence/acceptance-matrix.md) | Trace the row’s capability to the encoder/worker test, then to the recorded USB/physical observation. [`GAPS.md`](GAPS.md) lists known missing rows. | Read the matrix and the linked evidence; do not promote a fixture pass to “released”. |

## Project-specific constraints

- **One writer.** All device writes from the app go through the single
  `device-worker` in `worker.rs`. Do not open a second writable handle from a UI
  callback, timer or background refresh. Descriptor probing is read-only and
  runs separately; keep it that way.
- **Sensei has two DPI slots, not two logical presets.** The wire protocol's
  `0x53` command has preset IDs 1 and 2 only, and `0x92` readback returns two
  values; the CPI button toggles those slots. Rebind supports 3/4 logical
  presets by reading the active slot every 120 ms and rewriting the *inactive*
  slot with the next logical value after each press. This is the mouse
  equivalent of the K95 brightness key. Keep the cycle in the single worker;
  never let the window write the device directly.
- **HID poll transports are long-lived.** Never open a HIDAPI transport per
  timer tick. macOS HIDAPI leaks ~4 KB of `HIDElement`/`HIDLibElement` per open;
  the 120 ms DPI poll did that and grew Rebind to 3.1 GB in a day. Keep the
  cycle's one transport open, close it before a normal Sensei command, and
  keep `cycle_polls_reuse_one_open_transport` passing. Do not repaint the
  window for values the F01 pages do not display.
- **Fixed F01 window.** The shipping window is a fixed 1200 × 760 instrument:
  six screens (three Sensei, two K95, disconnected) with the reference's
  200/544/456 columns and 84/100/76/308/108/84 rows. Do not reintroduce a
  resizable breakpoint, page `ScrollView` or the old card/sidebar shell in
  `app.slint`; `legacy.slint` exists only so `--layout-lab` keeps rendering its
  frozen studies. The inline colour field is an RGB canvas plus
  `pick-color-field`; the hex field commits through `commit-hex`, not a second
  staged state.
- **Font face.** The reference resolves `-apple-system` to SF Pro. Slint 1.19's
  font database cannot resolve SF on this macOS build, so the window uses
  `Helvetica Neue` and the title/heading letter-spacing is tuned to that face.
  Do not claim glyph-identical typography; do keep the measured box geometry
  and update [ui-f01-still.md](evidence/ui-f01-still.md) when a capture changes.
- **One HIDAPI context.** `peripheral_host::hid::initialize()` must run on the
  long-lived main thread before any worker enumerates. Every enumeration/open
  goes through the process-wide lock in `hid.rs`. Adding a parallel `HidApi`
  instance can corrupt CoreFoundation state on macOS.
- **Shared devices.** `hidapi` is pinned with `macos-shared-device`; opening a
  collection must not seize the mouse/keyboard from the OS. Ordinary typing and
  pointing are a hard requirement, not a nice-to-have.
- **Report framing.** A `Report` payload never includes HIDAPI’s leading
  report-ID byte; `Report::framed` adds it. Unnumbered reports use `0`. Keep
  golden tests on payloads and framed bytes separate.
- **Identity by measured collections.** Supported models are matched by
  VID:PID, and collection roles by the measured usage page/usage pairs in
  `ids.rs` — never by product string. One physical device produces one row;
  ambiguous or missing vendor collections stay read-only until the owner
  chooses. Do not auto-write a duplicate.
- **An empty serial is not a serial.** hidapi's macOS backend publishes `""`
  when the device has no `SerialNumber` property (the Sensei 310 has none at
  all). `collect` filters that to absent; never reintroduce a token derived
  from the empty string, or every serial-less device on every machine shares
  one identity. Serial-less devices are identified by model, and grouped for
  display by the IORegistry `LocationID` (port), not by a fabricated unit id.
- **Generic rows are read-only.** `Inventory.others` lists pointer/keyboard
  hardware this build has no codec for. Only the host-key remap targets one
  (`can_bind_keys`: it has a keyboard collection and publishes VID/PID);
  nothing else may open or write it. Devices that publish no VID/PID (the
  Mac's internal keyboard) are never a `HostTarget`, because hidutil would
  match them by product string.
- **Portable vs local state.** `ProfileStore` contains portable values only
  (colours, DPI, future bindings). Serial numbers, HID paths, OS permissions and
  the `host-keymap.json` ownership record are local and must not leak into
  profiles or evidence. Evidence uses only a non-reversible identity token.
- **Profiles vs flash.** The profile panel's `SAVE` writes `profiles.json`; the
  action bar's `SAVE TO MOUSE…` writes mouse flash and requires an explicit
  acknowledgement plus a completed apply in this session
  (`AppState::save_block_reason`). K95 onboard save is not
  offered: there is no documented restorable path. Never add a repeated flash
  retry.
- **K95 software mode.** Host-owned lighting must always send the exit sequence
  on Stop and on worker shutdown. If the process is killed, `periferal
  k95-leave --yes` or a replug restores onboard lighting. Do not make the app
  exit path depend on the UI thread surviving.
- **G-key/host-remap boundaries.** `gkeys.json` and `host-keymap.json` are
  separate local stores. Host key remapping is macOS-only and lifetime-bound to
  the HID service; only entries this app owns may be removed. G-key reading and
  posting need separate TCC grants (Input Monitoring vs Accessibility); never
  silently treat one as the other.
- **Hardware-free tests.** `cargo test --workspace --locked` must not require a
  device, window server, Accessibility grant or elevated rights. Use
  `peripheral_core::fake::FakeTransport` and the injectable `TransportFactory`
  in worker tests. CI runs the same suite on all three OSes.
- **Isolate user state.** The app reads/writes the real per-user config by
  default. For experiments use `PERIFERAL_CONFIG_DIR=$(mktemp -d)`; tests and
  `--self-check` already honor it. Never point a test at the owner’s
  `profiles.json` or `gkeys.json`.
- **Licensing.** `peripheral-core`, `peripheral-host` and `periferal-cli` are
  `MIT OR Apache-2.0`; `configurator` links Slint under GPLv3 and is
  `GPL-3.0-only`. Do not move Slint or a GPL-only dependency into the shared
  crates. See [`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md) and
  [`evidence/sources.md`](evidence/sources.md).
- **Evidence classes.** Fixture pass, accepted USB transfer and physically
  observed behavior are different facts. Record only what was actually
  exercised; otherwise label the cause a hypothesis and name the unverified
  outcome.

## Daily working guidance

1. Start at the matching route above. Read the owning file and confirm the
   symbol still owns the behavior in the current code; directory names and old
   STATUS entries are not evidence.
2. For a visible-string or control request, search `crates/configurator/ui/app.slint`
   first, then the `ui.on_*` handler and `sync_ui` / `publish_models` in
   `main.rs`. A Slint property that is set nowhere is a stale or missing bridge.
3. Follow the state writer, not just the caller. For device symptoms, walk
   UI callback → `Command` → worker function → core encoder → transport. For
   persistence symptoms, walk `AppState` → `persist_profiles` / `save_gkey_actions`
   → `peripheral_host::store` → the actual JSON file.
4. For cross-component flows, use the closest stable symbol: `sensei_apply_command`,
   `k95_apply_command`, `profile_apply_command`, `remap_projection`,
   `plan_selection`, `scan_candidates_for`. Prefer these over line numbers.
5. If a request does not match a route, search for its visible text, event,
   setting, report ID or data type before inventing a new location. Then correct
   or extend this file when the architecture changes.
6. When a change alters ownership (for example moving profile logic or adding a
   second writer), update the map/route immediately; stale routes are worse than
   none.

Keep a brief plan when work spans several owners or is expensive to reverse.
Record acceptance, affected parts, verifiable milestones and the next step.
For independent requests, check shared dependencies and verify each outcome.
Use an independent review or check when an important acceptance criterion
remains uncertain.

## Verification

### Full and focused checks

```sh
# Full hardware-free suite (287 configurator + 76 core + 38 host + 3 CLI tests
# at the time of writing; the configurator total includes 3 ignored
# render-evidence tests and grows).
cargo test --workspace --locked

# Full local macOS release check: fmt, clippy -D warnings, tests, release
# build, ad-hoc bundle, codesign verification, then `dist/...app`.
./scripts/verify.sh

# Focused examples; the filter is a test-name substring.
cargo test -p configurator --locked launch_apply
cargo test -p configurator --locked save_is_refused_until_a_sensei_change_is_applied
cargo test -p peripheral-core --locked k95::tests::static_red_matches_the_reference_twelve_packets
cargo test -p peripheral-host --locked discover::tests

# F01 presentation evidence (offscreen, no window server or HID):
cargo test -p configurator --locked still_
cargo test -p configurator --locked the_colour_field_samples_the_reference_ramp
cargo test -p configurator --locked render_still_pages -- --ignored --test-threads=1
cargo test -p configurator --locked render_still_overlays -- --ignored --test-threads=1
```

`cargo fmt --all --check` and
`cargo clippy --workspace --all-targets --locked -- -D warnings` are enforced by
CI ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)); `scripts/verify.sh`
runs the same shape locally and also packages the app. `PERIFERAL_CONFIG_DIR`
does not affect compilation.

### Representative flow: saved profile reaches the window

This exercises the per-user store, the profile loader and selection without
touching a device:

```sh
CFG=$(mktemp -d)
PERIFERAL_CONFIG_DIR="$CFG" cargo run -p periferal-cli -- \
  profile-save --logo '#00ff00' --wheel '#0000ff' --name Daily
PERIFERAL_CONFIG_DIR="$CFG" cargo run -p configurator -- --self-check
```

Expected: the CLI prints `Saved profile "Daily" for sensei-310`; the app exits 0
and prints `self-check: window shown, inventory applied, worker joined` plus a
stderr line containing `profile="Daily"`. `--self-check` opens a real window and
enumerates attached hardware, so it is not a headless test. Device counts depend
on what is attached; the profile name is the assertion. This proves the store
round-trip and selection, **not** that any colour reached a device.

For a local UI change, run `cargo run -p configurator` and exercise the same
flow in the window. `cargo run -p configurator -- --design-lab` opens the
component gallery without HID/state; `--lab-section=cards|buttons|tabs|headers|rows|inputs|badges|menus`
shows one group.

### Hardware and visual limits

The suite cannot prove a physical LED changed, a device accepted a write, or a
G-key event reached macOS. Those are owner-observed rows in
[`evidence/acceptance-matrix.md`](evidence/acceptance-matrix.md). Use
`--dry-run` to inspect bytes without sending; a real `--yes` write should be a
deliberate, reversible action with the documented restore path.

The F01 window has an automated offscreen capture path:
`render_still_pages` and `render_still_overlays` paint the real `AppWindow` at
1200 × 760 into `target/ui-render-still/` (PPM, converted to PNG with `sips`).
They assert that every page and dialog paints; they do **not** diff pixels
inside CI. The measured comparison with the Chrome reference, the display scale,
the logical size and the font-face caveat are recorded in
[`evidence/ui-f01-still.md`](evidence/ui-f01-still.md). The design lab remains
the repeatable component gallery. When comparing a new reference, record the
display scale and logical window size in the capture note and inspect the final
window after the last edit. Do not claim pixel parity without measuring it.

### What is not covered

- The `periferal` CLI target has only a few unit tests (profile-save merging
  and `keymap --device` parsing); most argument parsing and every
  `--dry-run`/`--yes` gate is inspected rather than tested. Add tests here if
  CLI behavior changes.
- `HidapiTransport` is exercised only through its error-mapping unit test; real
  HIDAPI writes are verified by CLI/manual evidence, not CI.
- TCC prompts (Accessibility and Input Monitoring) cannot be granted by a test;
  permission-dependent outcomes remain manual.
- The README, STATUS and parts of the acceptance matrix predate the current
  in-window K95 key-binding/G-key UI. Verify current behavior in code and tests
  before repeating a prose claim.
