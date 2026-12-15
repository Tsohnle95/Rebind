# Gaps and blocked capabilities (Mac release 0.1.0)

This is the concise release gap list. The evidence classes behind each row are
in [evidence/acceptance-matrix.md](evidence/acceptance-matrix.md); the resume
checkpoint is [STATUS.md](STATUS.md).

## Awaiting the owner (physical observations)

| Gap | Exact action | Expected observation | Restore |
|---|---|---|---|
| K95 Apply from the window | Select the keyboard, Apply, type, close | keys blue, typing works, onboard lighting returns on quit | exit sequence is automatic |
| Vendor services explicitly inactive | Quit iCUE and SteelSeries services, repeat one colour check | same effects with vendors stopped | n/a |
| 50× physical attach/detach | Replug each device 50 times with the app open | rows recover, no growth or stuck handles | n/a |
| Sleep/wake | Sleep the Mac, wake, re-select a device | discovery recovers, no stale sessions | relaunch if needed |
| VoiceOver / keyboard navigation | Tab through device list, colours, DPI, Apply; read labels with VoiceOver | all controls reachable and labelled | n/a |
| Permission prompts | Revoke/deny any requested access; inventory should still work | ordinary input unaffected; dependent feature reports denied | re-grant in System Settings |
| Fresh-user-profile launch | Move the app to a clean account (or empty config dir) and launch | first-run defaults, profile save works | remove the new config dir |
| Sensei Save | Only with explicit overwrite approval | settings survive power cycle | cannot restore old values (no read-back) |

## DPI verification

DPI is set and verified through the device's own `0x92` settings readback:
it reports the active preset and both stored DPI values. `sensei-dpi-set`
writes the active preset and refuses to report success unless the readback
matches. A hardware check set the active preset to 1000 DPI and restored 1600,
both confirmed by readback. The earlier hand-motion raw-count procedures were
removed.

## Blocked by hardware/protocol

* **K95 onboard save**: the only persistent field (`0x14`) has no documented
  read-back or backup; writing it could destroy the owner's onboard profile.
  Volatile Apply is offered instead; no save claim is made.
* **K95 per-key lighting / LightEdge**: LED scancode tables exist upstream but
  physical per-key verification has not been done, so no key/zone controls are
  offered.
* **K95 G-keys**: no verified hardware assignment path and no per-device host
  isolation; not offered.
* **K95 host-only key remap**: the earlier no-effect result was a bug in this
  CLI (it wrote bare usage `4/5` instead of Apple's `0x700000000 | usage`).
  Fixed; the property reads back `0x700000004 -> 0x700000005` and the owner
  typed `aaaa` on the K95, receiving `bbbb` (2026-12-01); Shift+A produced
  capital B, the built-in keyboard stayed unaffected while active, and holding
  an unmapped L opened the macOS accent picker, so the earlier no-repeat result
  is Press-and-Hold rather than a remap defect. Auto-restore works and no TCC
  prompt appears. G1 hides the cursor while held, produces no keyboard usage and
  has no verified hardware assignment, so G-key bindings are exposed as
  unavailable. The host remap itself stays CLI-only/experimental. See
  evidence/k95-host-remap.md.
* **Host key remap for keyboards other than the K95**: the mechanism is shared,
  the CLI accepts `--device <vid:pid>`, and the window's "Other input devices"
  dialog can remap a key on any attached keyboard that publishes vendor/product
  ids. Only the K95 path has been physically observed (the `aaaa` → `bbbb`
  check above); a second keyboard has not been rebound end to end in the
  window. The dialog itself is offscreen-rendered and unit-tested, not
  hand-driven with live hardware.
* **Generic mice cannot be rebound on macOS**: `UserKeyMapping` is a keyboard
  usage map. A mouse this build has no codec for is listed read-only; there is
  no host-side button remap. Do not claim one.
* **The Mac's internal keyboard is not a target**: it publishes no
  vendor/product id, so hidutil could only match it by product string. It is
  listed as built-in and read-only.
* **Windows/Linux host remap**: `hostkeymap.rs` compiles to `unsupported` there.
  Generic discovery works (HIDAPI bus type still reports USB/Bluetooth) but
  rows over-split because there is no `LocationID` equivalent wired yet.
* **K95 hardware key remap**: this PID has no key→key firmware field.

## Distribution and measurement

* No Developer ID certificate is available on this machine (only local signing
  identities), so hardened-runtime signing, notarization, stapling and
  `spctl` assessment are **pending**. The local `.app` is ad-hoc signed and
  verified.
* First launch immediately after boot was not isolated; compositor/display
  latency and keystroke-to-pixels are not measured (event-loop dispatch is).
* The physical 50× reconnect batch and kernel USB handle churn are not measured;
  only 50 simulated cycles are (0 failures, 0 KiB growth).

## Deliberately out of scope for 0.1.0

Factory reset, firmware updates, chord/macro engines, virtual HID drivers, and
any helper/login agent. Settings that need host assistance (K95 software
lighting) end when the app quits, and the app sends the documented exit
sequence; there is no resident process.
