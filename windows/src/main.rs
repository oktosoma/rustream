//! Rustream — a tiny native Rust floating radio widget for Windows 11.
//!
//! No WebView, no bundled browser: audio is decoded by Windows Media
//! Foundation and the UI is hand-drawn with GDI+ on a layered (per-pixel
//! alpha) window. One small .exe; the only dependencies are Windows itself.
//!
//! Rustream ships with no stations. Add your own stream URLs, or import a
//! preset JSON file or link (see preset.example.json in the repository).
//! Stations can be exported back to a preset file to share or back up.
//!
//! - Floating dark card, 480x76 (mini 300x56), drag anywhere, pin = topmost
//! - Per-station accent colour on a black-graphite base
//! - Now-playing titles from AzuraCast / ICY metadata, or a metadata
//!   provider declared in the preset
//! - Last station / volume / position / pin / mini are saved and restored
//! - Tray icon, right-click menu, Ctrl+Alt+P play/pause

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{implement, Interface, BSTR, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

// ---------------------------------------------------------------- stations

#[derive(Clone)]
struct Station {
    name: String,
    id: String, // the stream URL; unique per station
    tagline: String,
    accent: u32, // ARGB
    url: String,
    /// Optional metadata provider mount declared by a preset. When absent,
    /// the title is read from the stream itself (AzuraCast API / ICY).
    meta_mount: Option<String>,
    tags: Vec<String>, // reserved for future filtering; not shown in the UI
}

const CUSTOM_ACCENTS: [u32; 6] = [
    0xFF38BDF8, 0xFFF472B6, 0xFFA3E635, 0xFFFBBF24, 0xFF818CF8, 0xFF34D399,
];
const DEFAULT_ACCENT: u32 = 0xFFF5B942;

/// Shown when the user has not added any station yet, so the UI never has
/// to special-case an empty list while painting.
fn placeholder_station() -> Station {
    Station {
        name: "No station yet".into(),
        id: String::new(),
        tagline: "Right-click to add or import a station".into(),
        accent: DEFAULT_ACCENT,
        url: String::new(),
        meta_mount: None,
        tags: Vec::new(),
    }
}

fn stations_path() -> std::path::PathBuf {
    settings_path().with_file_name("stations.json")
}

fn legacy_stations_path() -> std::path::PathBuf {
    settings_path().with_file_name("stations.ini")
}

fn load_stations() -> Vec<Station> {
    if let std::result::Result::Ok(text) = std::fs::read_to_string(stations_path()) {
        if let Some(stations) = parse_preset(&text) {
            return stations;
        }
    }
    // One-time migration from the old pipe-separated format.
    let mut out = Vec::new();
    if let std::result::Result::Ok(text) = std::fs::read_to_string(legacy_stations_path()) {
        for line in text.lines() {
            let parts: Vec<&str> = line.splitn(3, '|').collect();
            if parts.len() == 3 && is_stream_url(parts[1].trim()) {
                let accent = u32::from_str_radix(parts[2].trim(), 16).unwrap_or(DEFAULT_ACCENT);
                out.push(Station {
                    name: parts[0].trim().into(),
                    id: parts[1].trim().into(),
                    tagline: "Custom stream".into(),
                    accent,
                    url: parts[1].trim().into(),
                    meta_mount: None,
                    tags: Vec::new(),
                });
            }
        }
    }
    out
}

fn save_stations(stations: &[Station]) {
    let path = stations_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, preset_json(stations));
}

fn is_stream_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

#[derive(Clone, PartialEq)]
enum MetaTarget {
    None,
    Provider { id: String, mount: String },
    Stream { id: String, url: String },
}

impl Station {
    fn meta_target(&self) -> MetaTarget {
        if self.url.is_empty() {
            MetaTarget::None
        } else if let Some(mount) = &self.meta_mount {
            MetaTarget::Provider { id: self.id.clone(), mount: mount.clone() }
        } else {
            MetaTarget::Stream { id: self.id.clone(), url: self.url.clone() }
        }
    }
}

// ------------------------------------------------------------ preset JSON
// Minimal hand-rolled JSON reader/writer: just enough for preset files,
// so the app needs no extra dependencies.
//
// { "stations": [ { "name": "...", "url": "https://...",
///                   "tagline": "...", "accent": "#a78bfa",
///                   "tags": ["jazz"],
///                   "meta": { "type": "triton", "mount": "..." } } ] }
// tagline, accent, tags and meta are optional.

enum Json {
    Null,
    Bool,
    Num,
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while matches!(self.chars.peek(), Some(c) if c.is_whitespace()) {
            self.chars.next();
        }
    }
    fn expect(&mut self, want: char) -> Option<()> {
        self.skip_ws();
        if self.chars.next() == Some(want) { Some(()) } else { None }
    }
    fn value(&mut self) -> Option<Json> {
        self.skip_ws();
        match self.chars.peek()? {
            '{' => {
                self.chars.next();
                let mut pairs = Vec::new();
                self.skip_ws();
                if self.chars.peek() == Some(&'}') {
                    self.chars.next();
                    return Some(Json::Obj(pairs));
                }
                loop {
                    let key = match self.value()? {
                        Json::Str(s) => s,
                        _ => return None,
                    };
                    self.expect(':')?;
                    let val = self.value()?;
                    pairs.push((key, val));
                    self.skip_ws();
                    match self.chars.next()? {
                        ',' => continue,
                        '}' => break,
                        _ => return None,
                    }
                }
                Some(Json::Obj(pairs))
            }
            '[' => {
                self.chars.next();
                let mut items = Vec::new();
                self.skip_ws();
                if self.chars.peek() == Some(&']') {
                    self.chars.next();
                    return Some(Json::Arr(items));
                }
                loop {
                    items.push(self.value()?);
                    self.skip_ws();
                    match self.chars.next()? {
                        ',' => continue,
                        ']' => break,
                        _ => return None,
                    }
                }
                Some(Json::Arr(items))
            }
            '"' => Some(Json::Str(self.string()?)),
            't' => self.literal("true", Json::Bool),
            'f' => self.literal("false", Json::Bool),
            'n' => self.literal("null", Json::Null),
            _ => {
                // number: consume the token, value not needed for presets
                let mut seen = false;
                while matches!(self.chars.peek(), Some(c) if c.is_ascii_digit()
                    || matches!(c, '-' | '+' | '.' | 'e' | 'E'))
                {
                    seen = true;
                    self.chars.next();
                }
                if seen { Some(Json::Num) } else { None }
            }
        }
    }
    fn literal(&mut self, word: &str, value: Json) -> Option<Json> {
        for want in word.chars() {
            if self.chars.next() != Some(want) {
                return None;
            }
        }
        Some(value)
    }
    fn string(&mut self) -> Option<String> {
        self.expect('"')?;
        let mut out = String::new();
        loop {
            match self.chars.next()? {
                '"' => return Some(out),
                '\\' => match self.chars.next()? {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000C}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let hex: String = self.chars.by_ref().take(4).collect();
                        let mut code = u32::from_str_radix(&hex, 16).ok()?;
                        // surrogate pair
                        if (0xD800..0xDC00).contains(&code) {
                            let save: String = self.chars.by_ref().take(6).collect();
                            if let Some(rest) = save.strip_prefix("\\u") {
                                if let std::result::Result::Ok(low) = u32::from_str_radix(rest, 16) {
                                    code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                }
                            }
                        }
                        out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                    }
                    _ => return None,
                },
                c => out.push(c),
            }
        }
    }
}

fn parse_accent(text: &str) -> Option<u32> {
    let hex = text.trim().strip_prefix('#')?;
    let value = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        6 => Some(0xFF00_0000 | value),
        8 => Some(value),
        _ => None,
    }
}

fn parse_preset(text: &str) -> Option<Vec<Station>> {
    let mut parser = JsonParser { chars: text.chars().peekable() };
    let root = parser.value()?;
    let items = root.get("stations")?.as_arr()?;
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let Some(url) = item.get("url").and_then(Json::as_str) else { continue };
        let url = url.trim().to_string();
        if !is_stream_url(&url) {
            continue;
        }
        let name = item.get("name").and_then(Json::as_str)
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| parse_url(&url).map(|(_, host, _, _)| host)
                .unwrap_or_else(|| "Station".into()));
        let tagline = item.get("tagline").and_then(Json::as_str)
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "Custom stream".into());
        let accent = item.get("accent").and_then(Json::as_str)
            .and_then(parse_accent)
            .unwrap_or(CUSTOM_ACCENTS[i % CUSTOM_ACCENTS.len()]);
        let tags = item.get("tags").and_then(Json::as_arr)
            .map(|arr| arr.iter().filter_map(Json::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let meta_mount = item.get("meta")
            .filter(|meta| meta.get("type").and_then(Json::as_str) == Some("triton"))
            .and_then(|meta| meta.get("mount").and_then(Json::as_str))
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        out.push(Station {
            name,
            id: url.clone(),
            tagline,
            accent,
            url,
            meta_mount,
            tags,
        });
    }
    Some(out)
}

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn preset_json(stations: &[Station]) -> String {
    let mut out = String::from("{\n  \"stations\": [");
    for (i, st) in stations.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "\n    {{\n      \"name\": \"{}\",\n      \"url\": \"{}\",\n      \"tagline\": \"{}\",\n      \"accent\": \"#{:06x}\"",
            json_escape(&st.name),
            json_escape(&st.url),
            json_escape(&st.tagline),
            st.accent & 0x00FF_FFFF,
        ));
        if !st.tags.is_empty() {
            let tags: Vec<String> = st.tags.iter()
                .map(|t| format!("\"{}\"", json_escape(t))).collect();
            out.push_str(&format!(",\n      \"tags\": [{}]", tags.join(", ")));
        }
        if let Some(mount) = &st.meta_mount {
            out.push_str(&format!(
                ",\n      \"meta\": {{ \"type\": \"triton\", \"mount\": \"{}\" }}",
                json_escape(mount),
            ));
        }
        out.push_str("\n    }");
    }
    if !stations.is_empty() {
        out.push('\n');
    }
    out.push_str("  ]\n}\n");
    out
}

// ---------------------------------------------------------------- settings

#[derive(Clone)]
struct Settings {
    station: usize,
    volume: f64,
    topmost: bool,
    mini: bool,
    notifications: bool,
    update_notify: bool,
    update_last_check: u64,
    update_notified: String,
    x: Option<i32>,
    y: Option<i32>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { station: 0, volume: 0.8, topmost: true, mini: false, notifications: true, update_notify: false, update_last_check: 0, update_notified: String::new(), x: None, y: None }
    }
}

fn settings_path() -> std::path::PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    std::path::Path::new(&base).join("Rustream").join("settings.ini")
}

fn load_settings(stations: &[Station]) -> Settings {
    let mut s = Settings::default();
    if let std::result::Result::Ok(text) = std::fs::read_to_string(settings_path()) {
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match (k.trim(), v.trim()) {
                ("station", v) => {
                    if let Some(i) = stations.iter().position(|st| st.id == v) {
                        s.station = i;
                    }
                }
                ("volume", v) => s.volume = v.parse::<f64>().unwrap_or(0.8).clamp(0.0, 1.0),
                ("topmost", v) => s.topmost = v == "1",
                ("mini", v) => s.mini = v == "1",
                ("notifications", v) => s.notifications = v == "1",
                ("update_notify", v) => s.update_notify = v == "1",
                ("update_last_check", v) => s.update_last_check = v.parse().unwrap_or(0),
                ("update_notified", v) => s.update_notified = v.to_string(),
                ("x", v) => s.x = v.parse().ok(),
                ("y", v) => s.y = v.parse().ok(),
                _ => {}
            }
        }
    }
    s
}

fn save_settings(st: &State) {
    let s = &st.settings;
    let path = settings_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let body = format!(
        "station={}\nvolume={:.2}\ntopmost={}\nmini={}\nnotifications={}\nupdate_notify={}\nupdate_last_check={}\nupdate_notified={}\nx={}\ny={}\n",
        st.stations.get(s.station).map(|x| x.id.as_str()).unwrap_or(""),
        s.volume,
        s.topmost as u8,
        s.mini as u8,
        s.notifications as u8,
        s.update_notify as u8,
        s.update_last_check,
        s.update_notified,
        s.x.unwrap_or(0),
        s.y.unwrap_or(0),
    );
    let _ = std::fs::write(path, body);
}

// ---------------------------------------------------------------- state

const MARGIN: f32 = 16.0; // shadow margin around the card
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_NCLBUTTONDBLCLK: u32 = 0x00A3;
const WM_ENGINE: u32 = WM_APP + 1;
const WM_METADATA: u32 = WM_APP + 2;
const WM_TRAY: u32 = WM_APP + 3;
const WM_UPDATE: u32 = WM_APP + 4;
const VERSION: &str = "1.2.1";
const ABOUT_URL: &str = "https://oktosoma.github.io/rustream/";
const RELEASES_URL: &str = "https://github.com/oktosoma/rustream/releases/latest";
const RELEASES_API_URL: &str = "https://api.github.com/repos/oktosoma/rustream/releases/latest";
const TIMER_ANIM: usize = 1;
const TIMER_RETRY: usize = 2;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    None,
    Drag,
    Play,
    Prev,
    Next,
    Speaker,
    Volume,
    Pin,
    Minimize,
    Close,
    StationName,
    Search,
    Chip(usize),
}

struct Metadata {
    id: String,
    title: String,
    artist: String,
}

