# Mac release acceptance matrix (draft, awaiting owner hardware rows)

This matrix separates evidence classes on purpose. A fixture pass, a successful
USB transfer and a physically observed effect are different facts, and only the
last one can release a user-visible control.

Status legend: **fixture** = encoder/golden-report test; **USB** = the write was
accepted by the device (transport result); **physical** = the owner observed the
effect; **n/a** = not applicable.

Window presentation is a separate evidence class. The F01 "Still" port has its
own record in [ui-f01-still.md](ui-f01-still.md): reference and port captures at
1200 × 760, measured pixel deltas, the layout constants, and the font-face
caveat. It does not promote any hardware row.

| Capability | Device / collection | fixture | USB | physical | Quit behaviour | Power-cycle behaviour | Undo | Permission | Release status |
|---|---|:--:|:--:|:--:|---|---|---|---|---|
| Firmware read | Sensei `1038:1722` / `ffc0:0001` | pass | pass (`24 01` → 1.24) | n/a (read-only) | none | none | n/a | none needed | released |
| Firmware read | K95 `1b1c:1b2d` / `ffc2:0004` | pass | pass (feature-latched `0e01...` → 3.41) | n/a | none | none | n/a | none needed | released |
| Logo RGB | Sensei / `ffc0:0001` | pass | pass | **pass** (solid green, pointer fine; 2026-11-30) | volatile: revert on replug (unverified) | reverts unless saved (unverified) | re-apply / replug | none needed | released |
| Wheel RGB | Sensei / `ffc0:0001` | pass | pass | **pass** (blue simultaneously with green logo; 2026-11-30) | as above | as above | re-apply / replug | none needed | released |
| Lighting OFF switch | Sensei / `ffc0:0001` | pass (black static-lighting frames; profile round trip; apply, launch, reconnect and undo tests) | not sent (fixture/UI plumbing only) | **not physically observed**: the owner must confirm OFF darkens logo+wheel and re-enabling restores the stored colours | volatile unless saved; APPLY carries black while off | reverts on replug (unverified) | Undo restores the switch and stored colours, then previews | none needed | **fixture-only pending owner physical confirmation**; a flash save with lights off would store black irreversibly, so SAVE TO MOUSE is refused until lighting is re-enabled |
| DPI preset 1/2 | Sensei / `ffc0:0001` | pass | pass | **pass** (active preset set to 1000 and restored to 1600, both confirmed by `0x92` device readback, 2026-12-01; owner also observed DPI-button speed change) | volatile without Save | reverts without Save (unverified) | re-apply / `sensei-dpi-set` | none needed | released; Rebind host-cycles 3/4 logical presets by rewriting the inactive slot, so the CPI button can walk more than two values; raw-count doubling not measured and no longer used |
| Eight-button map | Sensei / `ffc0:0001` | pass | pass | **pass** (side button typed 'b'; other buttons/click fine; 2026-11-30) | volatile without Save | reverts without Save (unverified) | re-apply full map | none needed | released via CLI (not yet in window) |
| Save to device | Sensei / `ffc0:0001` | pass | not sent | n/a | persistent | persistent | **cannot restore old values** | none needed | **blocked on owner decision** (flash write; no read-back) |
| Static keyboard RGB | K95 / `ffc2:0004` | pass | pass | **pass** (all keys blue; typing worked in software mode; 2026-11-30) | ends when app quits (exit sequence sent) | onboard lighting returned after exit | Stop lighting / quit | none needed | released |
| K95 mode exit | K95 / `ffc2:0004` | pass | pass | **pass** (onboard lighting returned after automatic exit; 2026-11-30) | sent on quit and on STOP LIGHTING; the three-packet exit restores onboard lighting (`07 05 01`) then sends two `07 04 01` routing packets | unplug also exits | `k95-leave` | none needed | released |
| K95 remap/scan exit | K95 / `ffc2:0004` | pass | not sent | not separately observed | stops software input without restoring hardware lighting: two `07 04 01` packets and no `07 05 01`, so a live colour session survives | replug or `k95-leave` if a lighting session was also live | `k95-leave` | none needed | fixture-only; physical check pending |
| K95 lighting key identity | K95 `0x03` report | pass (`0x03` bit 71 only; generic HID brightness usages are unverified and inactive) | n/a (read-only) | observed in the owner's key log before the consolidated pass (`/tmp/periferal-k95-keys.log`) | n/a | n/a | n/a | Input Monitoring to read `0x03` | released as the brightness/profile key identity |
| K95 lighting burst timing | K95 / `ffc2:0004` | pass (12-packet colour re-send, no injected sleeps) | pass | measured **11-23 ms** per 12-packet brightness re-send in the consolidated pass | n/a | n/a | n/a | none needed | fixture plus on-machine timing; no physical LED claim |
| Onboard save (K95) | K95 / `ffc2:0004` | n/a | not attempted | n/a | n/a | n/a | n/a | n/a | **blocked**: no documented, restorable format; not offered |
| Hardware key remap (K95) | K95 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | **blocked**: no key→key field on this PID |
| Host-only key remap | K95 via `hidutil` | pass (merge/conflict tests) | property `0x700000004 -> 0x700000005` (bug fixed 2026-12-01) | **pass: `aaaa`→`bbbb`; Shift+A→B; built-in keyboard stayed `aaa`; auto-restore cleared it** | lost on reconnect (host property) | not tested | `k95-keymap --restore` | no prompt appeared (service property) | **CLI-only / experimental**; held-L baseline confirmed Press-and-Hold, so repeat is not a remap defect |
| G-key binding | K95 | pass (action persistence, decoded chords, keypad posting) | n/a (host posting) | not physically observed | lost on app exit (host process) | n/a | clear/rebind | Accessibility to post; Input Monitoring to read `0x03` | implemented in the window and tests; **physical output pending** |
| Per-key lighting / LightEdge | K95 | not implemented | n/a | n/a | n/a | n/a | n/a | n/a | **not offered** (no validated key/zone addressing yet) |
| Second identical device | any | pass (ambiguous-row unit test) | n/a | pending owner | n/a | n/a | n/a | n/a | owner must select target; never auto-writes |
| Device list / selection | both | n/a | n/a | **pass** (two rows, selectable, 2026-11-30); native StandardListView with keyboard/arrow navigation and accessible labels | n/a | n/a | n/a | none | released |
| Replug row refresh | both | n/a | n/a | **pass** (mouse row returned in ~5 s, 2026-11-30) | n/a | n/a | n/a | none | released |
| Clean window close | both | n/a | n/a | **pass** (no product process remains, 2026-11-30) | settings end as documented | n/a | n/a | none | released |
| Fresh profile startup | n/a | n/a | n/a | **pass** (empty config dir, self-check exit 0) | n/a | n/a | n/a | none | released |
| Corrupted profile startup | n/a | n/a | n/a | **pass** (invalid JSON warned, empty set, file untouched, exit 0) | n/a | n/a | n/a | none | released |
| Unknown device | any | pass (discovery-only) | n/a | n/a | n/a | n/a | n/a | n/a | discovery only |
| Vendor apps closed | both | n/a | read/query verified with iCUE/GG not running | pending owner with vendor services inactive | n/a | n/a | n/a | n/a | awaiting hardware |

