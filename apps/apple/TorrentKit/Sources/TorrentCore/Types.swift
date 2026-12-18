import Foundation

// The engine's types (crates/engine/src/model.rs, care.rs, settings.rs, schedule.rs) as JSON
// brings them: keys in snake_case on the wire, camelCase here (``Wire`` converts both ways).
// Encodable as well, so the stand-in engine answers in the very same JSON.

public enum TorrentState: String, Codable, Sendable, CaseIterable {
    case checking, downloading, seeding, queued, paused, completed, moving, error

    /// Talking to peers right now (so "pause" is what makes sense for it).
    public var isRunning: Bool { self == .downloading || self == .seeding || self == .checking }
}

public enum Priority: String, Codable, Sendable, CaseIterable, Comparable {
    case low, normal, high

    public static func < (a: Priority, b: Priority) -> Bool {
        let order: [Priority] = [.low, .normal, .high]
        return order.firstIndex(of: a)! < order.firstIndex(of: b)!
    }
}

/// For how long a torrent that has everything goes on giving it to others.
public enum SeedRule: Codable, Sendable, Hashable {
    case common
    case forever
    case own(ratio: Float?, minutes: UInt32?)

    private enum Keys: String, CodingKey { case rule, ratio, minutes }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        switch try c.decode(String.self, forKey: .rule) {
        case "forever": self = .forever
        case "own": self = .own(ratio: try c.decodeIfPresent(Float.self, forKey: .ratio), minutes: try c.decodeIfPresent(UInt32.self, forKey: .minutes))
        default: self = .common
        }
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: Keys.self)
        switch self {
        case .common: try c.encode("common", forKey: .rule)
        case .forever: try c.encode("forever", forKey: .rule)
        case .own(let ratio, let minutes):
            try c.encode("own", forKey: .rule)
            try c.encode(ratio, forKey: .ratio)
            try c.encode(minutes, forKey: .minutes)
        }
    }
}

public struct MoveView: Codable, Sendable, Hashable {
    public var movedBytes: UInt64
    public var totalBytes: UInt64
}

public struct CheckResult: Codable, Sendable, Hashable {
    public var asked: Bool
    public var finishedAt: UInt64
    public var tookMs: UInt64
    public var checkedBytes: UInt64
    public var totalPieces: UInt32
    public var goodPieces: UInt32
    public var lostPieces: UInt32
    public var lostBytes: UInt64
    public var foundPieces: UInt32
    public var foundBytes: UInt64
    public var lostFiles: Int
    public var lostNames: [String]
}

/// One row of the list.
public struct TorrentSummary: Codable, Sendable, Hashable, Identifiable {
    public var id: String
    public var order: Int
    public var name: String
    public var category: String?
    public var tags: [String]
    public var state: TorrentState
    public var error: String?
    public var progressBytes: UInt64
    public var totalBytes: UInt64
    public var uploadedBytes: UInt64
    public var seededSecs: UInt64
    public var seeding: SeedRule
    public var seedRatio: Float?
    public var seedMinutes: UInt32?
    public var seededEnough: Bool
    public var downloadSpeed: UInt64
    public var uploadSpeed: UInt64
    public var etaSecs: UInt64?
    public var peersConnected: UInt32
    public var peersSeen: UInt32
    public var outputFolder: String
    public var priority: Priority
    public var downloadLimit: UInt32?
    public var uploadLimit: UInt32?
    public var downloadShare: UInt64?
    public var uploadShare: UInt64?
    /// What is chosen for download, cut into equal stretches: how much of each is there, 0-255.
    public var pieces: [UInt8]
    public var inOrder: Bool
    public var check: CheckResult?
    public var moving: MoveView?
    /// It stands still because nothing of its files is where they are kept (a disk that is
    /// away); it is as it was by itself when they are back.
    public var away: Bool? = nil
    /// Of one that is away: the folder its files were in is there, without them. They were
    /// moved or deleted, and no disk is away.
    public var filesGone: Bool? = nil
    /// The one reason nothing is coming in, when nothing is and it is downloading.
    public var holdup: Holdup? = nil
    /// With everything here, it shows it to its peers a piece at a time ("super seeding"), so
    /// that what goes up goes to pieces the others have not.
    public var superSeed: Bool? = nil

