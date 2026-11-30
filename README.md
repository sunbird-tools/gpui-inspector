# gpui-inspector

Shows which GPUI view of Desktop Phoenix (Discord's native client) is under the mouse: its Rust
type path, the views above it, and their bounds. `docs/design.md` explains how.

```powershell
.\build.ps1                     # E:\phoenix-build\gpui-inspector-target\release
& E:\phoenix-build\gpui-inspector-target\release\inject.exe          # load into the running client
Start-Process http://127.0.0.1:4249/
& E:\phoenix-build\gpui-inspector-target\release\inject.exe --eject  # unhook and unload
```

Eject before rebuilding, since Windows keeps a loaded DLL's file locked. The DLL logs to
`%TEMP%\gpui-inspector.log`. `.\build.ps1 test --release` runs the tree tests.
