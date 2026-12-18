import Foundation

/// A stand-in engine for previews and screenshots: the torrents of the design
/// (apps/apple/design/canvas), moving as real ones do, answering in the engine's own JSON. It
/// touches no file and no network. Started with `-demo YES`.
public final class DemoBackend: Backend, @unchecked Sendable {
    private let lock = NSLock()
    private var torrents: [TorrentSummary]
    private var settings: Settings
    private var alt = false
    private var feedsView = DemoBackend.demoFeeds()
    /// A row to make an added torrent of, whatever is left of the list.
    private let template: TorrentSummary
    private let began = Date()

    public init() {
        func t(_ id: String, _ order: Int, _ name: String, _ cat: String?, _ state: TorrentState, size: Double, done: Double, down: Double = 0, up: Double = 0, peers: UInt32 = 0, inOrder: Bool = false, error: String? = nil) -> TorrentSummary {
            let total = UInt64(size * 1_073_741_824)
            return TorrentSummary(
                id: id, order: order, name: name, category: cat, tags: [], state: state, error: error,
                progressBytes: UInt64(Double(total) * done), totalBytes: total, uploadedBytes: UInt64(Double(total) * 0.3),
                seededSecs: 0, seeding: .common, seedRatio: nil, seedMinutes: nil, seededEnough: false,
                downloadSpeed: UInt64(down * 1_048_576), uploadSpeed: UInt64(up * 1_048_576), etaSecs: nil,
                peersConnected: peers, peersSeen: peers * 6, outputFolder: "/Volumes/Media/\(cat ?? "Downloads")",
                priority: .normal, downloadLimit: nil, uploadLimit: nil, downloadShare: nil, uploadShare: nil,
                pieces: [], inOrder: inOrder, check: nil, moving: nil
            )
        }
        torrents = [
            t("6a9b3c5f1e2d4a8b9c0d1e2f3a4b5c6d7e8f9a0b", 0, "Ubuntu 25.10 Desktop amd64", "Linux", .downloading, size: 5.9, done: 0.53, down: 8.6, up: 1.1, peers: 48),
            t("dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c", 1, "Big Buck Bunny 4K 60 fps", "Films", .downloading, size: 10.3, done: 0.214, down: 6.1, up: 0.47, peers: 37, inOrder: true),
            t("1f2e3d4c5b6a79880a1b2c3d4e5f60718293a4b5", 2, "Prelinger Archives: 1950s Industrial Films", "Archive", .downloading, size: 38.2, done: 0.07, down: 2.1, up: 0.09, peers: 22),
            t("2a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d", 3, "NASA Apollo 11 Mission Audio", "Archive", .downloading, size: 26.0, done: 0.81, down: 1.3, up: 0.3, peers: 15),
            t("3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e", 4, "Fedora Workstation 43 Live x86_64", "Linux", .seeding, size: 2.4, done: 1, up: 1.2, peers: 9),
            t("4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f", 5, "Debian 13.2 netinst amd64", "Linux", .seeding, size: 0.736, done: 1, up: 0.21, peers: 4),
            t("5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f80", 6, "Linux Mint 22.3 Cinnamon", "Linux", .seeding, size: 2.9, done: 1, up: 0.06, peers: 2),
            t("08ada5a7a6183aae1e09d831df6748d566095a10", 7, "Sintel 1080p", "Films", .seeding, size: 1.1, done: 1, up: 0.018, peers: 1),
            t("6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091", 8, "Wikipedia in English, November 2026 (Kiwix)", "Archive", .paused, size: 109, done: 0.64),
            t("7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2", 9, "Arch Linux 2026.12.01", "Linux", .queued, size: 1.4, done: 0),
            t("8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3", 10, "LibreOffice 25.8 for macOS", "Apps", .completed, size: 0.305, done: 1),
            t("91a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4", 11, "Tears of Steel 4K", "Films", .error, size: 6.4, done: 0.42, error: "The disk “Media 2” is not connected"),
        ]
        template = torrents[7]
        // Big Buck Bunny: what the card's pages show (design: Card).
        torrents[1].tags = ["blender", "4k"]
        torrents[7].tags = ["blender", "open source"]
        torrents[11].tags = ["4k", "blender"]
        torrents[3].tags = ["keep"]
        torrents[8].tags = ["keep", "offline"]
        torrents[1].seeding = .own(ratio: 2, minutes: nil)
        torrents[1].seedRatio = 2
        torrents[1].uploadLimit = 1_048_576
        torrents[1].downloadShare = 8_700_000
        torrents[1].priority = .high
        torrents[1].check = CheckResult(asked: true, finishedAt: UInt64(Date().timeIntervalSince1970) - 3 * 3600, tookMs: 41_000, checkedBytes: torrents[1].totalBytes, totalPieces: 2621, goodPieces: 2621, lostPieces: 0, lostBytes: 0, foundPieces: 0, foundBytes: 0, lostFiles: 0, lostNames: [])
        settings = Settings(
            downloadFolder: "/Volumes/Media", listenPort: 51413, upnp: true, utp: true, dht: true, localDiscovery: true,
            localTrackers: false, announceEveryTracker: false, announceEveryTier: true,
            downloadLimit: 25 * 1_048_576, uploadLimit: nil, altDownloadLimit: 2 * 1_048_576, altUploadLimit: 500 * 1024,
            altLimits: false,
            altSchedule: Schedule(on: true, spans: [
                Span(days: [true, true, true, true, true, false, false], from: 23 * 60, to: 7 * 60),
                Span(days: [false, false, false, false, false, true, true], from: 60, to: 9 * 60),
            ]),
            categories: [Category(name: "Apps", folder: nil), Category(name: "Archive", folder: "/Volumes/Media/Archive"), Category(name: "Films", folder: "/Volumes/Media/Films"), Category(name: "Linux", folder: "/Volumes/Media/ISO")],
            watch: [
                WatchFolder(folder: NSHomeDirectory() + "/Downloads/Torrents", category: nil),
                WatchFolder(folder: "/Volumes/Media/Incoming/Films", category: "Films"),
            ],
            recentFolders: ["/Volumes/Media/Films", NSHomeDirectory() + "/Movies", "/Volumes/Big/Music"], activeDownloads: 4, seedRatio: 2, seedMinutes: nil,
            seedInBackground: false, peersPerTorrent: nil, proxy: nil, videoPlayer: nil
        )
    }

