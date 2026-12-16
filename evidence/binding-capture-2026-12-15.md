# G-key binding/capture regression — 2026-12-15

Verified through the real installed window with CUA window-directed input.

Root causes:
1. The borderless NSPanel answered canBecomeKeyWindow=false. The window could not
   become key, so keyDown never fired and macOS beeped every unhandled key. Esc
   (the only capture cancel) was unreachable.
2. In G-key capture a page-3 mouse click was swallowed. Clear could not be
   clicked while capture was active, making the UI appear frozen.
3. Clear wrote GAction::Key{usage:4} ("A"), the old factory-default sentinel.
   A remained a real injected A whenever any other slot was bound.
4. Native binding edits persisted gkeys.json but never requested a replacement
   remap; the worker kept the old [GAction;6] snapshot.
5. Clearing the last binding had no supervisor Stop transition.
6. Schema 2 could not distinguish a default/cleared Key{4} from an intentional A.

Fixes:
- RebindPanel NSPanel subclass: canBecomeKeyWindow/canBecomeMainWindow = true.
- Page-3 mouse click cancels capture and falls through to the button/anchor.
- Clear stores empty Text. Schema 3 stores clears unambiguously and migrates
  schema-2 Key{4} to unbound once; intentional A in schema 3 round-trips.
- GAction::is_cleared covers empty Text and empty Sequence; worker skips them
  without posting or logging.
- Native edit/clear/macro requests a supervisor replacement. A Start/Restart
  dropped because the worker is busy is retained and retried.
- Supervisor stops a running session when the last binding disappears.
- K95Color on a new control path explicitly replaces a listener stuck in
  timeouts (raw polling made that necessary; raw reader is now removed).
- Native and Slint path-only reconnect clears claims even when Sensei is
  selected; native Poll refreshes after the 4 s backstop.
- Default bindings are six cleared slots.

Real-window proof (PID 29439, installed build):
- Click G1 -> Set binding -> press B: UI changed Unassigned -> B.
- gkeys.json G1: {"type":"key","usage":5}.
- scan log map: G1=B ... (K95RemapStart replaced old map).
- Click Clear: UI Unassigned; gkeys G1 {"type":"text","text":""};
  scan log map G1=Not bound.
- Final installed PID 30625 loads G1=Not bound and binds G2..G6 as before.

Automated tests added:
- cleared_gkey_slots_post_nothing_but_other_slots_still_work
- clearing_the_last_binding_stops_an_active_remap_once
- a_native_binding_edit_requests_a_replacement_session
- an_explicit_remap_start_request_replaces_an_active_session
- schema_two_key_four_sentinel_migrates_to_cleared
- a_replugged_k95_with_the_same_identity_still_sets_reconnect_by_path
- a_path_only_k95_reconnect_reapplies_even_when_sensei_is_selected
- a_new_colour_path_replaces_a_listener_stuck_in_raw_timeouts
- poll_is_a_refresh_backstop_not_a_permanent_refresh_storm

Memory status (NOT fixed):
- Fresh installed build: 16.3 MB with 4,343 HIDElement/HIDLibElement objects.
- After real key-window capture use: 18.8-19.1 MB; heap live objects stay flat.
- IOHIDDeviceGetReport polling was removed: Apple documents it for output/feature
  only, and the live scan saw zero 0x03 reports after 3.36M polls.
- IOHIDEventSystemClient was prototyped: K95 SupportedHIDEventMask has no
  VendorDefined bit and the HID driver never emits its 0xFFC0 report as an
  IOHIDEvent. Not viable.
- IOHIDAPI itself does not enumerate elements; IOKit creates the 4,343 element
  graph when the input-report callback is registered.
- Process lifetime malloc pressure relief was measured: it swaps pages but
  does not reduce the 2.2 MB post-key-window malloc fragmentation.
- Current architecture therefore cannot reach 15 MB with working K95 input and
  a key-window AppKit UI. A structural change is still required.