    /// Its disk is away, or its files are gone from a disk that is there (`isGone`):
    /// either way it waits for them.
    public var isAway: Bool { state == .error && away == true }

    /// Its files are gone from where they were, and the disk they were on is there.
    public var isGone: Bool { isAway && filesGone == true }

    /// The words for why it waits, and the longer ones for pointing at it.
    public var awayKey: (words: String, hint: String) { isGone ? ("state.gone", "away.gone") : ("state.away", "away.waits") }

    /// 0...1 of what is chosen for download.
    public var fraction: Double { totalBytes > 0 ? min(1, Double(progressBytes) / Double(totalBytes)) : 0 }

    /// All that was chosen of it is here, and known to be: it has something to show a piece
    /// at a time.
    public var hasEverything: Bool {
        totalBytes > 0 && progressBytes >= totalBytes && state != .checking && state != .moving && state != .error
    }
}

/// Why nothing is coming to a torrent that is downloading. `why` is one of `no_peers`,
/// `nobody_has_it`, `all_choking`, `peers_silent`, and has its words by `holdup.<why>`;
/// one that is not known yet is no reason not to read the rest.
public struct Holdup: Codable, Sendable, Hashable {
    public var why: String
    /// The pieces no peer has, or the peers that do not send or answer; 0 of nobody.
    public var count: UInt32
}

public enum MediaKind: String, Codable, Sendable { case video, audio }

public struct FileEntry: Codable, Sendable, Hashable, Identifiable {
    public var index: Int
    public var path: String
    public var length: UInt64
    public var progressBytes: UInt64
    public var included: Bool
    public var priority: Priority
    public var kind: MediaKind?

    public var id: Int { index }
    public var name: String { path.split(separator: "/").last.map(String.init) ?? path }
}

public struct PeerEntry: Codable, Sendable, Hashable, Identifiable {
    public var address: String
    public var client: String?
    public var connection: String?
    public var downloadedBytes: UInt64
    public var uploadedBytes: UInt64
    public var id: String { address }
}

public enum TrackerStatus: String, Codable, Sendable {
    case idle, waiting, asking, working, failed, refused, unsupported, standby
}

public struct TrackerEntry: Codable, Sendable, Hashable, Identifiable {
    public var url: String
    public var tier: UInt32
    public var status: TrackerStatus
    public var message: String?
    public var peers: UInt32?
    public var seeders: UInt32?
    public var leechers: UInt32?
    /// How many times the torrent was fetched whole, by the tracker's count: known of one
    /// that was asked how the swarm stands, and said.
    public var downloaded: UInt32? = nil
    public var lastAt: UInt64?
    public var nextInSecs: UInt64?
    public var id: String { url }
}

public enum WebSeedStatus: String, Codable, Sendable { case idle, working, failed, refused, unsupported }

public struct WebSeedEntry: Codable, Sendable, Hashable, Identifiable {
    public var url: String
    public var status: WebSeedStatus
    public var message: String?
    public var downloadedBytes: UInt64
    public var id: String { url }
}

/// Everything about one torrent, for the inspector.
public struct TorrentDetails: Codable, Sendable, Hashable {
    public var summary: TorrentSummary
    public var files: [FileEntry]
    public var trackers: [TrackerEntry]
    public var webSeeds: [WebSeedEntry]
    public var `private`: Bool
    public var peers: [PeerEntry]
    public var totalPieces: UInt32
    public var pieceLength: UInt32
    /// The whole torrent, first byte to last, in fine stretches: how much of each is on disk.
    public var pieces: [UInt8]
    /// Which stretches hold something chosen for download; empty when every file is chosen.
    public var piecesChosen: [Bool]
    public var playFile: Int?
}

public struct OwnAddress: Codable, Sendable, Hashable {
    public var ip: String
    public var router: Bool
    public var tracker: Bool
    public var peers: Int
    public var itself: Bool
    public var inner: Bool
}