    public func shutdown() {}

    public func invoke(_ command: String, argsJSON: Data) async throws -> Data {
        if command == "create_torrent" {
            let new = try Wire.decoder().decode([String: NewTorrent].self, from: argsJSON)["new"]
            return try await make(new)
        }
        let args = (try? JSONSerialization.jsonObject(with: argsJSON)) as? [String: Any] ?? [:]
        return try lock.withLock { try answer(command, args) }
    }

    // MARK: Making a torrent

    /// Sintel as the published torrent has it: 11 files, 128 KiB pieces.
    private static let sintelMeasure = SourceMeasure(name: "Sintel", totalBytes: 129_241_752, files: 11, pieceLength: 131_072)
    /// How long the stand-in takes to read Sintel: long enough to be seen.
    private static let reading: TimeInterval = 8
    private var makingSince: Date?
    private var makingStopped = false

    /// The reading, in time: how far it has got, and the torrent at its end.
    private func make(_ new: NewTorrent?) async throws -> Data {
        lock.withLock {
            makingSince = Date()
            makingStopped = false
        }
        defer { lock.withLock { makingSince = nil } }
        while true {
            try await Task.sleep(for: .milliseconds(100))
            let (since, stopped) = lock.withLock { (makingSince ?? Date(), makingStopped) }
            if stopped { throw EngineError("making the torrent: called off") }
            if Date().timeIntervalSince(since) >= Self.reading { break }
        }
        let m = Self.sintelMeasure
        let length = new?.pieceLength ?? m.pieceLength
        let id = "08ada5a7a6183aae1e09d831df6748d566095a10"
        let made = CreatedTorrent(
            id: id, name: m.name, totalBytes: m.totalBytes, pieceLength: length,
            pieces: UInt32((m.totalBytes + UInt64(length) - 1) / UInt64(length)), files: m.files,
            magnet: "magnet:?xt=urn:btih:\(id)&dn=Sintel" + TypedAddresses.lines(new?.trackers.joined(separator: "\n") ?? "").map { "&tr=" + ($0.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? $0) }.joined(),
            savedTo: new?.saveTo, seeding: new?.seed ?? false
        )
        return try encode(made)
    }

