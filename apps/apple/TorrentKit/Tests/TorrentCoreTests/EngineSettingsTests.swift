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

    let model = AppModel(backend: try RustBackend.start(state: state, downloads: downloads), strings: Strings(folder: nil))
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
}
