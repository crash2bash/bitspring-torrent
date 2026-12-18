import Foundation
import Testing
@testable import TorrentCore

/// The stand-in engine, and all that was said to it of the settings, word for word.
private final class Listening: Backend, @unchecked Sendable {
    let demo = DemoBackend()
    private let lock = NSLock()
    private var heard: [Data] = []

    /// What each change of the settings named, in the order they came.
    var said: [NSDictionary] {
        lock.withLock { heard }.compactMap { ((try? JSONSerialization.jsonObject(with: $0)) as? [String: Any])?["settings"] as? NSDictionary }
    }

    func invoke(_ command: String, argsJSON: Data) async throws -> Data {
        if command == "update_settings" { lock.withLock { heard.append(argsJSON) } }
        return try await demo.invoke(command, argsJSON: argsJSON)
    }

    func shutdown() {}
}

/// A change of the settings says to the engine what it changed and no more, a thing set to
/// nothing among it, and what is shown after is what the engine has.
@MainActor
@Test func aChangeOfTheSettingsSaysWhatChangedAndNoMore() async throws {
    let engine = Listening()
    let model = AppModel(backend: engine, strings: Strings(folder: nil))
    await model.loadSettings()
    let before = try #require(model.settings)
    #expect(try before.changed(from: before).isEmpty)

    func settle(_ count: Int) async {
        for _ in 0..<100 where engine.said.count < count { try? await Task.sleep(for: .milliseconds(20)) }
        // The answer is read back a moment after it is heard.
        try? await Task.sleep(for: .milliseconds(100))
    }

    model.change { $0.seededThen = "remove_with_files" }
    model.change { $0.encryption = "required"; $0.ipFilter = "/tmp/those.p2p" }
    model.change { $0.slow = Slow(download: 4096, upload: 1024, secs: 30) }
    // Nothing changed: nothing said.
    model.change { $0.anonymous = before.anonymous }
    await settle(3)
    #expect(engine.said == [
        ["seeded_then": "remove_with_files"],
        ["encryption": "required", "ip_filter": "/tmp/those.p2p"],
        ["slow": ["download": 4096, "upload": 1024, "secs": 30]],
    ])
    let view: SettingsView = try await engine.demo.call("get_settings")
    #expect(model.settings == view.settings)
    #expect(view.settings.seededThen == "remove_with_files")
    #expect(view.settings.encryption == "required")
    #expect(view.settings.slow == Slow(download: 4096, upload: 1024, secs: 30))
    // The rest is as it was.
    #expect(view.settings.listenPort == before.listenPort)
    #expect(view.settings.watch == before.watch)

    model.change { $0.ipFilter = nil; $0.slow = nil; $0.activeTorrents = 12 }
    await settle(4)
    #expect(engine.said.last == ["ip_filter": NSNull(), "slow": NSNull(), "active_torrents": 12])
    #expect(model.settings?.ipFilter == nil)
    #expect(model.settings?.slow == nil)
    #expect(model.settings?.activeTorrents == 12)
    #expect(model.toast == nil)
}

/// Addresses are kept out by hand and let in again, and one that is no address is said so
/// and keeps the rest out of the list too; a torrent that has everything shows a piece at a
/// time when told to.
@MainActor
@Test func addressesAreKeptOutByHandAndWhatHasEverythingShowsAPieceAtATime() async throws {
    let engine = Listening()
    let model = AppModel(backend: engine, strings: Strings(folder: nil))
    await model.loadSettings()
    await model.refresh()
    let had = try #require(model.settings?.banned)

    #expect(await model.keepOut([" 10.0.0.0/8 ", "", "192.0.2.7"]) == nil)
    #expect(model.settings?.banned == had + ["10.0.0.0/8", "192.0.2.7"])
    let refused = await model.keepOut(["198.51.100.1", "nonsense"])
    #expect(refused?.contains("nonsense") == true)
    #expect(model.settings?.banned == had + ["10.0.0.0/8", "192.0.2.7"])
    #expect(await model.keepOut(["192.0.2.7"], letIn: true) == nil)
    #expect(model.settings?.banned == had + ["10.0.0.0/8"])
    // Kept out by hand, they are not among what a change of the settings says.
    #expect(engine.said.isEmpty)

    let torrents = try #require(model.snapshot?.torrents)
    let whole = try #require(torrents.first { $0.hasEverything })
    #expect(torrents.contains { !$0.hasEverything })
    #expect(whole.superSeed != true)
    model.setSuperSeed([whole.id], true)
    for _ in 0..<100 where model.snapshot?.torrents.first(where: { $0.id == whole.id })?.superSeed != true {
        try? await Task.sleep(for: .milliseconds(20))
        await model.refresh()
    }
    #expect(model.snapshot?.torrents.first { $0.id == whole.id }?.superSeed == true)
}

