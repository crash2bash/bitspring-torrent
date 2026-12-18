import AppKit
import Foundation
import Observation

/// An entry with the feed it is of.
public struct Entry: Identifiable, Hashable, Sendable {
    public var feed: Feed
    public var item: FeedItem
    public var id: String { feed.url + "\n" + item.id }
}

extension AppModel {
    // MARK: Asking

    public func loadFeeds() async {
        if let view: FeedsView = try? await backend.call("feeds"), view != feeds {
            feeds = view
        }
    }

    /// The feed shown, or nil for all of them.
    public var shownFeed: Feed? { feeds?.feeds.first { $0.url == feedURL } }

    /// The entries shown: of the feed (or all feeds), of the filter and the search, newest first.
    public var entries: [Entry] {
        guard let view = feeds else { return [] }
        let shown = feedURL == nil ? view.feeds : view.feeds.filter { $0.url == feedURL }
        let words = feedSearch.lowercased().split(separator: " ")
        var all = shown.flatMap { f in f.items.map { Entry(feed: f, item: $0) } }
        if feedURL == nil { all.sort { $0.item.when > $1.item.when } }
        return all.filter { e in feedFilter.matches(e.item) && words.allSatisfy { e.item.title.lowercased().contains($0) } }
    }

    public func count(_ f: FeedFilter) -> Int {
        let shown = feedURL == nil ? feeds?.feeds ?? [] : feeds?.feeds.filter { $0.url == feedURL } ?? []
        return shown.reduce(0) { $0 + $1.items.filter(f.matches).count }
    }

    /// The feeds being asked now, of those shown.
    public var feedsChecking: Bool {
        guard let view = feeds else { return false }
        return feedURL.map { view.checking.contains($0) } ?? !view.checking.isEmpty
    }

    /// The rule that would take an entry, by the words alone (for the mark on its row); the
    /// engine decides what is really taken.
    public func rule(for e: Entry) -> FeedRule? {
        feeds?.rules.first { r in
            r.on && !r.regex && !r.must.trimmingCharacters(in: .whitespaces).isEmpty
                && (r.feeds.isEmpty || r.feeds.contains(e.feed.url))
                && RuleWords.matches(r, title: e.item.title)
        }
    }

    // MARK: Feeds

    public func addFeed(_ url: String) {
        let url = url.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !url.isEmpty else { return }
        struct A: Encodable { let url: String }
        feedURL = url
        runFeeds { try await self.backend.send("add_feed", A(url: url)) }
    }

    public func removeFeed(_ url: String) {
        struct A: Encodable { let url: String }
        if feedURL == url { feedURL = nil }
        runFeeds { try await self.backend.send("remove_feed", A(url: url)) }
    }

    /// A name of one's own for a feed, or (nil) its own title back.
    public func renameFeed(_ url: String, _ name: String?) {
        struct A: Encodable { let url: String; let name: String? }
        let name = name?.trimmingCharacters(in: .whitespaces)
        runFeeds { try await self.backend.send("rename_feed", A(url: url, name: name?.isEmpty == true ? nil : name)) }
    }

    /// Asks one feed now, or all of them.
    public func refreshFeeds(_ url: String?) {
        struct A: Encodable { let url: String? }
        Task {
            feeds?.checking = url.map { [$0] } ?? feeds?.feeds.map(\.url) ?? []
            try? await backend.send("refresh_feeds", A(url: url))
            await loadFeeds()
        }
    }

    /// Marks entries read: these of a feed, all of a feed (ids empty), all of all (url nil).
    public func markRead(_ url: String?, _ ids: [String]) {
        struct A: Encodable { let url: String?; let ids: [String] }
        // At once on screen; the engine catches up.
        if var view = feeds {
            for f in view.feeds.indices where url == nil || view.feeds[f].url == url {
                for i in view.feeds[f].items.indices where ids.isEmpty || ids.contains(view.feeds[f].items[i].id) {
                    view.feeds[f].items[i].read = true
                }
            }
            feeds = view
        }
        runFeeds { try await self.backend.send("mark_read", A(url: url, ids: ids)) }
    }

    public func setFeedOptions(every: UInt32? = nil, auto: Bool? = nil) {
        guard let view = feeds else { return }
        struct A: Encodable { let everyMinutes: UInt32; let auto: Bool }
        let a = A(everyMinutes: max(1, every ?? view.everyMinutes), auto: auto ?? view.auto)
        feeds?.everyMinutes = a.everyMinutes
        feeds?.auto = a.auto
        runFeeds { try await self.backend.send("set_feed_options", a) }
    }

    /// Opens the add sheet on an entry's torrent; once added, the entry is marked so.
    public func download(_ e: Entry) {
        guard let link = e.item.torrent else {
            say(strings.t("feeds.nothing"))
            return
        }
        struct A: Encodable { let url: String; let id: String }
        markRead(e.feed.url, [e.item.id])
        add(.link(link))
        adding?.onAdded = { [weak self] _ in
            guard let self else { return }
            Task {
                try? await self.backend.send("feed_item_added", A(url: e.feed.url, id: e.item.id))
                await self.loadFeeds()
            }
        }
    }

    public func copy(_ text: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }

    // MARK: Rules

    public func editRule(_ r: FeedRule?) {
        rule = RuleEditor(model: self, rule: r)
    }