struct State {
    hwnd: HWND,
    stations: Vec<Station>,
    placeholder: Station,
    settings: Settings,
    engine: Option<IMFMediaEngine>,
    _notify: Option<IMFMediaEngineNotify>,
    desired_playing: bool,
    playing: bool,
    buffering: bool,
    title: String,
    artist: String,
    hover: Hit,
    mouse_in: bool,
    picker_open: bool,
    picker_scroll: usize, // first visible chip row in the picker
    picker_search: String,
    dragging_volume: bool,
    started: Instant,
    meta_shared: Arc<Mutex<MetaTarget>>,
    tray_added: bool,
    toast: Option<Box<ToastState>>,
    last_song_key: String,
    notify_next_song: bool,
}

impl State {
    fn station(&self) -> &Station {
        self.stations.get(self.settings.station).unwrap_or(&self.placeholder)
    }
    fn has_station(&self) -> bool {
        !self.stations.is_empty()
    }
    fn card_size(&self) -> (f32, f32) {
        if self.settings.mini {
            (300.0, 56.0)
        } else if self.picker_open {
            let rows = picker_visible_rows(self) as f32;
            let search = if self.stations.len() > PICKER_SEARCH_THRESHOLD { 44.0 } else { 0.0 };
            (480.0, 88.0 + search + rows * 44.0)
        } else {
            (480.0, 76.0)
        }
    }
    fn scale(&self) -> f32 {
        unsafe { GetDpiForWindow(self.hwnd) as f32 / 96.0 }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------- painting

const WHITE: u32 = 0xFFF5F8FC;
const GREY: u32 = 0xFF8B94A0;
const RED: u32 = 0xFFF43F5E;

struct Painter {
    g: *mut GpGraphics,
}

impl Painter {
    fn rounded_path(&self, x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
        unsafe {
            let mut path: *mut GpPath = std::ptr::null_mut();
            GdipCreatePath(FillModeAlternate, &mut path);
            let d = r * 2.0;
            GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
            GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
            GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
            GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
            GdipClosePathFigure(path);
            path
        }
    }
    fn fill_rounded(&self, x: f32, y: f32, w: f32, h: f32, r: f32, color: u32) {
        unsafe {
            let path = self.rounded_path(x, y, w, h, r);
            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            GdipCreateSolidFill(color, &mut brush);
            GdipFillPath(self.g, brush as *mut GpBrush, path);
            GdipDeleteBrush(brush as *mut GpBrush);
            GdipDeletePath(path);
        }
    }
    fn fill_rounded_gradient(&self, x: f32, y: f32, w: f32, h: f32, r: f32, top: u32, bottom: u32) {
        unsafe {
            let path = self.rounded_path(x, y, w, h, r);
            let rect = RectF { X: x, Y: y, Width: w, Height: h };
            let mut brush: *mut GpLineGradient = std::ptr::null_mut();
            GdipCreateLineBrushFromRect(&rect, top, bottom, LinearGradientModeVertical, WrapModeTile, &mut brush);
            GdipFillPath(self.g, brush as *mut GpBrush, path);
            GdipDeleteBrush(brush as *mut GpBrush);
            GdipDeletePath(path);
        }
    }
    fn stroke_rounded(&self, x: f32, y: f32, w: f32, h: f32, r: f32, color: u32, width: f32) {
        unsafe {
            let path = self.rounded_path(x, y, w, h, r);
            let mut pen: *mut GpPen = std::ptr::null_mut();
            GdipCreatePen1(color, width, UnitPixel, &mut pen);
            GdipDrawPath(self.g, pen, path);
            GdipDeletePen(pen);
            GdipDeletePath(path);
        }
    }
    fn fill_ellipse(&self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        unsafe {
            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            GdipCreateSolidFill(color, &mut brush);
            GdipFillEllipse(self.g, brush as *mut GpBrush, x, y, w, h);
            GdipDeleteBrush(brush as *mut GpBrush);
        }
    }
    fn stroke_ellipse(&self, x: f32, y: f32, w: f32, h: f32, color: u32, width: f32) {
        unsafe {
            let mut pen: *mut GpPen = std::ptr::null_mut();
            GdipCreatePen1(color, width, UnitPixel, &mut pen);
            GdipDrawEllipse(self.g, pen, x, y, w, h);
            GdipDeletePen(pen);
        }
    }
    fn fill_polygon(&self, pts: &[(f32, f32)], color: u32) {
        unsafe {
            let points: Vec<PointF> = pts.iter().map(|&(x, y)| PointF { X: x, Y: y }).collect();
            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            GdipCreateSolidFill(color, &mut brush);
            GdipFillPolygon(self.g, brush as *mut GpBrush, points.as_ptr(), points.len() as i32, FillModeAlternate);
            GdipDeleteBrush(brush as *mut GpBrush);
        }
    }
    fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, color: u32, width: f32) {
        unsafe {
            let mut pen: *mut GpPen = std::ptr::null_mut();
            GdipCreatePen1(color, width, UnitPixel, &mut pen);
            GdipSetPenStartCap(pen, LineCapRound); GdipSetPenEndCap(pen, LineCapRound);
            GdipDrawLine(self.g, pen, x1, y1, x2, y2);
            GdipDeletePen(pen);
        }
    }
    fn arc(&self, x: f32, y: f32, w: f32, h: f32, start: f32, sweep: f32, color: u32, width: f32) {
        unsafe {
            let mut pen: *mut GpPen = std::ptr::null_mut();
            GdipCreatePen1(color, width, UnitPixel, &mut pen);
            GdipSetPenStartCap(pen, LineCapRound); GdipSetPenEndCap(pen, LineCapRound);
            GdipDrawArc(self.g, pen, x, y, w, h, start, sweep);
            GdipDeletePen(pen);
        }
    }
    fn font(&self, size: f32, bold: bool) -> (*mut GpFontFamily, *mut GpFont) {
        unsafe {
            let name = wide("Segoe UI");
            let mut family: *mut GpFontFamily = std::ptr::null_mut();
            GdipCreateFontFamilyFromName(PCWSTR(name.as_ptr()), std::ptr::null_mut(), &mut family);
            let mut font: *mut GpFont = std::ptr::null_mut();
            GdipCreateFont(family, size, if bold { 1 } else { 0 }, UnitPixel, &mut font);
            (family, font)
        }
    }
    fn text(&self, s: &str, x: f32, y: f32, w: f32, size: f32, bold: bool, color: u32) {
        unsafe {
            let (family, font) = self.font(size, bold);
            let mut fmt: *mut GpStringFormat = std::ptr::null_mut();
            GdipCreateStringFormat(0, 0, &mut fmt);
            GdipSetStringFormatTrimming(fmt, StringTrimmingEllipsisCharacter);
            GdipSetStringFormatFlags(fmt, StringFormatFlagsNoWrap.0);
            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            GdipCreateSolidFill(color, &mut brush);
            let ws = wide(s);
            let rect = RectF { X: x, Y: y, Width: w, Height: size * 1.5 };
            GdipDrawString(self.g, PCWSTR(ws.as_ptr()), -1, font, &rect, fmt, brush as *const GpBrush);
            GdipDeleteBrush(brush as *mut GpBrush);
            GdipDeleteStringFormat(fmt);
            GdipDeleteFont(font);
            GdipDeleteFontFamily(family);
        }
    }
    fn measure(&self, s: &str, size: f32, bold: bool) -> f32 {
        unsafe {
            let (family, font) = self.font(size, bold);
            let mut fmt: *mut GpStringFormat = std::ptr::null_mut();
            GdipCreateStringFormat(0, 0, &mut fmt);
            let ws = wide(s);
            let rect = RectF { X: 0.0, Y: 0.0, Width: 1000.0, Height: 100.0 };
            let mut bounds = RectF::default();
            GdipMeasureString(self.g, PCWSTR(ws.as_ptr()), -1, font, &rect, fmt, &mut bounds, std::ptr::null_mut(), std::ptr::null_mut());
            GdipDeleteStringFormat(fmt);
            GdipDeleteFont(font);
            GdipDeleteFontFamily(family);
            bounds.Width
        }
    }
}

fn paint(st: &State) {
    let (cw, ch) = st.card_size();
    let scale = st.scale();
    let win_w = ((cw + MARGIN * 2.0) * scale).round() as i32;
    let win_h = ((ch + MARGIN * 2.0) * scale).round() as i32;
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = win_w;
        bmi.bmiHeader.biHeight = -win_h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;
        let mut bits: *mut c_void = std::ptr::null_mut();
        let std::result::Result::Ok(dib) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            return;
        };
        let old = SelectObject(mem, dib.into());
        let mut g: *mut GpGraphics = std::ptr::null_mut();
        GdipCreateFromHDC(mem, &mut g);
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        GdipSetTextRenderingHint(g, TextRenderingHintAntiAlias);
        GdipScaleWorldTransform(g, scale, scale, MatrixOrderPrepend);
        let p = Painter { g };
        draw(st, &p);
        GdipDeleteGraphics(g);

