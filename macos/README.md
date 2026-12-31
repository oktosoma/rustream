# Rustream for macOS

A tiny native Swift floating radio player widget for macOS 13+
(Intel and Apple Silicon, universal binary). SwiftUI/AppKit panel,
AVPlayer audio, menu bar item — no Dock icon.

Rustream ships with no stations. Use the menu bar icon to add a custom
stream URL or import a preset JSON file — see the
[root README](../README.md) and [`../preset.example.json`](../preset.example.json).

## Features

- Floating dark card, 480×76 (mini 300×56), drag anywhere, pin = always on top
- Station picker chips, per-station accent colour, animated equalizer
- Now-playing titles from AzuraCast / ICY metadata or a preset-declared provider
- Song-change toast card
- Menu bar controls, media keys, Now Playing info
- Last station, volume, position, pin, mini mode and notifications are saved;
  the station list is stored as preset JSON in UserDefaults
- Optional start-at-login toggle (move the app to Applications first)

## Build

Needs Xcode Command Line Tools (`xcode-select --install`):

```bash
./build.sh
# build/Rustream.app (universal) + build/Rustream-macOS.zip
```

The app icon is stored as `icon.png.b64` (so the repo stays text-only) and
decoded by `build.sh`. The app is ad-hoc signed, not notarized, so the
first launch needs right-click → **Open** → **Open**.
