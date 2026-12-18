import AppKit
import Foundation
import Observation

/// The window's screens.
public enum Screen: String, Sendable { case transfers, feeds }

/// Which entries of the feeds are shown.
public enum FeedFilter: String, CaseIterable, Sendable {
    case all, new, added

    public func matches(_ item: FeedItem) -> Bool {
        switch self {
        case .all: true
        case .new: !item.isRead && !item.isAdded
        case .added: item.isAdded
        }
    }
}

/// Which torrents the list shows, as the web interface's filters (src/lib/state.ts).
public enum Filter: String, CaseIterable, Sendable {
    case all, downloading, seeding, completed, paused, error

    public func matches(_ t: TorrentSummary) -> Bool {
        // One that has everything and waits its turn to seed: complete, and no download.
        let waitsToSeed = t.state == .queued && t.totalBytes > 0 && t.progressBytes >= t.totalBytes
        return switch self {
        case .all: true
        // Those waiting their turn are downloads too: they start by themselves.
        case .downloading: t.state == .downloading || t.state == .checking || (t.state == .queued && !waitsToSeed)
        // "Completed" is about the data, not the activity: a seeding torrent is complete too.
        case .completed: t.state == .completed || t.state == .seeding || waitsToSeed
        case .seeding: t.state == .seeding
        case .paused: t.state == .paused
        case .error: t.state == .error
        }
    }
}

/// The session's speeds a second apart, for the session bar's graph.
public struct SpeedSample: Sendable, Hashable {
    public var down: UInt64
    public var up: UInt64
}

/// What the window shows and does: the list, the torrent in the inspector, the add sheet, the
/// limits. Asks the engine for the list every second, and for the inspector's torrent with it.
@MainActor
@Observable
public final class AppModel {
    public let backend: any Backend
    /// The interface's words: every view reads them here, so a language chosen in the settings
    /// redraws the windows in it at once.
    public private(set) var strings: Strings

    public private(set) var snapshot: Snapshot?
    public var filter: Filter = .all
    /// The category the list is narrowed to; nil for any.
    public var category: String?
    /// The tag the list is narrowed to; nil for any.
    public var tag: String?
    /// The categories being renamed: a snapshot may have the new name before the rename has
    /// answered, and the list stays narrowed to the old one until it does.
    private var renaming: Set<String> = []
    public var search = ""
    /// The column the list is sorted by; nil for the queue's own order. Kept for the next launch.
    public var sort: SortKey? = UserDefaults.standard.string(forKey: "sortKey").flatMap(SortKey.init) {
        didSet { UserDefaults.standard.set(sort?.rawValue, forKey: "sortKey") }
    }
    public var descending = UserDefaults.standard.object(forKey: "sortDescending") == nil || UserDefaults.standard.bool(forKey: "sortDescending") {
        didSet { UserDefaults.standard.set(descending, forKey: "sortDescending") }
    }
    public var selection: Set<String> = []
    /// The torrent the inspector shows: the one last picked.
    public var focus: String? {
        didSet { if focus != oldValue { details = nil; refreshDetails() } }
    }
    public private(set) var details: TorrentDetails?
    public private(set) var history: [SpeedSample] = []
    /// The add sheet, while it is open. When it goes, the next torrent the system handed over
    /// meanwhile is shown.
    public var adding: AddFlow? {
        didSet {
            if adding == nil, let back = suspendedRule {
                suspendedRule = nil
                // Once the add sheet has gone.
                Task { @MainActor in
                    try? await Task.sleep(for: .milliseconds(350))
                    self.rule = back
                }
                return
            }
            if adding == nil, !incoming.isEmpty {
                let next = incoming.removeFirst()
                Task { @MainActor in self.add(next) }
            }
        }
    }
    /// Torrents the system handed over while the add sheet was busy with another: one at a time.
    public private(set) var incoming: [Source] = []
    /// The sheet that makes a torrent, while it is open.
    public var creating: CreateFlow?
    /// The limits' popover is open.
    public var limitsOpen = false
    /// The popover of the categories and the tags, over the list.
    public var categoriesOpen = false
    /// Torrents asked to be removed: the confirmation is open.
    public var removing: [String]?
    /// One line about something that happened or went wrong; it goes by itself.
    public private(set) var toast: String?
    public private(set) var settings: Settings?

