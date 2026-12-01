# K95 host key remap: root cause of the earlier failure

Apple's TN2450 requires `HIDKeyboardModifierMappingSrc/Dst` values in the form
`0x700000000 | usage` (keyboard usage page). The first attempt used `hidutil`
matching the K95 keyboard service and appeared to accept the mapping, but
typing was unchanged.

## Root cause

`k95-keymap --set 0x04 0x05` constructed `KeyMapping { src: 4, dst: 5 }`
instead of `KeyMapping::new(0x04, 0x05)`, so the property stored `4/5` rather
than `0x700000004/0x700000005`. Readback at the time showed `src 0x4 -> dst 0x5`,
which is not a keyboard-page mapping.

## Fix and readback

The CLI now expands bare usages to the documented form (full values are passed
through unchanged). After the fix:

```
$ periferal k95-keymap --set 0x04 0x05 --yes
Applied.
$ periferal k95-keymap --list
 * src 0x700000004 (usage 0x4) -> dst 0x700000005 (usage 0x5)
```

The service readback now matches Apple's documented value form. The test mapping
was removed immediately (`--restore`), leaving no entries.

## Physical result (2026-12-01)

With the mapping applied for 30 seconds and an automatic restore armed, the owner
typed `aaaa` on the K95; the text field received `bbbb`. Every `a` became `b` and
the rest of the sentence was unaffected. The restore ran on schedule and the K95
service now has an empty `UserKeyMapping`; no other HID service carried an entry.

## Second physical run (2026-12-01)

With A→B applied for 90 seconds and an automatic restore armed:

* **Built-in MacBook keyboard:** typing `aaa` produced `aaa` — unaffected, as
  expected from the service-scoped property.
* **Shift+A on the K95:** produced capital `B`, so the Shift modifier survives
  the remap.
* **Hold A on the K95:** one `b`, no auto-repeat. This is **not attributable**
  to the remap: `ApplePressAndHoldEnabled` is unset (macOS default), which makes
  letter keys open the accent picker instead of repeating in text fields. A
  baseline hold of an unmapped key is still needed to separate the two.
* No Input Monitoring/Accessibility prompt appeared; the service property did
  not require a TCC grant in this run.

The mapping restored automatically and no service carries an entry afterwards.
The capability stays CLI-only/experimental because the repeat behaviour is
unresolved and a denied-permission case has not been exercised.


## Repeat and G-key resolution (2026-12-01)

* **Held L with no mapping:** macOS opens the accent/character picker. The
  earlier single `b` while holding A is therefore macOS Press-and-Hold, not a
  remap defect; down/up and modifiers were observed directly (Shift+A -> B).
* **G1 on the K95:** holding G1 hides the mouse pointer and releasing restores
  it; no keyboard character is produced. `UserKeyMapping` cannot see the G-key
  and no verified hardware assignment API is available, so G-key bindings are
  exposed as **unavailable**. Chord/macro engines and virtual HID drivers were
  not added.

The ordinary-key path is now closed: map/restore, modifier, second keyboard
unaffected, auto-restore, no TCC prompt, primary click still works.
