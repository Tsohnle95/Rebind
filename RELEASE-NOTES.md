# Peripheral Configurator 0.1.0 — release notes

Local macOS release for the owner's two wired peripherals. Built and tested on
macOS 27.0.1 (26A434), Apple Silicon arm64.

## Install and launch

1. `open "dist/Peripheral Configurator.app"` (or double-click it).
2. The window lists the Sensei 310 first and selects it automatically, loading the
   saved “Daily” profile.
3. Configure, press **Apply**; use **Undo changes** to revert to the last applied
   values. The button text and status line state exactly what is sent.

Build from source:

```sh
cargo build --workspace --release --locked
./scripts/package-macos.sh        # ad-hoc bundle
./scripts/verify.sh               # fmt + clippy + tests + build + bundle
```

## What is released

| Device | Controls |
|---|---|
| SteelSeries Sensei 310 (`1038:1722`) | logo RGB, wheel RGB, DPI presets 1/2, preview, apply, undo, explicit Save to device (overwrite acknowledgement), profile save/load |
| Corsair K95 RGB Platinum (`1b1c:1b2d`) | static whole-keyboard RGB, exit software lighting (always available), profile save/load |

Defaults stored in the “Daily” profile: mouse logo + wheel `#00ff00`, DPI
800/1600; keyboard `#0000ff`.

## Behaviour to know

* Sensei lighting/DPI/buttons are volatile unless **Save to device** is used;
  a replug restores the device's stored state. Save cannot be undone because
  the previous onboard values cannot be read back.
* K95 lighting is host-owned while the app runs; it ends when the app quits or
  when **Exit software lighting** is pressed. If the process is killed, the
  keyboard can be recovered from the next launch with that button (or a replug).
* The app keeps no resident helper or login item. Closing the window ends the
  product's processes.
* Profiles are versioned JSON in
  `~/Library/Application Support/dev.periferal.configurator/profiles.json`;
  writes are atomic and a corrupt file is reported without being overwritten.

## Not offered / not verified

* K95 onboard save, per-key/LightEdge lighting, G-key bindings.
* K95 hardware key remapping (absent in firmware). The macOS host-only
  `UserKeyMapping` path was accepted by the firmware but had no typing effect on
  macOS 27 and is **not released**.
* Sensei Save requires an explicit owner decision; not exercised for acceptance.
* DPI raw-count doubling is **not measured or claimed** (needs a mechanical
  motion fixture); the toggle's visible speed change is owner-observed.
* Remaining acceptance rows (permissions, vendor-inactive, physical replug
  batch, sleep/wake, VoiceOver, fresh-profile UI) are listed in
  [GAPS.md](GAPS.md).

## Signing and distribution

The bundle is ad-hoc signed (`dev.periferal.configurator`) and locally verified.
Hardened-runtime signing was tested. Notarization and Developer ID signing are
pending: this machine has no Developer ID identity, so `spctl --assess` rejects
the unnotarized ad-hoc bundle as expected.

## Evidence

* [STATUS.md](STATUS.md) — resume checkpoint and exact commands.
* [evidence/acceptance-matrix.md](evidence/acceptance-matrix.md) — per-capability
  fixture / USB / physical evidence.
* [evidence/build-verification.txt](evidence/build-verification.txt) — latest
  end-to-end verification output.
* [evidence/performance.md](evidence/performance.md) — M3 measurements.
* [evidence/sources.md](evidence/sources.md) — pinned protocol references and
  licence obligations.