    /// The screen the window shows.
    public var screen: Screen = .transfers
    /// The feeds, their entries and the rules, as last asked.
    public internal(set) var feeds: FeedsView?
    /// The feed whose entries are shown; nil for all of them.
    public var feedURL: String?
    public var feedFilter: FeedFilter = .all
    public var feedSearch = ""
    /// The rule being made or changed, while its sheet is open. Torrents handed over while it
    /// was put away for an add sheet are shown once it closes.
    public var rule: RuleEditor? {
        didSet {
            if rule == nil, adding == nil, suspendedRule == nil, !incoming.isEmpty {
                let next = incoming.removeFirst()
                Task { @MainActor in self.add(next) }
            }
        }
    }
    /// The files chosen in a torrent's card that the engine has not answered with yet.
    var fileChoice: [String: Set<Int>] = [:]
    /// How many file choices of each torrent are on their way to the engine.
    var fileWrites: [String: Int] = [:]
    /// File choices go to the engine one after another.
    var fileQueue: Task<Void, Never>?
    /// The rule's sheet, put away while the add sheet takes one of its matches; back after.
    var suspendedRule: RuleEditor?
    /// A move that found files of the torrent's names where it was to go: asked about.
    public var pendingMove: PendingMove?
    /// The unread count the feeds were last asked at.
    var feedsSeenUnread = -1

    private var polling: Task<Void, Never>?
    private var toastTask: Task<Void, Never>?
    private var ticks = 0

    public init(backend: any Backend, strings: Strings) {
        self.backend = backend
        self.strings = strings
    }

    // MARK: Asking the engine

    public func start() {
        guard polling == nil else { return }
        polling = Task { [weak self] in
            while !Task.isCancelled {
                await self?.refresh()
                try? await Task.sleep(for: .seconds(1))
            }
        }
        Task { await loadSettings() }
    }

    public func refresh() async {
        do {
            let snap: Snapshot = try await backend.call("snapshot")
            // Set only when it differs: every view that reads it is drawn again when it is set,
            // even to the same.
            if snap != snapshot { snapshot = snap }
            // A category or a tag that is no more narrows nothing.
            if let c = category, !renaming.contains(c), !snap.categories.contains(where: { $0.name == c }) { category = nil }
            if let t = tag, !snap.torrents.contains(where: { $0.tags.contains(t) }) { tag = nil }
            var last = history
            last.append(SpeedSample(down: snap.session.downloadSpeed, up: snap.session.uploadSpeed))
            if last.count > 60 { last.removeFirst(last.count - 60) }
            // A minute of nothing stays the same minute: the graph is not drawn again for it.
            if last != history { history = last }
            // The first torrent, when nothing is picked yet, so the inspector is never empty
            // while there is something to show.
            if focus == nil || !snap.torrents.contains(where: { $0.id == focus }) {
                focus = visible.first?.id
                if let focus { selection = [focus] }
            }
        } catch {
            say(error)
        }
        await loadDetails()
        // The feeds: while they are shown, at every round; otherwise when what is unread
        // changes, and now and then for what else may have (as the web interface does).
        let unread = snapshot?.feedsUnread ?? 0
        if screen == .feeds || rule != nil || feeds == nil || unread != feedsSeenUnread || ticks % 10 == 0 {
            feedsSeenUnread = unread
            await loadFeeds()
        }
        ticks += 1
        // Each thing the engine did by itself is told: several at once in one line each.
        if ticks % 3 == 0, let notices: [Notice] = try? await backend.call("take_notices"), !notices.isEmpty {
            say(notices.map { $0.text(strings) }.joined(separator: "\n"), for: notices.count > 1 ? 10 : 5)
        }
    }

    private func refreshDetails() {
        Task { await loadDetails() }
    }

    private func loadDetails() async {
        guard let id = focus else {
            details = nil
            return
        }
        struct A: Encodable { let id: String }
        if let d: TorrentDetails = try? await backend.call("details", A(id: id)), d.summary.id == focus {
            if d != details { details = d }
            showChoice(id)
        }
    }

    public func loadSettings() async {
        if let view: SettingsView = try? await backend.call("get_settings") {
            if settings != view.settings { settings = view.settings }
            restartPending = view.restartPending
        }
    }

    /// Settings saved since the start that hold only once the app is started again.
    public private(set) var restartPending = false

    // MARK: The list

    public var torrents: [TorrentSummary] { snapshot?.torrents ?? [] }

    /// The rows the list shows: of the filter, the category, the tag and the search, in the
    /// order sorted by (the queue's, if none).
    public var visible: [TorrentSummary] {
        let words = search.split(separator: " ").map { $0.lowercased() }
        let rows = torrents.filter { t in
            filter.matches(t)
                && (category == nil || t.category == category)
                && (tag == nil || t.tags.contains(tag!))
                && words.allSatisfy { t.name.lowercased().contains($0) }
        }
        guard let sort else { return rows }
        return sort.sorted(rows, descending: descending, locale: strings.locale)
    }