/// The settings in the engine's names: each thing it learned of late is written under its
/// name, and read from it.
@Test func whatTheEngineLearnedOfLateGoesInItsNames() async throws {
    let view: SettingsView = try await DemoBackend().call("get_settings")
    var settings = try #require(try JSONSerialization.jsonObject(with: Wire.encoder().encode(view.settings)) as? [String: Any])
    let learned: [String: Any] = [
        "encryption": "off", "anonymous": true, "ip_filter": "/tmp/those.p2p", "banned": ["10.0.0.0/8"],
        "connections": 300, "upload_slots": 6, "active_uploads": 3, "active_torrents": 8,
        "slow": ["download": 2048, "upload": 1024, "secs": 60], "seed_idle_minutes": 45,
        "seeded_then": "super_seed", "preallocate": true,
    ]
    for name in learned.keys { #expect(settings[name] != nil, "\(name) is not written") }
    settings.merge(learned) { _, new in new }
    let new = try Wire.decoder().decode(Settings.self, from: JSONSerialization.data(withJSONObject: settings))
    #expect(new.encryption == "off")
    #expect(new.anonymous)
    #expect(new.ipFilter == "/tmp/those.p2p")
    #expect(new.banned == ["10.0.0.0/8"])
    #expect(new.connections == 300)
    #expect(new.uploadSlots == 6)
    #expect(new.activeUploads == 3)
    #expect(new.activeTorrents == 8)
    #expect(new.slow == Slow(download: 2048, upload: 1024, secs: 60))
    #expect(new.seedIdleMinutes == 45)
    #expect(new.seededThen == "super_seed")
    #expect(new.preallocate)

    // What the snapshot says of those kept out, and of a torrent shown a piece at a time.
    let snapshot: Snapshot = try await DemoBackend().call("snapshot")
    var said = try #require(try JSONSerialization.jsonObject(with: Wire.encoder().encode(snapshot.session)) as? [String: Any])
    said.merge(["kept_out": 3, "ip_filter_failed": "no such file", "ip_filter_lines_unread": 1]) { _, new in new }
    let session = try Wire.decoder().decode(SessionSummary.self, from: JSONSerialization.data(withJSONObject: said))
    #expect(session.keptOut == 3)
    #expect(session.ipFilterFailed == "no such file")
    #expect(session.ipFilterLinesUnread == 1)
}

/// A tracker that was asked how the swarm stands says how many fetched the torrent whole;
/// one that was not says nothing of it.
@Test func aTrackerSaysHowManyFetchedTheTorrentWhole() throws {
    let asked = #"{"url":"udp://tracker.example:6969/announce","tier":0,"status":"working","message":null,"peers":50,"seeders":212,"leechers":38,"downloaded":1540,"last_at":1700000000,"next_in_secs":1560}"#
    let entry = try Wire.decoder().decode(TrackerEntry.self, from: Data(asked.utf8))
    #expect(entry.downloaded == 1540)
    #expect(entry.seeders == 212)
    let silent = #"{"url":"http://tracker.example/announce","tier":1,"status":"waiting","message":null,"peers":null,"seeders":null,"leechers":null,"downloaded":null,"last_at":null,"next_in_secs":0}"#
    #expect(try Wire.decoder().decode(TrackerEntry.self, from: Data(silent.utf8)).downloaded == nil)
}

/// Lines typed one under another are a list; of the tiers of trackers one empty line
/// between two stays, and none at the ends.
@Test func linesTypedOneUnderAnotherAreAList() {
    #expect(Format.lines("  *.lnk \r\n\r\n Thumbs.db\n\n") == ["*.lnk", "Thumbs.db"])
    #expect(Format.lines(" \n \n").isEmpty)
    #expect(Format.lines("\nudp://a.example:1/announce\nhttp://b.example/announce\n\n\n udp://c.example:2/announce \n\n", kept: true)
        == ["udp://a.example:1/announce", "http://b.example/announce", "", "udp://c.example:2/announce"])
}

