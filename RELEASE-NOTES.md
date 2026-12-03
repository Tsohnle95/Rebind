# Peripheral Configurator 0.1.0 — release notes

Local macOS release for the owner's two wired peripherals. Built and tested on
macOS 27.0.1 (26A434), Apple Silicon arm64.

## Interface

The window is a dark gaming console: device cards in the sidebar, lighting cards with sliders and live swatches, large DPI cards with an ACTIVE badge from the device readback, a visual eight-button grid, a quick color palette for the keyboard, and a persistent action bar with Apply, Undo and Save. Profiles live in the sidebar.

![Mouse panel](evidence/ui-gaming-2026-12-02.png)
![Keyboard panel](evidence/ui-keyboard-2026-12-03.png)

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
| SteelSeries Sensei 310 (`1038:1722`) | logo RGB, wheel RGB, DPI presets 1/2, **Set current DPI verified by device readback**, **side-button remapping with the full eight-button map and restore-default**, preview, apply, undo, explicit Save to device (overwrite acknowledgement), profile save/load |
| Corsair K95 RGB Platinum (`1b1c:1b2d`) | static whole-keyboard RGB, exit software lighting (always available), profile save/load |

Defaults stored in the “Daily” profile: mouse logo + wheel `#00ff00`, DPI
800/1600; keyboard `#0000ff`.

## Keyboard customization

The keyboard panel includes a clickable K95 layout, ordinary-key host remapping (Bind Key / Reset Host Maps), and a Start/Stop **Scan G-Keys** control. The scanner puts the keyboard into Corsair software input mode and reports which of G1–G6 are seen, then restores hardware mode. G-key binding is implemented host-side: in software mode, bits 120–125 are detected and the action is injected. Each of G1–G6 accepts a macro expression: a key (`b`), a chord (`cmd+shift+4`), text (`text:hello`), or a sequence (`cmd+c, cmd+v`). Actions persist in `gkeys.json`. G1 -> B was physically confirmed; chords/text/sequences use the same event path. It requires macOS Accessibility permission, runs only while Start G-Key Remap is active, and restores hardware mode on stop.

## Behaviour to know

* DPI changes are written to the active preset and verified with the device's `0x92` readback; the window reports the active preset and both stored values. The active preset itself is chosen by the mouse's hardware button.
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
  `UserKeyMapping` path is now proven in a CLI test (`a`→`b`, Shift+A→B,
  built-in keyboard unaffected, auto-restore) but remains **CLI-only and
  experimental**, not offered in the window.
* Sensei Save requires an explicit owner decision; not exercised for acceptance.
* Raw-count doubling is **not measured**; it is no longer used. DPI accuracy is
  proved by exact readback, and the DPI button's speed change is owner-observed.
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