    /// The tags the torrents have, each once, in the language's order: a tag is there for as
    /// long as a torrent has it.
    public var tags: [String] {
        let locale = Locale(identifier: strings.locale)
        return Set(torrents.flatMap(\.tags)).sorted { $0.compare($1, options: [.caseInsensitive, .numeric], locale: locale) == .orderedAscending }
    }

    /// A column's name clicked: sorted by it; clicked again, the other way round; a third time,
    /// the queue's order back. Numbers start with the biggest, names and time left with the least.
    public func sortBy(_ key: SortKey) {
        if sort != key {
            sort = key
            descending = key.biggestFirst
        } else if descending == key.biggestFirst {
            descending.toggle()
        } else {
            sort = nil
        }
    }

    public func count(_ f: Filter) -> Int { torrents.filter(f.matches).count }

    public var focused: TorrentSummary? { torrents.first { $0.id == focus } }

    public var chosen: [TorrentSummary] { torrents.filter { selection.contains($0.id) } }

    /// The torrents picked that the list shows now.
    public var chosenInSight: [TorrentSummary] { visible.filter { selection.contains($0.id) } }

    public func pick(_ id: String, extend: Bool = false, range: Bool = false) {
        if range, let anchor = focus, let a = visible.firstIndex(where: { $0.id == anchor }), let b = visible.firstIndex(where: { $0.id == id }) {
            selection.formUnion(visible[min(a, b)...max(a, b)].map(\.id))
        } else if extend {
            if selection.contains(id) { selection.remove(id) } else { selection.insert(id) }
        } else {
            selection = [id]
        }
        focus = id
    }

    // MARK: What can be done to torrents

    struct Ids: Encodable { let ids: [String] }

    public func pause(_ ids: [String]) { run { try await self.backend.send("pause", Ids(ids: ids)) } }
    public func resume(_ ids: [String]) { run { try await self.backend.send("resume", Ids(ids: ids)) } }
    public func recheck(_ ids: [String]) { run { try await self.backend.send("recheck", Ids(ids: ids)) } }

    public func remove(_ ids: [String], deleteFiles: Bool) {
        struct A: Encodable { let ids: [String]; let deleteFiles: Bool }
        removing = nil
        run { try await self.backend.send("remove", A(ids: ids, deleteFiles: deleteFiles)) }
    }

    public func setPriority(_ ids: [String], _ p: Priority) {
        struct A: Encodable { let ids: [String]; let priority: Priority }
        run { try await self.backend.send("set_priority", A(ids: ids, priority: p)) }
    }

    public func setInOrder(_ ids: [String], _ on: Bool) {
        struct A: Encodable { let ids: [String]; let inOrder: Bool }
        run { try await self.backend.send("set_in_order", A(ids: ids, inOrder: on)) }
    }

    /// Whether torrents that have everything show it to their peers a piece at a time.
    public func setSuperSeed(_ ids: [String], _ on: Bool) {
        struct A: Encodable { let ids: [String]; let on: Bool }
        run { try await self.backend.send("set_super_seed", A(ids: ids, on: on)) }
    }

    public func setCategory(_ ids: [String], _ name: String?) {
        struct A: Encodable { let ids: [String]; let category: String? }
        run { try await self.backend.send("set_category", A(ids: ids, category: name)) }
    }

    // MARK: Categories

    /// A new category (one of the name there already keeps its folder), or one given another
    /// name; the list stays narrowed to it if it was.
    public func nameCategory(_ old: String?, _ typed: String, then: (@MainActor (String) -> Void)? = nil) {
        let name = typed.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty, name != old else { return }
        struct Save: Encodable { let name: String; let folder: String? }
        struct Rename: Encodable { let from: String; let to: String }
        run {
            if let old {
                self.renaming.insert(old)
                defer { self.renaming.remove(old) }
                try await self.backend.send("rename_category", Rename(from: old, to: name))
                if self.category == old { self.category = name }
            } else {
                let folder = self.snapshot?.categories.first { $0.name == name }?.folder
                try await self.backend.send("save_category", Save(name: name, folder: folder))
            }
            // Only once the engine has it: a name it turns down is chosen nowhere.
            then?(name)
        }
    }