        let size = SIZE { cx: win_w, cy: win_h };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let _ = UpdateLayeredWindow(st.hwnd, Some(screen), None, Some(&size), Some(mem), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
        SelectObject(mem, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}

// ---------------------------------------------------------------- picker

const PICKER_MAX_ROWS: usize = 4;
const PICKER_SEARCH_THRESHOLD: usize = 12;

/// Station indices matching the picker search text (all when empty).
fn picker_filtered(st: &State) -> Vec<usize> {
    let query = st.picker_search.trim().to_lowercase();
    st.stations.iter().enumerate()
        .filter(|(_, station)| query.is_empty() || station.name.to_lowercase().contains(&query))
        .map(|(i, _)| i)
        .collect()
}

/// Total chip rows including the "+ Add station" chip.
fn picker_total_rows(st: &State) -> usize {
    (picker_filtered(st).len() + 1).div_ceil(3)
}

fn picker_visible_rows(st: &State) -> usize {
    picker_total_rows(st).min(PICKER_MAX_ROWS)
}

fn picker_max_scroll(st: &State) -> usize {
    picker_total_rows(st).saturating_sub(PICKER_MAX_ROWS)
}

fn picker_scroll(st: &State) -> usize {
    st.picker_scroll.min(picker_max_scroll(st))
}

/// Y offset of the first chip row (below the search field when shown).
fn picker_chips_top(st: &State) -> f32 {
    let search = if st.stations.len() > PICKER_SEARCH_THRESHOLD { 44.0 } else { 0.0 };
    MARGIN + 84.0 + search
}

fn close_picker(st: &mut State) {
    st.picker_open = false;
    st.picker_scroll = 0;
    st.picker_search.clear();
}

// ---------------------------------------------------------------- layout

struct Layout {
    play: (f32, f32, f32),
    prev: (f32, f32),
    next: (f32, f32),
    speaker: (f32, f32),
    slider: (f32, f32), // x, width (y = play cy)
    pin: (f32, f32),
    minimize: (f32, f32),
    close: (f32, f32),
    station_rect: (f32, f32, f32, f32),
}

fn layout(st: &State) -> Layout {
    let (cw, _) = st.card_size();
    if st.settings.mini {
        Layout {
            play: (MARGIN + cw - 34.0, MARGIN + 28.0, 17.0),
            prev: (-100.0, -100.0),
            next: (-100.0, -100.0),
            speaker: (-100.0, -100.0),
            slider: (-100.0, 0.0),
            pin: (MARGIN + cw - 64.0, MARGIN + 13.0),
            minimize: (MARGIN + cw - 40.0, MARGIN + 13.0),
            close: (MARGIN + cw - 16.0, MARGIN + 13.0),
            station_rect: (MARGIN + 56.0, MARGIN + 4.0, 120.0, 22.0),
        }
    } else {
        let cy = MARGIN + 42.0;
        Layout {
            play: (MARGIN + 356.0, cy, 19.0),
            prev: (MARGIN + 318.0, cy),
            next: (MARGIN + 394.0, cy),
            speaker: (MARGIN + 424.0, cy),
            slider: (MARGIN + 438.0, 34.0),
            pin: (MARGIN + cw - 64.0, MARGIN + 14.0),
            minimize: (MARGIN + cw - 40.0, MARGIN + 14.0),
            close: (MARGIN + cw - 16.0, MARGIN + 14.0),
            station_rect: (MARGIN + 76.0, MARGIN + 4.0, 170.0, 26.0),
        }
    }
}

fn chip_rect(top: f32, slot: usize) -> (f32, f32, f32, f32) {
    let col = (slot % 3) as f32;
    let row = (slot / 3) as f32;
    (MARGIN + 12.0 + col * 156.0, top + row * 44.0, 148.0, 36.0)
}

fn hit_test(st: &State, x: f32, y: f32) -> Hit {
    let (cw, ch) = st.card_size();
    if x < MARGIN || y < MARGIN || x > MARGIN + cw || y > MARGIN + ch {
        return Hit::None;
    }
    let l = layout(st);
    let near = |cx: f32, cy: f32, r: f32| (x - cx).powi(2) + (y - cy).powi(2) <= r * r;
    if st.mouse_in {
        if near(l.close.0, l.close.1, 11.0) { return Hit::Close; }
        if near(l.minimize.0, l.minimize.1, 11.0) { return Hit::Minimize; }
        if near(l.pin.0, l.pin.1, 11.0) { return Hit::Pin; }
    }
    if near(l.play.0, l.play.1, l.play.2 + 3.0) { return Hit::Play; }
    if !st.settings.mini {
        if near(l.prev.0, l.prev.1, 15.0) { return Hit::Prev; }
        if near(l.next.0, l.next.1, 15.0) { return Hit::Next; }
        if near(l.speaker.0, l.speaker.1, 13.0) { return Hit::Speaker; }
        if x >= l.slider.0 - 4.0 && x <= l.slider.0 + l.slider.1 + 4.0 && (y - l.play.1).abs() <= 11.0 {
            return Hit::Volume;
        }
        if st.picker_open {
            if st.stations.len() > PICKER_SEARCH_THRESHOLD
                && x >= MARGIN + 12.0 && x <= MARGIN + cw - 12.0
                && y >= MARGIN + 84.0 && y <= MARGIN + 120.0
            {
                return Hit::Search;
            }
            let filtered = picker_filtered(st);
            let top = picker_chips_top(st);
            let first = picker_scroll(st) * 3;
            let last = (first + PICKER_MAX_ROWS * 3).min(filtered.len() + 1);
            for slot in first..last {
                let (cx, cy, cw2, ch2) = chip_rect(top, slot - first);
                if x >= cx && x <= cx + cw2 && y >= cy && y <= cy + ch2 {
                    // station index, or stations.len() for the "+ Add" chip
                    let i = if slot < filtered.len() { filtered[slot] } else { st.stations.len() };
                    return Hit::Chip(i);
                }
            }
        }
    }
    let (sx, sy, sw, sh) = l.station_rect;
    if x >= sx && x <= sx + sw && y >= sy && y <= sy + sh {
        return Hit::StationName;
    }
    Hit::Drag
}

fn draw(st: &State, p: &Painter) {
    let (cw, ch) = st.card_size();
    let accent = st.station().accent;
    let x = MARGIN;
    let y = MARGIN;
    // soft shadow: stacked translucent rounded rects
    for i in 0..6 {
        let e = i as f32 * 2.2;
        p.fill_rounded(x - e, y - e + 5.0, cw + e * 2.0, ch + e * 2.0, 18.0 + e, 0x0D000000);
    }
    // card
    p.fill_rounded_gradient(x, y, cw, ch, 16.0, 0xF51B1E26, 0xF50C0E12);
    p.stroke_rounded(x + 0.5, y + 0.5, cw - 1.0, ch - 1.0, 16.0, 0x33FFFFFF, 1.0);
    // accent hairline on top
    p.line(x + 22.0, y + 1.0, x + cw - 22.0, y + 1.0, accent & 0x00FFFFFF | 0x66000000, 1.4);

    let mini = st.settings.mini;
    // artwork: black vinyl, accent rings
    let (ax, ay, asz) = if mini { (x + 10.0, y + 10.0, 36.0) } else { (x + 12.0, y + 12.0, 52.0) };
    p.fill_rounded(ax, ay, asz, asz, 12.0, 0xFF17191F);
    let (acx, acy) = (ax + asz / 2.0, ay + asz / 2.0);
    for (r, a) in [(0.42f32, 0x55u32), (0.32, 0x88), (0.22, 0xBB)] {
        p.stroke_ellipse(acx - asz * r, acy - asz * r, asz * r * 2.0, asz * r * 2.0,
                         accent & 0x00FFFFFF | (a << 24), 1.4);
    }
    p.fill_ellipse(acx - 4.5, acy - 4.5, 9.0, 9.0, accent);
    p.stroke_rounded(ax + 0.5, ay + 0.5, asz - 1.0, asz - 1.0, 12.0, 0x2AFFFFFF, 1.0);

    let tx = if mini { x + 56.0 } else { x + 76.0 };
    let name_size = if mini { 11.5 } else { 13.0 };
    p.text(&st.station().name, tx, y + if mini { 7.0 } else { 9.0 }, 170.0, name_size, true, accent);
    if !mini {
        let name_w = p.measure(&st.station().name, name_size, true);
        // LIVE pill
        let pill_x = tx + name_w + 10.0;
        let live = st.playing || st.buffering;
        p.fill_rounded(pill_x, y + 10.0, 46.0, 17.0, 8.5, if live { 0x33F43F5E } else { 0x228B94A0 });
        p.fill_ellipse(pill_x + 8.0, y + 15.5, 6.0, 6.0, if live { RED } else { GREY });
        p.text("LIVE", pill_x + 18.0, y + 11.5, 30.0, 10.0, true, if live { 0xFFFB7185 } else { GREY });
        // EQ bars
        let t = st.started.elapsed().as_secs_f32();
        for i in 0..5 {
            let h = if st.playing {
                5.0 + 6.0 * (0.5 + 0.5 * (t * 6.0 + i as f32 * 1.7).sin())
            } else {
                3.0
            };
            p.fill_rounded(pill_x + 56.0 + i as f32 * 6.0, y + 27.0 - h, 3.6, h, 1.8, accent);
        }
        // chevron for station picker
        let chx = pill_x + 92.0;
        p.line(chx, y + 16.0, chx + 5.0, y + 21.0, GREY, 1.8);
        p.line(chx + 5.0, y + 21.0, chx + 10.0, y + 16.0, GREY, 1.8);
    }

    let title_w = if mini { 150.0 } else { 218.0 };
    let title_y = if mini { y + 25.0 } else { y + 31.0 };
    let display_title = if st.buffering && st.desired_playing && !st.playing {
        "Buffering…".to_string()
    } else {
        st.title.clone()
    };
    p.text(&display_title, tx, title_y, title_w, if mini { 13.5 } else { 16.0 }, true, WHITE);
    if !mini {
        p.text(&st.artist, tx, y + 53.0, title_w, 12.0, false, GREY);
    }

    let l = layout(st);
    // hover highlight
    let hover_circle = |cx: f32, cy: f32, r: f32, hit: Hit| {
        if st.hover == hit {
            p.fill_ellipse(cx - r, cy - r, r * 2.0, r * 2.0, 0x1AFFFFFF);
        }
    };
    if !mini {
        hover_circle(l.prev.0, l.prev.1, 15.0, Hit::Prev);
        hover_circle(l.next.0, l.next.1, 15.0, Hit::Next);
        // prev / next icons
        let s = 7.0;
        p.fill_polygon(&[(l.prev.0 + s, l.prev.1 - s), (l.prev.0 + s, l.prev.1 + s), (l.prev.0 - s + 3.0, l.prev.1)], WHITE);
        p.fill_rounded(l.prev.0 - s - 3.0, l.prev.1 - s, 3.0, s * 2.0, 1.0, WHITE);
        p.fill_polygon(&[(l.next.0 - s, l.next.1 - s), (l.next.0 - s, l.next.1 + s), (l.next.0 + s - 3.0, l.next.1)], WHITE);
        p.fill_rounded(l.next.0 + s, l.next.1 - s, 3.0, s * 2.0, 1.0, WHITE);
        // speaker + volume
        let (sx, sy) = l.speaker;
        let muted = st.settings.volume <= 0.01;
        p.fill_polygon(&[(sx - 8.0, sy - 3.5), (sx - 3.0, sy - 3.5), (sx + 3.0, sy - 8.0),
                         (sx + 3.0, sy + 8.0), (sx - 3.0, sy + 3.5), (sx - 8.0, sy + 3.5)],
                       if muted { 0xFF5B6470 } else { GREY });
        if !muted {
            p.arc(sx + 1.0, sy - 7.0, 12.0, 14.0, -55.0, 110.0, GREY, 1.8);
        }
        let (vx, vw) = l.slider;
        p.fill_rounded(vx, l.play.1 - 2.0, vw, 4.0, 2.0, 0x33FFFFFF);
        p.fill_rounded(vx, l.play.1 - 2.0, vw * st.settings.volume as f32, 4.0, 2.0, accent);
        let knob_x = vx + vw * st.settings.volume as f32;
        p.fill_ellipse(knob_x - 5.0, l.play.1 - 5.0, 10.0, 10.0, WHITE);
    }
    // play / pause button
    let (pcx, pcy, pr) = l.play;
    if st.hover == Hit::Play {
        p.fill_ellipse(pcx - pr - 4.0, pcy - pr - 4.0, (pr + 4.0) * 2.0, (pr + 4.0) * 2.0,
                       accent & 0x00FFFFFF | 0x33000000);
    }
    p.fill_ellipse(pcx - pr, pcy - pr, pr * 2.0, pr * 2.0, accent);
    if st.buffering && st.desired_playing {
        let t = st.started.elapsed().as_secs_f32();
        p.arc(pcx - 8.0, pcy - 8.0, 16.0, 16.0, (t * 260.0) % 360.0, 250.0, 0xFF14100A, 3.0);
    } else if st.playing {
        p.fill_rounded(pcx - 7.0, pcy - 8.0, 5.0, 16.0, 1.6, 0xFF14100A);
        p.fill_rounded(pcx + 2.0, pcy - 8.0, 5.0, 16.0, 1.6, 0xFF14100A);
    } else {
        p.fill_polygon(&[(pcx - 5.0, pcy - 8.0), (pcx - 5.0, pcy + 8.0), (pcx + 9.0, pcy)], 0xFF14100A);
    }

    // window controls on hover
    if st.mouse_in {
        let pin_color = if st.settings.topmost { accent } else { GREY };
        p.fill_ellipse(l.pin.0 - 2.5, l.pin.1 - 6.0, 5.0, 5.0, pin_color);
        p.line(l.pin.0, l.pin.1 - 2.0, l.pin.0, l.pin.1 + 6.0, pin_color, 2.0);
        p.line(l.minimize.0 - 5.0, l.minimize.1, l.minimize.0 + 5.0, l.minimize.1, GREY, 2.0);
        p.line(l.close.0 - 4.5, l.close.1 - 4.5, l.close.0 + 4.5, l.close.1 + 4.5, GREY, 2.0);
        p.line(l.close.0 + 4.5, l.close.1 - 4.5, l.close.0 - 4.5, l.close.1 + 4.5, GREY, 2.0);
    }

    // station picker: search field (large lists), scrollable chip grid
    if st.picker_open && !mini {
        if st.stations.len() > PICKER_SEARCH_THRESHOLD {
            let (sx, sy, sw, sh) = (x + 12.0, y + 84.0, cw - 24.0, 36.0);
            p.fill_rounded(sx, sy, sw, sh, 18.0, 0xFF14171D);
            p.stroke_rounded(sx + 0.5, sy + 0.5, sw - 1.0, sh - 1.0, 18.0,
                             accent & 0x00FFFFFF | 0x55000000, 1.0);
            if st.picker_search.is_empty() {
                p.text("Search stations…", sx + 16.0, sy + 9.0, sw - 32.0, 13.0, false, GREY);
            } else {
                let shown = format!("{}|", st.picker_search);
                p.text(&shown, sx + 16.0, sy + 9.0, sw - 32.0, 13.0, false, WHITE);
            }
        }
        let filtered = picker_filtered(st);
        let top = picker_chips_top(st);
        let first = picker_scroll(st) * 3;
        let last = (first + PICKER_MAX_ROWS * 3).min(filtered.len() + 1);
        for slot in first..last {
            let (cx, cy, chw, chh) = chip_rect(top, slot - first);
            if slot == filtered.len() {
                // "+ Add" chip for a custom stream
                let i = st.stations.len();
                p.fill_rounded(cx, cy, chw, chh, 18.0, if st.hover == Hit::Chip(i) { 0xFF262B35 } else { 0xFF14171D });
                p.stroke_rounded(cx + 0.5, cy + 0.5, chw - 1.0, chh - 1.0, 18.0, 0x40FFFFFF, 1.0);
                let label = "+ Add station";
                let w = p.measure(label, 13.0, true);
                p.text(label, cx + (chw - w) / 2.0, cy + 9.0, w + 4.0, 13.0, true, GREY);
                continue;
            }
            let i = filtered[slot];
            let station = &st.stations[i];
            let selected = i == st.settings.station;
            if selected {
                p.fill_rounded(cx, cy, chw, chh, 18.0, station.accent);
                let w = p.measure(&station.name, 13.0, true);
                p.text(&station.name, cx + (chw - w) / 2.0, cy + 9.0, w + 4.0, 13.0, true, 0xFF14100A);
            } else {
                p.fill_rounded(cx, cy, chw, chh, 18.0, if st.hover == Hit::Chip(i) { 0xFF262B35 } else { 0xFF1C2029 });
                p.stroke_rounded(cx + 0.5, cy + 0.5, chw - 1.0, chh - 1.0, 18.0, 0x26FFFFFF, 1.0);
                p.fill_ellipse(cx + 14.0, cy + chh / 2.0 - 4.0, 8.0, 8.0, station.accent);
                p.text(&station.name, cx + 30.0, cy + 9.0, chw - 34.0, 13.0, true, WHITE);
            }
        }
        if filtered.is_empty() {
            p.text("No stations match.", x + 16.0, top + 53.0, cw - 32.0, 13.0, false, GREY);
        }
        // subtle scrollbar when the grid scrolls
        let total_rows = picker_total_rows(st);
        if total_rows > PICKER_MAX_ROWS {
            let track_h = PICKER_MAX_ROWS as f32 * 44.0 - 8.0;
            let thumb_h = (track_h * PICKER_MAX_ROWS as f32 / total_rows as f32).max(24.0);
            let max_scroll = picker_max_scroll(st) as f32;
            let thumb_y = top + (track_h - thumb_h) * (picker_scroll(st) as f32 / max_scroll);
            p.fill_rounded(x + cw - 7.0, top, 3.0, track_h, 1.5, 0x22FFFFFF);
            p.fill_rounded(x + cw - 7.0, thumb_y, 3.0, thumb_h, 1.5, 0x66FFFFFF);
        }
    }
}

// ---------------------------------------------------------------- audio

#[implement(IMFMediaEngineNotify)]
struct EngineNotify {
    hwnd: isize,
}

impl IMFMediaEngineNotify_Impl for EngineNotify_Impl {
    fn EventNotify(&self, event: u32, _param1: usize, _param2: u32) -> windows::core::Result<()> {
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut c_void)), WM_ENGINE, WPARAM(event as usize), LPARAM(0));
        }
        std::result::Result::Ok(())
    }
}

