import Foundation
import Observation

// MARK: - The engine's words for making a torrent (crates/engine/src/model.rs)

/// What there is to make a torrent of, before any of it is read.
public struct SourceMeasure: Codable, Sendable, Hashable {
    public var name: String
    public var totalBytes: UInt64
    public var files: Int
    /// The piece length it would be given by itself.
    public var pieceLength: UInt32

    public init(name: String, totalBytes: UInt64, files: Int, pieceLength: UInt32) {
        self.name = name
        self.totalBytes = totalBytes
        self.files = files
        self.pieceLength = pieceLength
    }
}

/// How far the reading has got.
public struct CreateProgress: Codable, Sendable, Hashable {
    public var hashedBytes: UInt64
    public var totalBytes: UInt64

    public init(hashedBytes: UInt64, totalBytes: UInt64) {
        self.hashedBytes = hashedBytes
        self.totalBytes = totalBytes
    }

    public var fraction: Double { totalBytes > 0 ? min(1, Double(hashedBytes) / Double(totalBytes)) : 0 }
}

/// A torrent to be made of a file or a folder.
public struct NewTorrent: Codable, Sendable, Hashable {
    public var path: String
    /// Bytes in a piece, a power of two; nil for one that suits the size.
    public var pieceLength: UInt32?
    public var `private`: Bool
    /// As typed: an address to a line, an empty line begins the next tier.
    public var trackers: [String]
    public var webSeeds: [String]
    public var comment: String?
    public var source: String?
    /// Where the .torrent file is written; nil for nowhere.
    public var saveTo: String?
    /// Added to the list and seeded from where the files are.
    public var seed: Bool
    /// A file at `saveTo` already is not written over: the engine takes the next free name.
    public var keepExisting = false
}

/// The torrent made.
public struct CreatedTorrent: Codable, Sendable, Hashable {
    public var id: String
    public var name: String
    public var totalBytes: UInt64
    public var pieceLength: UInt32
    public var pieces: UInt32
    public var files: Int
    public var magnet: String
    public var savedTo: String?
    public var seeding: Bool

    public init(id: String, name: String, totalBytes: UInt64, pieceLength: UInt32, pieces: UInt32, files: Int, magnet: String, savedTo: String?, seeding: Bool) {
        self.id = id
        self.name = name
        self.totalBytes = totalBytes
        self.pieceLength = pieceLength
        self.pieces = pieces
        self.files = files
        self.magnet = magnet
        self.savedTo = savedTo
        self.seeding = seeding
    }
}

// MARK: - Addresses as typed

/// Addresses typed one to a line, as the engine reads them (engine.rs, `tracker_tiers`).
public enum TypedAddresses {
    /// The trackers in their tiers: an empty line (or several) begins the next tier; a tier
    /// with nothing in it is not one.
    public static func tiers(_ text: String) -> [[String]] {
        var tiers: [[String]] = [[]]
        for line in text.split(separator: "\n", omittingEmptySubsequences: false).map({ $0.trimmingCharacters(in: .whitespaces) }) {
            if line.isEmpty {
                if tiers.last?.isEmpty == false { tiers.append([]) }
            } else {
                tiers[tiers.count - 1].append(line)
            }
        }
        if tiers.last?.isEmpty == true { tiers.removeLast() }
        return tiers
    }

    /// The addresses on lines of their own, empty lines left out.
    public static func lines(_ text: String) -> [String] {
        text.split(whereSeparator: \.isNewline).map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
    }
}

/// The piece lengths there are to choose from: powers of two, 32 KiB to 16 MiB.
public let pieceLengths: [UInt32] = (0..<10).map { UInt32(32 * 1024) << $0 }

// MARK: - The sheet's work

/// Making a torrent (design: Make a torrent): a file or a folder is measured, the options are
/// set, every byte is read and hashed while the engine is asked how far it has got, and the
/// torrent made is shown with its info hash, its magnet link and its file.
@MainActor
@Observable
public final class CreateFlow: Identifiable {
    public enum Stage: Equatable {
        /// Options are set (with or without something to make it of).
        case setting
        /// The engine is reading the files.
        case reading
        case made(CreatedTorrent)
    }

    /// Where the .torrent file is written.
    public enum Place: Equatable, Sendable {
        /// In the folder the file or folder is in.
        case beside
        case desktop
        case downloads
        /// A file chosen in a save panel.
        case chosen(URL)
        /// None: only seeded.
        case nowhere
    }

    public let id = UUID()
    private weak var model: AppModel?

    public private(set) var stage: Stage = .setting
    public private(set) var path: String?
    public private(set) var measured: SourceMeasure?
    /// Bytes in a piece; nil for the engine's choice by the size.
    public var pieceLength: UInt32?
    public var place: Place = .desktop
    public var comment = ""
    public var trackers = ""
    public var webSeeds = ""
    public var isPrivate = false
    public var source = ""
    public var seed = true
    /// What went wrong, in the engine's words.
    public private(set) var problem: String?
    public private(set) var progress: CreateProgress?
    /// When the reading began, for the time left.
    private var began: Date?
    private var stopping = false
    private var reading: Task<Void, Never>?
    /// Which choice of what to make it of the latest measurement is for.
    private var measuring = 0

    init(model: AppModel) {
        self.model = model
    }

    // MARK: What it is made of

    /// Measures the file or folder at `url`: its name, size and number of files.
    public func take(_ url: URL) {
        guard stage == .setting, let model else { return }
        let at = url.path(percentEncoded: false)
        problem = nil
        // What was chosen before is let go of at once: nothing is made of it while the new one
        // is measured, and a measurement that comes back after a newer choice is dropped.
        path = nil
        measured = nil
        measuring += 1
        let asked = measuring
        struct A: Encodable { let path: String }
        Task {
            do {
                let m: SourceMeasure = try await model.backend.call("measure_source", A(path: at))
                guard asked == measuring else { return }
                path = at
                measured = m
            } catch {
                guard asked == measuring else { return }
                problem = (error as? EngineError)?.message ?? error.localizedDescription
            }
        }
    }