    private func encode(_ value: some Encodable) throws -> Data {
        try Wire.encoder().encode(value)
    }

    private var seconds: Double { Date().timeIntervalSince(began) }

    /// The torrents as they are now: what downloads moves on with the time.
    private func now() -> [TorrentSummary] {
        let t = seconds
        return torrents.map { x in
            var x = x
            guard x.state == .downloading, x.totalBytes > 0 else {
                x.downloadSpeed = x.state == .downloading ? x.downloadSpeed : 0
                if x.state != .seeding { x.uploadSpeed = 0 }
                x.pieces = strip(x)
                return x
            }
            let wobble = 1 + 0.08 * sin(t / 1.7 + Double(x.order))
            let speed = Double(x.downloadSpeed) * wobble
            x.downloadSpeed = UInt64(speed)
            x.progressBytes = min(x.totalBytes, x.progressBytes + UInt64(speed * t))
            x.etaSecs = speed > 0 ? UInt64(Double(x.totalBytes - x.progressBytes) / speed) : nil
            x.pieces = strip(x)
            return x
        }
    }

    /// The row's map: 64 stretches, a run from the start for a torrent in order, scattered for
    /// one rarest first.
    private func strip(_ x: TorrentSummary) -> [UInt8] {
        let n = 64
        var rng = Seeded(seed: UInt64(x.order + 7))
        return (0..<n).map { i in
            if x.fraction >= 1 { return 255 }
            if x.inOrder { return Double(i) < x.fraction * Double(n) ? 255 : (Double(i) < x.fraction * Double(n) + 1 ? 120 : 0) }
            return rng.next() < x.fraction ? 255 : (rng.next() < 0.05 ? 110 : 0)
        }
    }

