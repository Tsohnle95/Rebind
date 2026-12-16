# Rebind

I built Rebind in protest against Corsair’s iCUE. I really don’t think I should have to Google how to change the colour of my keyboard.

I started with the two devices sitting on my desk. If you’ve got a **SteelSeries Sensei 310** or a **Corsair K95 RGB Platinum** and an Apple Silicon Mac, here’s what you can do with it so far.

![Rebind showing the Sensei 310 with its logo selected and a colour picker beside it](https://raw.githubusercontent.com/Tsohnle95/Tsohnle95.github.io/4922ea363ea03eb77daa3893b7085c0b9ab3a6b3/img/rebind.png)

## The mouse

I know where the logo is on my mouse. I couldn’t tell you whether it’s “Zone 1” or “Zone 2.” So I put the mouse right in the window and made the logo clickable.

You can change the logo and scroll wheel colours separately, remap the seven buttons and set up to four DPI presets. The first two live on the mouse. Rebind handles the extras while it’s running. **Save to mouse** writes supported settings to the device.

## The keyboard

![Rebind showing the K95 with G1 selected and assigned to Command Shift 4](https://raw.githubusercontent.com/Tsohnle95/Tsohnle95.github.io/4922ea363ea03eb77daa3893b7085c0b9ab3a6b3/img/rebind-keyboard.png)

Here I’ve set G1 to take a screenshot. You can assign a key, a shortcut or a text macro to a G-key and save different setups as profiles.

The Mac handles those bindings, so you’ll need to allow **Input Monitoring** and **Accessibility**. The K95 supports one colour across the keyboard in Rebind. That lighting lasts while the app is open. If it sticks after a crash, unplug the keyboard and plug it back in.

## Run it on your Mac

Rebind is still early. With Rust installed, run this from the repo root.

```sh
cargo run -p configurator
```

To make a standalone app, run `./scripts/package-macos.sh` and open `dist/Rebind.app`. For the hardware-free tests, run `cargo test --workspace --locked`.

[Why I built Rebind](https://tsohnle95.github.io/rebind.html) · [Release notes](RELEASE-NOTES.md) · [Hardware support and testing](evidence/acceptance-matrix.md)

<details>
<summary>Command-line reference</summary>

Rebind used to be called Peripheral Configurator. You’ll still see `periferal` in the command names.

| Command | What it does |
|---|---|
| `periferal inventory [--probe] [--evidence dir]` | read-only HID inventory: supported devices, plus every other attached pointer/keyboard with its transport and whether it is built in. `--probe` opens each collection in shared mode and reads its report descriptor |
| `periferal fw` | read-only firmware/identity queries for both devices |
| `periferal sensei-apply --logo '#00ff00' --wheel '#0000ff' --dpi1 800 --dpi2 1600 [--save] [--yes]` | ordered DPI + lighting transaction. Save is separate and writes flash |
| `periferal sensei-logo --color '#00ff00' --hold 20 [--then '#ff0000'] [--yes]` | temporary logo colour with replug/`--then` restore |
| `periferal sensei-button --index 5 --keyboard 0x68 [--save] [--yes]` | full eight-button map with one change |
| `periferal sensei-settings [--json]` | read-only `0x92` readback: active DPI preset and both stored DPI values |
| `periferal sensei-dpi-set --dpi-value <n> [--save] [--yes]` | write the active preset and verify the exact value by readback |
| `periferal k95-color --color '#0000ff' --hold 20 [--yes]` | enter software lighting mode, show a colour, then always send the exit sequence |
| `periferal k95-leave [--yes]` | send the exit sequence after an interrupted test |
| `periferal keymap [--device <vid:pid>] [--serial <s>] --list \| --set <src> <dst> \| --restore [--yes]` | macOS host-only key remap via the documented `UserKeyMapping` service property, for the K95 or any attached keyboard that publishes vendor/product ids. only this app's entries for that device are removed. `k95-keymap` remains an alias |
| `periferal k95-debug` | transport experiment for the vendor collection (read-only identity query) |

Every write requires `--yes`. `--dry-run` prints the exact bytes and sends
nothing.

</details>

## Licence

The core, host and CLI crates are available under MIT or Apache 2.0. The `configurator` app links Slint under its GPLv3 option and is GPL-3.0-only.

[Licence](LICENSE) · [Third-party notices](THIRD-PARTY-NOTICES.md) · [Protocol references](evidence/sources.md)