public struct SessionSummary: Codable, Sendable, Hashable {
    public var downloadSpeed: UInt64
    public var uploadSpeed: UInt64
    public var downloadedBytes: UInt64
    public var uploadedBytes: UInt64
    public var peersConnected: UInt32
    public var listenPort: UInt16?
    public var dhtNodes: Int?
    public var downloadLimit: UInt32?
    public var uploadLimit: UInt32?
    public var altLimits: Bool
    public var otherDownloadLimit: UInt32?
    public var otherUploadLimit: UInt32?
    public var altSwitchAt: UInt64?
    public var activeDownloads: Int?
    public var ownAddresses: [OwnAddress]
    public var peersPassedOver: UInt64
    public var providerNat: Bool
    /// The one network everything goes by is away: nothing is sent, nobody can come.
    /// (Nothing, from an engine that has no such rule.)
    public var networkAway: Bool? = nil
    /// How many ranges of addresses are kept out: the list's of the settings and those named
    /// by hand, those that touch being one.
    public var keptOut: Int? = nil
    /// The list of the settings could not be read, or names no address: why.
    public var ipFilterFailed: String? = nil
    /// Lines of the list that were not understood.
    public var ipFilterLinesUnread: Int? = nil
}

public struct Category: Codable, Sendable, Hashable, Identifiable {
    public var name: String
    public var folder: String?
    public var id: String { name }
}

/// The list and the session at one moment.
public struct Snapshot: Codable, Sendable, Hashable {
    public var torrents: [TorrentSummary]
    public var session: SessionSummary
    public var categories: [Category]
    public var feedsUnread: Int
}

/// Where a torrent comes from.
public enum Source: Codable, Sendable, Hashable {
    /// A magnet link, the address of a .torrent file, or an info hash.
    case link(String)
    /// A .torrent file on this Mac.
    case path(String)
    /// A torrent open in the add sheet, by id.
    case previewed(String)

    private enum Keys: String, CodingKey { case kind, value }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        let value = try c.decode(String.self, forKey: .value)
        switch try c.decode(String.self, forKey: .kind) {
        case "path": self = .path(value)
        case "previewed": self = .previewed(value)
        default: self = .link(value)
        }
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: Keys.self)
        switch self {
        case .link(let v): try c.encode("link", forKey: .kind); try c.encode(v, forKey: .value)
        case .path(let v): try c.encode("path", forKey: .kind); try c.encode(v, forKey: .value)
        case .previewed(let v): try c.encode("previewed", forKey: .kind); try c.encode(v, forKey: .value)
        }
    }
}

/// A torrent looked at but not added: what the add sheet shows.
public struct Preview: Codable, Sendable, Hashable {
    public var id: String
    public var name: String
    public var totalBytes: UInt64
    public var files: [FileEntry]
    public var outputFolder: String
    public var playFile: Int?
    public var existingFiles: [Int]
}

public struct AddOptions: Codable, Sendable, Hashable {
    public var folder: String?
    public var onlyFiles: [Int]?
    public var paused = false
    public var overExisting = false
    public var inOrder = false
    public var category: String?
    public var tags: [String] = []

    public init(folder: String? = nil, onlyFiles: [Int]? = nil, paused: Bool = false, overExisting: Bool = false, inOrder: Bool = false, category: String? = nil, tags: [String] = []) {
        self.folder = folder
        self.onlyFiles = onlyFiles
        self.paused = paused
        self.overExisting = overExisting
        self.inOrder = inOrder
        self.category = category
        self.tags = tags
    }
}

public struct AddOutcome: Codable, Sendable, Hashable {
    public var id: String
    public var alreadyPresent: Bool
}

/// A stretch of the week in which the second set of speed limits holds. One that ends before
/// it begins (23:00 to 07:00) ends the next morning; the days are the ones it begins on.
public struct Span: Codable, Sendable, Hashable {
    /// Monday first.
    public var days: [Bool]
    /// Minutes from midnight.
    public var from: UInt16
    public var to: UInt16

    public init(days: [Bool], from: UInt16, to: UInt16) {
        self.days = days
        self.from = from
        self.to = to
    }
}

public struct Schedule: Codable, Sendable, Hashable {
    public var on: Bool
    public var spans: [Span]

    public init(on: Bool = false, spans: [Span] = []) {
        self.on = on
        self.spans = spans
    }

