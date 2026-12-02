# Agent interface

Build and inject the current DLL, leave Desktop Phoenix visible, then use `tools/agent.py`
(or `agent.py` from a release). Python 3.10 or newer is the only dependency. This is local
inspection: the bridge talks only to `127.0.0.1:4249`, ignores HTTP proxies, and never sends
input, runs JavaScript, or calls Discord's account API. Snapshot refresh asks GPUI to redraw.
The explicit `gpui_accessibility` tool changes only the native Accessibility panel's menu gate
in memory, and restores it when disabled or when the inspector unloads.
The MCP process can start before Discord; tool calls explain how to connect when it is absent.

## MCP setup

Add a stdio server to your agent's MCP configuration, replacing the paths for your machine:

```json
{
  "mcpServers": {
    "gpui-inspector": {
      "command": "python",
      "args": ["C:/Users/manti/Desktop/projeler/gpui-inspector/tools/agent.py", "mcp"]
    }
  }
}
```

Use an absolute Python executable path if your MCP host cannot find `python`. The server uses
newline-delimited JSON-RPC over stdin/stdout; stdout contains only protocol messages.

Suggested agent instruction:

> Use gpui_snapshot to capture Discord's observed GPUI layout. Use gpui_find for view type
> paths or element IDs, gpui_tree for structure, gpui_inspect for ancestors and children, and
> gpui_hit_test for points in window-client logical pixels. Reuse the snapshot ID within one
> inspection. Capture again after UI changes. Do not treat bounds as proof an element accepts
> clicks, and do not infer text, styles, or view state that the inspector does not supply.

| Tool | Arguments | Result |
|---|---|---|
| `gpui_accessibility` | Optional `enabled` boolean | Native panel menu status; true enables, false restores, omitted reads |
| `gpui_snapshot` | `refresh` (default true) | Snapshot ID, windows, root refs, counts, ages, capabilities |
| `gpui_tree` | `snapshot`, optional `window`, `root`, `depth`, `offset`, `limit` | Flat preorder tree with parent refs |
| `gpui_find` | `snapshot`, at least one of `name`, `element`, `entity_id`; optional `window`, `offset`, `limit` | Matching nodes |
| `gpui_inspect` | `snapshot`, `ref`, optional `offset`, `limit` | Node, root-to-parent ancestors, direct children |
| `gpui_hit_test` | `snapshot`, `window`, `x`, `y` | Root-to-target chain and target, or null on a miss |

For example, call `gpui_snapshot {}`, then `gpui_find {"snapshot":"s1","name":"PanelView"}`.
Pass a returned node ref to `gpui_inspect {"snapshot":"s1","ref":"w1/0/2"}` (use the actual
returned IDs). The bridge retains four immutable snapshots in memory. References are paths
inside one snapshot, not durable element IDs; evicted or unknown snapshots fail explicitly.
Snapshot IDs belong to that MCP process and reset when it restarts. Each snapshot/query response includes
the time elapsed since capture. Nothing is written to disk by the bridge.

Results default to 50 nodes and cap at 200 per page. Follow `next_offset` until null. Tree depth
defaults to 4 and is relative to `root` when supplied; `total` counts nodes within the requested
depth. Find ignores case for name/element substrings, matches entity IDs exactly, and ANDs filters.
Entity IDs are decimal strings to preserve all 64 bits. Divs have no entity ID; their element ID
need not be globally unique. Unknown view names remain null.

## CLI

```powershell
python tools/agent.py status
python tools/agent.py tree --window w1 --depth 4 --limit 100
python tools/agent.py find --name RowView --limit 10
python tools/agent.py find --element message --limit 10
python tools/agent.py inspect --entity-id 12345
python tools/agent.py hit-test --window w1 120 300
python tools/agent.py accessibility enable
python tools/agent.py accessibility disable
```

Each command outputs one JSON object; failures output `{"error":"..."}` and exit 1. Status
reads cached data. Tree/find/inspect/hit-test commands request a redraw, wait 650 ms for the recorder's 500 ms
collection round, and capture once; `--no-refresh` reads cached data instead. Inspect resolves
an exact entity ID within that new capture and refuses ambiguous matches. Use MCP for inspecting
divs or for pagination and multi-step queries against the same immutable snapshot. CLI commands
make independent captures, so their path refs and `s1` IDs cannot be shared across invocations.

`accessibility status` reads the native menu gate; `enable` and `disable` set it explicitly
without taking a snapshot. After enabling, reopen native DevTools' overflow menu and search
Accessibility. This tool is marked as a local write in MCP; it never changes the client's
global development mode. See [native DevTools](native-devtools.md) for lifetime and limits.

## Coordinates and freshness

Bounds and hit-test inputs are **logical pixels relative to a window's client area**. These are
not desktop screen coordinates or necessarily screenshot pixels. For a known client origin and
Windows DPI scale, logical coordinates are `(screen_pixel - client_origin_pixel) / scale`.
The inspector currently cannot reliably map each recorded GPUI window to an HWND, so the API
does not supply a screen transform or guess one from window size. Choose a window from snapshot
results; window IDs are stable during an injection, not across reinjection.

`tree_age_ms` is time since the recorder last accepted a full-tree candidate; `activity_age_ms`
is time since its last observed view prepaint. Null means it has not observed that event yet.
The recorder combines an accepted tree with newer view bounds, so these are freshness hints,
not a single-frame timestamp. A redraw request is not a guarantee that Discord painted. Covered,
minimized, or locked windows may remain empty or stale. Closed windows may remain cached, and a
reused internal window address can reuse its ID. `ready` means at least one recorded node exists,
not that every window is current. Capture again after navigation or scrolling and inspect ages.

Hit testing uses the same bounds heuristic as the overlay: last eligible root, deepest chain,
then smaller leaf, then later paint order. It has no input dispatch, clipping, or occlusion
metadata. Div bounds may lag until the next accepted full redraw. Not all GPUI elements have
IDs, and some view names cannot be recovered. Text content, computed style, view-state fields,
screenshots, screen-coordinate queries, and click/type automation are not provided.

Element IDs may contain account-specific identifiers. Treat inspection results as private;
do not commit captures or include them in shared logs. No credentials or network payloads are read.

## Direct HTTP

`GET http://127.0.0.1:4249/api/v1/snapshot` returns API version 1, coordinate/availability metadata,
and window trees with the same age fields and decimal-string entity IDs. The read itself does
not request a redraw. `POST /rescan` requests one; wait at least 650 ms before reading, and check
the age fields. Existing `/frames`, `/hover`, and the human inspector page keep their original
formats. The endpoint requires `Host: 127.0.0.1:4249` and is not CORS-enabled.

An old DLL returns 404; the bridge reports that it must be ejected and replaced. If the port is
unreachable, start Desktop Phoenix and run `inject.exe`. Initial hook discovery can take roughly
25 seconds; keep Discord visible while waiting. `inject.exe --eject` unloads only the inspector.
