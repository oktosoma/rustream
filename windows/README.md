# Rustream for Windows

A tiny native Rust floating radio player widget for Windows 11.
No WebView and no bundled browser: audio is decoded by Windows Media
Foundation, the UI is hand-drawn with GDI+ on a layered (per-pixel alpha)
window, and metadata is fetched over WinHTTP. One small `.exe`; the only
dependencies are Windows itself.

Rustream ships with no stations. Right-click the widget to add a custom
stream URL or import a preset JSON file — see the
[root README](../README.md) and [`../preset.example.json`](../preset.example.json).

## Features

- Floating dark card, 480×76 (mini 300×56), drag anywhere, pin = always on top
- Station picker chips, per-station accent colour, animated equalizer
- Now-playing titles from AzuraCast / ICY metadata or a preset-declared provider
- Song-change toast while minimized to the tray
- Tray icon, right-click menu, `Ctrl+Alt+P` play/pause hotkey
- Last station, volume, position, pin, mini mode and notifications are saved
  in `%APPDATA%\Rustream\`; the station list lives in `stations.json` there
- Optional start-with-Windows toggle

## Build

```powershell
cargo build --release
# target\release\Rustream.exe
```

The `.cargo/config.toml` and `tools/mingw-linker.sh` in this folder are only
for cross-compiling from Linux with llvm-mingw; a normal Windows build does
not need them.

The exe is not code-signed, so SmartScreen may warn on first run:
**More info → Run anyway**.