    /// Where new torrents of the category are saved; nil for with the other downloads.
    public func setCategoryFolder(_ name: String, _ folder: String?) {
        struct A: Encodable { let name: String; let folder: String? }
        run { try await self.backend.send("save_category", A(name: name, folder: folder)) }
    }

    /// The torrents in it are then in none, and otherwise as they were.
    public func removeCategory(_ name: String) {
        struct A: Encodable { let name: String }
        run { try await self.backend.send("remove_category", A(name: name)) }
    }

    /// A file's priority, or (`nil`) the file left out of the download. Each change is made
    /// from the files chosen with the changes before it (not from the last answer of the
    /// engine, which may not have them yet), shown at once, and sent after the one before.
    public func setFile(_ id: String, _ file: FileEntry, priority: Priority?) {
        guard let d = details, d.summary.id == id else { return }
        let before = fileChoice[id] ?? Set(d.files.filter(\.included).map(\.index))
        var after = before
        if priority == nil { after.remove(file.index) } else { after.insert(file.index) }
        if after != before {
            fileChoice[id] = after
            showChoice(id)
        }
        fileWrites[id, default: 0] += 1
        let previous = fileQueue
        fileQueue = Task {
            defer { self.fileWrites[id, default: 1] -= 1 }
            await previous?.value
            do {
                if after != before {
                    struct F: Encodable { let id: String; let files: [Int] }
                    try await self.backend.send("set_files", F(id: id, files: after.sorted()))
                }
                if let priority {
                    struct P: Encodable { let id: String; let files: [Int]; let priority: Priority }
                    try await self.backend.send("set_file_priority", P(id: id, files: [file.index], priority: priority))
                }
            } catch {
                fileChoice[id] = nil
                say(error)
            }
            await refresh()
        }
    }

    /// The details as the files chosen here have them, until the engine's say the same.
    func showChoice(_ id: String) {
        guard var d = details, d.summary.id == id, let want = fileChoice[id] else { return }
        // Let go only once every write queued for it is done and the engine says the same.
        if fileWrites[id, default: 0] == 0, Set(d.files.filter(\.included).map(\.index)) == want {
            fileChoice[id] = nil
            return
        }
        for i in d.files.indices { d.files[i].included = want.contains(d.files[i].index) }
        details = d
    }

    // MARK: Limits

    public func setAltLimits(_ second: Bool) {
        struct A: Encodable { let second: Bool }
        run { try await self.backend.send("set_alt_limits", A(second: second)) }
    }

    /// The language chosen in the settings (a code of `Strings.languages`); nil for the
    /// system's.
    public var language: String? {
        UserDefaults.standard.string(forKey: Self.languageKey)
    }

    /// Speaks `code` from now on, and at the next start; nil for the system's language.
    public func setLanguage(_ code: String?) {
        if let code {
            UserDefaults.standard.set(code, forKey: Self.languageKey)
        } else {
            UserDefaults.standard.removeObject(forKey: Self.languageKey)
        }
        strings = strings.speaking(code)
    }

    static let languageKey = "language"

    /// Takes `folder` off the folders saved into of late (the add sheet's list); nil: all of
    /// them. The engine keeps that list itself, so it is not among the settings saved.
    public func forgetFolders(_ folder: String?) {
        settings?.recentFolders.removeAll { folder == nil || $0 == folder }
        struct A: Encodable { let folder: String? }
        changeSettings { try await self.backend.send("forget_folders", A(folder: folder)) }
    }

    /// The settings with a change made: the limits of a set, the schedule. Only what the
    /// change made different is said to the engine, which leaves the rest as it has it; what
    /// is shown after is what the engine then has, not what was asked.
    public func change(_ edit: @escaping (inout Settings) -> Void) {
        guard let before = settings else { return }
        var s = before
        edit(&s)
        guard let said = try? s.changed(from: before), !said.isEmpty,
              let args = try? JSONSerialization.data(withJSONObject: ["settings": said]) else { return }
        settings = s
        changeSettings {
            let answer = try await self.backend.invoke("update_settings", argsJSON: args)
            self.restartPending = (try? Wire.decoder().decode(Bool.self, from: answer)) ?? self.restartPending
        }
    }

    /// The last change of the settings sent, which the next one waits for.
    private var settingsChange: Task<Void, Never>?
    /// Changes of the settings made here that the engine has not answered yet.
    private var unsaved = 0