fn create_engine(hwnd: HWND) -> Option<(IMFMediaEngine, IMFMediaEngineNotify)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL).ok()?;
        let factory: IMFMediaEngineClassFactory =
            CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let notify: IMFMediaEngineNotify = EngineNotify { hwnd: hwnd.0 as isize }.into();
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 3).ok()?;
        let attrs = attrs?;
        let unknown: windows::core::IUnknown = notify.cast().ok()?;
        attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &unknown).ok()?;
        attrs.SetUINT32(&MF_MEDIA_ENGINE_AUDIO_CATEGORY, 11).ok()?; // AudioCategory_Media
        attrs.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, hwnd.0 as u64).ok()?;
        let engine = factory.CreateInstance(MF_MEDIA_ENGINE_AUDIOONLY.0 as u32, &attrs).ok()?;
        Some((engine, notify))
    }
}

fn engine_load(st: &State) {
    if !st.has_station() {
        return;
    }
    if let Some(engine) = &st.engine {
        unsafe {
            let _ = engine.SetVolume(st.settings.volume);
            let _ = engine.SetMuted(false);
            let _ = engine.SetSource(&BSTR::from(st.station().url.as_str()));
            let _ = engine.Load();
            if st.desired_playing {
                let _ = engine.Play();
            }
        }
    }
}

// ---------------------------------------------------------------- metadata

fn http_get(host: &str, path: &str) -> Option<String> {
    unsafe {
        let agent = wide(&format!("Rustream/{VERSION}"));
        let session = WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                                  PCWSTR::null(), PCWSTR::null(), 0);
        if session.is_null() { return None; }
        let _ = WinHttpSetTimeouts(session, 3000, 3000, 5000, 5000);
        let host_w = wide(host);
        let connect = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), 443, 0);
        if connect.is_null() {
            let _ = WinHttpCloseHandle(session);
            return None;
        }
        let verb = wide("GET");
        let path_w = wide(path);
        let request = WinHttpOpenRequest(connect, PCWSTR(verb.as_ptr()), PCWSTR(path_w.as_ptr()),
                                         PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE);
        if request.is_null() {
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return None;
        }
        let mut out: Option<String> = None;
        if WinHttpSendRequest(request, None, None, 0, 0, 0).is_ok()
            && WinHttpReceiveResponse(request, std::ptr::null_mut()).is_ok()
        {
            let mut body: Vec<u8> = Vec::new();
            loop {
                let mut buf = [0u8; 4096];
                let mut read: u32 = 0;
                if WinHttpReadData(request, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut read).is_err()
                    || read == 0
                {
                    break;
                }
                body.extend_from_slice(&buf[..read as usize]);
                if body.len() > 262_144 { break; }
            }
            out = Some(String::from_utf8_lossy(&body).into_owned());
        }
        let _ = WinHttpCloseHandle(request);
        let _ = WinHttpCloseHandle(connect);
        let _ = WinHttpCloseHandle(session);
        out
    }
}

fn xml_property(xml: &str, name: &str) -> Option<String> {
    let marker = format!("name=\"{name}\"");
    let start = xml.find(&marker)?;
    let rest = &xml[start..];
    let cdata = rest.find("<![CDATA[")? + 9;
    let end = rest[cdata..].find("]]>")?;
    Some(rest[cdata..cdata + end].trim().to_string())
}

fn title_case(s: &str) -> String {
    s.split_whitespace()
        .map(|word| {
            let lower = word.to_lowercase();
            let mut chars = lower.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_url(url: &str) -> Option<(bool, String, u16, String)> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return None;
    };
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse().ok()?),
        None => (hostport.to_string(), if secure { 443 } else { 80 }),
    };
    Some((secure, host, port, path.to_string()))
}

/// Read the ICY StreamTitle from a direct MP3/AAC stream (AzuraCast,
/// Icecast, Shoutcast). Returns (title, artist).
fn icy_title(url: &str) -> Option<(String, String)> {
    let (secure, host, port, path) = parse_url(url)?;
    unsafe {
        let agent = wide(&format!("Rustream/{VERSION}"));
        let session = WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                                  PCWSTR::null(), PCWSTR::null(), 0);
        if session.is_null() { return None; }
        let _ = WinHttpSetTimeouts(session, 3000, 3000, 5000, 8000);
        let host_w = wide(&host);
        let connect = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), port, 0);
        if connect.is_null() {
            let _ = WinHttpCloseHandle(session);
            return None;
        }
        let verb = wide("GET");
        let path_w = wide(&path);
        let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let request = WinHttpOpenRequest(connect, PCWSTR(verb.as_ptr()), PCWSTR(path_w.as_ptr()),
                                         PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags);
        let mut result: Option<(String, String)> = None;
        if !request.is_null() {
            let headers = wide("Icy-MetaData: 1\r\n");
            if WinHttpSendRequest(request, Some(&headers), None, 0, 0, 0).is_ok()
                && WinHttpReceiveResponse(request, std::ptr::null_mut()).is_ok()
            {
                // Scan the raw stream for the ICY metadata block; more
                // robust than trusting the icy-metaint header query.
                let mut body: Vec<u8> = Vec::new();
                while body.len() < 131_072 {
                    let mut chunk = [0u8; 8192];
                    let mut read: u32 = 0;
                    if WinHttpReadData(request, chunk.as_mut_ptr() as *mut c_void,
                                       chunk.len() as u32, &mut read).is_err() || read == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..read as usize]);
                    let text = String::from_utf8_lossy(&body);
                    if let Some(pos) = text.find("StreamTitle='") {
                        let rest = &text[pos + 13..];
                        if let Some(endq) = rest.find("';") {
                            let raw = rest[..endq].trim().to_string();
                            if !raw.is_empty() {
                                result = Some(match raw.split_once(" - ") {
                                    Some((artist, title)) => {
                                        (title.trim().to_string(), artist.trim().to_string())
                                    }
                                    None => (raw, String::new()),
                                });
                            }
                            break;
                        }
                    }
                }
            }
            let _ = WinHttpCloseHandle(request);
        }
        let _ = WinHttpCloseHandle(connect);
        let _ = WinHttpCloseHandle(session);
        result
    }
}


fn http_get_url(url: &str) -> Option<String> {
    http_fetch_text(url, 262_144)
}

/// GET a text document with a hard size cap. None on network error,
/// non-200 status, or a body larger than `limit` bytes.
fn http_fetch_text(url: &str, limit: usize) -> Option<String> {
    http_fetch_text_detailed(url, limit).ok()
}

/// Like `http_fetch_text`, but the error says what went wrong (HTTP
/// status, redirect problem, size) so callers can show it.
///
/// Redirects are followed manually (up to 5) instead of relying on
/// WinHTTP's automatic handling, which does not fire for every
/// shortener-style 301. https -> http downgrades are refused.
fn http_fetch_text_detailed(url: &str, limit: usize) -> Result<String, String> {
    let mut current = url.to_string();
    for _ in 0..=5 {
        let (secure, host, port, path) = parse_url(&current)
            .ok_or_else(|| "That link is not a valid http(s) URL.".to_string())?;
        let outcome = unsafe { http_get_once(secure, &host, port, &path, limit) }?;
        match outcome {
            FetchOutcome::Body(text) => return std::result::Result::Ok(text),
            FetchOutcome::Redirect(location) => {
                let next = resolve_location(&current, &location)
                    .ok_or_else(|| "That link redirected somewhere invalid.".to_string())?;
                let (next_secure, _, _, _) = parse_url(&next)
                    .ok_or_else(|| "That link redirected somewhere invalid.".to_string())?;
                if secure && !next_secure {
                    return std::result::Result::Err("That link redirected from https to http, so it was not followed.".to_string());
                }
                current = next;
            }
        }
    }
    std::result::Result::Err("That link redirected too many times.".to_string())
}

enum FetchOutcome {
    Body(String),
    Redirect(String),
}

/// One GET with WinHTTP automatic redirects disabled. std::result::Result::Ok(Body) on 200,
/// std::result::Result::Ok(Redirect(location)) on 301/302/303/307/308, std::result::Result::Err(message) otherwise.
unsafe fn http_get_once(
    secure: bool,
    host: &str,
    port: u16,
    path: &str,
    limit: usize,
) -> Result<FetchOutcome, String> {
    let agent = wide(&format!("Rustream/{VERSION}"));
    let session = WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                              PCWSTR::null(), PCWSTR::null(), 0);
    if session.is_null() {
        return std::result::Result::Err("Could not start the download.".to_string());
    }
    let _ = WinHttpSetTimeouts(session, 3000, 3000, 5000, 5000);
    let host_w = wide(host);
    let connect = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), port, 0);
    if connect.is_null() {
        let _ = WinHttpCloseHandle(session);
        return std::result::Result::Err(format!("Could not connect to {host}."));
    }
    let verb = wide("GET");
    let path_w = wide(path);
    let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
    let request = WinHttpOpenRequest(connect, PCWSTR(verb.as_ptr()), PCWSTR(path_w.as_ptr()),
                                     PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags);
    let mut out: Result<FetchOutcome, String> =
        std::result::Result::Err("Could not start the download.".to_string());
    if !request.is_null() {
        // We follow redirects ourselves so shortener links (301 to a
        // different host) work and downgrades can be refused.
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
        let _ = WinHttpSetOption(
            Some(request as *const c_void),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy),
        );
        if WinHttpSendRequest(request, None, None, 0, 0, 0).is_err()
            || WinHttpReceiveResponse(request, std::ptr::null_mut()).is_err()
        {
            out = std::result::Result::Err(format!("Could not download from {host}. Check the link and try again."));
        } else {
            let mut status: u32 = 0;
            let mut status_len = 4u32;
            let status_ok = WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status as *mut u32 as *mut c_void),
                &mut status_len,
                std::ptr::null_mut(),
            ).is_ok();
            if !status_ok {
                out = std::result::Result::Err("The server sent an unreadable response.".to_string());
            } else if matches!(status, 301 | 302 | 303 | 307 | 308) {
                out = match query_header_string(request, WINHTTP_QUERY_LOCATION) {
                    Some(location) if !location.trim().is_empty() => {
                        std::result::Result::Ok(FetchOutcome::Redirect(location.trim().to_string()))
                    }
                    _ => std::result::Result::Err(format!("The link redirected (HTTP {status}) without a destination.")),
                };
            } else if status == 200 {
                let mut body: Vec<u8> = Vec::new();
                let mut too_big = false;
                loop {
                    let mut buf = [0u8; 8192];
                    let mut read: u32 = 0;
                    if WinHttpReadData(request, buf.as_mut_ptr() as *mut c_void,
                                       buf.len() as u32, &mut read).is_err() || read == 0 {
                        break;
                    }
                    body.extend_from_slice(&buf[..read as usize]);
                    if body.len() > limit {
                        too_big = true;
                        break;
                    }
                }
                out = if too_big {
                    std::result::Result::Err("That file is too large to be a preset.".to_string())
                } else {
                    std::result::Result::Ok(FetchOutcome::Body(String::from_utf8_lossy(&body).into_owned()))
                };
            } else {
                out = std::result::Result::Err(format!("The server answered HTTP {status}. Check the link and try again."));
            }
        }
        let _ = WinHttpCloseHandle(request);
    }
    let _ = WinHttpCloseHandle(connect);
    let _ = WinHttpCloseHandle(session);
    out
}

/// Read a response header as a String (WinHTTP returns UTF-16).
unsafe fn query_header_string(request: *mut c_void, info_level: u32) -> Option<String> {
    let mut len: u32 = 0;
    let _ = WinHttpQueryHeaders(
        request,
        info_level,
        PCWSTR::null(),
        None,
        &mut len,
        std::ptr::null_mut(),
    );
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u16; (len as usize).div_ceil(2)];
    let mut len2 = len;
    WinHttpQueryHeaders(
        request,
        info_level,
        PCWSTR::null(),
        Some(buf.as_mut_ptr() as *mut c_void),
        &mut len2,
        std::ptr::null_mut(),
    ).ok()?;
    let units = (len2 as usize) / 2;
    let slice = &buf[..units.min(buf.len())];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    Some(String::from_utf16_lossy(&slice[..end]))
}

/// Resolve a redirect Location against the URL that produced it.
/// Handles absolute, scheme-relative, root-relative, query-only and
/// plain relative locations.
fn resolve_location(current: &str, location: &str) -> Option<String> {
    let location = location.trim();
    if location.starts_with("https://") || location.starts_with("http://") {
        return Some(location.to_string());
    }
    let (secure, host, port, path) = parse_url(current)?;
    let scheme = if secure { "https" } else { "http" };
    let default_port = if secure { 443 } else { 80 };
    let authority = if port == default_port {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    if let Some(rest) = location.strip_prefix("//") {
        return Some(format!("{scheme}://{rest}"));
    }
    if location.starts_with('/') {
        return Some(format!("{scheme}://{authority}{location}"));
    }
    if location.starts_with('?') {
        let base_path = path.split('?').next().unwrap_or("/");
        return Some(format!("{scheme}://{authority}{base_path}{location}"));
    }
    // Relative to the current path's directory.
    let base_path = path.split('?').next().unwrap_or("/");
    let dir = match base_path.rfind('/') {
        Some(i) => &base_path[..=i],
        None => "/",
    };
    Some(format!("{scheme}://{authority}{dir}{location}"))
}

fn json_string_after(json: &str, marker: &str) -> Option<String> {
    let start = json.find(marker)? + marker.len();
    let rest = &json[start..];
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => break,
            },
            _ => out.push(c),
        }
    }
    None
}

