import Foundation
import Testing
@testable import TorrentCore

/// The Settings window's changes, as its model makes them, in the real engine's settings.json:
/// a watched folder with a category, recent folders forgotten one and all. It starts the engine
/// (once per process), so it runs only when asked: `BST_ENGINE_STATE=<an empty folder> swift
/// test`; the folder gets a settings.json with peers off and two recent folders to forget.
@MainActor
@Test(.enabled(if: ProcessInfo.processInfo.environment["BST_ENGINE_STATE"] != nil))
func theWindowsChangesReachTheEngine() async throws {
    let state = URL(filePath: ProcessInfo.processInfo.environment["BST_ENGINE_STATE"]!)
    let downloads = state.appending(path: "downloads")
    let watched = state.appending(path: "watched")
    for d in [downloads, watched] { try FileManager.default.createDirectory(at: d, withIntermediateDirectories: true) }
    let file = state.appending(path: "settings.json")
    let seed: [String: Any] = [
        "download_folder": downloads.path(percentEncoded: false), "dht": false, "upnp": false, "local_discovery": false,
        "recent_folders": ["/Volumes/Media/Films", "/Volumes/Big/Music"],
    ]
    try JSONSerialization.data(withJSONObject: seed).write(to: file)

    let engine = try RustBackend.start(state: state, downloads: downloads)
    let model = AppModel(backend: engine, strings: Strings(folder: nil))
    await model.loadSettings()
    #expect(model.settings?.recentFolders == ["/Volumes/Media/Films", "/Volumes/Big/Music"])

    model.change { $0.watch.append(WatchFolder(folder: watched.path(percentEncoded: false), category: nil)) }
    model.change { $0.watch[0].category = "Films" }
    model.forgetFolders("/Volumes/Media/Films")

    struct Saved: Decodable { let watch: [WatchFolder]; let recentFolders: [String] }
    func saved() throws -> Saved { try Wire.decoder().decode(Saved.self, from: Data(contentsOf: file)) }
    func settle(_ done: (Saved) -> Bool) async throws -> Saved {
        for _ in 0..<50 {
            if let s = try? saved(), done(s) { return s }
            try await Task.sleep(for: .milliseconds(100))
        }
        return try saved()
    }

    var s = try await settle { $0.recentFolders == ["/Volumes/Big/Music"] && $0.watch.first?.category == "Films" }
    #expect(s.watch == [WatchFolder(folder: watched.path(percentEncoded: false), category: "Films")])
    #expect(s.recentFolders == ["/Volumes/Big/Music"])

    model.forgetFolders(nil)
    model.change { $0.watch.removeAll() }
    s = try await settle { $0.recentFolders.isEmpty && $0.watch.isEmpty }
    #expect(s.recentFolders.isEmpty)
    #expect(s.watch.isEmpty)
    #expect(model.toast == nil)
    #expect(model.settings?.recentFolders.isEmpty == true)

    // The categories, as the popover over the list makes, names, places and removes them.
    func categories(_ done: ([TorrentCore.Category]) -> Bool) async -> [TorrentCore.Category] {
        for _ in 0..<50 {
            await model.refresh()
            if let c = model.snapshot?.categories, done(c) { return c }
            try? await Task.sleep(for: .milliseconds(100))
        }
        return model.snapshot?.categories ?? []
    }
    model.nameCategory(nil, "  Films  ")
    let made = await categories { !$0.isEmpty }
    #expect(made.map(\.name) == ["Films"])
    model.setCategoryFolder("Films", "/Volumes/Media/Films")
    let placed = await categories { $0.first?.folder != nil }
    #expect(placed.first?.folder == "/Volumes/Media/Films")
    model.category = "Films"
    model.nameCategory("Films", "Cinema")
    // Renamed, it keeps its folder, and the list stays narrowed to it.
    // (Waited for till the rename has answered too: a snapshot may show it before.)
    let renamed = await categories { $0.first?.name == "Cinema" && model.category == "Cinema" }
    #expect(renamed == [TorrentCore.Category(name: "Cinema", folder: "/Volumes/Media/Films")])
    #expect(model.category == "Cinema")
    model.removeCategory("Cinema")
    let gone = await categories { $0.isEmpty }
    #expect(gone.isEmpty)
    #expect(model.category == nil)
    #expect(model.toast == nil)
    // A name the engine turns down is chosen nowhere, and the toast says why.
    model.nameCategory(nil, "Films, Series") { model.category = $0 }
    for _ in 0..<50 where model.toast == nil { try? await Task.sleep(for: .milliseconds(100)) }
    #expect(model.toast?.contains("commas") == true)
    #expect(model.category == nil)
    for _ in 0..<80 where model.toast != nil { try? await Task.sleep(for: .milliseconds(100)) }

    // What the engine learned of late, each said from the window, and read back from the
    // engine as it then has it.
    func has(_ done: (TorrentCore.Settings) -> Bool) async throws -> TorrentCore.Settings {
        for _ in 0..<50 {
            let view: SettingsView = try await engine.call("get_settings")
            if done(view.settings), model.settings == view.settings { return view.settings }
            try await Task.sleep(for: .milliseconds(100))
        }
        return try await engine.call("get_settings", as: SettingsView.self).settings
    }
    model.change { $0.encryption = "required" }
    model.change { $0.anonymous = true }
    model.change { $0.connections = 300; $0.uploadSlots = 6 }
    model.change { $0.activeUploads = 3; $0.activeTorrents = 8 }
    model.change { $0.slow = Slow(download: 4096, upload: 1024, secs: 30) }
    model.change { $0.seedIdleMinutes = 45; $0.seededThen = "remove_with_files" }
    model.change { $0.preallocate = true }
    model.change { $0.uploadSlotsAll = 20; $0.dscp = 8 }
    model.change { $0.markUnfinished = true }
    model.change { $0.proxyTrackers = "direct" }
    model.change { $0.proxyTrackers = "socks5h://name:word@127.0.0.1:1080" }
    model.change { $0.trackersForNew = ["udp://one.example:6969/announce", "", "http://two.example/announce"] }
    model.change { $0.skippedNames = ["*.lnk", "Thumbs.db"] }
    var now = try await has { $0.preallocate && $0.skippedNames.count == 2 }
    #expect(model.settings == now)
    #expect(now.encryption == "required")
    #expect(now.anonymous)
    #expect(now.connections == 300)
    #expect(now.uploadSlots == 6)
    #expect(now.activeUploads == 3)
    #expect(now.activeTorrents == 8)
    #expect(now.slow == Slow(download: 4096, upload: 1024, secs: 30))
    #expect(now.seedIdleMinutes == 45)
    #expect(now.seededThen == "remove_with_files")
    #expect(now.preallocate)
    #expect(now.uploadSlotsAll == 20)
    #expect(now.markUnfinished)
    #expect(now.proxyTrackers == "socks5h://name:word@127.0.0.1:1080")
    #expect(now.dscp == 8)
    #expect(now.trackersForNew == ["udp://one.example:6969/announce", "", "http://two.example/announce"])
    #expect(now.skippedNames == ["*.lnk", "Thumbs.db"])
    // Some of those wait for the engine to be started again, and it says so.
    #expect(model.restartPending)
    // What was not spoken of is as it was.
    #expect(!now.dht)
    #expect(now.downloadFolder == downloads.path(percentEncoded: false))

    // Addresses kept out by hand, and one that is none.
    func keptOut(_ done: (SessionSummary) -> Bool) async -> SessionSummary? {
        for _ in 0..<50 {
            await model.refresh()
            if let s = model.snapshot?.session, done(s) { return s }
            try? await Task.sleep(for: .milliseconds(100))
        }
        return model.snapshot?.session
    }
    #expect(await model.keepOut(["10.1.0.0/16", "192.0.2.7"]) == nil)
    #expect(model.settings?.banned.count == 2)
    #expect(await keptOut { $0.keptOut == 2 }?.keptOut == 2)
    #expect(await model.keepOut(["192.0.2.7"], letIn: true) == nil)
    #expect(model.settings?.banned.count == 1)
    let refused = await model.keepOut(["198.51.100.1", "not an address"])
    #expect(refused?.contains("not an address") == true)
    #expect(model.settings?.banned.count == 1)

    // A list of them somebody else keeps: read, read again when replaced, and missed.
    let list = state.appending(path: "those.p2p")
    try Data("Somebody:198.51.100.0-198.51.100.255\n203.0.113.0/24\nnobody at all\n".utf8).write(to: list)
    model.change { $0.ipFilter = list.path(percentEncoded: false) }
    var out = await keptOut { $0.keptOut == 3 }
    #expect(out?.keptOut == 3)
    #expect(out?.ipFilterFailed == nil)
    #expect(out?.ipFilterLinesUnread == 1)
    try Data("198.51.100.0/24\n".utf8).write(to: list)
    model.readIpFilterAgain()
    out = await keptOut { $0.keptOut == 2 }
    #expect(out?.keptOut == 2)
    #expect((out?.ipFilterLinesUnread ?? 0) == 0)
    model.change { $0.ipFilter = state.appending(path: "no-such-list.p2p").path(percentEncoded: false) }
    out = await keptOut { $0.ipFilterFailed != nil }
    #expect(out?.ipFilterFailed != nil)
    #expect(out?.keptOut == 1)

    // And all of it put back, a thing set to nothing among it.
    #expect(await model.keepOut(["10.1.0.0/16"], letIn: true) == nil)
    model.change { $0.ipFilter = nil; $0.slow = nil; $0.encryption = "preferred"; $0.seededThen = "stop"; $0.seedIdleMinutes = nil }
    model.change { $0.uploadSlotsAll = nil; $0.dscp = nil; $0.trackersForNew = []; $0.skippedNames = []; $0.markUnfinished = false; $0.proxyTrackers = nil }
    now = try await has { $0.ipFilter == nil && $0.slow == nil && $0.seededThen == "stop" && $0.skippedNames.isEmpty }
    #expect(now.uploadSlotsAll == nil)
    #expect(!now.markUnfinished)
    #expect(now.proxyTrackers == nil)
    #expect(now.dscp == nil)
    #expect(now.trackersForNew.isEmpty)
    #expect(now.ipFilter == nil)
    #expect(now.slow == nil)
    #expect(now.encryption == "preferred")
    #expect(now.seededThen == "stop")
    #expect(now.seedIdleMinutes == nil)
    #expect(now.banned.isEmpty)
    #expect(await keptOut { $0.keptOut == 0 && $0.ipFilterFailed == nil }?.keptOut == 0)
    #expect(model.toast == nil)
}
