// Rustream for macOS — floating radio widget (Intel + Apple Silicon).
// SwiftUI/AppKit panel, AVPlayer audio, menu bar item.
// Ships with no stations: add your own stream URLs or import a preset
// file or link.

import AppKit
import AVFoundation
import MediaPlayer
import ServiceManagement
import SwiftUI
import UniformTypeIdentifiers

// MARK: - Stations

struct Station: Identifiable {
    let name: String
    let urlString: String
    let tagline: String
    let accentHex: UInt32
    /// Optional metadata provider mount declared by a preset. When absent,
    /// the title is read from the stream itself (AzuraCast API / ICY).
    let metaMount: String?
    let tags: [String] // reserved for future filtering; not shown in the UI
    var id: String { urlString }
    var accent: Color { Color(hex: accentHex) }
    var streamURL: URL? { URL(string: urlString) }
}

extension Color {
    init(hex: UInt32) {
        self.init(
            red: Double((hex >> 16) & 0xFF) / 255,
            green: Double((hex >> 8) & 0xFF) / 255,
            blue: Double(hex & 0xFF) / 255
        )
    }
}

let appVersion = "1.2.0"
let aboutURL = URL(string: "https://oktosoma.github.io/rustream/")!
let releasesURL = URL(string: "https://github.com/oktosoma/rustream/releases/latest")!
let releasesAPIURL = URL(string: "https://api.github.com/repos/oktosoma/rustream/releases/latest")!

let customAccents: [UInt32] = [0x38BDF8, 0xF472B6, 0xA3E635, 0xFBBF24, 0x818CF8, 0x34D399]

/// Shown when the user has not added any station yet.
let placeholderStation = Station(
    name: "No station yet",
    urlString: "",
    tagline: "Right-click the menu bar icon to add or import a station",
    accentHex: 0xF5B942,
    metaMount: nil,
    tags: []
)

// MARK: - Preset JSON
// { "stations": [ { "name": "...", "url": "https://...",
//                   "tagline": "...", "accent": "#a78bfa", "tags": ["jazz"],
//                   "meta": { "type": "triton", "mount": "..." } } ] }
// tagline, accent, tags and meta are optional.

struct Preset: Codable {
    var stations: [PresetStation]
}

struct PresetStation: Codable {
    var name: String?
    var url: String
    var tagline: String?
    var accent: String?
    var tags: [String]?
    var meta: PresetMeta?
}

struct PresetMeta: Codable {
    var type: String
    var mount: String?
}

func parseAccent(_ text: String?) -> UInt32? {
    guard let text else { return nil }
    let hex = text.trimmingCharacters(in: .whitespaces)
        .replacingOccurrences(of: "#", with: "")
    guard hex.count == 6 || hex.count == 8, let value = UInt32(hex, radix: 16) else {
        return nil
    }
    return value & 0xFFFFFF
}

func station(from preset: PresetStation, index: Int) -> Station? {
    let url = preset.url.trimmingCharacters(in: .whitespaces)
    guard url.hasPrefix("http://") || url.hasPrefix("https://") else { return nil }
    let name = preset.name?.trimmingCharacters(in: .whitespaces)
    let tagline = preset.tagline?.trimmingCharacters(in: .whitespaces)
    return Station(
        name: (name?.isEmpty == false) ? name! : (URL(string: url)?.host ?? "Station"),
        urlString: url,
        tagline: (tagline?.isEmpty == false) ? tagline! : "Custom stream",
        accentHex: parseAccent(preset.accent) ?? customAccents[index % customAccents.count],
        metaMount: (preset.meta?.type == "triton") ? preset.meta?.mount : nil,
        tags: preset.tags ?? []
    )
}

func presetStation(from station: Station) -> PresetStation {
    PresetStation(
        name: station.name,
        url: station.urlString,
        tagline: station.tagline,
        accent: String(format: "#%06x", station.accentHex),
        tags: station.tags.isEmpty ? nil : station.tags,
        meta: station.metaMount.map { PresetMeta(type: "triton", mount: $0) }
    )
}

func decodePreset(_ data: Data) -> [Station]? {
    guard let preset = try? JSONDecoder().decode(Preset.self, from: data) else { return nil }
    return preset.stations.enumerated().compactMap { station(from: $0.element, index: $0.offset) }
}

func encodePreset(_ stations: [Station]) -> Data? {
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
    return try? encoder.encode(Preset(stations: stations.map(presetStation(from:))))
}

// MARK: - Player state

final class PlayerState: ObservableObject {
    @Published var stations: [Station]
    @Published var stationIndex: Int
    @Published var title: String
    @Published var artist: String
    @Published var isPlaying = false
    @Published var isBuffering: Bool
    @Published var volume: Double
    @Published var mini: Bool
    @Published var pickerOpen = false
    @Published var pickerSearch = ""
    @Published var pinned: Bool
    @Published var notifications: Bool

    var station: Station {
        stations.indices.contains(stationIndex) ? stations[stationIndex] : placeholderStation
    }
    var hasStation: Bool { !stations.isEmpty }
    var onToast: (() -> Void)?
    var onLayoutChange: (() -> Void)?
    var onAddStation: (() -> Void)?

    private let player = AVPlayer()
    private var desiredPlaying: Bool
    private var lastSongKey = ""
    private var notifyNextSong = false
    private var metadataTimer: Timer?
    private var statusObservation: NSKeyValueObservation?
    private let defaults = UserDefaults.standard

    init() {
        let loaded = defaults.data(forKey: "stationsJSON").flatMap(decodePreset) ?? []
        stations = loaded
        let savedURL = defaults.string(forKey: "station") ?? ""
        let index = loaded.firstIndex(where: { $0.urlString == savedURL }) ?? 0
        stationIndex = index
        title = loaded.indices.contains(index) ? loaded[index].name : "Add or import a station"
        artist = loaded.indices.contains(index) ? loaded[index].tagline : placeholderStation.tagline
        desiredPlaying = !loaded.isEmpty
        isBuffering = !loaded.isEmpty
        volume = defaults.object(forKey: "volume") as? Double ?? 0.8
        mini = defaults.bool(forKey: "mini")
        pinned = defaults.object(forKey: "pinned") as? Bool ?? true
        notifications = defaults.object(forKey: "notifications") as? Bool ?? true

        statusObservation = player.observe(\.timeControlStatus, options: [.new]) { [weak self] player, _ in
            DispatchQueue.main.async {
                guard let self else { return }
                switch player.timeControlStatus {
                case .playing:
                    self.isPlaying = true
                    self.isBuffering = false
                case .waitingToPlayAtSpecifiedRate:
                    self.isBuffering = self.desiredPlaying
                case .paused:
                    self.isPlaying = false
                    if !self.desiredPlaying { self.isBuffering = false }
                @unknown default:
                    break
                }
                self.updateNowPlayingInfo()
            }
        }
        setupRemoteCommands()
    }

