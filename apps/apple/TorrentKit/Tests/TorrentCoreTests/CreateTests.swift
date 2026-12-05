import Foundation
import Testing
@testable import TorrentCore

/// Trackers as typed: an empty line, or several, begins the next tier, as engine.rs reads them.
@Test func trackersFallIntoTiersAtEmptyLines() {
    let typed = """

    udp://tracker.opentrackr.org:1337/announce
      udp://open.demonii.com:1337/announce


    wss://tracker.webtorrent.dev

    """
    #expect(TypedAddresses.tiers(typed) == [
        ["udp://tracker.opentrackr.org:1337/announce", "udp://open.demonii.com:1337/announce"],
        ["wss://tracker.webtorrent.dev"],
    ])
    #expect(TypedAddresses.tiers("\n \n").isEmpty)
    #expect(TypedAddresses.lines("https://a.example/\n\n https://b.example/ \n") == ["https://a.example/", "https://b.example/"])
}

@Test func pieceLengthsRunFrom32KiBTo16MiB() {
    #expect(pieceLengths.first == UInt32(32 * 1024))
    #expect(pieceLengths.last == UInt32(16 * 1024 * 1024))
    #expect(pieceLengths.count == 10)
}

/// The sheet's work on the stand-in engine: what is measured, what holds it back, and what is
/// sent in the engine's names.
@MainActor
@Test func theSheetMeasuresAndAsksInTheEnginesNames() async throws {
    let model = AppModel(backend: DemoBackend(), strings: Strings(folder: nil))
    model.openCreate(of: URL(filePath: "/Volumes/Media/Sintel"))
    let flow = try #require(model.creating)
    for _ in 0..<50 where flow.measured == nil {
        try await Task.sleep(for: .milliseconds(20))
    }
    #expect(flow.measured?.name == "Sintel")
    // 129 241 752 bytes in 128 KiB pieces, the last one short.
    #expect(flow.pieces == 987)
    flow.pieceLength = 1024 * 1024
    #expect(flow.pieces == 124)
    #expect(flow.file?.lastPathComponent == "Sintel.torrent")
    flow.place = .beside
    #expect(flow.file?.path(percentEncoded: false) == "/Volumes/Media/Sintel.torrent")
    #expect(flow.canMake)

    flow.place = .nowhere
    flow.seed = false
    #expect(flow.hold == "mac.create.nothing")
    flow.seed = true
    flow.isPrivate = true
    #expect(flow.hold == "mac.create.needsTracker")
    flow.trackers = "udp://tracker.example:1337/announce"
    flow.source = "  TRK "
    #expect(flow.canMake)

    let json = try #require(String(data: Wire.encoder().encode(flow.order), encoding: .utf8))
    #expect(json.contains("\"piece_length\":1048576"))
    #expect(json.contains("\"private\":true"))
    #expect(json.contains("\"web_seeds\":[\"\"]"))
    #expect(json.contains("\"source\":\"TRK\""))
    #expect(json.contains("\"save_to\":null") || !json.contains("save_to"))
    #expect(!json.contains("\"comment\":\""))
}

@Test func aMadeTorrentAsTheEngineWritesIt() throws {
    let json = """
    {"id":"08ada5a7a6183aae1e09d831df6748d566095a10","name":"Sintel","total_bytes":129241752,"piece_length":131072,
    "pieces":987,"files":11,"magnet":"magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10&dn=Sintel",
    "saved_to":null,"seeding":true}
    """
    let made = try Wire.decoder().decode(CreatedTorrent.self, from: Data(json.utf8))
    #expect(made.pieces == 987)
    #expect(made.savedTo == nil)
    #expect(made.seeding)
}
