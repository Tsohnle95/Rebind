# Guided DPI measurement page

This is the measurement procedure. It needs no ruler, no guessed distance, no
timed beeps and no hand-placed stops.

## Launch

```sh
./target/release/periferal-ui --dpi-guide
```

The page opens on the AOC display. It contains two fixed markers, **START** and
**END**, and a status area.

## Procedure

1. Put the mouse on the pad as usual. Click **Start window 1**.
2. The page moves the pointer to START. Guide the pointer across the page to
   END. The page counts the traversal, moves the pointer back to START and asks
   for the next pass; do five passes. Speed does not matter.
3. When window 1 finishes, the page shows the mean counts and the per-pass
   coefficient of variation, and tells you: **“Press the mouse's DPI button once,
   then click Start window 2.”**
4. Press the hardware DPI button once, then click **Start window 2** and guide
   five more passes between the same markers.
5. The page restores pointer acceleration and shows both means, both CVs, the
   ratio and a verdict.

## What makes it valid

* **Fixed cursor span:** the markers are at 15 % and 85 % of the same window, and
  the tool warps the pointer to START before every pass. No distance is guessed
  and no timing window is used.
* **Pointer acceleration is disabled** for the measurement (`HIDPointerAcceleration`
  set to 0 and restored afterwards), so raw HID counts across the fixed span are
  proportional to the active DPI preset instead of speed.
* **Five passes per window** with a **≤ 3 % per-pass CV** requirement. A higher CV
  means the pointer was lifted, cut short or the span changed; the page reports
  INCONSISTENT instead of producing a bogus ratio.
* **Hardware selector:** the DPI button is the documented way to change the
  active preset; the 0x53 command only stages values.

## Verdict rules (fixed in advance)

* Both windows 5/5 passes and both CV ≤ 3 %.
* Ratio (window 2 mean ÷ window 1 mean) within **1.90–2.10** → window 2 was half
  the DPI of window 1.
* Ratio within **0.47–0.53** → window 2 was double the DPI of window 1.
* Otherwise: **NO DOUBLING** — the preset change did not alter raw counts, and
  the DPI scaling claim stays unverified.

Raw counts, per-pass values, means, CVs and the ratio are shown on the page.
Results are recorded in `evidence/hardware/owner-checks-*.md` and the
acceptance matrix.