    private func answer(_ command: String, _ a: [String: Any]) throws -> Data {
        let ids = a["ids"] as? [String] ?? []
        switch command {
        case "snapshot":
            let list = now()
            let session = SessionSummary(
                downloadSpeed: list.reduce(0) { $0 + $1.downloadSpeed }, uploadSpeed: list.reduce(0) { $0 + $1.uploadSpeed },
                downloadedBytes: 0, uploadedBytes: 0, peersConnected: list.reduce(0) { $0 + $1.peersConnected }, listenPort: 51413,
                dhtNodes: 1284, downloadLimit: alt ? settings.altDownloadLimit : settings.downloadLimit,
                uploadLimit: alt ? settings.altUploadLimit : settings.uploadLimit, altLimits: alt,
                otherDownloadLimit: alt ? settings.downloadLimit : settings.altDownloadLimit,
                otherUploadLimit: alt ? settings.uploadLimit : settings.altUploadLimit,
                altSwitchAt: UInt64(nextSwitch().timeIntervalSince1970), activeDownloads: 4,
                ownAddresses: [
                    OwnAddress(ip: "203.0.113.42", router: true, tracker: true, peers: 12, itself: false, inner: false),
                    OwnAddress(ip: "2001:db8::1c", router: false, tracker: false, peers: 3, itself: true, inner: false),
                ],
                peersPassedOver: 2, providerNat: false, networkAway: nil,
                keptOut: settings.banned.count + (settings.ipFilter != nil ? 231_847 : 0), ipFilterFailed: nil,
                ipFilterLinesUnread: settings.ipFilter != nil ? 3 : 0
            )
            return try encode(Snapshot(torrents: list, session: session, categories: settings.categories, feedsUnread: feedsView.feeds.reduce(0) { $0 + $1.unread }))
        case "details":
            let id = a["id"] as? String ?? ""
            guard let x = now().first(where: { $0.id == id }) else { throw EngineError("no torrent \(id)") }
            return try encode(details(x))
        case "pause", "resume", "start_now":
            for i in torrents.indices where ids.contains(torrents[i].id) {
                if command == "pause" {
                    torrents[i].state = torrents[i].fraction >= 1 ? .completed : .paused
                } else {
                    torrents[i].state = torrents[i].fraction >= 1 ? .seeding : .downloading
                    if torrents[i].downloadSpeed == 0 { torrents[i].downloadSpeed = 3 * 1_048_576 }
                    if torrents[i].uploadSpeed == 0 { torrents[i].uploadSpeed = 120 * 1024 }
                }
            }
            return Data("null".utf8)
        case "remove":
            torrents.removeAll { ids.contains($0.id) }
            return Data("null".utf8)
        case "set_priority":
            let p = Priority(rawValue: a["priority"] as? String ?? "") ?? .normal
            for i in torrents.indices where ids.contains(torrents[i].id) { torrents[i].priority = p }
            return Data("null".utf8)
        case "set_in_order":
            for i in torrents.indices where ids.contains(torrents[i].id) { torrents[i].inOrder = a["in_order"] as? Bool ?? false }
            return Data("null".utf8)
        case "set_super_seed":
            for i in torrents.indices where ids.contains(torrents[i].id) { torrents[i].superSeed = a["on"] as? Bool ?? false }
            return Data("null".utf8)
        case "ban", "unban":
            let said = (a["addresses"] as? [String] ?? []).map { $0.trimmingCharacters(in: .whitespaces) }
            if let odd = said.first(where: { $0.rangeOfCharacter(from: .decimalDigits) == nil }) {
                throw EngineError("not an address, a range of them or a network: \(odd)")
            }
            if command == "ban" {
                settings.banned += said.filter { !settings.banned.contains($0) }
            } else {
                settings.banned.removeAll { said.contains($0) }
            }
            return Data("null".utf8)
        case "read_ip_filter_again":
            return Data("null".utf8)
        case "set_alt_limits":
            alt = a["second"] as? Bool ?? false
            return Data("null".utf8)
        case "get_settings":
            return try encode(SettingsView(settings: settings, restartPending: false))
        case "update_settings":
            // As the engine takes them: what is said is as it is said, the rest stays.
            if let given = a["settings"] as? [String: Any],
               var all = try JSONSerialization.jsonObject(with: Wire.encoder().encode(settings)) as? [String: Any] {
                all.merge(given) { _, said in said }
                var new = try Wire.decoder().decode(Settings.self, from: JSONSerialization.data(withJSONObject: all))
                // As the engine: the categories, the recent folders and those kept out by
                // hand are kept apart.
                new.categories = settings.categories
                new.recentFolders = settings.recentFolders
                new.banned = settings.banned
                settings = new
            }
            return Data("false".utf8)
        case "forget_folders":
            let folder = a["folder"] as? String
            settings.recentFolders.removeAll { folder == nil || $0 == folder }
            return Data("null".utf8)
        case "take_notices":
            return Data("[]".utf8)
        case "outside_link":
            return try encode(a["link"] as? String ?? "")
        case "to_open":
            return Data("null".utf8)
        case "announce", "add_trackers", "remove_trackers", "add_web_seeds", "remove_web_seeds":
            return Data("1".utf8)
        case "set_torrent_limits":
            for i in torrents.indices where torrents[i].id == a["id"] as? String {
                torrents[i].downloadLimit = (a["download"] as? Int).map(UInt32.init)
                torrents[i].uploadLimit = (a["upload"] as? Int).map(UInt32.init)
            }
            return Data("null".utf8)
        case "set_tags":
            for i in torrents.indices where ids.contains(torrents[i].id) {
                torrents[i].tags = torrents[i].tags.filter { !(a["remove"] as? [String] ?? []).contains($0) } + (a["add"] as? [String] ?? [])
            }
            return Data("null".utf8)
        case "set_seeding":
            if let raw = a["rule"], let data = try? JSONSerialization.data(withJSONObject: raw), let rule = try? Wire.decoder().decode(SeedRule.self, from: data) {
                for i in torrents.indices where ids.contains(torrents[i].id) {
                    torrents[i].seeding = rule
                    if case .own(let r, let m) = rule { torrents[i].seedRatio = r; torrents[i].seedMinutes = m } else { torrents[i].seedRatio = rule == .forever ? nil : settings.seedRatio; torrents[i].seedMinutes = nil }
                }
            }
            return Data("null".utf8)
        case "feeds":
            return try encode(feedsView)
        case "add_feed":
            let url = a["url"] as? String ?? ""
            if !feedsView.feeds.contains(where: { $0.url == url }) {
                feedsView.feeds.append(Feed(url: url, name: URL(string: url)?.host() ?? url, named: false, items: [], checkedAt: clock, error: nil))
            }
            return Data("null".utf8)
        case "remove_feed":
            feedsView.feeds.removeAll { $0.url == a["url"] as? String }
            return Data("null".utf8)
        case "rename_feed":
            if let i = feedsView.feeds.firstIndex(where: { $0.url == a["url"] as? String }) {
                feedsView.feeds[i].name = (a["name"] as? String) ?? URL(string: feedsView.feeds[i].url)?.host() ?? feedsView.feeds[i].url
            }
            return Data("null".utf8)
        case "refresh_feeds":
            for i in feedsView.feeds.indices where feedsView.feeds[i].error == nil { feedsView.feeds[i].checkedAt = clock }
            return Data("null".utf8)
        case "mark_read":
            let url = a["url"] as? String, ids = a["ids"] as? [String] ?? []
            for f in feedsView.feeds.indices where url == nil || feedsView.feeds[f].url == url {
                for i in feedsView.feeds[f].items.indices where ids.isEmpty || ids.contains(feedsView.feeds[f].items[i].id) {
                    feedsView.feeds[f].items[i].read = true
                }
            }
            return Data("null".utf8)
        case "feed_item_added":
            for f in feedsView.feeds.indices where feedsView.feeds[f].url == a["url"] as? String {
                for i in feedsView.feeds[f].items.indices where feedsView.feeds[f].items[i].id == a["id"] as? String {
                    feedsView.feeds[f].items[i].added = true
                }
            }
            return Data("null".utf8)
        case "set_feed_options":
            feedsView.everyMinutes = UInt32(a["every_minutes"] as? Int ?? 30)
            feedsView.auto = a["auto"] as? Bool ?? true
            return Data("null".utf8)
        case "save_rule", "match_rule":
            guard let raw = a["rule"], let data = try? JSONSerialization.data(withJSONObject: raw) else { return Data("null".utf8) }
            var rule = try Wire.decoder().decode(FeedRule.self, from: data)
            if command == "match_rule" {
                let found = feedsView.feeds.filter { rule.feeds.isEmpty || rule.feeds.contains($0.url) }.flatMap { f in
                    f.items.filter { RuleWords.matches(rule, title: $0.title) }.map { item in
                        let ep = RuleWords.episode(item.title)
                        return RuleMatch(feed: f.url, id: item.id, title: item.title, episode: ep, had: rule.oncePerEpisode && ep.map(rule.episodes.contains) == true)
                    }
                }
                return try encode(found)
            }
            let was = a["was"] as? String
            if let i = feedsView.rules.firstIndex(where: { $0.name == (was ?? rule.name) }) {
                rule.madeAt = feedsView.rules[i].madeAt
                rule.episodes = feedsView.rules[i].episodes
                feedsView.rules[i] = rule
            } else {
                rule.madeAt = clock
                feedsView.rules.append(rule)
            }
            return Data("null".utf8)
        case "remove_rule":
            feedsView.rules.removeAll { $0.name == a["name"] as? String }
            return Data("null".utf8)
        case "measure_source":
            var m = Self.sintelMeasure
            if let path = a["path"] as? String { m.name = URL(filePath: path).lastPathComponent }
            return try encode(m)
        case "creating":
            guard let since = makingSince else { return Data("null".utf8) }
            let total = Self.sintelMeasure.totalBytes
            // Not quite even, as a disk is not.
            let t = min(1, Date().timeIntervalSince(since) / Self.reading)
            let done = UInt64(Double(total) * min(1, max(0, t + 0.03 * sin(t * 9))))
            return try encode(CreateProgress(hashedBytes: done, totalBytes: total))
        case "cancel_create":
            makingStopped = true
            return Data("null".utf8)
        case "preview":
            return try encode(sintel)
        case "existing_files":
            return Data("[]".utf8)
        case "add":
            if !torrents.contains(where: { $0.id == sintel.id }) {
                var x = template
                x.id = sintel.id
                x.order = torrents.count
                x.name = sintel.name
                x.state = .downloading
                x.progressBytes = 0
                x.totalBytes = sintel.totalBytes
                x.downloadSpeed = 9 * 1_048_576
                x.inOrder = true
                torrents.append(x)
            }
            return try encode(AddOutcome(id: sintel.id, alreadyPresent: false))
        case "save_category":
            let name = a["name"] as? String ?? ""
            let folder = a["folder"] as? String
            if let i = settings.categories.firstIndex(where: { $0.name == name }) {
                settings.categories[i].folder = folder
            } else {
                settings.categories.append(Category(name: name, folder: folder))
            }
            return Data("null".utf8)
        case "rename_category":
            let from = a["from"] as? String ?? "", to = a["to"] as? String ?? ""
            if from != to, settings.categories.contains(where: { $0.name == to }) { throw EngineError("there is a category \"\(to)\" already") }
            for i in settings.categories.indices where settings.categories[i].name == from { settings.categories[i].name = to }
            for i in torrents.indices where torrents[i].category == from { torrents[i].category = to }
            return Data("null".utf8)
        case "remove_category":
            let name = a["name"] as? String ?? ""
            settings.categories.removeAll { $0.name == name }
            for i in torrents.indices where torrents[i].category == name { torrents[i].category = nil }
            return Data("null".utf8)
        case "set_category":
            let name = a["category"] as? String
            if let name, !settings.categories.contains(where: { $0.name == name }) { settings.categories.append(Category(name: name, folder: nil)) }
            for i in torrents.indices where ids.contains(torrents[i].id) { torrents[i].category = name }
            return Data("null".utf8)
        case "place_of":
            return try encode("/Volumes/Media")
        case "stream_url":
            return try encode("http://127.0.0.1:0/demo")
        default:
            return Data("null".utf8)
        }
    }