/// The stand-in, as an engine told to leave pictures out unless they are asked for: the
/// last file of what it shows comes not chosen. What it is told to add is kept.
private final class Picky: Backend, @unchecked Sendable {
    let demo = DemoBackend()
    private let lock = NSLock()
    private var asked: [[Int]?] = []
    /// The files each adding named; nil for one that named none.
    var onlyFiles: [[Int]?] { lock.withLock { asked } }

    func invoke(_ command: String, argsJSON: Data) async throws -> Data {
        let answer = try await demo.invoke(command, argsJSON: argsJSON)
        if command == "add" {
            let options = ((try? JSONSerialization.jsonObject(with: argsJSON)) as? [String: Any])?["options"] as? [String: Any]
            lock.withLock { asked.append(options?["only_files"] as? [Int]) }
        }
        guard command == "preview", var preview = try JSONSerialization.jsonObject(with: answer) as? [String: Any],
              var files = preview["files"] as? [[String: Any]], !files.isEmpty else { return answer }
        files[files.count - 1]["included"] = false
        preview["files"] = files
        return try JSONSerialization.data(withJSONObject: preview)
    }

    func shutdown() {}
}

/// A file the engine leaves out by its name comes unticked in the add sheet, and one that
/// is ticked there is asked for by name: an engine told nothing of the files would leave it
/// out again.
@MainActor
@Test func whatTheEngineLeavesOutComesUntickedAndIsAskedForByNameWhenTicked() async throws {
    let engine = Picky()
    let model = AppModel(backend: engine, strings: Strings(folder: nil))
    await model.refresh()

    func looked() async throws -> (AddFlow, Preview) {
        let flow = AddFlow(model: model, source: .link("magnet:?xt=urn:btih:5e1f1e4a0f2d4c3b8a7e6d5c4b3a291807f6e5d4"))
        flow.look()
        for _ in 0..<100 where !flow.canAdd { try await Task.sleep(for: .milliseconds(20)) }
        return (flow, try #require(flow.preview))
    }
    func added(_ count: Int) async throws {
        for _ in 0..<100 where engine.onlyFiles.count < count { try await Task.sleep(for: .milliseconds(20)) }
    }

    var (flow, preview) = try await looked()
    let last = try #require(preview.files.last?.index)
    let rest = preview.files.map(\.index).filter { $0 != last }
    #expect(flow.chosen == Set(rest))
    flow.commit()
    try await added(1)
    #expect(engine.onlyFiles.last == .some(rest))

    (flow, preview) = try await looked()
    flow.chosen.insert(last)
    flow.commit()
    try await added(2)
    #expect(engine.onlyFiles.last == .some(preview.files.map(\.index).sorted()))
}

/// Trackers are asked as everything else, or from here, or through a proxy of their own;
/// and that one chosen with no address typed yet leaves the setting as it was.
@Test func trackersAreAskedAsAllElseOrFromHereOrThroughAProxyOfTheirOwn() {
    #expect(Format.trackersVia(nil) == "same")
    #expect(Format.trackersVia("  ") == "same")
    #expect(Format.trackersVia(" direct ") == "direct")
    #expect(Format.trackersVia("socks5://127.0.0.1:1080") == "own")

    #expect(Format.proxyTrackers(way: "same", address: "http://proxy.example:8080", was: "direct") == nil)
    #expect(Format.proxyTrackers(way: "direct", address: "", was: nil) == "direct")
    #expect(Format.proxyTrackers(way: "own", address: " http://proxy.example:8080 ", was: "direct") == "http://proxy.example:8080")
    #expect(Format.proxyTrackers(way: "own", address: " ", was: "direct") == "direct")
    #expect(Format.proxyTrackers(way: "own", address: "", was: nil) == nil)
}
