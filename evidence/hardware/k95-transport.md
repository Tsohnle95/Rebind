# K95 RGB Platinum transport result (card 03 risk)

Measured on macOS 27.0.1 (26A434), arm64, with `hidapi` 2.6.7 and
`macos-shared-device`, vendor collection `ffc2:0004` on USB interface 1.

## What was sent

Read-only identity query, exactly the reference packet (64 bytes, unnumbered
output report, HIDAPI buffer = one leading 0 report-ID byte + 64 payload
bytes):

```
0e 01 00 00 00 … 00        (0x0e = CMD_GET, 0x01 = FIELD_IDENT)
```

The write returned success with the full 64 payload bytes; a short-write check
would have rejected anything less.

## What came back

`IOHIDDeviceGetReport(kIOHIDReportTypeFeature)` after the write returned 65
bytes: the leading report-ID byte followed by the 64-byte identity reply.

```
00 | 0e 01 00 00 01 01 00 01 29 03 03 03 1c 1b 2d 1b 01 01 00 01 c0 ff 40 00 01 00 00 00 02 00 02 02 01 00 …
```

| Field | Value |
|---|---|
| Firmware version (u16 LE at reply +8) | `0x0329` = 3.41 |
| Bootloader (u16 LE at +10) | `0x0303` |
| Vendor / product (+12, +14) | `0x1b1c` / `0x1b2d` |
| Poll-rate code (+16) | `0x01` = 1 ms |
| Layout (+23) | `0x00` = ANSI |

Three consecutive attempts produced byte-identical replies.

The interrupt IN pipe (64-byte input report on the same collection) produced no
data within 4 s, both before and after the write. The identity reply is latched
in the feature report on this host.

## What this establishes, and what it does not

Established:

* HIDAPI's output write on the exact vendor collection (`ffc2:0004`, interface
  1) reaches the board: the board answers the query that was written.
* A working request/response read path exists on current macOS without claiming
  an interface, seizing the keyboard or suppressing input: the feature report.
* The reply parses into a plausible, self-consistent identity block whose
  vendor/product match the USB IDs.

Not established:

* Whether the board *acts on* the 12-packet static colour/mode writes. The
  query proves the transport, not the effect; the colour path still needs an
  owner-observed physical check.
* Whether the same feature-latched reply behaviour occurs on other macOS
  versions or on Windows/Linux (cards 11/12).

No mode change and no persistent write was performed for this result, so
nothing needs restoring.
