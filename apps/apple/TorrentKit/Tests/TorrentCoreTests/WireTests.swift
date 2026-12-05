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