    /// Whether the second set holds at a minute of the week (Monday 00:00 is 0), as the
    /// engine's schedule.rs decides it.
    public func holds(minuteOfWeek m: Int) -> Bool {
        let day = 24 * 60
        return spans.contains { span in
            let from = Int(span.from), to = Int(span.to)
            let d = (m / day) % 7, minute = m % day
            if from < to { return span.days[d] && (from..<to).contains(minute) }
            // Past midnight: from `from` on its day to `to` the next, or the whole day round.
            let yesterday = (d + 6) % 7
            return (span.days[d] && minute >= from) || (span.days[yesterday] && minute < to)
        }
    }
}

public struct WatchFolder: Codable, Sendable, Hashable {
    public var folder: String
    public var category: String?

    public init(folder: String, category: String? = nil) {
        self.folder = folder
        self.category = category
    }
}

/// What a torrent that hardly moves is: one that downloads with less than so many bytes a
/// second coming, or has everything with less than so many going, for so many seconds on end.
public struct Slow: Codable, Sendable, Hashable {
    public var download: UInt32
    public var upload: UInt32
    public var secs: UInt32

    /// As the engine has it unless told otherwise: under 2 KiB/s for a minute.
    public init(download: UInt32 = 2 * 1024, upload: UInt32 = 2 * 1024, secs: UInt32 = 60) {
        self.download = download
        self.upload = upload
        self.secs = secs
    }
}

/// The settings, every field the engine has (settings.rs). A change of them says to the
/// engine only what it changed (``Settings/changed(from:)``).
public struct Settings: Codable, Sendable, Hashable {
    public var downloadFolder: String
    public var listenPort: UInt16
    public var upnp: Bool
    public var utp: Bool
    public var dht: Bool
    public var localDiscovery: Bool
    public var localTrackers: Bool
    public var announceEveryTracker: Bool
    public var announceEveryTier: Bool
    public var downloadLimit: UInt32?
    public var uploadLimit: UInt32?
    public var altDownloadLimit: UInt32?
    public var altUploadLimit: UInt32?
    public var altLimits: Bool
    public var altSchedule: Schedule
    public var categories: [Category]
    public var watch: [WatchFolder]
    public var recentFolders: [String]
    public var activeDownloads: Int?
    /// How many that have everything seed at once; nil for all of them.
    public var activeUploads: Int? = nil
    /// How many run at once, downloading and seeding together; nil for no such limit.
    public var activeTorrents: Int? = nil
    /// All a file will be long is set aside on its disk from the first. From the next start.
    public var preallocate: Bool = false
    /// A file that is not all here yet goes by its name with ".!bst" after it, and by its
    /// own when the last of it is written. From the next start.
    public var markUnfinished: Bool = false
    /// One that runs and hardly moves takes no place in the line; nil for every running one
    /// taking its place.
    public var slow: Slow? = nil
    public var seedRatio: Float?
    public var seedMinutes: UInt32?
    /// One that has given nothing to anybody for so many minutes has seeded enough too.
    public var seedIdleMinutes: UInt32? = nil
    /// What becomes of one that has seeded enough: `stop`, `remove`, `remove_with_files` or
    /// `super_seed`.
    public var seededThen: String = "stop"
    public var seedInBackground: Bool
    public var peersPerTorrent: Int?
    /// Peers of all the torrents together; nil for the engine's own number. From the next start.
    public var connections: Int? = nil
    /// To how many peers of one torrent pieces are given at once. From the next start.
    public var uploadSlots: Int? = nil
    /// To how many peers of all the torrents together pieces are given at once; nil for no
    /// such limit. From the next start.
    public var uploadSlotsAll: Int? = nil
    /// The class what goes between peers and us is marked with (DSCP, 0 to 63); nil for no
    /// mark. From the next start.
    public var dscp: Int? = nil
    /// Trackers every torrent added from now on is given besides its own: an address each,
    /// and an empty one before the next tier.
    public var trackersForNew: [String] = []
    /// Names of files that are not fetched unless asked for: as they are, or with * and ?.
    public var skippedNames: [String] = []
    public var proxy: String?
    /// How trackers are asked, where that is not as everything else is: a proxy of their
    /// own, written as `proxy` is, or "direct". Feeds and .torrent files fetched by a link
    /// go the same way. From the next start.
    public var proxyTrackers: String? = nil
    /// Everything goes by this network and no other (a VPN's, by the system's name for it).
    public var network: String? = nil
    /// Whether what goes between peers and us is hidden: `preferred`, `required` or `off`.
    /// From the next start.
    public var encryption: String = "preferred"
    /// The engine does not say what client it is. From the next start.
    public var anonymous: Bool = false
    /// A file of addresses to have nothing to do with, kept by somebody else.
    public var ipFilter: String? = nil
    /// Addresses kept out by hand. Changed with "ban" and "unban", not with the other settings.
    public var banned: [String] = []
    public var videoPlayer: String?