    func start() {
        loadStream()
        fetchMetadata()
        metadataTimer = Timer.scheduledTimer(withTimeInterval: 10, repeats: true) { [weak self] _ in
            self?.fetchMetadata()
        }
    }

    private func loadStream() {
        guard hasStation, let url = station.streamURL else { return }
        let item = AVPlayerItem(url: url)
        player.replaceCurrentItem(with: item)
        player.volume = Float(volume)
        if desiredPlaying {
            isBuffering = true
            player.play()
        }
    }

    func togglePlay() {
        guard hasStation else { return }
        if desiredPlaying {
            desiredPlaying = false
            player.pause()
            isPlaying = false
            isBuffering = false
        } else {
            desiredPlaying = true
            loadStream() // reconnect at the live edge
        }
        updateNowPlayingInfo()
    }

    func setStation(_ index: Int) {
        guard stations.indices.contains(index) else { return }
        stationIndex = index
        defaults.set(station.urlString, forKey: "station")
        title = station.name
        artist = station.tagline
        desiredPlaying = true
        notifyNextSong = true
        pickerOpen = false
        pickerSearch = ""
        loadStream()
        fetchMetadata()
        onLayoutChange?()
    }

    func previousStation() {
        guard hasStation else { return }
        setStation((stationIndex + stations.count - 1) % stations.count)
    }

    func nextStation() {
        guard hasStation else { return }
        setStation((stationIndex + 1) % stations.count)
    }

    // MARK: Station list

    private func saveStations() {
        if let data = encodePreset(stations) {
            defaults.set(data, forKey: "stationsJSON")
        }
    }

    func addStation(name: String, urlString: String) {
        let url = urlString.trimmingCharacters(in: .whitespaces)
        guard url.hasPrefix("http://") || url.hasPrefix("https://") else { return }
        let trimmedName = name.trimmingCharacters(in: .whitespaces)
        stations.append(Station(
            name: trimmedName.isEmpty ? (URL(string: url)?.host ?? "Station") : trimmedName,
            urlString: url,
            tagline: "Custom stream",
            accentHex: customAccents[stations.count % customAccents.count],
            metaMount: nil,
            tags: []
        ))
        saveStations()
        setStation(stations.count - 1)
    }

    func removeCurrentStation() {
        guard hasStation else { return }
        removeStations(at: [stationIndex])
    }

    /// Removes several stations at once, keeping playback sane: if the
    /// current station goes, switch to the nearest remaining one (or
    /// the empty state); otherwise keep playing the same station.
    func removeStations(at indices: Set<Int>) {
        guard !indices.isEmpty, hasStation else { return }
        let current = stationIndex
        let currentURL = station.urlString
        let currentRemoved = indices.contains(current)
        stations = stations.enumerated()
            .filter { !indices.contains($0.offset) }
            .map { $0.element }
        saveStations()
        pickerSearch = ""
        if stations.isEmpty {
            stationIndex = 0
            desiredPlaying = false
            isPlaying = false
            isBuffering = false
            title = "Add or import a station"
            artist = placeholderStation.tagline
            player.pause()
            player.replaceCurrentItem(with: nil)
            pickerOpen = false
            onLayoutChange?()
            updateNowPlayingInfo()
        } else if currentRemoved {
            setStation(min(current, stations.count - 1))
        } else {
            if let index = stations.firstIndex(where: { $0.urlString == currentURL }) {
                stationIndex = index
            }
            onLayoutChange?()
        }
    }

    /// Merges incoming stations, skipping duplicates by stream URL.
    /// Returns (added, skipped).
    @discardableResult
    func mergePreset(_ incoming: [Station]) -> (added: Int, skipped: Int) {
        let wasEmpty = stations.isEmpty
        var added = 0
        var skipped = 0
        for station in incoming {
            if stations.contains(where: { $0.urlString == station.urlString }) {
                skipped += 1
            } else {
                stations.append(station)
                added += 1
            }
        }
        saveStations()
        if wasEmpty && hasStation {
            setStation(0)
        } else {
            onLayoutChange?()
        }
        return (added, skipped)
    }

    /// Imports a preset file. Returns (added, skipped), or nil when the
    /// file is not a valid preset.
    func importPreset(from fileURL: URL) -> (added: Int, skipped: Int)? {
        guard let data = try? Data(contentsOf: fileURL),
              let incoming = decodePreset(data) else { return nil }
        return mergePreset(incoming)
    }

    /// Downloads a preset from a link and merges it. Completion runs on
    /// the main queue with (added, skipped) or an error message.
    func importPreset(fromURL url: URL,
                      completion: @escaping ((added: Int, skipped: Int)?, String?) -> Void) {
        guard url.scheme == "http" || url.scheme == "https" else {
            completion(nil, "Paste a preset link starting with http:// or https://")
            return
        }
        var request = URLRequest(url: url)
        request.timeoutInterval = 15
        request.setValue("Rustream/\(appVersion)", forHTTPHeaderField: "User-Agent")
        URLSession.shared.dataTask(with: request) { [weak self] data, response, _ in
            DispatchQueue.main.async {
                guard let self else { return }
                let status = (response as? HTTPURLResponse)?.statusCode ?? 0
                guard status == 200, let data, data.count <= 1_048_576 else {
                    completion(nil, "Could not download that preset. Check the link and try again.")
                    return
                }
                guard let incoming = decodePreset(data) else {
                    completion(nil, "That link is not a valid Rustream preset.")
                    return
                }
                completion(self.mergePreset(incoming), nil)
            }
        }.resume()
    }

    func exportPreset(to fileURL: URL) -> Bool {
        guard let data = encodePreset(stations) else { return false }
        return (try? data.write(to: fileURL)) != nil
    }

    func setVolume(_ value: Double) {
        volume = value
        player.volume = Float(value)
        defaults.set(value, forKey: "volume")
    }

    func toggleMini() {
        mini.toggle()
        pickerOpen = false
        pickerSearch = ""
        defaults.set(mini, forKey: "mini")
        onLayoutChange?()
    }

    func togglePicker() {
        if mini {
            mini = false
            defaults.set(false, forKey: "mini")
        } else {
            pickerOpen.toggle()
            if !pickerOpen { pickerSearch = "" }
        }
        onLayoutChange?()
    }

