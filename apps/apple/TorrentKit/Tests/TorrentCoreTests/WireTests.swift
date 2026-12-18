import Foundation
import Testing
@testable import TorrentCore

/// The engine's JSON as model.rs writes it, read into the Swift types.
@Test func aSnapshotAsTheEngineWritesIt() throws {
    let json = """
    {"torrents":[{"id":"08ada5a7","order":0,"name":"Sintel","category":"Films","tags":[],"state":"downloading","error":null,
    "progress_bytes":10,"total_bytes":100,"uploaded_bytes":0,"seeded_secs":0,"seeding":{"rule":"own","ratio":2.0,"minutes":null},
    "seed_ratio":2.0,"seed_minutes":null,"seeded_enough":false,"download_speed":1024,"upload_speed":0,"eta_secs":90,
    "peers_connected":3,"peers_seen":9,"output_folder":"/x","priority":"high","download_limit":null,"upload_limit":null,
    "download_share":null,"upload_share":null,"pieces":[255,0],"in_order":true,"check":null,"moving":null}],
    "session":{"download_speed":1024,"upload_speed":0,"downloaded_bytes":0,"uploaded_bytes":0,"peers_connected":3,
    "listen_port":51413,"dht_nodes":12,"download_limit":null,"upload_limit":null,"alt_limits":false,"other_download_limit":null,
    "other_upload_limit":null,"alt_switch_at":null,"active_downloads":null,"own_addresses":[],"peers_passed_over":0,"provider_nat":false},
    "categories":[{"name":"Films","folder":null}],"feeds_unread":0}
    """
    let snap = try Wire.decoder().decode(Snapshot.self, from: Data(json.utf8))
    #expect(snap.torrents[0].seeding == .own(ratio: 2, minutes: nil))
    #expect(snap.torrents[0].etaSecs == 90)
    #expect(snap.torrents[0].priority == .high)
    #expect(snap.session.dhtNodes == 12)
}

