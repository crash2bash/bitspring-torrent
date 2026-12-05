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
}