    func setPinned(_ value: Bool) {
        pinned = value
        defaults.set(value, forKey: "pinned")
        onLayoutChange?()
    }

    func setNotifications(_ value: Bool) {
        notifications = value
        defaults.set(value, forKey: "notifications")
        if value { onToast?() } // preview
    }

    var autostartEnabled: Bool {
        SMAppService.mainApp.status == .enabled
    }

    func setAutostart(_ enabled: Bool) {
        do {
            if enabled {
                try SMAppService.mainApp.register()
            } else {
                try SMAppService.mainApp.unregister()
            }
        } catch {
            NSLog("Rustream autostart failed: \(error)")
        }
        objectWillChange.send()
    }

    // MARK: Metadata

    private func fetchMetadata() {
        guard hasStation else { return }
        let current = station
        if let mount = current.metaMount {
            fetchProviderMetadata(mount: mount, stationID: current.id)
        } else if let apiURL = Self.azuracastAPIURL(for: current.urlString) {
            fetchAzuracastMetadata(apiURL: apiURL, stationID: current.id)
        } else {
            fetchICYMetadata(station: current)
        }
    }

    private func applyMetadata(stationID: String, title newTitle: String, artist newArtist: String) {
        guard station.id == stationID, !newTitle.isEmpty else { return } // stale fetch
        let artist = newArtist.isEmpty ? station.tagline : newArtist
        let key = "\(stationID)|\(newTitle)|\(artist)"
        let changed = !lastSongKey.isEmpty && key != lastSongKey
        title = newTitle
        self.artist = artist
        if notifications && (changed || notifyNextSong) {
            onToast?()
        }
        notifyNextSong = false
        lastSongKey = key
        updateNowPlayingInfo()
    }

    private func makeRequest(_ url: URL) -> URLRequest {
        var request = URLRequest(url: url)
        request.setValue("Rustream/\(appVersion) macOS", forHTTPHeaderField: "User-Agent")
        request.timeoutInterval = 8
        return request
    }

    /// Metadata from a provider mount declared in the preset.
    private func fetchProviderMetadata(mount: String, stationID: String) {
        let encoded = mount.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) ?? mount
        guard let url = URL(string: "https://np.tritondigital.com/public/nowplaying?mountName=\(encoded)&numberToFetch=1")
        else { return }
        URLSession.shared.dataTask(with: makeRequest(url)) { [weak self] data, _, _ in
            guard let self, let data,
                  let xml = String(data: data, encoding: .utf8),
                  let rawTitle = Self.xmlProperty(xml, "cue_title"), !rawTitle.isEmpty
            else { return }
            let rawArtist = Self.xmlProperty(xml, "track_artist_name") ?? ""
            DispatchQueue.main.async {
                self.applyMetadata(
                    stationID: stationID,
                    title: Self.titleCase(rawTitle),
                    artist: rawArtist.isEmpty ? "" : Self.titleCase(rawArtist))
            }
        }.resume()
    }

    /// AzuraCast stations expose /api/nowplaying/<shortcode> next to the
    /// /listen/<shortcode>/... stream URL.
    private static func azuracastAPIURL(for urlString: String) -> URL? {
        guard let components = URLComponents(string: urlString),
              let scheme = components.scheme, let host = components.host else { return nil }
        let parts = components.path.split(separator: "/").map(String.init)
        guard parts.count >= 2, parts[0] == "listen" else { return nil }
        var api = URLComponents()
        api.scheme = scheme
        api.host = host
        api.port = components.port
        api.path = "/api/nowplaying/\(parts[1])"
        return api.url
    }

    private struct NowPlayingResponse: Decodable {
        struct NowPlaying: Decodable {
            struct Song: Decodable {
                let title: String?
                let artist: String?
            }
            let song: Song?
        }
        let now_playing: NowPlaying?
    }

    private func fetchAzuracastMetadata(apiURL: URL, stationID: String) {
        URLSession.shared.dataTask(with: makeRequest(apiURL)) { [weak self] data, _, _ in
            guard let self, let data,
                  let response = try? JSONDecoder().decode(NowPlayingResponse.self, from: data),
                  let song = response.now_playing?.song,
                  let rawTitle = song.title?.trimmingCharacters(in: .whitespaces),
                  !rawTitle.isEmpty
            else { return }
            let title = rawTitle.replacingOccurrences(of: "*", with: "")
                .trimmingCharacters(in: .whitespaces)
            let artist = (song.artist ?? "").trimmingCharacters(in: .whitespaces)
            DispatchQueue.main.async {
                self.applyMetadata(stationID: stationID, title: title, artist: artist)
            }
        }.resume()
    }

    private var icyFetcher: ICYTitleFetcher?

    /// Fallback: read the ICY StreamTitle embedded in the stream itself.
    private func fetchICYMetadata(station current: Station) {
        guard let url = current.streamURL else { return }
        let fetcher = ICYTitleFetcher()
        icyFetcher = fetcher
        fetcher.fetch(url: url) { [weak self] raw in
            guard let self, let raw, !raw.isEmpty else { return }
            let parts = raw.components(separatedBy: " - ")
            let title = parts.count > 1 ? parts.dropFirst().joined(separator: " - ") : raw
            let artist = parts.count > 1 ? parts[0] : ""
            DispatchQueue.main.async {
                self.applyMetadata(
                    stationID: current.id,
                    title: title.trimmingCharacters(in: .whitespaces),
                    artist: artist.trimmingCharacters(in: .whitespaces))
            }
        }
    }

    private static func xmlProperty(_ xml: String, _ name: String) -> String? {
        guard let marker = xml.range(of: "name=\"\(name)\"") else { return nil }
        let rest = xml[marker.upperBound...]
        guard let start = rest.range(of: "<![CDATA["),
              let end = rest.range(of: "]]>", range: start.upperBound..<rest.endIndex)
        else { return nil }
        return String(rest[start.upperBound..<end.lowerBound]).trimmingCharacters(in: .whitespaces)
    }

    private static func titleCase(_ s: String) -> String {
        s.split(separator: " ").map { word in
            let lower = word.lowercased()
            return lower.prefix(1).uppercased() + lower.dropFirst()
        }.joined(separator: " ")
    }

    // MARK: Media keys / Now Playing

    private func setupRemoteCommands() {
        let center = MPRemoteCommandCenter.shared()
        center.playCommand.addTarget { [weak self] _ in
            guard let self, !self.desiredPlaying else { return .success }
            self.togglePlay()
            return .success
        }
        center.pauseCommand.addTarget { [weak self] _ in
            guard let self, self.desiredPlaying else { return .success }
            self.togglePlay()
            return .success
        }
        center.togglePlayPauseCommand.addTarget { [weak self] _ in
            self?.togglePlay()
            return .success
        }
        center.nextTrackCommand.addTarget { [weak self] _ in
            self?.nextStation()
            return .success
        }
        center.previousTrackCommand.addTarget { [weak self] _ in
            self?.previousStation()
            return .success
        }
    }

    private func updateNowPlayingInfo() {
        var info: [String: Any] = [
            MPMediaItemPropertyTitle: title,
            MPMediaItemPropertyArtist: artist,
            MPMediaItemPropertyAlbumTitle: station.name,
            MPNowPlayingInfoPropertyIsLiveStream: true,
        ]
        info[MPNowPlayingInfoPropertyPlaybackRate] = isPlaying ? 1.0 : 0.0
        MPNowPlayingInfoCenter.default().nowPlayingInfo = info
        MPNowPlayingInfoCenter.default().playbackState = isPlaying ? .playing : .paused
    }
}

