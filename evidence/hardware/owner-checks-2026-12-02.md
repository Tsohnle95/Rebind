# Owner checks — 2026-12-02

macOS 27.0.1 (26A434), arm64, app v0.1.0 arm64, both devices attached.
Corsair iCUE VirtualHIDDeviceDriver was **active** for these checks; the
vendor-inactive rerun is pending (requires iCUE removal/restart, see STATUS).

## Sleep/wake (app open, Sensei selected)

Procedure: Apple menu → Sleep, wait ~10 s, wake; window observed on the AOC.

Result: **pass**. The window returned with both rows (`SteelSeries Sensei 310 ·
ready`, `Corsair K95 RGB Platinum · ready`), status reported `2 supported (2
ready)`, no error text, and the process remained alive (`pid 89305`) with no new
crash report. No automatic re-apply was requested or observed.

Screenshot: `/Users/tdawg/screenshots/snapshot/2026-12-02-155021-PsDfds/capture.png`
(local path, not committed).
