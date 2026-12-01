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

## Still needed

One physical keypress: with the mapping applied, typing `a` on the K95 should
produce `b`, and the built-in keyboard should still type `a`. That single check
has not been run since the fix, so the capability remains unreleased.
