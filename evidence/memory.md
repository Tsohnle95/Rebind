# Memory: the 3 GB HID leak and the steady-state result

**Symptom (2026-12-12):** Activity Monitor showed Rebind at **3.08 GB** memory,
13 threads, 10,854 ports, 16.8% CPU after 26 hours. `vmmap` showed a 3.1 GB
physical footprint with **3.0 GB in `Malloc Small` swapped out**; RSS was only
15.9 MB, which is why the process still looked "idle" while the footprint grew.

## Root cause

`heap` named the leak precisely:

| Object | Count | Bytes |
|---|---:|---:|
| `HIDLibElement` | 5,260,146 | 842 MB |
| `HIDElement` | 5,260,146 | 673 MB |
| `NSConcreteMutableData (Bytes Storage)` | 1,501,675 | 673 MB |
| `CFData` | 5,260,437 | 337 MB |
| `CFString` | 2,256,922 | 240 MB |

The host DPI cycle polled the Sensei every **120 ms**. Each poll called the
transport factory and opened a fresh HIDAPI control handle. On macOS each open
leaks a HID element graph of roughly 4 KB. The arithmetic matches exactly:

```
8.33 opens/s * 26 h * 3600 s = ~780,000 opens
780,000 * ~4 KB             = ~3.1 GB
5,260,146 HIDLibElement / 780,000 opens ~= 6.7 elements per open
```

The 120 ms cycle was also setting two unused Slint properties on every poll,
forcing an 8 fps repaint and the 16.8% idle CPU.

## Fix

1. `worker.rs` keeps **one** `Box<dyn Transport>` for the DPI cycle
   (`sensei_cycle`). It is reused across polls and closed before any normal
   Sensei command (apply/preview/save/query/button) opens its own transport.
2. The window timer no longer writes `active-preset` / `current-dpi` (neither
   is painted by the F01 pages). It updates the state only when the value
   changes, so the idle window does not repaint at 8 fps.
3. `cycle_polls_reuse_one_open_transport` counts opens across two polls and
   asserts exactly one. It will fail if a future change reopens per poll.

## Measured steady state

New process launched at 21:36:34, measured with `vmmap -summary` and `heap -s`:

| Metric | Before | After |
|---|---:|---:|
| Physical footprint | 3.08 GB | **43.9 MB** (peak 45.6 MB) |
| HIDLibElement / HIDElement | 5,260,146 / 5,260,146 | **4,364 / 4,364, flat** |
| CPU (idle) | 16.8% | **1.1–1.4%** |
| Threads | 13 | 12 |
| Uptime at measurement | 26 h | 7 min 19 s |

The footprint was **43.9 MB at every 60-second sample for more than five
minutes**; the HID object counters stayed at exactly 4,364. The full sample log
is [performance/memory-watch-2026-12-12.txt](performance/memory-watch-2026-12-12.txt).

Reproduce:

```sh
PID=$(pgrep -f 'Applications/Rebind.app/Contents/MacOS/Rebind' | head -1)
vmmap -summary "$PID" | grep 'Physical footprint'
heap "$PID" -s | grep -E 'HIDLibElement|HIDElement'
```

## What is not claimed

This is a **44 MB steady-state GUI**, not 5 MB. Slint, the window server
connection, the font database and the rendered 1200 x 760 surface are the
floor; the app's own HID/state allocations are a few MB. Getting to single-digit
MB would mean replacing the Slint GUI with a CLI/TUI, not another allocation
tweak. What is proven is that the unbounded HID growth is gone: 3.1 GB ->
43.9 MB, flat for five minutes and 70x smaller.


## Why 15–20 MB is not reachable with this GUI

Measured after the leak fix, all at the same 1200 × 760 layout:

| Configuration | Physical footprint |
|---|---:|
| Layout lab: same Slint/winit backend, no HID/AppState/worker | **33.6 MB** |
| Shipping F01 window at 1× | **43.5–45.2 MB** |
| Shipping F01 window on the 2× Retina display | **79.5 MB** |
| F01 with Slint's `accessibility` feature removed, 1× | **42.8 MB** |

The app-owned delta over the bare Slint/winit floor is about 10 MB: decoded
device art (~4.6 MB), HIDAPI's device graph (~1.2 MB), state/worker/threads, and
accessibility. Even deleting every one of those would land near the 33.6 MB
floor. Disabling accessibility saved under 1 MB and would remove the labels the
F01 markup carries.

A 15–20 MB target therefore requires not using this Slint/winit window at all:
a TUI/CLI front end can be single-digit MB, or a custom native renderer would
need to replace the toolkit. It is not an allocation-tuning problem.


## Native floor research

Bare native AppKit windows were built and measured locally: Objective-C + Cocoa
= **24.0 MB**, Swift + AppKit = **28.1 MB** (1200 x 760, one text draw, no app
code). Reported figures for the lightweight Rust stacks are higher: egui glow
31 MB Task Manager / 53 MB working set, egui wgpu 90-142 MB, and Makepad's empty
window around 300 MB on Linux. `softbuffer` still sits on winit/AppKit and
provides no widgets.

The GUI floor is therefore the window server plus AppKit, not Slint. A native
custom AppKit/CoreGraphics rewrite can plausibly reach **24-30 MB**, but not the
15-20 MB target; sub-20 MB with a graphical window is not supported by any
measured stack. Details and test sources: [native-floor/README.md](native-floor/README.md).


## Pre-rendered native path to 20 MB

A borderless native window with the complete F01 Lighting page presented as a
1200x760 CGImage measured **16.8 MB** (peak 23.1 MB) on the AOC 1x display. The
same page drawn live with AppKit paths/text/images measured 24.1 MB; a plain
borderless window is 13.3 MB. The static-skin + dynamic-overlay architecture
therefore has ~3 MB of headroom under 20 MB for the Rust core/worker and the
dynamic controls. See [native-floor/README.md](native-floor/README.md).