## Owner checks already performed (2026-11-30)

See `evidence/hardware/owner-checks-2026-11-30.md`: Sensei logo green, wheel
blue simultaneously, DPI toggle changed pointer speed, K95 all keys blue,
typing during software mode, onboard lighting restored after exit, side button
typed 'b'. A profile with green mouse (logo+wheel) and blue keyboard was stored.
The K95 host-only key remap was tested and had **no typing effect**; it is not
released.

## Owner checks that would promote remaining rows

1. `sensei-button --index 5 --keyboard 0x68 --yes`, press the side button in a
   blank document, expect F13 (or the chosen key), confirm the other buttons and
   primary click still work, then replug (nothing saved).
2. With the app open, unplug and replug each device; confirm rows disappear and
   return and that typing/pointing never stops.
3. Revisit the host-only remap only with a service-targeted property write
   (all K95 keyboard services, or IOKit setProperty); do not release until a
   key actually remaps.
4. Quit iCUE's updater and SteelSeries services (or confirm they do not touch
   the devices) and repeat one colour check each.
5. 50 physical attach/detach cycles for the footprint/retained-object batch.
6. Raw-count DPI doubling at 800 vs 1600 with a short ruler test.

Every command prints exactly what it will send and requires `--yes`; dry runs
(`--dry-run`) print the bytes without touching a device.