    /// The piece length it will have: the one chosen, or the engine's by the size.
    public var shownPieceLength: UInt32? { pieceLength ?? measured?.pieceLength }

    public var pieces: Int? {
        guard let m = measured, let l = shownPieceLength, l > 0 else { return nil }
        return Int((m.totalBytes + UInt64(l) - 1) / UInt64(l))
    }

    public var tiers: [[String]] { TypedAddresses.tiers(trackers) }
    public var seedServers: [String] { TypedAddresses.lines(webSeeds) }

    // MARK: Where the file goes

    /// The .torrent file it will be written to; nil for none.
    public var file: URL? {
        let name = (measured?.name ?? "torrent") + ".torrent"
        let fm = FileManager.default
        // A place picked without a save panel never writes over a file that is there: the next
        // free name is taken ("Sintel 2.torrent"). One chosen in a save panel was confirmed there.
        switch place {
        case .beside: return path.map { Self.free(URL(filePath: $0).deletingLastPathComponent(), name) }
        case .desktop: return fm.urls(for: .desktopDirectory, in: .userDomainMask).first.map { Self.free($0, name) }
        case .downloads: return fm.urls(for: .downloadsDirectory, in: .userDomainMask).first.map { Self.free($0, name) }
        case .chosen(let url): return url
        case .nowhere: return nil
        }
    }

    /// `name` in `folder`, or with " 2", " 3"... before its ending if that is taken.
    static func free(_ folder: URL, _ name: String) -> URL {
        let fm = FileManager.default
        let stem = (name as NSString).deletingPathExtension, ext = (name as NSString).pathExtension
        var url = folder.appending(path: name)
        var n = 2
        while fm.fileExists(atPath: url.path(percentEncoded: false)) {
            url = folder.appending(path: "\(stem) \(n).\(ext)")
            n += 1
        }
        return url
    }

    // MARK: Making it

    /// Why what is chosen can't be made, as a key of the words; nil when nothing holds it back.
    public var hold: String? {
        if file == nil && !seed { return "mac.create.nothing" }
        if isPrivate && tiers.isEmpty { return "mac.create.needsTracker" }
        return nil
    }

    public var canMake: Bool { stage == .setting && measured != nil && hold == nil }

    /// What is sent to the engine.
    public var order: NewTorrent? {
        guard let path else { return nil }
        let note = comment.trimmingCharacters(in: .whitespacesAndNewlines)
        let word = source.trimmingCharacters(in: .whitespacesAndNewlines)
        return NewTorrent(
            path: path, pieceLength: pieceLength, private: isPrivate,
            trackers: [trackers], webSeeds: [webSeeds],
            comment: note.isEmpty ? nil : note,
            source: isPrivate && !word.isEmpty ? word : nil,
            saveTo: file?.path(percentEncoded: false), seed: seed,
            // Only a file chosen in a save panel, which asked, may replace one that is there.
            keepExisting: { if case .chosen = place { return false } else { return true } }()
        )
    }

    /// Reads and hashes every byte, asking the engine every quarter second how far it has got.
    public func make() {
        guard canMake, let order, let model, let measured else { return }
        problem = nil
        stopping = false
        progress = CreateProgress(hashedBytes: 0, totalBytes: measured.totalBytes)
        began = Date()
        stage = .reading
        struct A: Encodable { let new: NewTorrent }
        let watch = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(250))
                guard let self, !Task.isCancelled else { return }
                if let p: CreateProgress = try? await model.backend.call("creating") {
                    if !Task.isCancelled { self.progress = p }
                }
            }
        }
        reading = Task {
            defer { watch.cancel() }
            do {
                let made: CreatedTorrent = try await model.backend.call("create_torrent", A(new: order))
                progress = nil
                stage = .made(made)
                if made.seeding {
                    await model.refresh()
                    model.filter = .all
                    model.pick(made.id)
                }
            } catch {
                progress = nil
                stage = .setting
                // Called off: nothing to say.
                if !stopping { problem = (error as? EngineError)?.message ?? error.localizedDescription }
            }
        }
    }

    /// Time left at the pace so far; nil before there is a pace.
    public func left(now: Date = Date()) -> UInt64? {
        guard let p = progress, let began, p.hashedBytes > 0 else { return nil }
        let spent = now.timeIntervalSince(began)
        guard spent > 0.5 else { return nil }
        let pace = Double(p.hashedBytes) / spent
        return UInt64((Double(p.totalBytes - min(p.hashedBytes, p.totalBytes)) / pace).rounded(.up))
    }

    /// Stops the reading; nothing is written.
    public func stop() {
        guard stage == .reading, let model else { return }
        stopping = true
        Task { try? await model.backend.send("cancel_create") }
    }

    /// Back to the start for another, the options kept.
    public func another() {
        stage = .setting
        path = nil
        measured = nil
        comment = ""
        problem = nil
        if case .chosen = place { place = .desktop }
    }

    /// Closes the sheet; a reading under way is called off.
    public func close() {
        if stage == .reading { stop() }
        model?.creating = nil
    }
}

extension AppModel {
    /// Opens the sheet that makes a torrent; `of`: a file or folder to make it of at once.
    public func openCreate(of url: URL? = nil) {
        let flow = CreateFlow(model: self)
        creating = flow
        if let url { flow.take(url) }
    }
}