/// Reads the ICY StreamTitle from a direct MP3/AAC stream by scanning the
/// first chunk of the response for the metadata block, then cancels.
final class ICYTitleFetcher: NSObject, URLSessionDataDelegate {
    private var buffer = Data()
    private var completion: ((String?) -> Void)?
    private var session: URLSession?

    func fetch(url: URL, completion: @escaping (String?) -> Void) {
        self.completion = completion
        var request = URLRequest(url: url)
        request.setValue("1", forHTTPHeaderField: "Icy-MetaData")
        request.setValue("Rustream/\(appVersion) macOS", forHTTPHeaderField: "User-Agent")
        request.timeoutInterval = 10
        let session = URLSession(configuration: .default, delegate: self, delegateQueue: nil)
        self.session = session
        session.dataTask(with: request).resume()
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        buffer.append(data)
        let text = String(decoding: buffer, as: UTF8.self)
        if let start = text.range(of: "StreamTitle='"),
           let end = text.range(of: "';", range: start.upperBound..<text.endIndex) {
            finish(String(text[start.upperBound..<end.lowerBound]))
        } else if buffer.count > 131072 {
            finish(nil)
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        finish(nil)
    }

    private func finish(_ title: String?) {
        guard let completion else { return }
        self.completion = nil
        session?.invalidateAndCancel()
        session = nil
        completion(title)
    }
}

// MARK: - Views

struct VinylView: View {
    let accent: Color
    let size: CGFloat
    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: 12)
                .fill(Color(hex: 0x17191F))
            ForEach([0.84, 0.64, 0.44], id: \.self) { fraction in
                Circle()
                    .stroke(accent.opacity(0.55), lineWidth: 1.4)
                    .frame(width: size * fraction, height: size * fraction)
            }
            Circle().fill(accent).frame(width: 9, height: 9)
        }
        .frame(width: size, height: size)
        .overlay(RoundedRectangle(cornerRadius: 12).stroke(Color.white.opacity(0.12), lineWidth: 1))
    }
}

struct EQView: View {
    let accent: Color
    let playing: Bool
    var body: some View {
        TimelineView(.periodic(from: .now, by: 0.09)) { context in
            let t = context.date.timeIntervalSinceReferenceDate
            HStack(alignment: .bottom, spacing: 2.4) {
                ForEach(0..<5, id: \.self) { i in
                    let h = playing ? 5 + 6 * (0.5 + 0.5 * sin(t * 6 + Double(i) * 1.7)) : 3
                    RoundedRectangle(cornerRadius: 1.8)
                        .fill(accent)
                        .frame(width: 3.6, height: h)
                }
            }
            .frame(height: 12, alignment: .bottom)
        }
    }
}

struct CardBackground: View {
    let accent: Color
    var body: some View {
        RoundedRectangle(cornerRadius: 16)
            .fill(LinearGradient(
                colors: [Color(hex: 0x1B1E26), Color(hex: 0x0C0E12)],
                startPoint: .top, endPoint: .bottom))
            .overlay(RoundedRectangle(cornerRadius: 16).stroke(Color.white.opacity(0.14), lineWidth: 1))
            .overlay(alignment: .top) {
                Rectangle().fill(accent.opacity(0.45))
                    .frame(height: 1.4)
                    .padding(.horizontal, 22)
            }
            .shadow(color: .black.opacity(0.45), radius: 14, y: 6)
    }
}

struct PlayerView: View {
    @ObservedObject var state: PlayerState
    var onMinimize: () -> Void
    var onClose: () -> Void
    @State private var hovering = false

    var body: some View {
        Group {
            if state.mini {
                miniBody
            } else {
                fullBody
            }
        }
        .background(CardBackground(accent: state.station.accent))
        .onHover { hovering = $0 }
        .overlay(alignment: .topTrailing) {
            if hovering { windowControls }
        }
        .onTapGesture(count: 2) { state.toggleMini() }
    }

    private var windowControls: some View {
        HStack(spacing: 10) {
            Button { state.setPinned(!state.pinned) } label: {
                Image(systemName: state.pinned ? "pin.fill" : "pin")
                    .foregroundColor(state.pinned ? state.station.accent : .gray)
            }
            Button(action: onMinimize) {
                Image(systemName: "minus").foregroundColor(.gray)
            }
            Button(action: onClose) {
                Image(systemName: "xmark").foregroundColor(.gray)
            }
        }
        .buttonStyle(.plain)
        .font(.system(size: 10, weight: .semibold))
        .padding(.top, 8)
        .padding(.trailing, 12)
    }

    private var playButton: some View {
        Button { state.togglePlay() } label: {
            ZStack {
                Circle().fill(state.station.accent)
                    .frame(width: state.mini ? 34 : 38, height: state.mini ? 34 : 38)
                if state.isBuffering && !state.isPlaying {
                    ProgressView()
                        .controlSize(.small)
                        .colorScheme(.dark)
                } else {
                    Image(systemName: state.isPlaying ? "pause.fill" : "play.fill")
                        .font(.system(size: 15, weight: .bold))
                        .foregroundColor(Color(hex: 0x14100A))
                        .offset(x: state.isPlaying ? 0 : 1.5)
                }
            }
        }
        .buttonStyle(.plain)
    }

    private var miniBody: some View {
        HStack(spacing: 10) {
            VinylView(accent: state.station.accent, size: 36)
            VStack(alignment: .leading, spacing: 2) {
                Text(state.station.name)
                    .font(.system(size: 11.5, weight: .bold))
                    .foregroundColor(state.station.accent)
                Text(state.isBuffering && !state.isPlaying ? "Buffering…" : state.title)
                    .font(.system(size: 13.5, weight: .semibold))
                    .foregroundColor(.white)
                    .lineLimit(1)
            }
            Spacer(minLength: 0)
            playButton
        }
        .padding(.horizontal, 12)
        .frame(width: 300, height: 56)
    }

