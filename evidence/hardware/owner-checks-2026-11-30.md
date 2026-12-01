# Owner-observed hardware checks — 2026-11-30

Owner present, watching the devices. Commands were run from the CLI only; no
window was opened for these checks. Host macOS 27.0.1 (26A434), arm64. Both
devices attached. `iCUEUpdateService` was running (iCUE5's updater); the main
iCUE app, SteelSeries GG/Engine and their device daemons were not observed.
The device paths below do not go through vendor software.

## 1. Sensei 310 logo colour

```
periferal sensei-logo --color '#00ff00' --hold 20 --yes
```

Wrote FEATURE `5b0000e803...01ff0000ff0000` (35 B payload / 36 B framed).

Observed: **logo turned solid green**; pointing/clicking unaffected.
Persistence: no `0x59` save was sent, so this was volatile. The owner then asked
to keep green as part of a saved profile rather than restoring a different
colour; restore path is unplug/replug (device-stored lighting) or re-applying a
profile.

## 2. K95 static colour and typing

```
periferal k95-color --color '#0000ff' --hold 20 --yes
periferal k95-color --color '#00aa44' --hold 25 --yes     # typing window
```

20-packet plan: software-mode entry (routing table for 152 keys), 12 colour
packets, then `07 04 01` twice.

Observed: **all keys turned blue** in the first run. In the second run the owner
**typed while software lighting was active and typing worked normally**. After
the automatic exit sequence, **onboard lighting returned** within the expected
time. No keepalive traffic; the exit sequence is sent by the tool and by the
app's worker on quit.

## 3. Sensei independent zones and DPI

```
periferal sensei-apply --logo '#00ff00' --wheel '#0000ff' --dpi1 800 --dpi2 1600 --yes
```

Observed: **logo green and wheel blue at the same time**, pointer unaffected.
Owner pressed the mouse's DPI button and **the pointer speed changed**, matching
the two presets. Raw-count doubling at 800 vs 1600 was not measured (no ruler
test yet); this is recorded as the remaining card 04 measurement.

## 4. Stored profile

Owner asked to keep green mouse (logo + wheel) and blue keyboard as a profile.
Saved through `periferal profile-save` to
`~/Library/Application Support/dev.periferal.configurator/profiles.json`
(schema 1, ids `default-sensei-310` / `default-k95-platinum`, name "Daily").
The final state applied to the mouse after the zone test was logo+wheel green,
DPI 800/1600, again volatile (no save).

## Restore status

* Mouse lighting/DPI: not saved; unplug/replug restores the device-stored state.
  The saved profile reapplies green/800/1600 on demand.
* Keyboard: exit sequence sent; onboard lighting confirmed back.
* No flash write of any kind was performed during these checks.
