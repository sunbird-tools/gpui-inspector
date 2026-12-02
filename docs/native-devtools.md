# Phoenix's native Accessibility panel

Static analysis of the Windows Discord.exe installed on December 2, 2026. RVAs below are
research references for that binary, not signatures or supported patch addresses.

The native panel exists, but its presence in the binary does not imply menu availability.
Its title is `Accessibility` (`DESKTOP_DEVTOOLS_TAB_A11Y`), its internal key is `a11y`, and
its tab enum value is 30. The renderer contains `Details`, `Component Stack Trace`, and
`Enable in-app heading overlay`. This is separate from the bug reporter's screenshot picker.

## Why the menu hides it

The tab registry spans RVA `0x1608eaa0..0x1608f280`, with 84 entries of 24 bytes. Each entry
contains a keyword slice, a tab enum at +16, group at +17, and visibility gate at +18.
Accessibility's entry is number 29, tab 30, group 10, gate 4. It is the only entry with gate 4.

The iterator at `0x83b51b5` supplies that registry and five capability bytes to the filter.
The filter at `0x398be36` dispatches on the entry's gate. Gate 4 reaches `0x398be73`, which
returns bit 0 of capability byte 2. Filtering therefore precedes menu search.

The capability builder at `0x3c81909` places the result of `0x5e2e060` into byte 2. That getter
reads the client configuration reached through `[client_root+0x6a8]` and returns its byte at
data+0x258 (the Arc reader at `0x2f5dd50` adds the Arc header). It does not read Sunbird's
staff override. The broader developer/staff check at `0x5e2d650` does consult the override;
it is a different capability.

The meaning of configuration byte +0x258 is corroborated by `0x601f5e0`: at `0x601f833` it
reads that same byte and selects the literal `production` when zero or `development` when
nonzero (`0x15b41b70` and `0x15b41b7a`). Thus Accessibility requires the runtime development
flag, rather than merely staff-menu access. The user's search screenshot shows the panel
absent; no live configuration or account data was read to obtain these findings.

## Access implications

Searching for Accessibility cannot bypass this filter. No ordinary UI toggle or launch option
for the development flag has been verified.

The inspector now provides a reversible override for this one registry entry. After injecting
the current DLL, use **Enable native Accessibility** at http://127.0.0.1:4249/, or:

```powershell
python tools/agent.py accessibility enable
python tools/agent.py accessibility status
python tools/agent.py accessibility disable
```

MCP tool `gpui_accessibility` takes `{"enabled":true}` to enable, `{"enabled":false}` to
restore, or `{}` to read status. Direct HTTP equivalents are `GET /api/v1/accessibility`
and `POST /api/v1/accessibility/enable` or `/disable`.

Close and reopen the native DevTools overflow menu, then search **Accessibility**. Changing
the gate does not automatically open or close the panel. `menu_enabled` reports whether the
registry gate is always visible; `overridden` reports whether this inspector changed it.
Neither field claims the panel is open or that its contents are populated.

The locator finds the registry by its iterator instructions, identifies the entry by its
`a11y` and `screen reader` keywords, and verifies the visibility filter's jump table. Missing,
ambiguous or changed layouts fail without writing. It changes the gate in one atomic aligned
word write, retaining the tab ID, group and padding. It never changes the development flag,
account flags, settings, or the installed executable. Disable and inspector unload restore
the original word, unless another tool changed the metadata in the meantime. Nothing persists
across Discord restarts. Unsupported builds return an error rather than using the RVAs above.

Enable/disable and repeated calls were verified against the running December 2 client. This
verifies menu metadata; it does not verify the panel's audit data feed.

## What the panel actually does

Follow-up static analysis confirms this is an accessibility **audit viewer**, not a general
element-tree inspector. Construction at `0x3960f4e` starts the task at `0xe0d1c30`. The task
gets an accessibility JSON snapshot through `0xe083aa0 → 0xe08eff0 → 0x3987a1e → 0x3948344 →
0x72ea2d0 → 0x7fc48d0`, then callback `0x3c87520` runs checker `0x9216630` and report grouping
`0x9218080`. The loop sleeps one second at `0xe0d2c14` before repeating. No manual run button
or additional enable gate was found in that path.

The checks include empty accessible names on buttons, form inputs without labels, nested
interactive elements, and labels without values. The renderer lists groups of diagnostic
findings under **Name**. Selecting a group opens **Details** and **Component Stack Trace**;
the report includes title, description, tags, elements, and message. Panel fields +8/+0x10
hold the grouped reports; +0x18 holds the selected report's string ID. They are not a list
of all windows or accessibility nodes.

The heading switch is independent of those checks. `0x3987bc6` maps heading levels to labels
`H1` through `H6`, and `0x3a9483b` builds their overlays. It does not start mouse picking.

### Why an empty panel is ambiguous

The JSON getter `0x7fc48d0` returns `None` immediately if its source+0x20 is -1. Its caller
passes window+0x2518, making this sentinel window+0x2538. Windows consumer `0xf94b820` takes
the pending accessibility update and resets the same sentinel at `0xf94b892`/`0xf94b8f3`.
Windows UI Automation can retain nodes after this pending snapshot has been consumed.

Callback `0x3c87520` turns a missing snapshot into an empty findings vector. Invalid input
also produces an empty vector, as does a valid snapshot with no violations. The panel does
not distinguish these outcomes in its empty UI. Therefore seeing only the heading switch
does not establish either that there are no violations or that a second control is missing.
The exact cause in the user's session was not sampled: live investigation stopped at the
user's request. No extra staff gate or release-build disabling branch was found in the
producer/checker path. `LD_A11Y_CHECK_OUT` is a separate checker-output path, not an enable
flag for this panel.
