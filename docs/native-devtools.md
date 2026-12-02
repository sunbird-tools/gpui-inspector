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
for the development flag has been verified. A narrow local change could expose this one
registry entry by changing its visibility gate to the always-visible gate, without changing
the client's global environment. That has not been applied or live-tested. The panel may have
additional requirements once opened; its implementation is not proof that all inspector
features work in a production session.