/// AzuraCast stations (most Indonesian web radio) expose a now-playing
/// JSON API next to the stream: /listen/<shortcode>/... ->
/// /api/nowplaying/<shortcode>. Richer and more reliable than ICY.
fn azuracast_title(url: &str) -> Option<(String, String)> {
    let (secure, host, port, path) = parse_url(url)?;
    let shortcode = path.strip_prefix("/listen/")?.split('/').next()?;
    if shortcode.is_empty() {
        return None;
    }
    let scheme = if secure { "https" } else { "http" };
    let api = format!("{scheme}://{host}:{port}/api/nowplaying/{shortcode}");
    let json = http_get_url(&api)?;
    let np = json.find("\"now_playing\"")?;
    let tail = &json[np..];
    let artist = json_string_after(tail, "\"artist\":\"").unwrap_or_default();
    let title = json_string_after(tail, "\"title\":\"")?;
    let title = title.trim().trim_end_matches('*').trim().to_string();
    if title.is_empty() {
        return None;
    }
    Some((title, artist.trim().to_string()))
}

fn metadata_thread(hwnd: isize, meta_shared: Arc<Mutex<MetaTarget>>) {
    let mut last_target: Option<MetaTarget> = None;
    let mut last_fetch = Instant::now() - Duration::from_secs(60);
    loop {
        let target = meta_shared.lock().map(|m| m.clone()).ok();
        if let Some(target) = target {
            if last_target.as_ref() != Some(&target) || last_fetch.elapsed() >= Duration::from_secs(10) {
                last_target = Some(target.clone());
                last_fetch = Instant::now();
                let fetched: Option<(String, String, String)> = match &target {
                    MetaTarget::None => None,
                    MetaTarget::Provider { id, mount } => {
                        let path = format!("/public/nowplaying?mountName={mount}&numberToFetch=1");
                        http_get("np.tritondigital.com", &path).and_then(|xml| {
                            let title = xml_property(&xml, "cue_title").unwrap_or_default();
                            let artist = xml_property(&xml, "track_artist_name").unwrap_or_default();
                            if title.is_empty() {
                                None
                            } else {
                                Some((id.clone(), title_case(&title), title_case(&artist)))
                            }
                        })
                    }
                    MetaTarget::Stream { id, url } => {
                        azuracast_title(url).or_else(|| icy_title(url))
                            .map(|(title, artist)| (id.clone(), title, artist))
                    }
                };
                if let Some((id, title, artist)) = fetched {
                    let meta = Box::new(Metadata { id, title, artist });
                    unsafe {
                        let _ = PostMessageW(Some(HWND(hwnd as *mut c_void)), WM_METADATA,
                                             WPARAM(0), LPARAM(Box::into_raw(meta) as isize));
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}


// ---------------------------------------------------------------- autostart

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "Rustream";

fn autostart_enabled() -> bool {
    unsafe {
        let key = wide(RUN_KEY);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), None, KEY_READ, &mut hkey) != ERROR_SUCCESS {
            return false;
        }
        let value = wide(RUN_VALUE);
        let ok = RegQueryValueExW(hkey, PCWSTR(value.as_ptr()), None, None, None, None) == ERROR_SUCCESS;
        let _ = RegCloseKey(hkey);
        ok
    }
}

fn set_autostart(enabled: bool) {
    unsafe {
        let key = wide(RUN_KEY);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), None, KEY_SET_VALUE, &mut hkey) != ERROR_SUCCESS {
            return;
        }
        let value = wide(RUN_VALUE);
        if enabled {
            if let std::result::Result::Ok(exe) = std::env::current_exe() {
                let cmd = wide(&format!("\"{}\"", exe.display()));
                let bytes = std::slice::from_raw_parts(cmd.as_ptr() as *const u8, cmd.len() * 2);
                let _ = RegSetValueExW(hkey, PCWSTR(value.as_ptr()), None, REG_SZ, Some(bytes));
            }
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(value.as_ptr()));
        }
        let _ = RegCloseKey(hkey);
    }
}

// ---------------------------------------------------------------- actions

fn resize_window(st: &State) {
    let (cw, ch) = st.card_size();
    let scale = st.scale();
    unsafe {
        let _ = SetWindowPos(
            st.hwnd,
            Some(if st.settings.topmost { HWND_TOPMOST } else { HWND_NOTOPMOST }),
            0, 0,
            ((cw + MARGIN * 2.0) * scale).round() as i32,
            ((ch + MARGIN * 2.0) * scale).round() as i32,
            SWP_NOMOVE | SWP_NOACTIVATE,
        );
    }
    paint(st);
}

fn tray_tip(st: &State) -> String {
    format!("{} — {}", st.station().name, st.title)
}

fn tray_update(st: &mut State, add: bool) {
    unsafe {
        let mut data = NOTIFYICONDATAW::default();
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = st.hwnd;
        data.uID = 1;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAY;
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        data.hIcon = LoadIconW(Some(hinst.into()), PCWSTR(1 as *const u16))
            .unwrap_or_else(|_| LoadIconW(None, IDI_APPLICATION).unwrap_or_default());
        let tip = wide(&tray_tip(st));
        let n = tip.len().min(data.szTip.len());
        data.szTip[..n].copy_from_slice(&tip[..n]);
        if add {
            st.tray_added = Shell_NotifyIconW(NIM_ADD, &data).as_bool();
        } else if st.tray_added {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }
}

fn set_station(st: &mut State, idx: usize) {
    if idx >= st.stations.len() {
        return;
    }
    st.settings.station = idx;
    st.notify_next_song = true;
    st.title = st.station().name.clone();
    st.artist = st.station().tagline.clone();
    st.buffering = true;
    st.playing = false;
    st.desired_playing = true;
    if let std::result::Result::Ok(mut m) = st.meta_shared.lock() {
        *m = st.station().meta_target();
    }
    engine_load(st);
    save_settings(st);
    tray_update(st, false);
    paint(st);
}

fn toggle_play(st: &mut State) {
    if !st.has_station() {
        return;
    }
    if st.desired_playing {
        st.desired_playing = false;
        st.playing = false;
        st.buffering = false;
        if let Some(engine) = &st.engine {
            unsafe { let _ = engine.Pause(); }
        }
    } else {
        st.desired_playing = true;
        st.buffering = true;
        engine_load(st); // reconnect at the live edge
    }
    paint(st);
}

fn show_menu(st: &mut State, x: i32, y: i32) {
    unsafe {
        let std::result::Result::Ok(menu) = CreatePopupMenu() else { return };
        let add = |id: usize, label: &str, checked: bool| {
            let w = wide(label);
            let flags = if checked { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, flags, id, PCWSTR(w.as_ptr()));
        };
        add(1, if st.desired_playing { "Pause" } else { "Play" }, false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        if st.stations.len() > 20 {
            // too many to list; the picker (with search) is the way in
            let label = wide(&format!("{} stations — pick from the widget", st.stations.len()));
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(label.as_ptr()));
        } else {
            for (i, station) in st.stations.iter().enumerate() {
                add(100 + i, &station.name, i == st.settings.station);
            }
        }
        add(8, "Add custom station…", false);
        add(10, "Import preset…", false);
        add(12, "Import preset from URL…", false);
        add(11, "Export preset…", false);
        if st.has_station() {
            add(9, "Remove this station", false);
            add(13, "Remove stations…", false);
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(2, "Always on top", st.settings.topmost);
        add(3, "Mini mode", st.settings.mini);
        add(4, "Reload stream", false);
        add(6, "Start with Windows", autostart_enabled());
        add(7, "Song notifications", st.settings.notifications);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(16, "Notify me about new versions", st.settings.update_notify);
        add(14, "Check for updates…", false);
        add(15, "About RUstream", false);
        add(5, "Exit", false);
        let _ = SetForegroundWindow(st.hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, None, st.hwnd, None);
        let _ = DestroyMenu(menu);
        match cmd.0 {
            1 => toggle_play(st),
            2 => {
                st.settings.topmost = !st.settings.topmost;
                save_settings(st);
                resize_window(st);
            }
            3 => {
                st.settings.mini = !st.settings.mini;
                close_picker(st);
                save_settings(st);
                resize_window(st);
            }
            4 => {
                if !st.has_station() {
                    return;
                }
                st.buffering = true;
                st.desired_playing = true;
                engine_load(st);
                paint(st);
            }
            5 => {
                let _ = DestroyWindow(st.hwnd);
            }
            6 => {
                set_autostart(!autostart_enabled());
            }
            7 => {
                st.settings.notifications = !st.settings.notifications;
                save_settings(st);
                if st.settings.notifications {
                    // preview so the user sees the toast right away
                    show_toast(st);
                }
            }
            8 => add_custom_station(st),
            9 => remove_station(st),
            13 => remove_stations_dialog(st),
            16 => {
                st.settings.update_notify = !st.settings.update_notify;
                save_settings(st);
            }
            14 => check_for_updates(st.hwnd, true),
            15 => open_url(ABOUT_URL),
            10 => import_preset(st),
            12 => import_preset_from_url(st),
            11 => export_preset(st),
            id if (100..100 + st.stations.len() as i32).contains(&id) => {
                set_station(st, (id - 100) as usize);
            }
            _ => {}
        }
    }
}


// ---------------------------------------------------------------- custom stations


/// Window size for a dialog whose controls are laid out in a
/// `client_w` x `client_h` logical (96-DPI) client area. Controls are
/// positioned in client coordinates, so the caption and frame must be
/// added on top of the scaled client size — passing the client height
/// straight to CreateWindowExW clips the bottom row of buttons by the
/// title-bar height (worse at scaled DPI).
fn dialog_window_size(client_w: i32, client_h: i32, dpi: u32) -> (i32, i32) {
    let scale = dpi as f32 / 96.0;
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: (client_w as f32 * scale).round() as i32,
        bottom: (client_h as f32 * scale).round() as i32,
    };
    unsafe {
        let _ = AdjustWindowRectExForDpi(
            &mut rect,
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            false,
            WS_EX_TOPMOST,
            dpi,
        );
    }
    (rect.right - rect.left, rect.bottom - rect.top)
}

struct AddDialog {
    name_edit: HWND,
    url_edit: HWND,
    accepted: bool,
    done: bool,
    name: String,
    url: String,
}

fn edit_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        let mut buf = vec![0u16; (len + 1) as usize];
        let n = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize]).trim().to_string()
    }
}

