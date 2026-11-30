# gpui-inspector design

A UI debugger for Desktop Phoenix: point at Discord's window and see the view under the cursor
(Rust type path), its ancestor views, element bounds, element id and style where known, and view
state fields where underive has a layout.

## Where it runs

Agreed: a library crate here that Sunbird's desktop runtime calls into, served through
Sunbird's existing debug shell (127.0.0.1:4242, token-gated) and shown as an Inspector tab in
Sunbird's DevTools window. Reasons: Sunbird's hook crate runs ShadowHook in unique mode, so a
second injected DLL with its own hook engine can't safely hook the same GPUI functions; Sunbird
already has the loopback server, the token, and the DevTools window; and its rules put binary
locators in `crates/sigs`. The Sunbird side would be a dependency and a few lines of glue, which
this repo writes down for whoever owns Sunbird rather than committing there.

For the first prototype only, a standalone DLL injected with `phoenix-inject` into a Discord
started without Sunbird, so nothing in Sunbird has to change to prove the mapping works.

## Hover to element to view

Observed in build gb71ec80:

- GPUI passes `type_name::<V>()` to its entity-update helper (1,758 view names).
- Per-view render entries exist (PanelView at RVA 0x454d9c0), reached through closure vtables
  given to a shared function with 1,276 callers.
- Discord ships its own bug-reporter element picker
  (`discord_desktop_devtools::nav::bug_reporter::picker::ElementPicker`, with
  `features_ui::element_picker::PickerOutline` and `platform::render_highlight::Overlay`).
- `Div::new` does not store a source `Location`, so GPUI's own inspector (which records
  `file:line` per element) is not compiled in.

Plan, in order of preference:

1. Reverse the ElementPicker: if it already hit-tests the element under the cursor, call it.
2. Otherwise record each frame's views as GPUI lays them out: name (from the update helper),
   entity id, and bounds (from the view element's prepaint), nested by call order. A hit test is
   the deepest recorded view whose bounds hold the point; its chain is the ancestry.
3. Element detail (id, style) from `Div::id` and the hitboxes GPUI registers during prepaint.

## Interface

A human tool (agreed 2026-11-30: no agent API beyond what the page itself needs). A hover mode
outlines the hovered view in Discord's window and shows its chain, bounds, id and state in the
DevTools Inspector tab. The page reads `GET /inspect/at?x=&y=` and `GET /inspect/tree` from the
debug shell.
