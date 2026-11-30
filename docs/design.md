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

The prototype is a standalone DLL that `inject` loads into the running Desktop Phoenix (no
restart, so the owner's session stays as it is) and unloads again with `inject --eject`. It
carries its own copy of Sunbird's hook crate, which is fine only because it hooks functions
Sunbird leaves alone.

## Hover to view

Observed in build gb71ec80 (RVAs for orientation; the DLL finds everything by pattern):

- GPUI prepaints views through one shared function (RVA 0x8b47020, the "1,276 callers" function).
  Its arguments carry the view's `EntityId` (`edx` generation, `r8d` slot), a pointer to its
  layout bounds (argument 5, four `f32` in window logical pixels), the view (argument 7) and the
  window (argument 12). Sunbird's `observe` stub on its entry records each visit.
- It makes exactly one `call rel32` to the per-view prepaint (RVA 0xb017e80, call at 0x8b471d6).
  A view's child views only enter while that call runs, so wrapping it gives exact nesting.
- The view argument has three shapes, and each yields `type_name::<V>()`:
  `{fn, data}` where `fn` stores a literal name into the `AnyView` it builds (`lea`, `mov
  [rsi+28h]`, `mov [rsi+30h], len`); `{fn, data}` where `fn` copies an existing `AnyView`, which
  sits 8 bytes into `data` with its name at +0x28/+0x30; and `{&AnyView, ..}` from a third caller,
  where the `AnyView` starts with the same entity id. Names are also remembered per entity.
- Discord's GPUI fork (`gpui-pre`, with `discord_cached_views`) skips clean views above the shared
  function, so an ordinary frame only visits the path to whatever changed, and piecing those
  together left views where they were before they moved (scrolled rows, duplicated
  `MessagesView`s). So the tree only comes from full redraws: `WM_SETTINGCHANGE("ImmersiveColorSet")`
  sent to Discord's `Zed::Window`s makes GPUI redraw every view, 200 to 300 ms later (measured,
  about 160 views for the main window), and the largest frame within 500 ms of the request
  replaces the tree once that window is over. Discord skips some of those redraws (in one 20 s
  sample about half the rounds only saw ordinary frames of 4 to 54 views against full ones of about
  125), so a round's frame must hold at least half as many views as the tree it replaces, unless
  that tree is over 3 s old. The overlay asks again every 700 ms while the mouse
  is on Discord. Frames split only while no view's prepaint runs, when the first view comes again
  or after a 4 ms pause. GPUI draws nothing while Discord is covered, so the tree only fills in
  once Discord is visible.
- Hit test: of the roots holding the point, the one painted last (popovers and menus are roots
  of their own), skipping empty layers as large as the window, then the deepest chain under it. Equally deep chains go to the smaller innermost
  view, then to the one painted last: a message list's full-height `LeafView` is painted after
  its `RowView`s and would otherwise cover them.

## Elements inside a view

A view's own content (a message's avatar, name and text inside its `RowView`) is plain elements,
not views. GPUI's accessibility layer exposes them through UI Automation: about 790 elements in the
main window, each with a role, bounds that match the view bounds, and the GPUI element id as the
automation id (`rail-guild`, `sidebar-channel`, `user-panel-mute`,
`message-content-<message id>`). The overlay thread asks UI Automation for the element chain at
the mouse (`ElementFromPoint`, then parents up to the window) whenever the mouse moves. It never
asks from Discord's UI thread, since UI Automation answers by messaging that thread. Element names
can be message text, so they are only shown, never logged.

Measured on the owner's window: 163 views recorded, 149 named (the rest are mostly zero-size or
full-window layers, plus the composer). Hovering the server rail reports `gpui_base::root::Root`,
`discord_desktop::ui::rail::view::RailView`, `discord_desktop::ui::rail::tile_view::RailTileView`.

Not used, and why: Discord's bug-reporter `ElementPicker` only needs a region for a screenshot
(`picked-element.png`), and GPUI's own inspector is not compiled in (`Div::new` stores no source
`Location`).

Known limits: the tree is up to about a second old, and the inspector costs Discord a full redraw
every 700 ms while the mouse is on it. Hooking the view cache's skip would let ordinary frames keep
the tree current. Element styles and view state are not read yet.

## Interface

A human tool (agreed 2026-11-30: no agent API beyond what the page itself needs). The prototype
serves a page on 127.0.0.1:4249 that shows the chain under the mouse, keeping the last one while
the mouse is away from Discord, and outlines the hovered view over Discord: a click-through,
topmost, color-keyed layered window on the DLL's own thread, laid over the client area while the
mouse is on Discord, drawing ancestor views thin, the view thick in blue with a tag of its name
and size, and the innermost element in green with a tag of its role and id.
Drawing outside GPUI keeps Discord's frames untouched. Planned: the same page as an Inspector tab in Sunbird's DevTools reading `GET /inspect/at?x=&y=` and
`GET /inspect/tree` from the debug shell.