    private var fullBody: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                VinylView(accent: state.station.accent, size: 52)
                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 8) {
                        Button { state.togglePicker() } label: {
                            HStack(spacing: 4) {
                                Text(state.station.name)
                                    .font(.system(size: 13, weight: .bold))
                                    .foregroundColor(state.station.accent)
                                Image(systemName: state.pickerOpen ? "chevron.up" : "chevron.down")
                                    .font(.system(size: 8, weight: .bold))
                                    .foregroundColor(.gray)
                            }
                        }
                        .buttonStyle(.plain)
                        livePill
                        EQView(accent: state.station.accent, playing: state.isPlaying)
                    }
                    Text(state.isBuffering && !state.isPlaying ? "Buffering…" : state.title)
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundColor(.white)
                        .lineLimit(1)
                    Text(state.artist)
                        .font(.system(size: 12))
                        .foregroundColor(Color(hex: 0x8B94A0))
                        .lineLimit(1)
                }
                .frame(width: 196, alignment: .leading)
                Button { state.previousStation() } label: {
                    Image(systemName: "backward.fill").foregroundColor(.white)
                }
                .buttonStyle(.plain)
                playButton
                Button { state.nextStation() } label: {
                    Image(systemName: "forward.fill").foregroundColor(.white)
                }
                .buttonStyle(.plain)
                Button { state.setVolume(state.volume > 0.01 ? 0 : 0.8) } label: {
                    Image(systemName: state.volume > 0.01 ? "speaker.wave.2.fill" : "speaker.slash.fill")
                        .foregroundColor(.gray)
                        .font(.system(size: 12))
                }
                .buttonStyle(.plain)
                Slider(value: Binding(
                    get: { state.volume },
                    set: { state.setVolume($0) }
                ), in: 0...1)
                .frame(width: 52)
                .tint(state.station.accent)
                .controlSize(.mini)
            }
            .padding(.horizontal, 12)
            .frame(height: 76)

            if state.pickerOpen {
                VStack(spacing: 8) {
                    if state.stations.count > 12 {
                        TextField("Search stations…", text: $state.pickerSearch)
                            .textFieldStyle(.plain)
                            .font(.system(size: 13))
                            .foregroundColor(.white)
                            .padding(.horizontal, 14)
                            .frame(height: 36)
                            .background(Capsule().fill(Color(hex: 0x14171D)))
                            .overlay(Capsule().stroke(state.station.accent.opacity(0.4), lineWidth: 1))
                            .onChange(of: state.pickerSearch) { _ in
                                state.onLayoutChange?()
                            }
                    }
                    ScrollView {
                        LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 8), count: 3), spacing: 8) {
                            ForEach(filteredStations, id: \.element.id) { index, station in
                                chip(index: index, station: station)
                            }
                            Button { state.onAddStation?() } label: {
                                Text("+ Add station")
                                    .font(.system(size: 13, weight: .bold))
                                    .foregroundColor(Color(hex: 0x8B94A0))
                                    .lineLimit(1)
                                    .frame(maxWidth: .infinity)
                                    .frame(height: 36)
                                    .background(Capsule().fill(Color(hex: 0x14171D)))
                                    .overlay(Capsule().stroke(Color.white.opacity(0.2), lineWidth: 1))
                            }
                            .buttonStyle(.plain)
                        }
                        if filteredStations.isEmpty {
                            Text("No stations match.")
                                .font(.system(size: 13))
                                .foregroundColor(Color(hex: 0x8B94A0))
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.top, 4)
                        }
                    }
                    .frame(height: pickerGridHeight)
                }
                .padding(.horizontal, 12)
                .padding(.bottom, 12)
            }
        }
        .frame(width: 480)
    }

    /// Stations matching the picker search, with their real indices.
    private var filteredStations: [(index: Int, element: Station)] {
        let query = state.pickerSearch.trimmingCharacters(in: .whitespaces).lowercased()
        return Array(state.stations.enumerated())
            .filter { query.isEmpty || $0.element.name.lowercased().contains(query) }
            .map { (index: $0.offset, element: $0.element) }
    }

    /// Chip grid height, capped at four rows; the rest scrolls.
    private var pickerGridHeight: CGFloat {
        let chips = filteredStations.count + 1 // + "+ Add station"
        let rows = min((chips + 2) / 3, 4)
        return CGFloat(rows * 44 - 8)
    }

    private var livePill: some View {
        HStack(spacing: 4) {
            Circle()
                .fill(state.isPlaying || state.isBuffering ? Color(hex: 0xF43F5E) : Color.gray)
                .frame(width: 6, height: 6)
            Text("LIVE")
                .font(.system(size: 10, weight: .bold))
                .foregroundColor(state.isPlaying || state.isBuffering ? Color(hex: 0xFB7185) : .gray)
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 3)
        .background(Capsule().fill(Color(hex: 0xF43F5E).opacity(0.18)))
    }

    private func chip(index: Int, station: Station) -> some View {
        let selected = index == state.stationIndex
        return Button { state.setStation(index) } label: {
            HStack(spacing: 7) {
                if !selected {
                    Circle().fill(station.accent).frame(width: 8, height: 8)
                }
                Text(station.name)
                    .font(.system(size: 13, weight: .bold))
                    .foregroundColor(selected ? Color(hex: 0x14100A) : .white)
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity)
            .frame(height: 36)
            .background(Capsule().fill(selected ? station.accent : Color(hex: 0x1C2029)))
            .overlay(Capsule().stroke(Color.white.opacity(selected ? 0 : 0.12), lineWidth: 1))
        }
        .buttonStyle(.plain)
    }
}

struct ToastView: View {
    @ObservedObject var state: PlayerState
    var onHover: (Bool) -> Void
    var onClick: () -> Void