extern "system" fn add_dialog_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AddDialog;
        match msg {
            WM_COMMAND => {
                if !ptr.is_null() {
                    let dlg = &mut *ptr;
                    match wparam.0 & 0xFFFF {
                        1 => {
                            dlg.name = edit_text(dlg.name_edit);
                            dlg.url = edit_text(dlg.url_edit);
                            if dlg.url.starts_with("http://") || dlg.url.starts_with("https://") {
                                dlg.accepted = true;
                                dlg.done = true;
                                let _ = DestroyWindow(hwnd);
                            } else {
                                let text = wide("Paste a direct stream URL starting with http:// or https://\n(e.g. https://streaming.example.com/listen/station/station)");
                                let title = wide("Rustream");
                                MessageBoxW(Some(hwnd), PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()),
                                            MB_OK | MB_ICONWARNING);
                            }
                        }
                        2 => {
                            dlg.done = true;
                            let _ = DestroyWindow(hwnd);
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
                let hdc = HDC(wparam.0 as *mut c_void);
                SetTextColor(hdc, COLORREF(0x00FCF8F5));
                SetBkColor(hdc, COLORREF(0x00221B18));
                LRESULT(GetStockObject(BLACK_BRUSH).0 as isize)
            }
            WM_CLOSE => {
                if !ptr.is_null() {
                    (*ptr).done = true;
                }
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn add_custom_station(st: &mut State) {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class_name = wide("RustreamAddStation");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(add_dialog_wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        // centre on the work area
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0,
                                      Some(&mut work as *mut RECT as *mut c_void),
                                      SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let scale = GetDpiForWindow(st.hwnd) as f32 / 96.0;
        let sc = |v: i32| (v as f32 * scale).round() as i32;
        let (dw, dh) = dialog_window_size(430, 192, GetDpiForWindow(st.hwnd));
        let dx = work.left + ((work.right - work.left) - dw) / 2;
        let dy = work.top + ((work.bottom - work.top) - dh) / 2;

        let title = wide("Add custom station");
        let dialog = CreateWindowExW(
            WS_EX_TOPMOST,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            dx, dy, dw, dh,
            Some(st.hwnd), None, Some(hinst.into()), None,
        );
        let std::result::Result::Ok(dialog) = dialog else { return };

        let font = GetStockObject(DEFAULT_GUI_FONT);
        let make = |class: &str, text: &str, style: WINDOW_STYLE, x: i32, y: i32, w: i32, h: i32, id: usize| -> HWND {
            let class_w = wide(class);
            let text_w = wide(text);
            let ctrl = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_w.as_ptr()),
                PCWSTR(text_w.as_ptr()),
                WS_CHILD | WS_VISIBLE | style,
                sc(x), sc(y), sc(w), sc(h),
                Some(dialog), Some(HMENU(id as *mut c_void)), Some(hinst.into()), None,
            ).unwrap_or_default();
            SendMessageW(ctrl, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            ctrl
        };
        make("STATIC", "Station name", WINDOW_STYLE(0), 20, 16, 390, 20, 0);
        let name_edit = make("EDIT", "", WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32) | WS_BORDER,
                             20, 38, 390, 26, 10);
        make("STATIC", "Stream URL (direct MP3/AAC stream)", WINDOW_STYLE(0), 20, 76, 390, 20, 0);
        let url_edit = make("EDIT", "", WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32) | WS_BORDER,
                            20, 98, 390, 26, 11);
        make("BUTTON", "Add & Play", WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
             216, 142, 94, 30, 1);
        make("BUTTON", "Cancel", WS_TABSTOP, 316, 142, 94, 30, 2);

        let mut dlg = Box::new(AddDialog {
            name_edit,
            url_edit,
            accepted: false,
            done: false,
            name: String::new(),
            url: String::new(),
        });
        SetWindowLongPtrW(dialog, GWLP_USERDATA, &mut *dlg as *mut AddDialog as isize);
        let _ = EnableWindow(st.hwnd, false);
        let _ = ShowWindow(dialog, SW_SHOW);
        let _ = SetForegroundWindow(dialog);
        let _ = SetFocus(Some(name_edit));

        let mut msg = MSG::default();
        while !dlg.done && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if !IsDialogMessageW(dialog, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let _ = EnableWindow(st.hwnd, true);
        let _ = SetForegroundWindow(st.hwnd);

        if dlg.accepted {
            let name = if dlg.name.is_empty() {
                parse_url(&dlg.url).map(|(_, host, _, _)| host).unwrap_or_else(|| "Custom".into())
            } else {
                dlg.name.clone()
            };
            let accent = CUSTOM_ACCENTS[st.stations.len() % CUSTOM_ACCENTS.len()];
            st.stations.push(Station {
                name,
                id: dlg.url.clone(),
                tagline: "Custom stream".into(),
                accent,
                url: dlg.url.clone(),
                meta_mount: None,
                tags: Vec::new(),
            });
            save_stations(&st.stations);
            let idx = st.stations.len() - 1;
            set_station(st, idx);
        }
    }
}

fn remove_station(st: &mut State) {
    if st.has_station() {
        remove_stations(st, &[st.settings.station]);
    }
}

/// Remove the given station indices, keeping playback sane: if the
/// current station goes, switch to the nearest remaining one (or the
/// empty state); otherwise keep playing the same station.
fn remove_stations(st: &mut State, indices: &[usize]) {
    if indices.is_empty() || st.stations.is_empty() {
        return;
    }
    let current = st.settings.station;
    let current_id = st.station().id.clone();
    let current_removed = indices.contains(&current);
    let mut kept = Vec::new();
    for (i, station) in st.stations.drain(..).enumerate() {
        if !indices.contains(&i) {
            kept.push(station);
        }
    }
    st.stations = kept;
    save_stations(&st.stations);
    st.picker_search.clear();
    st.picker_scroll = 0;
    if st.stations.is_empty() {
        st.settings.station = 0;
        st.desired_playing = false;
        st.playing = false;
        st.buffering = false;
        st.title = "Add or import a station".into();
        st.artist = st.placeholder.tagline.clone();
        if let Some(engine) = &st.engine {
            unsafe { let _ = engine.Pause(); }
        }
        if let std::result::Result::Ok(mut m) = st.meta_shared.lock() {
            *m = MetaTarget::None;
        }
        close_picker(st);
        save_settings(st);
        tray_update(st, false);
        resize_window(st);
        paint(st);
    } else if current_removed {
        let idx = current.min(st.stations.len() - 1);
        set_station(st, idx);
    } else {
        if let Some(idx) = st.stations.iter().position(|x| x.id == current_id) {
            st.settings.station = idx;
        }
        save_settings(st);
        resize_window(st);
        paint(st);
    }
}

struct RemoveDialog {
    list: HWND,
    count: usize,
    accepted: bool,
    done: bool,
    selected: Vec<usize>,
}

fn selected_indices(list: HWND, count: usize) -> Vec<usize> {
    unsafe {
        (0..count)
            .filter(|&i| SendMessageW(list, LB_GETSEL, Some(WPARAM(i)), None).0 > 0)
            .collect()
    }
}

extern "system" fn remove_dialog_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RemoveDialog;
        match msg {
            WM_COMMAND => {
                if !ptr.is_null() {
                    let dlg = &mut *ptr;
                    match wparam.0 & 0xFFFF {
                        1 => {
                            let selected = selected_indices(dlg.list, dlg.count);
                            if selected.is_empty() {
                                let text = wide("Tick at least one station to remove.");
                                let title = wide("Rustream");
                                MessageBoxW(Some(hwnd), PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()),
                                            MB_OK | MB_ICONINFORMATION);
                            } else if selected.len() > 1 && {
                                let text = wide(&format!(
                                    "Remove {} stations from your list?", selected.len()));
                                let title = wide("Rustream");
                                MessageBoxW(Some(hwnd), PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()),
                                            MB_YESNO | MB_ICONQUESTION) != IDYES
                            } {
                                // keep the dialog open
                            } else {
                                dlg.selected = selected;
                                dlg.accepted = true;
                                dlg.done = true;
                                let _ = DestroyWindow(hwnd);
                            }
                        }
                        2 => {
                            dlg.done = true;
                            let _ = DestroyWindow(hwnd);
                        }
                        3 => {
                            // LB_SETSEL with lParam -1 selects/deselects all
                            SendMessageW(dlg.list, LB_SETSEL, Some(WPARAM(1)), Some(LPARAM(-1)));
                        }
                        4 => {
                            SendMessageW(dlg.list, LB_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORLISTBOX => {
                let hdc = HDC(wparam.0 as *mut c_void);
                SetTextColor(hdc, COLORREF(0x00FCF8F5));
                SetBkColor(hdc, COLORREF(0x00221B18));
                LRESULT(GetStockObject(BLACK_BRUSH).0 as isize)
            }
            WM_CLOSE => {
                if !ptr.is_null() {
                    (*ptr).done = true;
                }
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// Checklist dialog for removing several stations at once.
fn remove_stations_dialog(st: &mut State) {
    if !st.has_station() {
        return;
    }
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class_name = wide("RustreamRemoveStations");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(remove_dialog_wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0,
                                      Some(&mut work as *mut RECT as *mut c_void),
                                      SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let scale = GetDpiForWindow(st.hwnd) as f32 / 96.0;
        let sc = |v: i32| (v as f32 * scale).round() as i32;
        let rows = st.stations.len().clamp(3, 12) as i32;
        let list_h = rows * 22 + 8;
        let (dw, dh) = dialog_window_size(430, 16 + 20 + 8 + list_h + 14 + 30 + 20,
                                          GetDpiForWindow(st.hwnd));
        let dx = work.left + ((work.right - work.left) - dw) / 2;
        let dy = work.top + ((work.bottom - work.top) - dh) / 2;

        let title = wide("Remove stations");
        let dialog = CreateWindowExW(
            WS_EX_TOPMOST,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            dx, dy, dw, dh,
            Some(st.hwnd), None, Some(hinst.into()), None,
        );
        let std::result::Result::Ok(dialog) = dialog else { return };

        let font = GetStockObject(DEFAULT_GUI_FONT);
        let make = |class: &str, text: &str, style: WINDOW_STYLE, x: i32, y: i32, w: i32, h: i32, id: usize| -> HWND {
            let class_w = wide(class);
            let text_w = wide(text);
            let ctrl = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_w.as_ptr()),
                PCWSTR(text_w.as_ptr()),
                WS_CHILD | WS_VISIBLE | style,
                sc(x), sc(y), sc(w), sc(h),
                Some(dialog), Some(HMENU(id as *mut c_void)), Some(hinst.into()), None,
            ).unwrap_or_default();
            SendMessageW(ctrl, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            ctrl
        };
        make("STATIC", "Tick the stations to remove", WINDOW_STYLE(0), 20, 16, 390, 20, 0);
        let list = make("LISTBOX", "",
                        WS_TABSTOP | WS_BORDER | WS_VSCROLL
                            | WINDOW_STYLE((LBS_MULTIPLESEL | LBS_NOTIFY | LBS_HASSTRINGS) as u32),
                        20, 44, 390, list_h, 10);
        SendMessageW(list, LB_SETITEMHEIGHT, Some(WPARAM(0)), Some(LPARAM(sc(22) as isize)));
        for station in &st.stations {
            let name_w = wide(&station.name);
            SendMessageW(list, LB_ADDSTRING, None, Some(LPARAM(name_w.as_ptr() as isize)));
        }
        let by = 44 + list_h + 14;
        make("BUTTON", "Select all", WS_TABSTOP, 20, by, 76, 30, 3);
        make("BUTTON", "Select none", WS_TABSTOP, 104, by, 86, 30, 4);
        make("BUTTON", "Remove selected", WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
             198, by, 118, 30, 1);
        make("BUTTON", "Cancel", WS_TABSTOP, 324, by, 86, 30, 2);

        let mut dlg = Box::new(RemoveDialog {
            list,
            count: st.stations.len(),
            accepted: false,
            done: false,
            selected: Vec::new(),
        });
        SetWindowLongPtrW(dialog, GWLP_USERDATA, &mut *dlg as *mut RemoveDialog as isize);
        let _ = EnableWindow(st.hwnd, false);
        let _ = ShowWindow(dialog, SW_SHOW);
        let _ = SetForegroundWindow(dialog);
        let _ = SetFocus(Some(list));

        let mut msg = MSG::default();
        while !dlg.done && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if !IsDialogMessageW(dialog, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let _ = EnableWindow(st.hwnd, true);
        let _ = SetForegroundWindow(st.hwnd);

        if dlg.accepted {
            let selected = dlg.selected.clone();
            remove_stations(st, &selected);
        }
    }
}

fn open_url(url: &str) {
    unsafe {
        let verb = wide("open");
        let url_w = wide(url);
        let _ = ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(url_w.as_ptr()),
                              PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

// ---------------------------------------------------------------- updates
// One quiet check a day against the GitHub releases API; a manual check
// from the menu reports either way. No tracking, just the version tag.

fn parse_semver(text: &str) -> Option<(u32, u32, u32)> {
    let text = text.trim().trim_start_matches('v');
    let mut parts = text.split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next().unwrap_or("0").parse().ok()?;
    let patch: u32 = parts.next().unwrap_or("0")
        .chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok()?;
    Some((major, minor, patch))
}

fn fetch_latest_version() -> Option<String> {
    let body = http_fetch_text(RELEASES_API_URL, 262_144)?;
    let at = body.find("\"tag_name\"")?;
    let rest = &body[at + 10..];
    let start = rest.find('"')? + 1;
    let end = rest[start..].find('"')?;
    let tag = rest[start..start + end].trim().trim_start_matches('v').to_string();
    parse_semver(&tag)?;
    Some(tag)
}

/// Background check; the result is posted back as WM_UPDATE with the
/// latest version string (empty when the check failed).
fn check_for_updates(hwnd: HWND, manual: bool) {
    let hwnd_isize = hwnd.0 as isize;
    std::thread::spawn(move || {
        if !manual {
            std::thread::sleep(Duration::from_secs(5));
        }
        let latest = fetch_latest_version().unwrap_or_default();
        unsafe {
            let payload = Box::into_raw(Box::new(latest));
            let _ = PostMessageW(Some(HWND(hwnd_isize as *mut c_void)), WM_UPDATE,
                                 WPARAM(manual as usize), LPARAM(payload as isize));
        }
    });
}

fn handle_update_result(st: &mut State, manual: bool, latest: &str) {
    let newer = match (parse_semver(latest), parse_semver(VERSION)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    };
    if newer {
        if !manual && st.settings.update_notified == latest {
            return; // already told them about this release
        }
        st.settings.update_notified = latest.to_string();
        save_settings(st);
        unsafe {
            let text = wide(&format!(
                "RUstream {latest} is available (you have {VERSION}).\n\nOpen the download page?"));
            let title = wide("Rustream");
            let answer = MessageBoxW(Some(st.hwnd), PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()),
                                     MB_YESNO | MB_ICONINFORMATION);
            if answer == IDYES {
                open_url(RELEASES_URL);
            }
        }
    } else if manual {
        if latest.is_empty() {
            message_box(st.hwnd, "Could not check for updates. Check your connection and try again.");
        } else {
            message_box(st.hwnd, &format!("You're up to date — RUstream {VERSION} is the latest version."));
        }
    }
}

/// Native open/save file dialog filtered to preset JSON files.
fn preset_file_dialog(owner: HWND, save: bool, title: &str) -> Option<String> {
    unsafe {
        let mut file_buf = [0u16; 1024];
        if save {
            let suggested = wide("rustream-preset.json");
            file_buf[..suggested.len()].copy_from_slice(&suggested);
        }
        let filter: Vec<u16> = "Preset JSON (*.json)\0*.json\0All files (*.*)\0*.*\0\0"
            .encode_utf16().collect();
        let title_w = wide(title);
        let def_ext = wide("json");
        let mut ofn = OPENFILENAMEW {
            lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: owner,
            lpstrFilter: PCWSTR(filter.as_ptr()),
            nFilterIndex: 1,
            lpstrFile: PWSTR(file_buf.as_mut_ptr()),
            nMaxFile: file_buf.len() as u32,
            lpstrTitle: PCWSTR(title_w.as_ptr()),
            Flags: if save {
                OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST
            } else {
                OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST
            },
            lpstrDefExt: PCWSTR(def_ext.as_ptr()),
            ..Default::default()
        };
        let ok = if save {
            GetSaveFileNameW(&mut ofn)
        } else {
            GetOpenFileNameW(&mut ofn)
        };
        if !ok.as_bool() {
            return None;
        }
        let len = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
        Some(String::from_utf16_lossy(&file_buf[..len]))
    }
}

fn message_box(owner: HWND, text: &str) {
    unsafe {
        let text_w = wide(text);
        let title_w = wide("Rustream");
        MessageBoxW(Some(owner), PCWSTR(text_w.as_ptr()), PCWSTR(title_w.as_ptr()),
                    MB_OK | MB_ICONINFORMATION);
    }
}

/// Merge incoming stations, skipping duplicates by stream URL.
/// Returns (added, skipped).
fn merge_preset(st: &mut State, incoming: Vec<Station>) -> (usize, usize) {
    let was_empty = st.stations.is_empty();
    let (mut added, mut skipped) = (0usize, 0usize);
    for station in incoming {
        if st.stations.iter().any(|x| x.url == station.url) {
            skipped += 1;
            continue;
        }
        st.stations.push(station);
        added += 1;
    }
    save_stations(&st.stations);
    if was_empty && !st.stations.is_empty() {
        set_station(st, 0);
    } else {
        resize_window(st);
    }
    (added, skipped)
}

fn import_summary(added: usize, skipped: usize) -> String {
    let noun = |n: usize| if n == 1 { "station" } else { "stations" };
    format!("{} {} added, {} already in your list.", added, noun(added), skipped)
}

fn import_preset(st: &mut State) {
    let Some(path) = preset_file_dialog(st.hwnd, false, "Import station preset") else {
        return;
    };
    let parsed = std::fs::read_to_string(&path).ok()
        .and_then(|text| parse_preset(&text));
    let Some(incoming) = parsed else {
        message_box(st.hwnd, "That file is not a valid Rustream preset.");
        return;
    };
    let (added, skipped) = merge_preset(st, incoming);
    message_box(st.hwnd, &import_summary(added, skipped));
}

/// One-field dialog asking for a preset link. Reuses the add-station
/// dialog machinery with both edit handles pointing at the URL field.
fn preset_url_dialog(st: &State) -> Option<String> {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class_name = wide("RustreamAddStation");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(add_dialog_wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0,
                                      Some(&mut work as *mut RECT as *mut c_void),
                                      SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let scale = GetDpiForWindow(st.hwnd) as f32 / 96.0;
        let sc = |v: i32| (v as f32 * scale).round() as i32;
        let (dw, dh) = dialog_window_size(430, 134, GetDpiForWindow(st.hwnd));
        let dx = work.left + ((work.right - work.left) - dw) / 2;
        let dy = work.top + ((work.bottom - work.top) - dh) / 2;

        let title = wide("Import preset from URL");
        let dialog = CreateWindowExW(
            WS_EX_TOPMOST,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            dx, dy, dw, dh,
            Some(st.hwnd), None, Some(hinst.into()), None,
        );
        let std::result::Result::Ok(dialog) = dialog else { return None };

        let font = GetStockObject(DEFAULT_GUI_FONT);
        let make = |class: &str, text: &str, style: WINDOW_STYLE, x: i32, y: i32, w: i32, h: i32, id: usize| -> HWND {
            let class_w = wide(class);
            let text_w = wide(text);
            let ctrl = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_w.as_ptr()),
                PCWSTR(text_w.as_ptr()),
                WS_CHILD | WS_VISIBLE | style,
                sc(x), sc(y), sc(w), sc(h),
                Some(dialog), Some(HMENU(id as *mut c_void)), Some(hinst.into()), None,
            ).unwrap_or_default();
            SendMessageW(ctrl, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            ctrl
        };
        make("STATIC", "Preset link (https://…/preset.json)", WINDOW_STYLE(0), 20, 16, 390, 20, 0);
        let url_edit = make("EDIT", "", WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32) | WS_BORDER,
                            20, 38, 390, 26, 11);
        make("BUTTON", "Import", WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
             216, 84, 94, 30, 1);
        make("BUTTON", "Cancel", WS_TABSTOP, 316, 84, 94, 30, 2);

        let mut dlg = Box::new(AddDialog {
            name_edit: url_edit,
            url_edit,
            accepted: false,
            done: false,
            name: String::new(),
            url: String::new(),
        });
        SetWindowLongPtrW(dialog, GWLP_USERDATA, &mut *dlg as *mut AddDialog as isize);
        let _ = EnableWindow(st.hwnd, false);
        let _ = ShowWindow(dialog, SW_SHOW);
        let _ = SetForegroundWindow(dialog);
        let _ = SetFocus(Some(url_edit));

        let mut msg = MSG::default();
        while !dlg.done && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if !IsDialogMessageW(dialog, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let _ = EnableWindow(st.hwnd, true);
        let _ = SetForegroundWindow(st.hwnd);

        if dlg.accepted { Some(dlg.url.clone()) } else { None }
    }
}

fn import_preset_from_url(st: &mut State) {
    let Some(url) = preset_url_dialog(st) else { return };
    if !is_stream_url(&url) {
        message_box(st.hwnd, "Paste a preset link starting with http:// or https://");
        return;
    }
    let text = match http_fetch_text_detailed(&url, 1_048_576) {
        std::result::Result::Ok(text) => text,
        std::result::Result::Err(why) => {
            message_box(st.hwnd, &format!("Could not download that preset. {why}"));
            return;
        }
    };
    let Some(incoming) = parse_preset(&text) else {
        message_box(st.hwnd, "That link is not a valid Rustream preset.");
        return;
    };
    let (added, skipped) = merge_preset(st, incoming);
    message_box(st.hwnd, &import_summary(added, skipped));
}

fn export_preset(st: &mut State) {
    let Some(path) = preset_file_dialog(st.hwnd, true, "Export station preset") else {
        return;
    };
    match std::fs::write(&path, preset_json(&st.stations)) {
        std::result::Result::Ok(()) => {
            message_box(st.hwnd, &format!("Exported {} station(s).", st.stations.len()));
        }
        std::result::Result::Err(_) => {
            message_box(st.hwnd, "Could not write that file.");
        }
    }
}

// ---------------------------------------------------------------- toast
// Floating "now playing" card that slides in above the widget for a few
// seconds whenever the song changes.

struct ToastState {
    hwnd: HWND,
    main_hwnd: HWND,
    title: String,
    artist: String,
    station: String,
    accent: u32,
    started: Instant,
    hover: bool,
}

const TOAST_W: f32 = 340.0;
const TOAST_H: f32 = 84.0;

fn toast_alpha_slide(elapsed_ms: f32) -> (u8, f32) {
    if elapsed_ms < 250.0 {
        let t = elapsed_ms / 250.0;
        ((t * 255.0) as u8, (1.0 - t) * 14.0)
    } else if elapsed_ms > 7400.0 {
        let t = ((elapsed_ms - 7400.0) / 600.0).clamp(0.0, 1.0);
        (((1.0 - t) * 255.0) as u8, t * 8.0)
    } else {
        (255, 0.0)
    }
}

fn paint_toast(ts: &ToastState, alpha: u8) {
    let scale = unsafe { GetDpiForWindow(ts.hwnd) as f32 / 96.0 };
    let win_w = ((TOAST_W + MARGIN * 2.0) * scale).round() as i32;
    let win_h = ((TOAST_H + MARGIN * 2.0) * scale).round() as i32;
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = win_w;
        bmi.bmiHeader.biHeight = -win_h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;
        let mut bits: *mut c_void = std::ptr::null_mut();
        let std::result::Result::Ok(dib) =
            CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        else {
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            return;
        };
        let old = SelectObject(mem, dib.into());
        let mut g: *mut GpGraphics = std::ptr::null_mut();
        GdipCreateFromHDC(mem, &mut g);
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        GdipSetTextRenderingHint(g, TextRenderingHintAntiAlias);
        GdipScaleWorldTransform(g, scale, scale, MatrixOrderPrepend);
        let p = Painter { g };
        let (x, y) = (MARGIN, MARGIN);
        for i in 0..6 {
            let e = i as f32 * 2.2;
            p.fill_rounded(x - e, y - e + 5.0, TOAST_W + e * 2.0, TOAST_H + e * 2.0, 18.0 + e, 0x0D000000);
        }
        p.fill_rounded_gradient(x, y, TOAST_W, TOAST_H, 16.0, 0xF51B1E26, 0xF50C0E12);
        p.stroke_rounded(x + 0.5, y + 0.5, TOAST_W - 1.0, TOAST_H - 1.0, 16.0, 0x33FFFFFF, 1.0);
        p.line(x + 22.0, y + 1.0, x + TOAST_W - 22.0, y + 1.0,
               ts.accent & 0x00FFFFFF | 0x66000000, 1.4);
        // vinyl artwork
        let (ax, ay, asz) = (x + 12.0, y + 12.0, 60.0);
        p.fill_rounded(ax, ay, asz, asz, 12.0, 0xFF17191F);
        let (acx, acy) = (ax + asz / 2.0, ay + asz / 2.0);
        for (r, a) in [(0.42f32, 0x55u32), (0.32, 0x88), (0.22, 0xBB)] {
            p.stroke_ellipse(acx - asz * r, acy - asz * r, asz * r * 2.0, asz * r * 2.0,
                             ts.accent & 0x00FFFFFF | (a << 24), 1.4);
        }
        p.fill_ellipse(acx - 4.5, acy - 4.5, 9.0, 9.0, ts.accent);
        p.stroke_rounded(ax + 0.5, ay + 0.5, asz - 1.0, asz - 1.0, 12.0, 0x2AFFFFFF, 1.0);
        // text
        let tx = x + 86.0;
        p.text(&format!("NOW PLAYING  •  {}", ts.station), tx, y + 12.0, TOAST_W - 100.0, 10.5, true, ts.accent);
        p.text(&ts.title, tx, y + 29.0, TOAST_W - 100.0, 15.5, true, WHITE);
        p.text(&ts.artist, tx, y + 52.0, TOAST_W - 100.0, 12.0, false, GREY);
        GdipDeleteGraphics(g);

        let size = SIZE { cx: win_w, cy: win_h };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: AC_SRC_ALPHA as u8 };
        let _ = UpdateLayeredWindow(ts.hwnd, Some(screen), None, Some(&size), Some(mem), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
        SelectObject(mem, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}

fn toast_tick(ts: &mut ToastState) {
    unsafe {
        if ts.hover && ts.started.elapsed() > Duration::from_millis(7000) {
            ts.started = Instant::now() - Duration::from_millis(7000);
        }
        let elapsed = ts.started.elapsed().as_secs_f32() * 1000.0;
        if elapsed > 8000.0 {
            let _ = KillTimer(Some(ts.hwnd), 1);
            let _ = ShowWindow(ts.hwnd, SW_HIDE);
            return;
        }
        let (alpha, slide) = toast_alpha_slide(elapsed);
        let scale = GetDpiForWindow(ts.hwnd) as f32 / 96.0;
        let win_w = ((TOAST_W + MARGIN * 2.0) * scale).round() as i32;
        let win_h = ((TOAST_H + MARGIN * 2.0) * scale).round() as i32;
        // anchor: above the widget, right edges aligned; if the widget is
        // hidden in the tray, bottom-right of the work area
        let mut anchor = RECT::default();
        if IsWindowVisible(ts.main_hwnd).as_bool() && GetWindowRect(ts.main_hwnd, &mut anchor).is_ok() {
            // use widget rect as-is
        } else {
            let mut work = RECT::default();
            let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0,
                Some(&mut work as *mut RECT as *mut c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
            anchor = RECT { left: work.right - win_w, top: work.bottom, right: work.right, bottom: work.bottom };
        }
        let mut x = anchor.right - win_w;
        let mut y = anchor.top - win_h - 4 + (slide * scale) as i32;
        if y < 0 {
            y = anchor.bottom + 4 + (slide * scale) as i32;
        }
        if x < 0 {
            x = 0;
        }
        let _ = SetWindowPos(ts.hwnd, Some(HWND_TOPMOST), x, y, win_w, win_h,
                             SWP_NOACTIVATE | SWP_SHOWWINDOW);
        paint_toast(ts, alpha);
    }
}

fn show_toast(st: &mut State) {
    if st.toast.is_none() {
        st.toast = Some(Box::new(ToastState {
            hwnd: HWND(std::ptr::null_mut()),
            main_hwnd: st.hwnd,
            title: String::new(),
            artist: String::new(),
            station: String::new(),
            accent: 0,
            started: Instant::now(),
            hover: false,
        }));
    }
    let (title, artist, station, accent) = (
        st.title.clone(),
        st.artist.clone(),
        st.station().name.to_string(),
        st.station().accent,
    );
    let ts = st.toast.as_mut().unwrap();
    ts.title = title;
    ts.artist = artist;
    ts.station = station;
    ts.accent = accent;
    ts.started = Instant::now();
    ts.hover = false;
    unsafe {
        if ts.hwnd.0.is_null() {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let class_name = wide("RustreamToast");
            let title = wide("Now Playing");
            if let std::result::Result::Ok(hwnd) = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                0, 0, 372, 116,
                None, None, Some(hinst.into()), None,
            ) {
                ts.hwnd = hwnd;
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut **ts as *mut ToastState as isize);
            } else {
                return;
            }
        }
        toast_tick(ts);
        SetTimer(Some(ts.hwnd), 1, 33, None);
    }
}

extern "system" fn toast_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ToastState;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let ts = &mut *ptr;
        match msg {
            WM_TIMER => {
                toast_tick(ts);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if !ts.hover {
                    ts.hover = true;
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                ts.hover = false;
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let _ = KillTimer(Some(hwnd), 1);
                let _ = ShowWindow(hwnd, SW_HIDE);
                let _ = ShowWindow(ts.main_hwnd, SW_SHOW);
                let _ = SetForegroundWindow(ts.main_hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

// ---------------------------------------------------------------- window

unsafe fn state_from(hwnd: HWND) -> Option<&'static mut State> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
    if ptr.is_null() { None } else { Some(&mut *ptr) }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let Some(st) = state_from(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                paint(st);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_TIMER => {
                if wparam.0 == TIMER_ANIM {
                    if st.playing || st.buffering {
                        paint(st);
                    }
                } else if wparam.0 == TIMER_RETRY {
                    let _ = KillTimer(Some(hwnd), TIMER_RETRY);
                    if st.desired_playing {
                        engine_load(st);
                    }
                }
                LRESULT(0)
            }
            WM_ENGINE => {
                let event = wparam.0 as i32;
                if event == MF_MEDIA_ENGINE_EVENT_PLAYING.0 {
                    st.playing = true;
                    st.buffering = false;
                } else if event == MF_MEDIA_ENGINE_EVENT_CANPLAY.0
                    || event == MF_MEDIA_ENGINE_EVENT_CANPLAYTHROUGH.0
                {
                    // some AAC streams never fire PLAYING;
                    // canplay is proof enough the audio is flowing
                    if st.desired_playing {
                        st.buffering = false;
                        st.playing = true;
                    }
                    if st.desired_playing {
                        if let Some(engine) = &st.engine {
                            let _ = engine.Play();
                        }
                    }
                } else if event == MF_MEDIA_ENGINE_EVENT_PAUSE.0 {
                    st.playing = false;
                } else if event == MF_MEDIA_ENGINE_EVENT_WAITING.0
                    || event == MF_MEDIA_ENGINE_EVENT_STALLED.0
                {
                    if st.desired_playing && !st.playing {
                        st.buffering = true;
                    }
                } else if event == MF_MEDIA_ENGINE_EVENT_ERROR.0
                    || event == MF_MEDIA_ENGINE_EVENT_ENDED.0
                {
                    st.playing = false;
                    if st.desired_playing {
                        st.buffering = true;
                        SetTimer(Some(hwnd), TIMER_RETRY, 5000, None);
                    }
                }
                paint(st);
                LRESULT(0)
            }
            WM_UPDATE => {
                if lparam.0 != 0 {
                    let latest = Box::from_raw(lparam.0 as *mut String);
                    handle_update_result(st, wparam.0 != 0, &latest);
                }
                LRESULT(0)
            }
            WM_METADATA => {
                if lparam.0 != 0 {
                    let meta = Box::from_raw(lparam.0 as *mut Metadata);
                    if meta.id == st.station().id {
                        let artist = if meta.artist.is_empty() {
                            st.station().tagline.to_string()
                        } else {
                            meta.artist.clone()
                        };
                        let key = format!("{}|{}|{}", meta.id, meta.title, artist);
                        let changed = !st.last_song_key.is_empty() && key != st.last_song_key;
                        st.title = meta.title;
                        st.artist = artist;
                        tray_update(st, false);
                        paint(st);
                        // toast only while minimized to tray; the widget itself
                        // already shows the new title when visible
                        if st.settings.notifications && (changed || st.notify_next_song)
                            && !IsWindowVisible(hwnd).as_bool()
                        {
                            show_toast(st);
                        }
                        st.notify_next_song = false;
                        st.last_song_key = key;
                    }
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let scale = st.scale();
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                if !st.mouse_in {
                    st.mouse_in = true;
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
                if st.dragging_volume {
                    let l = layout(st);
                    let v = ((x - l.slider.0) / l.slider.1).clamp(0.0, 1.0);
                    st.settings.volume = v as f64;
                    if let Some(engine) = &st.engine {
                        let _ = engine.SetVolume(st.settings.volume);
                    }
                    paint(st);
                } else {
                    let hit = hit_test(st, x, y);
                    if hit != st.hover {
                        st.hover = hit;
                        paint(st);
                    }
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                st.mouse_in = false;
                st.hover = Hit::None;
                paint(st);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let scale = st.scale();
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                match hit_test(st, x, y) {
                    Hit::Play => toggle_play(st),
                    Hit::Prev => {
                        if st.has_station() {
                            let i = (st.settings.station + st.stations.len() - 1) % st.stations.len();
                            set_station(st, i);
                        }
                    }
                    Hit::Next => {
                        if st.has_station() {
                            let i = (st.settings.station + 1) % st.stations.len();
                            set_station(st, i);
                        }
                    }
                    Hit::Speaker => {
                        st.settings.volume = if st.settings.volume > 0.01 { 0.0 } else { 0.8 };
                        if let Some(engine) = &st.engine {
                            let _ = engine.SetVolume(st.settings.volume);
                        }
                        save_settings(st);
                        paint(st);
                    }
                    Hit::Volume => {
                        st.dragging_volume = true;
                        SetCapture(hwnd);
                        let l = layout(st);
                        st.settings.volume = ((x - l.slider.0) / l.slider.1).clamp(0.0, 1.0) as f64;
                        if let Some(engine) = &st.engine {
                            let _ = engine.SetVolume(st.settings.volume);
                        }
                        paint(st);
                    }
                    Hit::Pin => {
                        st.settings.topmost = !st.settings.topmost;
                        save_settings(st);
                        resize_window(st);
                    }
                    Hit::Minimize => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    Hit::Close => {
                        let _ = DestroyWindow(hwnd);
                    }
                    Hit::StationName => {
                        if st.settings.mini {
                            st.settings.mini = false;
                            save_settings(st);
                        } else if st.picker_open {
                            close_picker(st);
                        } else {
                            st.picker_open = true;
                            st.picker_search.clear();
                            // start scrolled so the current station is visible
                            st.picker_scroll = (st.settings.station / 3)
                                .min(picker_max_scroll(st));
                            let _ = SetFocus(Some(hwnd));
                        }
                        resize_window(st);
                    }
                    Hit::Search => {
                        let _ = SetFocus(Some(hwnd));
                    }
                    Hit::Chip(i) => {
                        close_picker(st);
                        resize_window(st);
                        if i >= st.stations.len() {
                            add_custom_station(st);
                        } else {
                            set_station(st, i);
                        }
                    }
                    Hit::Drag => {
                        let _ = ReleaseCapture();
                        SendMessageW(hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(LPARAM(0)));
                    }
                    Hit::None => {}
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if st.dragging_volume {
                    st.dragging_volume = false;
                    let _ = ReleaseCapture();
                    save_settings(st);
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                let scale = st.scale();
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                if hit_test(st, x, y) == Hit::Drag {
                    st.settings.mini = !st.settings.mini;
                    close_picker(st);
                    save_settings(st);
                    resize_window(st);
                }
                LRESULT(0)
            }
            WM_NCLBUTTONDBLCLK => {
                st.settings.mini = !st.settings.mini;
                close_picker(st);
                save_settings(st);
                resize_window(st);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                if st.picker_open && !st.settings.mini {
                    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                    if delta > 0 {
                        st.picker_scroll = picker_scroll(st).saturating_sub(1);
                    } else if delta < 0 {
                        st.picker_scroll = (picker_scroll(st) + 1).min(picker_max_scroll(st));
                    }
                    paint(st);
                }
                LRESULT(0)
            }
            WM_CHAR => {
                if st.picker_open && st.stations.len() > PICKER_SEARCH_THRESHOLD {
                    match wparam.0 as u32 {
                        8 => { // backspace
                            st.picker_search.pop();
                            st.picker_scroll = 0;
                            resize_window(st);
                        }
                        27 => { // escape: clear search, or close when already clear
                            if st.picker_search.is_empty() {
                                close_picker(st);
                            } else {
                                st.picker_search.clear();
                                st.picker_scroll = 0;
                            }
                            resize_window(st);
                        }
                        c if c >= 32 && c != 127 => {
                            if let Some(ch) = char::from_u32(c) {
                                if st.picker_search.chars().count() < 40 {
                                    st.picker_search.push(ch);
                                    st.picker_scroll = 0;
                                    resize_window(st);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                if st.picker_open && !st.settings.mini {
                    match wparam.0 as u16 {
                        0x28 => { // VK_DOWN
                            st.picker_scroll = (picker_scroll(st) + 1).min(picker_max_scroll(st));
                            paint(st);
                        }
                        0x26 => { // VK_UP
                            st.picker_scroll = picker_scroll(st).saturating_sub(1);
                            paint(st);
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                show_menu(st, pt.x, pt.y);
                LRESULT(0)
            }
            WM_HOTKEY => {
                toggle_play(st);
                LRESULT(0)
            }
            WM_TRAY => {
                match (lparam.0 & 0xFFFF) as u32 {
                    WM_LBUTTONUP => {
                        if IsWindowVisible(hwnd).as_bool() {
                            let _ = ShowWindow(hwnd, SW_HIDE);
                        } else {
                            let _ = ShowWindow(hwnd, SW_SHOW);
                            let _ = SetForegroundWindow(hwnd);
                            paint(st);
                        }
                    }
                    WM_RBUTTONUP => {
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        show_menu(st, pt.x, pt.y);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_MOVE => {
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_ok() {
                    st.settings.x = Some(rect.left);
                    st.settings.y = Some(rect.top);
                }
                LRESULT(0)
            }
            WM_EXITSIZEMOVE => {
                save_settings(st);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                resize_window(st);
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                save_settings(st);
                if st.tray_added {
                    let mut data = NOTIFYICONDATAW::default();
                    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                    data.hWnd = hwnd;
                    data.uID = 1;
                    let _ = Shell_NotifyIconW(NIM_DELETE, &data);
                }
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

// ---------------------------------------------------------------- main

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        // single instance
        let mutex_name = wide("RustreamSingleInstance");
        let _mutex = CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr()));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }

        // GDI+
        let mut gdip_token: usize = 0;
        let startup = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: false.into(),
            SuppressExternalCodecs: false.into(),
        };
        GdiplusStartup(&mut gdip_token, &startup, std::ptr::null_mut());

        let stations = load_stations();
        let settings = load_settings(&stations);
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class_name = wide("RustreamWindow");
        let icon = LoadIconW(Some(hinst.into()), PCWSTR(1 as *const u16))
            .unwrap_or_else(|_| LoadIconW(None, IDI_APPLICATION).unwrap_or_default());
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hIcon: icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let toast_class = wide("RustreamToast");
        let toast_wc = WNDCLASSW {
            lpfnWndProc: Some(toast_wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(toast_class.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&toast_wc);

        // provisional size at 96 dpi; corrected once we know the window DPI
        let (cw, ch) = if settings.mini { (300.0, 56.0) } else { (480.0, 76.0) };
        let win_w = (cw + MARGIN * 2.0) as i32;
        let win_h = (ch + MARGIN * 2.0) as i32;

        // default position: bottom-right of the work area, above the taskbar
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut RECT as *mut c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let mut x = work.right - win_w - 12;
        let mut y = work.bottom - win_h - 12;
        if let (Some(sx), Some(sy)) = (settings.x, settings.y) {
            if !(sx == 0 && sy == 0) && sx > -win_w && sy > -win_h && sx < work.right && sy < work.bottom {
                x = sx;
                y = sy;
            }
        }

        let placeholder = placeholder_station();
        let title = wide(stations.get(settings.station).map(|x| x.name.as_str()).unwrap_or(&placeholder.name));
        let ex_style = WS_EX_LAYERED | WS_EX_TOOLWINDOW
            | if settings.topmost { WS_EX_TOPMOST } else { WINDOW_EX_STYLE(0) };
        let hwnd = CreateWindowExW(
            ex_style,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            x, y, win_w, win_h,
            None, None, Some(hinst.into()), None,
        )
        .expect("failed to create window");

        let meta_shared = Arc::new(Mutex::new(stations.get(settings.station).map(|x| x.meta_target()).unwrap_or(MetaTarget::None)));
        let state_stations_empty = stations.is_empty();
        let mut state = Box::new(State {
            hwnd,
            title: stations.get(settings.station).map(|x| x.name.clone())
                .unwrap_or_else(|| "Add or import a station".into()),
            artist: stations.get(settings.station).map(|x| x.tagline.clone())
                .unwrap_or_else(|| placeholder.tagline.clone()),
            placeholder,
            stations,
            settings,
            engine: None,
            _notify: None,
            desired_playing: !state_stations_empty,
            playing: false,
            buffering: !state_stations_empty,
            hover: Hit::None,
            mouse_in: false,
            picker_open: false,
            picker_scroll: 0,
            picker_search: String::new(),
            dragging_volume: false,
            started: Instant::now(),
            meta_shared: meta_shared.clone(),
            tray_added: false,
            toast: None,
            last_song_key: String::new(),
            notify_next_song: false,
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut *state as *mut State as isize);

        if let Some((engine, notify)) = create_engine(hwnd) {
            state.engine = Some(engine);
            state._notify = Some(notify);
        }
        engine_load(&state);
        resize_window(&state);
        tray_update(&mut state, true);
        SetTimer(Some(hwnd), TIMER_ANIM, 66, None);
        let _ = RegisterHotKey(Some(hwnd), 1, MOD_CONTROL | MOD_ALT, 'P' as u32);

        let hwnd_isize = hwnd.0 as isize;
        std::thread::spawn(move || metadata_thread(hwnd_isize, meta_shared));

        let _ = ShowWindow(hwnd, SW_SHOW);
        paint(&state);

        // quiet update check, at most once a day, only if opted in
        // (off by default; manual menu check always works)
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs()).unwrap_or(0);
        if state.settings.update_notify && now.saturating_sub(state.settings.update_last_check) >= 86_400 {
            state.settings.update_last_check = now;
            save_settings(&state);
            check_for_updates(hwnd, false);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        GdiplusShutdown(gdip_token);
    }
}
