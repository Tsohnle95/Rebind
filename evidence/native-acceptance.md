# Native UI owner acceptance

Automated status (2026-12-13): pages/dialogs/menus/toast render offscreen;
workspace tests and all-target clippy pass; installed six-page cycle is
16.1-17.8 MB; read-only real-device policy reports SenseiApply/K95Color and
remap auto-start eligibility. No hardware write, G-key capture or input
injection has been performed by the agent.

The rows below are deliberately **not checked**. They require the owner at the
keyboard/mouse and a reversible device state.

## Preconditions

- `~/Applications/Rebind.app` installed (SnapNote-signed, bundle id
  `dev.periferal.configurator`).
- For G-keys: System Settings → Privacy & Security, grant the app Accessibility
  (post keys) and Input Monitoring (read the K95 0x03 report). These are separate
  grants.
- Optional backup: `~/Applications/Rebind-Slint-backup.zip`.
- Use a temporary config for experiments:
  `PERIFERAL_CONFIG_DIR=$(mktemp -d) open "$HOME/Applications/Rebind.app"`.

## Rows

| Check | Expected | Status |
|---|---|---|
| Launch | native window on AOC, “Rebind”, no Dock takeover; close exits cleanly | unverified by owner |
| Sensei lighting | Apply logo/wheel colour; device changes; undo restores staged value | unverified |
| Sensei DPI | 2-4 presets select/edit; Apply writes; CPI button cycles; host cycle keeps up | unverified |
| Sensei buttons | capture key/mouse, clear/defaults, Apply; side button behaviour | unverified |
| K95 lighting | Apply/Stop; software lighting enters and exits; typing still works | unverified |
| K95 bind | per-key inspector, Bind key destination, Clear; behaviour in host | unverified |
| G-keys | Start/Stop, ACTIVE badge, physical G1-G6 capture, chords/text macro | unverified |
| Profiles | save/new/rename/delete/load; save-to-mouse flash confirmation | unverified |
| Launch auto-apply | reopening restores saved Sensei/K95 profile without manual Apply | unverified |
| Memory | Activity Monitor footprint stays under 20 MB during a normal session | unverified |

Stop any K95 software lighting with Stop or `periferal k95-leave --yes` before
unplugging. If a test writes a colour/DPI/button map, restore the owner profile
through Load → Apply.