    private let sintel = Preview(
        id: "5e1f1e4a0f2d4c3b8a7e6d5c4b3a291807f6e5d4", name: "Sintel, 4K master", totalBytes: 5_690_000_000,
        files: [
            FileEntry(index: 0, path: "Sintel 4K/sintel_4096x1744.mkv", length: 4_939_212_390, progressBytes: 0, included: true, priority: .normal, kind: .video),
            FileEntry(index: 1, path: "Sintel 4K/sintel_1080p.mkv", length: 671_088_640, progressBytes: 0, included: true, priority: .normal, kind: .video),
            FileEntry(index: 2, path: "Sintel 4K/Subtitles/sintel_en.srt", length: 7_168, progressBytes: 0, included: true, priority: .normal, kind: nil),
            FileEntry(index: 3, path: "Sintel 4K/Subtitles/sintel_ru.srt", length: 8_192, progressBytes: 0, included: true, priority: .normal, kind: nil),
            FileEntry(index: 4, path: "Sintel 4K/poster_4k.png", length: 6_501_171, progressBytes: 0, included: true, priority: .normal, kind: nil),
        ],
        outputFolder: "/Volumes/Media/Films", playFile: 0, existingFiles: []
    )

    private func details(_ x: TorrentSummary) -> TorrentDetails {
        let n = 414
        var rng = Seeded(seed: UInt64(x.order + 77))
        let have = Int(x.fraction * Double(n))
        let pieces: [UInt8] = (0..<n).map { i in
            if x.fraction >= 1 { return 255 }
            if x.inOrder {
                if i < have { return 255 }
                if i < have + 4 { return 128 }
                return i < have + 40 && rng.next() < 0.18 ? 255 : 0
            }
            return rng.next() < x.fraction ? 255 : (x.state == .downloading && rng.next() < 0.03 ? 128 : 0)
        }
        let files: [FileEntry] = x.name.hasPrefix("Big Buck Bunny") ? [
            FileEntry(index: 0, path: "bbb_sunflower_2160p_60fps.mp4", length: 10_952_166_605, progressBytes: x.progressBytes, included: true, priority: .high, kind: .video),
            FileEntry(index: 1, path: "bbb_subtitles_en.srt", length: 49_152, progressBytes: 49_152, included: true, priority: .normal, kind: nil),
            FileEntry(index: 2, path: "making_of_1080p.mp4", length: 100_663_296, progressBytes: 0, included: false, priority: .normal, kind: .video),
        ] : [FileEntry(index: 0, path: "\(x.name).iso", length: x.totalBytes, progressBytes: x.progressBytes, included: true, priority: .normal, kind: nil)]
        let peers = (0..<Int(min(x.peersConnected, 12))).map { i in
            PeerEntry(address: "203.0.113.\(10 + i * 7):\(51000 + i * 13)", client: ["qBittorrent 5.1", "Transmission 4.1", "libtorrent 2.0", "BitSpring 0.4"][i % 4], connection: i % 3 == 0 ? "utp" : "tcp", downloadedBytes: UInt64(9_000_000 / (i + 1)), uploadedBytes: UInt64(1_200_000 / (i + 1)))
        }
        let trackers = [
            TrackerEntry(url: "udp://tracker.opentrackr.org:1337/announce", tier: 0, status: .working, message: nil, peers: 50, seeders: 212, leechers: 38, downloaded: 1540, lastAt: UInt64(Date().timeIntervalSince1970) - 240, nextInSecs: 1560),
            TrackerEntry(url: "udp://explodie.org:6969/announce", tier: 1, status: .working, message: nil, peers: 31, seeders: 140, leechers: 22, lastAt: UInt64(Date().timeIntervalSince1970) - 600, nextInSecs: 1200),
            TrackerEntry(url: "wss://tracker.webtorrent.dev", tier: 2, status: .unsupported, message: nil, peers: nil, seeders: nil, leechers: nil, lastAt: nil, nextInSecs: nil),
            TrackerEntry(url: "http://tracker.example.org/announce", tier: 3, status: .failed, message: "connection timed out", peers: nil, seeders: nil, leechers: nil, lastAt: UInt64(Date().timeIntervalSince1970) - 60, nextInSecs: 300),
        ]
        return TorrentDetails(
            summary: x, files: files, trackers: trackers,
            webSeeds: x.name.hasPrefix("Big Buck") ? [
                WebSeedEntry(url: "https://webtorrent.io/torrents/", status: .working, message: nil, downloadedBytes: 12_582_912),
                WebSeedEntry(url: "http://192.168.1.1/films/", status: .refused, message: nil, downloadedBytes: 0),
            ] : [], private: false, peers: peers,
            totalPieces: 2621, pieceLength: 4_194_304, pieces: pieces, piecesChosen: [], playFile: files.first { $0.kind == .video && $0.included }?.index
        )
    }

