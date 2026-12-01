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

## Not measured, and no longer requested from the owner

* **DPI raw-count doubling.** Setting a preset value does not activate it
  (`0x53` only stages values), and the hardware DPI button is the selector. Two
  attempts are recorded in `evidence/hardware/owner-checks-2026-11-30.md`
  (same-active-preset ratio 0.981; one toggle with uncontrolled travel 0.78).
  Establishing a true 2× ratio needs fixed travel. The guided page
  (`periferal-ui --dpi-guide`) uses fixed on-screen markers, disables pointer
  acceleration, records five passes per preset and rejects inconsistent windows;
  see [evidence/dpi-test-protocol.md](evidence/dpi-test-protocol.md). The
  improvised ruler/beep procedures remain withdrawn. The DPI feature is released
  on the owner-observed speed change; raw-count doubling is **not claimed** until
  the page's verdict is recorded.

## Blocked by hardware/protocol

* **K95 onboard save**: the only persistent field (`0x14`) has no documented
  read-back or backup; writing it could destroy the owner's onboard profile.
  Volatile Apply is offered instead; no save claim is made.
* **K95 per-key lighting / LightEdge**: LED scancode tables exist upstream but
  physical per-key verification has not been done, so no key/zone controls are
  offered.
* **K95 G-keys**: no verified hardware assignment path and no per-device host
  isolation; not offered.
* **K95 host-only key remap**: `UserKeyMapping` was accepted by `hidutil` but
  typing was unchanged on macOS 27, so it is experimental and not released.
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