    // Optionals are written as null, not left out: the engine reads a missing one as its
    // default, which for a limit is "none" anyway, but keeping them makes the intent plain.
    public func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(downloadFolder, forKey: .downloadFolder)
        try c.encode(listenPort, forKey: .listenPort)
        try c.encode(upnp, forKey: .upnp)
        try c.encode(utp, forKey: .utp)
        try c.encode(dht, forKey: .dht)
        try c.encode(localDiscovery, forKey: .localDiscovery)
        try c.encode(localTrackers, forKey: .localTrackers)
        try c.encode(announceEveryTracker, forKey: .announceEveryTracker)
        try c.encode(announceEveryTier, forKey: .announceEveryTier)
        try c.encode(downloadLimit, forKey: .downloadLimit)
        try c.encode(uploadLimit, forKey: .uploadLimit)
        try c.encode(altDownloadLimit, forKey: .altDownloadLimit)
        try c.encode(altUploadLimit, forKey: .altUploadLimit)
        try c.encode(altLimits, forKey: .altLimits)
        try c.encode(altSchedule, forKey: .altSchedule)
        try c.encode(categories, forKey: .categories)
        try c.encode(watch, forKey: .watch)
        try c.encode(recentFolders, forKey: .recentFolders)
        try c.encode(activeDownloads, forKey: .activeDownloads)
        try c.encode(activeUploads, forKey: .activeUploads)
        try c.encode(activeTorrents, forKey: .activeTorrents)
        try c.encode(preallocate, forKey: .preallocate)
        try c.encode(markUnfinished, forKey: .markUnfinished)
        try c.encode(slow, forKey: .slow)
        try c.encode(seedRatio, forKey: .seedRatio)
        try c.encode(seedMinutes, forKey: .seedMinutes)
        try c.encode(seedIdleMinutes, forKey: .seedIdleMinutes)
        try c.encode(seededThen, forKey: .seededThen)
        try c.encode(seedInBackground, forKey: .seedInBackground)
        try c.encode(peersPerTorrent, forKey: .peersPerTorrent)
        try c.encode(connections, forKey: .connections)
        try c.encode(uploadSlots, forKey: .uploadSlots)
        try c.encode(uploadSlotsAll, forKey: .uploadSlotsAll)
        try c.encode(dscp, forKey: .dscp)
        try c.encode(trackersForNew, forKey: .trackersForNew)
        try c.encode(skippedNames, forKey: .skippedNames)
        try c.encode(proxy, forKey: .proxy)
        try c.encode(proxyTrackers, forKey: .proxyTrackers)
        try c.encode(network, forKey: .network)
        try c.encode(encryption, forKey: .encryption)
        try c.encode(anonymous, forKey: .anonymous)
        try c.encode(ipFilter, forKey: .ipFilter)
        try c.encode(banned, forKey: .banned)
        try c.encode(videoPlayer, forKey: .videoPlayer)
    }

    /// What is different in these from `before`, by the engine's names for the settings and
    /// as JSON: all that needs saying of a change, the rest staying as the engine has it.
    public func changed(from before: Settings) throws -> [String: Any] {
        func named(_ settings: Settings) throws -> [String: Any] {
            try JSONSerialization.jsonObject(with: Wire.encoder().encode(settings)) as? [String: Any] ?? [:]
        }
        let (was, now) = (try named(before), try named(self))
        return now.filter { name, value in !((was[name] as? NSObject)?.isEqual(value) ?? false) }
    }
}

public struct SettingsView: Codable, Sendable, Hashable {
    public var settings: Settings
    public var restartPending: Bool
}

// MARK: - Feeds