    public func setRule(_ r: FeedRule, on: Bool) {
        var r = r
        r.on = on
        if let i = feeds?.rules.firstIndex(where: { $0.name == r.name }) { feeds?.rules[i].on = on }
        struct A: Encodable { let rule: FeedRule; let was: String? }
        runFeeds { try await self.backend.send("save_rule", A(rule: r, was: r.name)) }
    }

    func runFeeds(_ work: @escaping @MainActor () async throws -> Void) {
        Task {
            do {
                try await work()
            } catch {
                say(error)
            }
            await loadFeeds()
        }
    }
}

extension RuleWords {
    /// The episode a title is of, as rss.rs writes it: "S01E05".
    public static func episode(_ title: String) -> String? {
        guard let m = title.range(of: #"(?i)\bS(\d{1,2})[ ._-]?E(\d{1,3})\b"#, options: .regularExpression) else { return nil }
        let digits = title[m].split(whereSeparator: { !$0.isNumber }).compactMap { Int($0) }
        guard digits.count >= 2 else { return nil }
        return String(format: "S%02dE%02d", digits[0], digits[1])
    }
}

/// The words of a rule as the engine's rss.rs reads them, for the marks on the rows and the
/// chips in the rule's sheet: words apart must all be there; `|` between groups is "or"; `*`
/// stands for anything; letters' case does not matter.
public enum RuleWords {
    /// The groups of words, "or" between them.
    public static func groups(_ text: String) -> [[String]] {
        text.split(separator: "|").map { $0.split(separator: " ").map(String.init) }.filter { !$0.isEmpty }
    }

    public static func has(_ title: String, _ word: String) -> Bool {
        // `*` and `?` stand for any letters, or one; nothing else is special.
        let pattern = NSRegularExpression.escapedPattern(for: word)
            .replacingOccurrences(of: "\\*", with: ".*")
            .replacingOccurrences(of: "\\?", with: ".")
        return title.range(of: pattern, options: [.regularExpression, .caseInsensitive]) != nil
    }

    public static func matches(_ r: FeedRule, title: String) -> Bool {
        let must = groups(r.must), not = groups(r.mustNot)
        let yes = must.isEmpty || must.contains { $0.allSatisfy { has(title, $0) } }
        let no = not.contains { $0.allSatisfy { has(title, $0) } }
        return yes && !no
    }
}

/// A rule being made or changed: the draft, and what it would take now, asked of the engine
/// a moment after each change.
@MainActor
@Observable
public final class RuleEditor: Identifiable {
    public let id = UUID()
    private weak var model: AppModel?
    /// Its name as saved; nil for a new one.
    public let was: String?
    public var draft: FeedRule {
        didSet { if draft != oldValue { askMatches() } }
    }
    public private(set) var matches: [RuleMatch] = []
    public private(set) var matchError: String?
    private let saved: FeedRule?
    private var asking: Task<Void, Never>?

    init(model: AppModel, rule: FeedRule?) {
        self.model = model
        was = rule?.name
        saved = rule
        draft = rule ?? .blank
        askMatches(now: true)
    }

    /// Something changed since it was opened (what the engine keeps by itself aside).
    public var dirty: Bool {
        var a = draft, b = saved ?? .blank
        a.madeAt = 0; b.madeAt = 0; a.episodes = []; b.episodes = []
        return a != b
    }

    public var canSave: Bool { dirty && !draft.name.trimmingCharacters(in: .whitespaces).isEmpty }

    private func askMatches(now: Bool = false) {
        asking?.cancel()
        let rule = draft
        asking = Task {
            if !now { try? await Task.sleep(for: .milliseconds(250)) }
            guard !Task.isCancelled, let model else { return }
            struct A: Encodable { let rule: FeedRule }
            do {
                let found: [RuleMatch] = try await model.backend.call("match_rule", A(rule: rule))
                guard !Task.isCancelled else { return }
                matches = found
                matchError = nil
            } catch {
                guard !Task.isCancelled else { return }
                matches = []
                matchError = (error as? EngineError)?.message ?? error.localizedDescription
            }
        }
    }

    public func save() {
        guard let model, canSave else { return }
        var rule = draft
        rule.name = rule.name.trimmingCharacters(in: .whitespaces)
        rule.folder = rule.folder?.trimmingCharacters(in: .whitespaces).isEmpty == true ? nil : rule.folder
        struct A: Encodable { let rule: FeedRule; let was: String? }
        let was = was
        Task {
            do {
                try await model.backend.send("save_rule", A(rule: rule, was: was))
                model.rule = nil
                await model.loadFeeds()
            } catch {
                model.say(error)
            }
        }
    }

    public func remove() {
        guard let model else { return }
        guard let was else {
            model.rule = nil
            return
        }
        struct A: Encodable { let name: String }
        model.rule = nil
        model.runFeeds { try await model.backend.send("remove_rule", A(name: was)) }
    }

    /// Downloads a match now, through the add sheet.
    public func take(_ m: RuleMatch) {
        guard let model, let feed = model.feeds?.feeds.first(where: { $0.url == m.feed }), let item = feed.items.first(where: { $0.id == m.id }) else { return }
        guard item.torrent != nil else {
            model.say(model.strings.t("feeds.nothing"))
            return
        }
        // The rule as it is being written comes back once the add sheet is done with.
        model.suspendedRule = self
        model.rule = nil
        model.download(Entry(feed: feed, item: item))
    }
}