/// What the engine says of a torrent that waits: for its disk, or for somebody to ask. An
/// engine that says neither is read as before, and a reason not known yet is no error.
@Test func aTorrentThatWaitsSaysWhatFor() throws {
    func row(state: String, _ more: String) throws -> TorrentSummary {
        let json = """
        {"id":"08ada5a7","order":0,"name":"Sintel","category":null,"tags":[],"state":"\(state)","error":null,
        "progress_bytes":10,"total_bytes":100,"uploaded_bytes":0,"seeded_secs":0,"seeding":{"rule":"common"},
        "seed_ratio":null,"seed_minutes":null,"seeded_enough":false,"download_speed":0,"upload_speed":0,"eta_secs":null,
        "peers_connected":0,"peers_seen":0,"output_folder":"/x","priority":"normal","download_limit":null,"upload_limit":null,
        "download_share":null,"upload_share":null,"pieces":[],"in_order":false,"check":null,"moving":null\(more)}
        """
        return try Wire.decoder().decode(TorrentSummary.self, from: Data(json.utf8))
    }
    let held = try row(state: "downloading", #","away":false,"holdup":{"why":"all_choking","count":4}"#)
    #expect(held.holdup == Holdup(why: "all_choking", count: 4) && !held.isAway)
    let (en, ru) = (Strings(folder: locales, pick: "en"), Strings(folder: locales, pick: "ru"))
    for why in ["no_peers", "nobody_has_it", "all_choking", "peers_silent", "network_away"] {
        #expect(en.has("holdup.\(why)") && ru.t("holdup.\(why)") != en.t("holdup.\(why)"))
    }
    #expect(ru.t("state.away") == "Диск не подключён" && ru.has("away.waits"))
    #expect(ru.has("status.networkAway") && ru.has("status.networkAwayHint") && ru.has("settings.network") && ru.has("settings.networkHint"))
    let away = try row(state: "error", #","away":true,"holdup":null"#)
    #expect(away.isAway && away.holdup == nil && !away.isGone && away.awayKey.words == "state.away")
    // Files gone from a disk that is there are waited for as well, and said as they are.
    let gone = try row(state: "error", #","away":true,"files_gone":true"#)
    #expect(gone.isAway && gone.isGone && gone.awayKey == ("state.gone", "away.gone"))
    #expect(ru.t("state.gone") == "Файлы не найдены" && ru.has("away.gone") && en.has("away.gone"))
    #expect(try !row(state: "paused", #","away":true,"files_gone":true"#).isGone)
    #expect(try !row(state: "paused", #","away":true"#).isAway)
    let before = try row(state: "error", "")
    #expect(!before.isAway && before.holdup == nil)
    #expect(try row(state: "downloading", #","holdup":{"why":"something_new","count":0}"#).holdup?.why == "something_new")
}

@Test func argumentsGoInTheEnginesNames() throws {
    let options = AddOptions(onlyFiles: [0, 2], inOrder: true)
    let json = try #require(String(data: Wire.encoder().encode(options), encoding: .utf8))
    #expect(json.contains("\"only_files\":[0,2]"))
    #expect(json.contains("\"in_order\":true"))
    let source = try #require(String(data: Wire.encoder().encode(Source.previewed("abc")), encoding: .utf8))
    #expect(source.contains("\"kind\":\"previewed\""))
}

@Test func theScheduleHoldsPastMidnight() {
    let s = Schedule(on: true, spans: [Span(days: [true, false, false, false, false, false, false], from: 23 * 60, to: 7 * 60)])
    #expect(s.holds(minuteOfWeek: 23 * 60 + 30))
    #expect(s.holds(minuteOfWeek: 24 * 60 + 6 * 60))
    #expect(!s.holds(minuteOfWeek: 24 * 60 + 8 * 60))
}

@Test func russianCountsTakeTheirForms() {
    #expect(Strings.form(1, locale: "ru") == "one")
    #expect(Strings.form(3, locale: "ru") == "few")
    #expect(Strings.form(11, locale: "ru") == "many")
    #expect(Strings.form(22, locale: "ru") == "few")
}

/// A rule's words read as rss.rs reads them: all words of a group, any group, `*` and `?`.
@Test func ruleWordsReadAsTheEngineDoes() {
    var r = FeedRule.blank
    r.must = "pioneer 1080p | expanse s0?e*"
    r.mustNot = "720p | sample"
    #expect(RuleWords.matches(r, title: "Pioneer One S01E06 1080p"))
    #expect(RuleWords.matches(r, title: "The Expanse S05E03 WEB"))
    #expect(!RuleWords.matches(r, title: "Pioneer One S01E06 720p"))
    #expect(!RuleWords.matches(r, title: "Pioneer One 1080p sample"))
    #expect(!RuleWords.matches(r, title: "Pioneer One S01E06"))
    #expect(RuleWords.episode("Pioneer.One.S1E5.1080p") == "S01E05")
}

/// The shared dictionaries, from this file's place in the repository.
private let locales = URL(filePath: #filePath).deletingLastPathComponent()
    .appending(path: "../../../../desktop/src/lib/locales").standardized

/// A language picked in the settings: the same words in it, from the same dictionaries; nil
/// goes back to the system's.
@Test func wordsSpeakTheLanguagePicked() {
    let ru = Strings(folder: locales, pick: "ru")
    #expect(ru.locale == "ru")
    #expect(ru.t("mac.folders") == "Папки")
    let en = ru.speaking("en")
    #expect(en.locale == "en")
    #expect(en.t("mac.folders") == "Folders")
    #expect(Strings.languages.map(\.code).contains(ru.speaking(nil).locale))
    #expect(Strings.languages.map(\.name).contains(en.systemLanguage))
}

/// Every word the Mac app asks for under `mac.` has a Russian one too.
@Test func russianHasEveryMacWord() throws {
    func keys(_ code: String) throws -> Set<String> {
        let data = try Data(contentsOf: locales.appending(path: "\(code).json"))
        return Set(try JSONDecoder().decode([String: String].self, from: data).keys.filter { $0.hasPrefix("mac.") })
    }
    #expect(try keys("en").subtracting(keys("ru")).isEmpty)
}

/// The stand-in forgets recent folders as the engine does, and keeps them through a save of
/// the settings, which holds another list.
@Test func theDemoForgetsRecentFolders() async throws {
    let demo = DemoBackend()
    var view: SettingsView = try await demo.call("get_settings")
    let first = try #require(view.settings.recentFolders.first)
    struct Forget: Encodable { let folder: String? }
    try await demo.send("forget_folders", Forget(folder: first))
    view = try await demo.call("get_settings")
    #expect(!view.settings.recentFolders.contains(first))
    #expect(!view.settings.recentFolders.isEmpty)
    struct Save: Encodable { let settings: Settings }
    var changed = view.settings
    changed.recentFolders = []
    changed.watch.append(WatchFolder(folder: "/tmp/watched", category: "Films"))
    _ = try await demo.call("update_settings", Save(settings: changed), as: Bool.self)
    view = try await demo.call("get_settings")
    #expect(!view.settings.recentFolders.isEmpty)
    #expect(view.settings.watch.last == WatchFolder(folder: "/tmp/watched", category: "Films"))
    try await demo.send("forget_folders", Forget(folder: nil))
    view = try await demo.call("get_settings")
    #expect(view.settings.recentFolders.isEmpty)
}

/// A change of one hour on the grid leaves a stretch set to the minute elsewhere as it was.
@Test func anHourChangedKeepsTheMinutesElsewhere() {
    let monday = [true, false, false, false, false, false, false]
    let s = Schedule(on: true, spans: [Span(days: monday, from: 9 * 60 + 5, to: 9 * 60 + 20)])
    var grid = s.hourGrid()
    grid[4][10] = true
    let e = s.edited(to: grid)
    #expect(e.holds(minuteOfWeek: 9 * 60 + 10))
    #expect(!e.holds(minuteOfWeek: 9 * 60 + 25))
    #expect(!e.holds(minuteOfWeek: 9 * 60 + 2))
    #expect(e.holds(minuteOfWeek: 4 * 1440 + 10 * 60 + 59))
    #expect(!e.holds(minuteOfWeek: 4 * 1440 + 11 * 60))
}

/// Hours alike on several days stay one stretch, so the engine's 64 hold after an edit.
@Test func theSameHoursOnSeveralDaysStayOneStretch() {
    let weekdays = [true, true, true, true, true, false, false]
    var spans: [Span] = []
    for hour in 0..<10 {
        let from = UInt16(hour * 60 + 5)
        spans.append(Span(days: weekdays, from: from, to: from + 15))
    }
    let s = Schedule(on: true, spans: spans)
    var grid = s.hourGrid()
    grid[6][22] = true
    let e = s.edited(to: grid)
    #expect(e.spans.count == 11)
    #expect(e.holds(minuteOfWeek: 2 * 1440 + 3 * 60 + 10))
}