/// One entry of a feed: as a rule a torrent, with what is said of it.
public struct FeedItem: Codable, Sendable, Hashable, Identifiable {
    public var id: String
    public var title: String
    /// What to add: a magnet link or the address of a .torrent file.
    public var torrent: String?
    public var page: String?
    public var published: UInt64?
    public var size: UInt64?
    public var seenAt: UInt64
    /// It was there the first time the feed was asked: no rule takes it by itself.
    public var firstLook: Bool?
    public var read: Bool?
    public var added: Bool?

    /// When it came, in seconds since 1970: published where the feed says, else first seen.
    public var when: UInt64 { published ?? seenAt }
    public var isRead: Bool { read ?? false }
    public var isAdded: Bool { added ?? false }
}

/// A feed of torrents (RSS or Atom).
public struct Feed: Codable, Sendable, Hashable, Identifiable {
    public var url: String
    public var name: String
    public var named: Bool?
    public var items: [FeedItem]
    public var checkedAt: UInt64?
    public var error: String?
    public var id: String { url }

    public var unread: Int { items.filter { !$0.isRead }.count }
}

/// What is downloaded from feeds by itself: entries whose title the rule matches.
public struct FeedRule: Codable, Sendable, Hashable, Identifiable {
    public var name: String
    public var on: Bool
    public var must: String
    public var mustNot: String
    public var regex: Bool
    /// The feeds it looks at, by address; none: all of them.
    public var feeds: [String]
    public var oncePerEpisode: Bool
    public var category: String?
    public var folder: String?
    public var paused: Bool
    /// When it was made, in seconds since 1970: it takes what came after.
    public var madeAt: UInt64
    /// The episodes it has downloaded, when it downloads each once.
    public var episodes: [String]
    public var id: String { name }

    public static let blank = FeedRule(name: "", on: true, must: "", mustNot: "", regex: false, feeds: [], oncePerEpisode: false, category: nil, folder: nil, paused: false, madeAt: 0, episodes: [])
}

/// The feeds, their entries and the rules, for the Feeds screen.
public struct FeedsView: Codable, Sendable, Hashable {
    public var feeds: [Feed]
    public var rules: [FeedRule]
    public var everyMinutes: UInt32
    public var auto: Bool
    /// The feeds being asked right now, by address.
    public var checking: [String]
}

/// An entry a rule matches.
public struct RuleMatch: Codable, Sendable, Hashable, Identifiable {
    public var feed: String
    public var id: String
    public var title: String
    public var episode: String?
    /// It would be passed by as an episode the rule has downloaded already.
    public var had: Bool

    /// Unique among the matches: two feeds may carry an entry of the same id.
    public var key: String { feed + "\n" + id }
}

extension Schedule {
    /// The week as seven days of 24 hours, an hour lit where the second set holds at its half.
    public func hourGrid() -> [[Bool]] {
        (0..<7).map { d in (0..<24).map { h in holds(minuteOfWeek: d * 1440 + h * 60 + 30) } }
    }

    /// The schedule with the hours changed on the grid changed, and nothing else: stretches
    /// set to the minute (the web interface's editor makes them, the engine keeps them) stay as
    /// they are wherever the grid was not touched.
    public func edited(to grid: [[Bool]]) -> Schedule {
        let before = hourGrid()
        let day = 24 * 60
        var minutes = (0..<(7 * day)).map { holds(minuteOfWeek: $0) }
        for d in 0..<7 {
            for h in 0..<24 where grid[d][h] != before[d][h] {
                for m in 0..<60 { minutes[d * day + h * 60 + m] = grid[d][h] }
            }
        }
        // Runs of each day, the same hours on several days made one stretch of those days, so
        // the engine's limit of 64 stretches holds as it held before.
        var spans: [Span] = []
        for d in 0..<7 {
            var m = 0
            while m < day {
                guard minutes[d * day + m] else { m += 1; continue }
                var end = m
                while end < day && minutes[d * day + end] { end += 1 }
                let (from, to) = (UInt16(m), UInt16(end == day ? 0 : end))
                if let i = spans.firstIndex(where: { $0.from == from && $0.to == to }) {
                    spans[i].days[d] = true
                } else {
                    var days = Array(repeating: false, count: 7)
                    days[d] = true
                    spans.append(Span(days: days, from: from, to: to))
                }
                m = end
            }
        }
        return Schedule(on: on, spans: spans)
    }
}