    var body: some View {
        HStack(spacing: 12) {
            VinylView(accent: state.station.accent, size: 60)
            VStack(alignment: .leading, spacing: 4) {
                Text("NOW PLAYING  •  \(state.station.name)")
                    .font(.system(size: 10.5, weight: .bold))
                    .foregroundColor(state.station.accent)
                    .lineLimit(1)
                Text(state.title)
                    .font(.system(size: 15.5, weight: .semibold))
                    .foregroundColor(.white)
                    .lineLimit(1)
                Text(state.artist)
                    .font(.system(size: 12))
                    .foregroundColor(Color(hex: 0x8B94A0))
                    .lineLimit(1)
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 12)
        .frame(width: 340, height: 84)
        .background(CardBackground(accent: state.station.accent))
        .onHover(perform: onHover)
        .onTapGesture(perform: onClick)
    }
}

// MARK: - App delegate (panel, toast, menu bar)

final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, NSMenuDelegate {
    private let state = PlayerState()
    private var panel: NSPanel!
    private var toastPanel: NSPanel!
    private var statusItem: NSStatusItem!
    private var toastTimer: Timer?
    private var toastHovering = false

    private var panelSize: NSSize {
        if state.mini { return NSSize(width: 300, height: 56) }
        guard state.pickerOpen else { return NSSize(width: 480, height: 76) }
        let query = state.pickerSearch.trimmingCharacters(in: .whitespaces).lowercased()
        let matching = state.stations.filter {
            query.isEmpty || $0.name.lowercased().contains(query)
        }.count
        let chips = matching + 1 // matching stations + "+ Add station"
        let rows = min((chips + 2) / 3, 4) // cap at four rows; grid scrolls
        let searchHeight = state.stations.count > 12 ? 44 : 0
        return NSSize(width: 480, height: CGFloat(76 + searchHeight + rows * 44 + 4))
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        state.onToast = { [weak self] in self?.showToast() }
        state.onLayoutChange = { [weak self] in self?.layoutPanel() }
        state.onAddStation = { [weak self] in self?.showAddStationDialog() }
        setupPanel()
        setupToastPanel()
        setupStatusItem()
        state.start()
        scheduleUpdateCheck()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        false
    }

    private func makePanel(size: NSSize) -> NSPanel {
        let panel = NSPanel(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = false // SwiftUI card draws its own
        panel.isMovableByWindowBackground = true
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        panel.hidesOnDeactivate = false
        return panel
    }

    private func setupPanel() {
        panel = makePanel(size: panelSize)
        panel.delegate = self
        panel.contentView = NSHostingView(rootView: PlayerView(
            state: state,
            onMinimize: { [weak self] in self?.panel.orderOut(nil) },
            onClose: { NSApp.terminate(nil) }
        ))
        layoutPanel()
        // restore position, else bottom-right above the Dock
        let defaults = UserDefaults.standard
        if defaults.object(forKey: "panelX") != nil {
            panel.setFrameOrigin(NSPoint(
                x: defaults.double(forKey: "panelX"),
                y: defaults.double(forKey: "panelY")))
        } else if let screen = NSScreen.main {
            let visible = screen.visibleFrame
            panel.setFrameOrigin(NSPoint(
                x: visible.maxX - panelSize.width - 16,
                y: visible.minY + 16))
        }
        panel.orderFrontRegardless()
    }

    private func layoutPanel() {
        guard panel != nil else { return }
        let newSize = panelSize
        var frame = panel.frame
        // keep the bottom-right corner anchored while resizing
        frame.origin.x += frame.width - newSize.width
        frame.origin.y += frame.height - newSize.height
        frame.size = newSize
        panel.setFrame(frame, display: true, animate: true)
        panel.level = state.pinned ? .floating : .normal
    }

    func windowDidMove(_ notification: Notification) {
        guard let window = notification.object as? NSWindow, window === panel else { return }
        UserDefaults.standard.set(panel.frame.origin.x, forKey: "panelX")
        UserDefaults.standard.set(panel.frame.origin.y, forKey: "panelY")
    }

    // MARK: Toast

    private func setupToastPanel() {
        toastPanel = makePanel(size: NSSize(width: 340, height: 84))
        toastPanel.level = .floating
        toastPanel.contentView = NSHostingView(rootView: ToastView(
            state: state,
            onHover: { [weak self] hovering in
                self?.toastHovering = hovering
                if !hovering { self?.scheduleToastDismiss(after: 1.2) }
            },
            onClick: { [weak self] in
                self?.dismissToast()
                self?.panel.orderFrontRegardless()
            }
        ))
        toastPanel.alphaValue = 0
    }

    private func showToast() {
        guard toastPanel != nil else { return }
        let size = NSSize(width: 340, height: 84)
        var origin: NSPoint
        if panel.isVisible {
            origin = NSPoint(x: panel.frame.maxX - size.width, y: panel.frame.maxY + 8)
            if let screen = NSScreen.main, origin.y + size.height > screen.visibleFrame.maxY {
                origin.y = panel.frame.minY - size.height - 8
            }
        } else if let screen = NSScreen.main {
            let visible = screen.visibleFrame
            origin = NSPoint(x: visible.maxX - size.width - 16, y: visible.minY + 16)
        } else {
            origin = .zero
        }
        toastPanel.setFrame(NSRect(origin: NSPoint(x: origin.x, y: origin.y - 14), size: size), display: true)
        toastPanel.orderFrontRegardless()
        NSAnimationContext.runAnimationGroup { context in
            context.duration = 0.25
            toastPanel.animator().alphaValue = 1
            toastPanel.animator().setFrame(NSRect(origin: origin, size: size), display: true)
        }
        scheduleToastDismiss(after: 8)
    }

    private func scheduleToastDismiss(after seconds: TimeInterval) {
        toastTimer?.invalidate()
        toastTimer = Timer.scheduledTimer(withTimeInterval: seconds, repeats: false) { [weak self] _ in
            guard let self, !self.toastHovering else { return }
            self.dismissToast()
        }
    }

    private func dismissToast() {
        toastTimer?.invalidate()
        NSAnimationContext.runAnimationGroup({ context in
            context.duration = 0.4
            toastPanel.animator().alphaValue = 0
        }, completionHandler: { [weak self] in
            self?.toastPanel.orderOut(nil)
        })
    }

    // MARK: Menu bar

    private func setupStatusItem() {
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        if let button = statusItem.button {
            button.image = NSImage(systemSymbolName: "radio", accessibilityDescription: "Rustream")
        }
        let menu = NSMenu()
        menu.delegate = self
        statusItem.menu = menu
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        func add(_ title: String, _ action: Selector, checked: Bool = false, tag: Int = 0) {
            let item = NSMenuItem(title: title, action: action, keyEquivalent: "")
            item.target = self
            item.state = checked ? .on : .off
            item.tag = tag
            menu.addItem(item)
        }
        add(state.isPlaying ? "Pause" : "Play", #selector(menuTogglePlay))
        menu.addItem(.separator())
        if state.stations.count > 20 {
            // too many to list; the picker (with search) is the way in
            let note = NSMenuItem(
                title: "\(state.stations.count) stations — pick from the widget",
                action: nil, keyEquivalent: "")
            note.isEnabled = false
            menu.addItem(note)
        } else {
            for (index, station) in state.stations.enumerated() {
                add(station.name, #selector(menuStation(_:)), checked: index == state.stationIndex, tag: index)
            }
        }
        add("Add Custom Station…", #selector(menuAddStation))
        add("Import Preset…", #selector(menuImportPreset))
        add("Import Preset from URL…", #selector(menuImportPresetFromURL))
        add("Export Preset…", #selector(menuExportPreset))
        if state.hasStation {
            add("Remove This Station", #selector(menuRemoveStation))
            add("Remove Stations…", #selector(menuRemoveStations))
        }
        menu.addItem(.separator())
        add(panel.isVisible ? "Hide Widget" : "Show Widget", #selector(menuTogglePanel))
        add("Always on Top", #selector(menuTogglePin), checked: state.pinned)
        add("Mini Mode", #selector(menuToggleMini), checked: state.mini)
        add("Song Notifications", #selector(menuToggleNotifications), checked: state.notifications)
        add("Start with macOS", #selector(menuToggleAutostart), checked: state.autostartEnabled)
        menu.addItem(.separator())
        add("Notify me about new versions", #selector(menuToggleUpdateNotify),
            checked: UserDefaults.standard.bool(forKey: "updateNotify"))
        add("Check for Updates…", #selector(menuCheckForUpdates))
        add("About RUstream", #selector(menuAbout))
        add("Quit Rustream", #selector(menuQuit))
    }

    @objc private func menuTogglePlay() { state.togglePlay() }
    @objc private func menuStation(_ sender: NSMenuItem) {
        state.setStation(sender.tag)
        panel.orderFrontRegardless()
    }
    @objc private func menuAddStation() { showAddStationDialog() }

    private func showAddStationDialog() {
        NSApp.activate(ignoringOtherApps: true)
        let alert = NSAlert()
        alert.messageText = "Add custom station"
        alert.informativeText = "Paste a direct MP3/AAC stream URL."
        alert.addButton(withTitle: "Add & Play")
        alert.addButton(withTitle: "Cancel")
        let nameField = NSTextField(frame: NSRect(x: 0, y: 34, width: 320, height: 24))
        nameField.placeholderString = "Station name"
        let urlField = NSTextField(frame: NSRect(x: 0, y: 0, width: 320, height: 24))
        urlField.placeholderString = "Stream URL (direct MP3/AAC)"
        let accessory = NSView(frame: NSRect(x: 0, y: 0, width: 320, height: 64))
        accessory.addSubview(nameField)
        accessory.addSubview(urlField)
        alert.accessoryView = accessory
        alert.window.initialFirstResponder = nameField
        guard alert.runModal() == .alertFirstButtonReturn else { return }
        let url = urlField.stringValue.trimmingCharacters(in: .whitespaces)
        guard url.hasPrefix("http://") || url.hasPrefix("https://") else {
            showMessage("Paste a direct stream URL starting with http:// or https://")
            return
        }
        state.addStation(name: nameField.stringValue, urlString: url)
        panel.orderFrontRegardless()
    }

    @objc private func menuImportPreset() {
        NSApp.activate(ignoringOtherApps: true)
        let panel = NSOpenPanel()
        panel.title = "Import station preset"
        panel.allowedContentTypes = [.json]
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url else { return }
        if let result = state.importPreset(from: url) {
            showMessage(importSummary(added: result.added, skipped: result.skipped))
            self.panel.orderFrontRegardless()
        } else {
            showMessage("That file is not a valid Rustream preset.")
        }
    }

    private func importSummary(added: Int, skipped: Int) -> String {
        let noun = added == 1 ? "station" : "stations"
        return "\(added) \(noun) added, \(skipped) already in your list."
    }

    @objc private func menuImportPresetFromURL() {
        NSApp.activate(ignoringOtherApps: true)
        let alert = NSAlert()
        alert.messageText = "Import preset from URL"
        alert.informativeText = "Paste a link to a preset JSON file. Stations already in your list are skipped."
        alert.addButton(withTitle: "Import")
        alert.addButton(withTitle: "Cancel")
        let urlField = NSTextField(frame: NSRect(x: 0, y: 0, width: 320, height: 24))
        urlField.placeholderString = "https://…/preset.json"
        alert.accessoryView = urlField
        alert.window.initialFirstResponder = urlField
        guard alert.runModal() == .alertFirstButtonReturn else { return }
        let text = urlField.stringValue.trimmingCharacters(in: .whitespaces)
        guard let url = URL(string: text),
              url.scheme == "http" || url.scheme == "https" else {
            showMessage("Paste a preset link starting with http:// or https://")
            return
        }
        state.importPreset(fromURL: url) { [weak self] result, error in
            guard let self else { return }
            if let result {
                self.showMessage(self.importSummary(added: result.added, skipped: result.skipped))
                self.panel.orderFrontRegardless()
            } else {
                self.showMessage(error ?? "Could not download that preset.")
            }
        }
    }

    @objc private func menuExportPreset() {
        NSApp.activate(ignoringOtherApps: true)
        let panel = NSSavePanel()
        panel.title = "Export station preset"
        panel.allowedContentTypes = [.json]
        panel.nameFieldStringValue = "rustream-preset.json"
        guard panel.runModal() == .OK, let url = panel.url else { return }
        if state.exportPreset(to: url) {
            showMessage("Exported \(state.stations.count) station(s).")
        } else {
            showMessage("Could not write that file.")
        }
    }

    @objc private func menuRemoveStation() { state.removeCurrentStation() }

    private func showMessage(_ text: String) {
        NSApp.activate(ignoringOtherApps: true)
        let alert = NSAlert()
        alert.messageText = "Rustream"
        alert.informativeText = text
        alert.addButton(withTitle: "OK")
        alert.runModal()
    }

    @objc private func menuAbout() {
        NSWorkspace.shared.open(aboutURL)
    }

    @objc private func menuRemoveStations() { showRemoveStationsDialog() }

    /// Checklist dialog for removing several stations at once.
    private func showRemoveStationsDialog() {
        guard state.hasStation else { return }
        NSApp.activate(ignoringOtherApps: true)
        let alert = NSAlert()
        alert.messageText = "Remove stations"
        alert.informativeText = "Tick the stations to remove."
        alert.addButton(withTitle: "Remove Selected")
        alert.addButton(withTitle: "Cancel")

        let rowHeight: CGFloat = 22
        let visibleRows = min(max(state.stations.count, 3), 12)
        let listHeight = CGFloat(visibleRows) * rowHeight
        let width: CGFloat = 320
        let accessory = NSView(frame: NSRect(x: 0, y: 0, width: width, height: listHeight + 36))

        let document = NSView(frame: NSRect(
            x: 0, y: 0, width: width - 16,
            height: CGFloat(state.stations.count) * rowHeight))
        var checkboxes: [NSButton] = []
        for (index, station) in state.stations.enumerated() {
            let y = document.frame.height - CGFloat(index + 1) * rowHeight
            let box = NSButton(checkboxWithTitle: station.name, target: nil, action: nil)
            box.frame = NSRect(x: 4, y: y, width: width - 24, height: rowHeight)
            document.addSubview(box)
            checkboxes.append(box)
        }
        let scroll = NSScrollView(frame: NSRect(x: 0, y: 36, width: width, height: listHeight))
        scroll.hasVerticalScroller = true
        scroll.documentView = document
        accessory.addSubview(scroll)

        // Select all / none flip every checkbox; the closures ride on
        // the buttons via a small target holder below.
        let holder = CheckboxGroup(checkboxes: checkboxes)
        let allButton = NSButton(title: "Select All", target: holder,
                                 action: #selector(CheckboxGroup.selectAll))
        allButton.frame = NSRect(x: 0, y: 0, width: 100, height: 28)
        allButton.bezelStyle = .rounded
        let noneButton = NSButton(title: "Select None", target: holder,
                                  action: #selector(CheckboxGroup.selectNone))
        noneButton.frame = NSRect(x: 108, y: 0, width: 100, height: 28)
        noneButton.bezelStyle = .rounded
        accessory.addSubview(allButton)
        accessory.addSubview(noneButton)
        alert.accessoryView = accessory

        guard alert.runModal() == .alertFirstButtonReturn else { return }
        let selected = Set(checkboxes.enumerated()
            .filter { $0.element.state == .on }
            .map { $0.offset })
        guard !selected.isEmpty else {
            showMessage("Tick at least one station to remove.")
            return
        }
        if selected.count > 1 {
            let confirm = NSAlert()
            confirm.messageText = "Remove \(selected.count) stations?"
            confirm.informativeText = "They will be removed from your list."
            confirm.addButton(withTitle: "Remove")
            confirm.addButton(withTitle: "Cancel")
            guard confirm.runModal() == .alertFirstButtonReturn else { return }
        }
        state.removeStations(at: selected)
        panel.orderFrontRegardless()
    }

    // MARK: Update check
    // Opt-in (off by default): one quiet check a day against the GitHub
    // releases API; a manual check from the menu always works. No tracking.

    @objc private func menuToggleUpdateNotify() {
        let defaults = UserDefaults.standard
        defaults.set(!defaults.bool(forKey: "updateNotify"), forKey: "updateNotify")
    }

    private func scheduleUpdateCheck() {
        let defaults = UserDefaults.standard
        guard defaults.bool(forKey: "updateNotify") else { return }
        let last = defaults.double(forKey: "updateLastCheck")
        let now = Date().timeIntervalSince1970
        guard now - last >= 86_400 else { return }
        defaults.set(now, forKey: "updateLastCheck")
        DispatchQueue.main.asyncAfter(deadline: .now() + 5) { [weak self] in
            self?.checkForUpdates(manual: false)
        }
    }

    @objc private func menuCheckForUpdates() { checkForUpdates(manual: true) }

    private func checkForUpdates(manual: Bool) {
        var request = URLRequest(url: releasesAPIURL)
        request.timeoutInterval = 15
        request.setValue("Rustream/\(appVersion)", forHTTPHeaderField: "User-Agent")
        URLSession.shared.dataTask(with: request) { [weak self] data, response, _ in
            DispatchQueue.main.async {
                guard let self else { return }
                let status = (response as? HTTPURLResponse)?.statusCode ?? 0
                var latest: String?
                if status == 200, let data,
                   let object = try? JSONSerialization.jsonObject(with: data),
                   let dict = object as? [String: Any],
                   let tag = dict["tag_name"] as? String {
                    latest = tag.hasPrefix("v") ? String(tag.dropFirst()) : tag
                }
                self.handleUpdateResult(manual: manual, latest: latest)
            }
        }.resume()
    }

    private func handleUpdateResult(manual: Bool, latest: String?) {
        let defaults = UserDefaults.standard
        if let latest, isNewerVersion(latest, than: appVersion) {
            if !manual, defaults.string(forKey: "updateNotifiedVersion") == latest {
                return // already told them about this release
            }
            defaults.set(latest, forKey: "updateNotifiedVersion")
            NSApp.activate(ignoringOtherApps: true)
            let alert = NSAlert()
            alert.messageText = "RUstream \(latest) is available"
            alert.informativeText = "You have \(appVersion). Open the download page?"
            alert.addButton(withTitle: "Open Download Page")
            alert.addButton(withTitle: "Later")
            if alert.runModal() == .alertFirstButtonReturn {
                NSWorkspace.shared.open(releasesURL)
            }
        } else if manual {
            if latest == nil {
                showMessage("Could not check for updates. Check your connection and try again.")
            } else {
                showMessage("You're up to date — RUstream \(appVersion) is the latest version.")
            }
        }
    }

    private func isNewerVersion(_ candidate: String, than current: String) -> Bool {
        func parts(_ text: String) -> [Int] {
            text.split(separator: ".").map { Int($0.prefix(while: { $0.isNumber })) ?? 0 }
        }
        let a = parts(candidate)
        let b = parts(current)
        for i in 0..<max(a.count, b.count) {
            let x = i < a.count ? a[i] : 0
            let y = i < b.count ? b[i] : 0
            if x != y { return x > y }
        }
        return false
    }

    @objc private func menuTogglePanel() {
        if panel.isVisible {
            panel.orderOut(nil)
        } else {
            panel.orderFrontRegardless()
        }
    }
    @objc private func menuTogglePin() { state.setPinned(!state.pinned) }
    @objc private func menuToggleMini() { state.toggleMini() }
    @objc private func menuToggleNotifications() { state.setNotifications(!state.notifications) }
    @objc private func menuToggleAutostart() { state.setAutostart(!state.autostartEnabled) }
    @objc private func menuQuit() { NSApp.terminate(nil) }
}

/// Target holder for the remove-stations Select All / None buttons.
final class CheckboxGroup: NSObject {
    private let checkboxes: [NSButton]
    init(checkboxes: [NSButton]) { self.checkboxes = checkboxes }
    @objc func selectAll() { checkboxes.forEach { $0.state = .on } }
    @objc func selectNone() { checkboxes.forEach { $0.state = .off } }
}

// MARK: - Entry point

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.setActivationPolicy(.accessory) // menu bar app, no Dock icon
app.run()
