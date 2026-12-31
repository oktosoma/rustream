# Contributing to Rustream

Thanks for your interest in Rustream! It is a small, simple floating
radio widget for Windows and macOS. Contributions are welcome.

## Ground rules

- **Keep it simple.** Rustream is a tiny floating player, not a radio
  directory. Features that add layers of UI need a strong case.
- **No hardcoded stations.** Rustream ships with zero stations.
  Stations come from the user's own preset file or manual entry.
  Please do not add station names, stream URLs, or broadcaster
  endpoints to the code, presets, or docs. Use `example.com`
  placeholders in examples.
- **English everywhere.** UI text, comments, and docs are in English.
- **Native and light.** Windows is Rust + Win32/Media Foundation,
  macOS is Swift + AppKit/SwiftUI. No WebView, no heavy frameworks,
  no new dependencies without discussing first.

## Building

### Windows

```powershell
cd windows
cargo build --release
```

The icon files are stored base64-encoded; decode them first:

```powershell
python -c "import base64,pathlib; [pathlib.Path(n).write_bytes(base64.b64decode(pathlib.Path(n+'.b64').read_text())) for n in ('icon.ico','icon.png')]"
```

### macOS

```bash
bash macos/build.sh
```

Produces a universal (Intel + Apple Silicon) `Rustream.app` in
`macos/build/`. Requires Xcode Command Line Tools.

## Making a change

1. Fork the repository and create a branch from `main`.
2. Make your change. Test it on the platform you touched.
3. Open a pull request and fill in the template.
4. CI builds both Windows and macOS on every pull request; please
   make sure it is green.

Bug reports and feature ideas go through GitHub Issues. For bugs,
include your OS version, the Rustream version, and steps to reproduce.

## Presets

Station presets are JSON files users import themselves. The format is
documented in the README. Example presets in this repo must only use
placeholder `example.com` URLs.
