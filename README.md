# RUstream

**Are you streaming?**

A tiny floating radio player widget for Windows and macOS.

RUstream reads two ways: *Rust* + *stream*, where it was born — a tiny
Rust widget for Windows, a dark little card that floats above your work,
plays a stream, and shows what is playing — and *are you streaming?*,
which is the only question it ever asks. It has since grown a native
macOS sibling. No WebView, no bundled browser, no account, no tracking:
just a small native player on each platform.

![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20macOS-blue)
![License](https://img.shields.io/badge/license-MIT-green)

## Features

- **Floating dark card** (480×76, mini mode 300×56) with a per-station
  accent colour on a black-graphite base. Drag it anywhere, pin it on top.
- **Bring your own stations.** RUstream ships with no stations built in.
  Add any direct MP3/AAC stream URL, or import a preset file with a whole
  list at once.
- **Now-playing titles** read from the stream: AzuraCast now-playing API,
  ICY `StreamTitle` metadata, or a metadata provider declared in a preset.
- **Song-change toast** — a small "now playing" card that appears for a
  few seconds when the track changes.
- **Remembers everything**: last station, volume, window position, pin,
  mini mode, notification preference.
- **System integration**: tray icon and `Ctrl+Alt+P` play/pause on Windows;
  menu bar item, media keys and Now Playing info on macOS.
- **Start at login** toggle on both platforms.

## Download

Grab the latest build from the
[Releases page](https://github.com/oktosoma/rustream/releases):

- `Rustream.exe` — Windows 10/11, single file, nothing to install.
- `Rustream-macOS.zip` — macOS 13+, universal binary (Intel + Apple Silicon).
  Unzip and move `Rustream.app` to Applications.

The apps are not code-signed (this is a small open-source project), so the
first launch needs one extra click:

- **Windows**: SmartScreen may say "Windows protected your PC" —
  choose **More info → Run anyway**.
- **macOS**: right-click `Rustream.app` → **Open** → **Open**.

## Adding stations

Right-click the widget (Windows) or use the menu bar icon (macOS):

- **Add custom station…** — a name plus a direct stream URL
  (MP3/AAC, e.g. an Icecast, Shoutcast or AzuraCast `/listen/...` URL).
  Web page URLs, YouTube and Spotify links are not streams and will not play.
- **Import preset…** — load a preset JSON file (see below).
- **Export preset…** — save your station list to share or back up.
- **Remove this station** — removes the station that is currently selected.

## Preset format

A preset is a JSON file with a `stations` array. Only `url` is required;
`name`, `tagline`, `accent`, `tags` and `meta` are optional.
See [`preset.example.json`](preset.example.json):

```json
{
  "stations": [
    {
      "name": "Example Jazz",
      "url": "https://stream.example.com/listen/jazz/jazz",
      "tagline": "Jazz • 100.4 FM",
      "accent": "#a78bfa",
      "tags": ["jazz"]
    },
    {
      "name": "Example News",
      "url": "https://stream.example.com/news.mp3",
      "tagline": "News & talk",
      "accent": "#ef4444"
    }
  ]
}
```

- `accent` is a hex colour (`#rrggbb`) used for the station name, play
  button and highlights.
- `tags` is reserved for future filtering and is not shown in the UI yet.
- `meta` can declare a metadata provider for streams whose titles are not
  in the stream itself:
  `"meta": { "type": "triton", "mount": "EXAMPLE_MOUNT" }`.

## Building from source

### Windows (`windows/`)

Native Rust + Win32 + Media Foundation. Needs a Rust toolchain:

```powershell
cd windows
cargo build --release
# target\release\Rustream.exe
```

### macOS (`macos/`)

SwiftUI/AppKit + AVPlayer. Needs Xcode Command Line Tools
(`xcode-select --install`):

```bash
cd macos
./build.sh
# build/Rustream.app (universal) + build/Rustream-macOS.zip
```

## Project layout

```
windows/   Rust app for Windows 11
macos/     Swift app for macOS 13+
preset.example.json
```

## License

MIT — see [LICENSE](LICENSE).