    private var clock: UInt64 { UInt64(Date().timeIntervalSince1970) }

    /// The design's feeds: DistroWatch, the Internet Archive's films, VODO (Pioneer One was made
    /// to be shared over BitTorrent), and one that does not answer.
    static func demoFeeds() -> FeedsView {
        let now = UInt64(Date().timeIntervalSince1970)
        func item(_ id: String, _ title: String, _ gb: Double, _ ago: UInt64, read: Bool = false, added: Bool = false) -> FeedItem {
            FeedItem(id: id, title: title, torrent: "magnet:?xt=urn:btih:\(String(repeating: "0", count: 40 - id.count))\(id)", page: nil, published: now - ago, size: UInt64(gb * 1_073_741_824), seenAt: now - ago, firstLook: false, read: read || added, added: added)
        }
        let h: UInt64 = 3600, d: UInt64 = 86400
        let distro = Feed(url: "https://distrowatch.com/news/torrents.xml", name: "DistroWatch: torrents", named: false, items: [
            item("d1", "Ubuntu 25.10 Desktop amd64", 5.9, 40 * 60),
            item("d2", "Kubuntu 25.10 Desktop amd64", 4.2, 41 * 60),
            item("d3", "Debian 13.2 netinst amd64", 0.74, 3 * h, added: true),
            item("d4", "Linux Mint 22.3 Cinnamon", 2.9, 1 * d + 2 * h, read: true),
            item("d5", "Fedora Workstation 43 Live x86_64", 2.4, 2 * d, added: true),
            item("d6", "openSUSE Tumbleweed 20261204 DVD x86_64", 4.4, 26 * h),
            item("d7", "Arch Linux 2026.12.01", 1.4, 4 * d, read: true),
        ], checkedAt: now - 240, error: nil)
        let archive = Feed(url: "https://archive.org/services/collection-rss.php?collection=feature_films", name: "Internet Archive: Feature Films", named: true, items: [
            item("a1", "Night of the Living Dead (1968)", 1.6, 1 * h),
            item("a2", "His Girl Friday (1940)", 1.1, 5 * h),
            item("a3", "Charade (1963)", 2.0, 1 * d + 3 * h, read: true),
            item("a4", "The General (1926)", 0.9, 3 * d, read: true),
        ], checkedAt: now - 240, error: nil)
        let vodo = Feed(url: "https://vodo.net/feeds/public", name: "VODO", named: false, items: [
            item("v6", "Pioneer One S01E06 1080p", 1.4, 12 * 60),
            item("v5", "Pioneer One S01E05 1080p", 1.4, 5 * h, added: true),
            item("v5s", "Pioneer One S01E05 720p", 0.78, 5 * h, read: true),
            item("v4", "Pioneer One S01E04 1080p", 1.4, 6 * d, added: true),
            item("v4r", "Pioneer One S01E04 1080p REPACK", 1.4, 6 * d, read: true),
            item("v3", "Pioneer One S01E03 1080p", 1.3, 14 * d, added: true),
        ], checkedAt: now - 240, error: nil)
        let dead = Feed(url: "https://linuxtracker.org/rss.php", name: "Linuxtracker", named: false, items: [], checkedAt: now - 2 * h, error: "Could not be reached: timed out")
        let made = now - 2 * d
        return FeedsView(feeds: [distro, archive, vodo, dead], rules: [
            FeedRule(name: "Pioneer One 1080p", on: true, must: "Pioneer One 1080p", mustNot: "720p | sample", regex: false, feeds: [vodo.url], oncePerEpisode: true, category: "Films", folder: nil, paused: false, madeAt: made, episodes: ["S01E03", "S01E04", "S01E05"]),
            FeedRule(name: "Debian netinst", on: true, must: "debian netinst amd64", mustNot: "", regex: false, feeds: [], oncePerEpisode: false, category: "Linux", folder: nil, paused: false, madeAt: made, episodes: []),
            FeedRule(name: "Fedora Workstation", on: false, must: "fedora workstation", mustNot: "beta", regex: false, feeds: [distro.url], oncePerEpisode: false, category: "Linux", folder: nil, paused: true, madeAt: made, episodes: []),
        ], everyMinutes: 30, auto: true, checking: [])
    }

    /// When the demo schedule switches next: 23:00 today or tomorrow.
    private func nextSwitch() -> Date {
        let cal = Calendar.current
        let today = cal.date(bySettingHour: 23, minute: 0, second: 0, of: Date()) ?? Date()
        return today > Date() ? today : today.addingTimeInterval(86400)
    }
}

/// The same numbers every run, so screenshots compare.
struct Seeded {
    var state: UInt64
    init(seed: UInt64) { state = seed &* 0x9E37_79B9_7F4A_7C15 | 1 }
    mutating func next() -> Double {
        state ^= state << 13
        state ^= state >> 7
        state ^= state << 17
        return Double(state % 1_000_000) / 1_000_000
    }
}
