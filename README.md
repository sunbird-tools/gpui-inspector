# gpui-inspector

Shows which GPUI view of Desktop Phoenix (Discord's native client) is under the mouse: its Rust
type path, the views above it, and their bounds, outlined over Discord. `docs/design.md` explains
how.

Download `gpui_inspector.dll` and `inject.exe` from the latest release into one folder, start Desktop
Phoenix, run `inject.exe`, and open http://127.0.0.1:4249/. F8 over Discord freezes what is under
the mouse; `inject.exe --eject` unloads it. Run `inject.exe` again after Discord restarts. Releases
are built by `.github/workflows/build.yml` when a `v*` tag is pushed.

To build it yourself:

```powershell
.\build.ps1                     # E:\phoenix-build\gpui-inspector-target\release
& E:\phoenix-build\gpui-inspector-target\release\inject.exe          # load into the running client
Start-Process http://127.0.0.1:4249/
& E:\phoenix-build\gpui-inspector-target\release\inject.exe --eject  # unhook and unload
```

Eject before rebuilding, since Windows keeps a loaded DLL's file locked. The DLL logs to
`%TEMP%\gpui-inspector.log`. `.\build.ps1 test --release` runs the tree tests.

Agents can use the Python CLI or its MCP stdio server (Python 3.10+, no packages):

```powershell
python tools/agent.py status
python tools/agent.py find --name PanelView
python tools/agent.py tree --depth 3 --limit 50
python tools/agent.py hit-test --window w1 120 300
python tools/agent.py mcp
```

To expose Phoenix's hidden native Accessibility panel, click **Enable native Accessibility**
on the inspector page or run `python tools/agent.py accessibility enable`. Reopen native
DevTools' overflow menu and search **Accessibility**. Use `accessibility disable` to restore
the original gate; ejecting the inspector also restores it. [Details](docs/native-devtools.md).

[Agent setup and API](docs/agents.md) covers MCP configuration, snapshot references, coordinate
units, and limitations. Use the current DLL: v0.1.0 predates the agent API. Future releases include
`agent.py` and `agents.md` alongside the DLL and injector. Run the bridge tests with
`python -m unittest discover -s tools -p test_agent.py -v`.