    /// Sends a change of the settings after the ones before it. The engine applies a change to
    /// the settings it holds and writes them whole, so two at once could undo one another (or
    /// trip over the file being replaced); a change it refuses puts back what it has. The
    /// settings are read back once the last of them is answered, and not between two, where
    /// it would undo the later for a moment.
    private func changeSettings(_ work: @escaping @MainActor () async throws -> Void) {
        let before = settingsChange
        unsaved += 1
        settingsChange = Task {
            await before?.value
            do {
                try await work()
                await refresh()
            } catch {
                say(error)
            }
            unsaved -= 1
            if unsaved == 0 { await loadSettings() }
        }
    }

    /// Keeps addresses out by hand from now (an address, a range or a network each), or lets
    /// those kept out so in again. What the engine said against it, if it would not: an
    /// address that is none.
    public func keepOut(_ addresses: [String], letIn: Bool = false) async -> String? {
        let list = addresses.map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
        guard !list.isEmpty else { return nil }
        var refused: String?
        do {
            try await backend.send(letIn ? "unban" : "ban", ["addresses": list])
        } catch {
            refused = (error as? EngineError)?.message ?? error.localizedDescription
        }
        // Those kept out are among the settings, and come back with them.
        await settingsChange?.value
        await loadSettings()
        await refresh()
        return refused
    }

    /// Reads the list of addresses to keep out again from its file, for one that was replaced
    /// by a newer. What it came to is in the next snapshot.
    public func readIpFilterAgain() {
        run { try await self.backend.send("read_ip_filter_again") }
    }

    // MARK: Files and players

    public func reveal(_ id: String, path: String = "") {
        struct A: Encodable { let id: String; let path: String }
        Task {
            do {
                let place: String = try await backend.call("place_of", A(id: id, path: path))
                var url = URL(filePath: place)
                while !FileManager.default.fileExists(atPath: url.path(percentEncoded: false)) && url.pathComponents.count > 1 {
                    url.deleteLastPathComponent()
                }
                NSWorkspace.shared.activateFileViewerSelecting([url])
            } catch {
                say(error)
            }
        }
    }

    /// Starts BitSpring Video (or the player the settings name) on a file while it downloads.
    public func play(_ id: String, file: Int) {
        struct A: Encodable { let id: String; let file: Int }
        struct S: Encodable { let ids: [String] }
        Task {
            do {
                try await backend.send("start_now", S(ids: [id]))
                let address: String = try await backend.call("stream_url", A(id: id, file: file))
                try Player.start(address: address, chosen: settings?.videoPlayer)
            } catch {
                say(error)
            }
        }
    }

    // MARK: Adding

    /// Opens the add sheet on a link or a file (from the sheet itself, Finder, a browser).
    public func add(_ source: Source) {
        let flow = AddFlow(model: self, source: source)
        adding = flow
        flow.look()
        Task { await loadSettings() }
    }

    /// What the system handed over (a magnet link from a browser, a .torrent file from Finder):
    /// a stranger's link loses the trackers and web seeds it may not make this machine ask
    /// (the engine's outside.rs, as the Tauri app does), and waits its turn while the add sheet
    /// shows another.
    public func receive(_ source: Source) {
        Task {
            var source = source
            if case .link(let link) = source {
                struct A: Encodable { let link: String }
                guard let kept: String = try? await backend.call("outside_link", A(link: link)) else { return }
                source = .link(kept)
            }
            if adding == nil {
                add(source)
            } else {
                incoming.append(source)
            }
        }
    }

    // MARK: Words for the user

    public func say(_ text: String, for seconds: Double = 5) {
        toast = text
        toastTask?.cancel()
        toastTask = Task {
            try? await Task.sleep(for: .seconds(seconds))
            if !Task.isCancelled { toast = nil }
        }
    }

    public func say(_ error: any Error) {
        say((error as? EngineError)?.message ?? error.localizedDescription)
    }

    func run(_ work: @escaping @MainActor () async throws -> Void) {
        Task {
            do {
                try await work()
                await refresh()
            } catch {
                say(error)
            }
        }
    }
}

/// Something the engine did by itself.
public struct Notice: Decodable, Sendable {
    public var kind: String
    public var file: String?
    public var name: String?
    public var why: String?
    public var rule: String?
    public var title: String?

    func text(_ s: Strings) -> String {
        switch kind {
        case "watch_added": s.t("watch.added", ["name": name ?? ""])
        case "watch_failed": s.t("watch.failed", ["file": file ?? "", "why": why ?? ""])
        case "feed_added": s.t("rules.added", ["rule": rule ?? "", "title": title ?? ""])
        default: s.t("rules.failed", ["rule": rule ?? "", "title": title ?? "", "why": why ?? ""])
        }
    }
}
