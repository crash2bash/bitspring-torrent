import Foundation
import Testing
@testable import TorrentCore

private func row(_ order: Int, _ name: String, down: UInt64 = 0, eta: UInt64? = nil) -> TorrentSummary {
    TorrentSummary(
        id: "\(order)", order: order, name: name, category: nil, tags: [], state: .downloading, error: nil,
        progressBytes: 0, totalBytes: 100, uploadedBytes: 0, seededSecs: 0, seeding: .common, seedRatio: nil,
        seedMinutes: nil, seededEnough: false, downloadSpeed: down, uploadSpeed: 0, etaSecs: eta, peersConnected: 0,
        peersSeen: 0, outputFolder: "/", priority: .normal, downloadLimit: nil, uploadLimit: nil, downloadShare: nil,
        uploadShare: nil, pieces: [], inOrder: false, check: nil, moving: nil
    )
}

/// As lib/state.ts sorts: equal rows keep the queue's order; names as the language reads them,
/// with numbers as numbers; nothing arriving after every real estimate.
@Test func theListSortsAsTheWebInterfaceDoes() {
    let rows = [row(0, "file 10", down: 5, eta: nil), row(1, "File 9", down: 9, eta: 30), row(2, "ёлка", down: 5, eta: 10)]
    #expect(SortKey.name.sorted(rows, descending: false, locale: "en").map(\.name) == ["File 9", "file 10", "ёлка"])
    // Russian puts its own letters first, as Intl.Collator("ru") does.
    #expect(SortKey.name.sorted(rows, descending: false, locale: "ru").map(\.name) == ["ёлка", "File 9", "file 10"])
    // Ties at 5: the one queued first comes first either way the list is turned.
    #expect(SortKey.down.sorted(rows, descending: false, locale: "en").map(\.order) == [0, 2, 1])
    #expect(SortKey.down.sorted(rows, descending: true, locale: "en").map(\.order) == [1, 0, 2])
    #expect(SortKey.eta.sorted(rows, descending: false, locale: "en").map(\.order) == [2, 1, 0])
}

/// A column's name clicked: by it, biggest first (names and time left from the least); again,
/// the other way; a third time, the queue's order back.
@MainActor
@Test func aColumnClickedThreeTimesGivesTheQueuesOrderBack() {
    UserDefaults.standard.removeObject(forKey: "sortKey")
    let model = AppModel(backend: DemoBackend(), strings: Strings(folder: nil, pick: "en"))
    model.sort = nil
    model.sortBy(.down)
    #expect(model.sort == .down && model.descending)
    model.sortBy(.down)
    #expect(model.sort == .down && !model.descending)
    model.sortBy(.down)
    #expect(model.sort == nil)
    model.sortBy(.name)
    #expect(model.sort == .name && !model.descending)
    model.sort = nil
}
