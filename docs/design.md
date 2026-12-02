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

### December 2 shared prepaint layout

The December 2 Windows binary moves the shared prepaint's bounds temporary from `rbp+10h`
to `rbp+40h` and adds a shared stack argument before the window. The window is now argument
13 (`entry_rsp+68h`); bounds and view remain arguments 5 and 7. The twelve-argument call to
the per-view prepaint is unchanged, including its window at argument 9. The inspector matches
the new call's outgoing stack setup and verifies the shared frame prologue and window load
before selecting that layout. The original call signature still selects argument 12. Neither
variant relies on an RVA; missing, ambiguous or unexpected frame layouts fail before hooking.

## Divs with element ids

A view's own content (a message's header, text and reactions inside its `RowView`) is elements,
not views. Every div is prepainted by one function (`Drawable<Div>::prepaint`, shared with
`Stateful<Div>`, RVA 0x84467a0), reached only through two element vtables. It is found as the one
function loading "must call request_layout before prepaint" that also checks a div's element id
(`cmp byte [interactivity+0x390], 0xFF`), and both vtable slots are pointed at a wrapper, so no code
is patched that Sunbird's own `Div::id` hook could share. The div's boxed `Interactivity` is at
wrapper+0x88 and its `ElementId` at +0x390 (tag 2 a name, 5 a name and a number, 1 a number;
names are `SharedString`s, tag 0x18 static or 0x19 `Arc<str>`). After prepaint the wrapper holds
the div's bounds at +0x28. Divs with an id join the tree inside the view or div being prepainted.
Locating the function scans the code twice and takes about 25 s after loading.

The December 2 build outlines the element-ID read into a getter. The locator verifies its call
with the embedded Div at wrapper+0x80 and the getter's boxed-interactivity load at Div+8 and ID
load at +0x390. Div and Stateful<Div> now have separate prepaints, each with two vtable slots;
each gets its own forwarding wrapper. Interactivity, element-ID encoding and recorded bounds
offsets are unchanged.

## Interface

The prototype serves a page on 127.0.0.1:4249 that shows the chain under the mouse, keeping the last one while
the mouse is away from Discord, and outlines the hovered view over Discord: a click-through,
topmost, color-keyed layered window on the DLL's own thread, laid over the client area while the
mouse is on Discord, drawing the view thick in blue with a tag of its name and size, and each view
around it (all but the window's root) thin in its own color with its name tagged at its top left,
tags sharing a corner lined up side by side. F8 over Discord freezes the chain (the key is polled, not registered, so other apps keep
F8): the outline and the page keep it while the mouse goes to the browser, and clicking a view in
the page outlines that one instead. (A UI Automation element layer was tried and dropped on 2026-11-30: the owner wants
Discord's own views and GPUI elements, not the accessibility tree.)
Drawing outside GPUI keeps Discord's frames untouched. Planned: the same page as an Inspector tab in Sunbird's DevTools reading `GET /inspect/at?x=&y=` and
`GET /inspect/tree` from the debug shell.

## Agent interface

The versioned `GET /api/v1/snapshot` endpoint copies the recorder's windows under one lock,
with injection-local window IDs and tree/activity ages. Entity IDs serialize as decimal strings.
It preserves the human page's existing routes and formats. `tools/agent.py` supplies a standard
library Python CLI and MCP stdio server; querying captured trees happens outside Discord.
The MCP process holds four immutable snapshots, making node paths unambiguous across a sequence
of queries even as Discord redraws. Search, subtree listing, ancestry and bounds hit testing
return bounded pages rather than entire trees. Capture can request a redraw independently of
mouse hover. See [agent setup](agents.md) for the contract and observed-layout limitations.
