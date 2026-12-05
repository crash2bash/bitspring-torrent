import AppKit
import Foundation

/// What a move of a torrent's files came to (model.rs, MoveOutcome).
public struct MoveOutcome: Codable, Sendable, Hashable {
    public struct NoRoom: Codable, Sendable, Hashable {
        public var need: UInt64
        public var free: UInt64
    }

    public var folder: String
    public var moved: Bool
    public var movedFiles: Int
    public var movedBytes: UInt64
    public var copied: Bool
    public var foundFiles: Int
    public var leftBehind: Int
    public var noRoom: NoRoom?
    public var shortBy: UInt64?
}

/// What the torrent's card does: its own limits and seeding, its trackers and web seeds, its
/// tags, a move of its files, and its files opened, copied and streamed.
extension AppModel {
    // MARK: Speed

    /// A torrent's own limits, bytes per second; nil for none.
    public func setTorrentLimits(_ id: String, download: UInt32?, upload: UInt32?) {
        struct A: Encodable { let id: String; let download: UInt32?; let upload: UInt32?
            func encode(to e: any Encoder) throws {
                var c = e.container(keyedBy: K.self)
                try c.encode(id, forKey: .id)
                try c.encode(download, forKey: .download)
                try c.encode(upload, forKey: .upload)
            }
            enum K: String, CodingKey { case id, download, upload }
        }
        run { try await self.backend.send("set_torrent_limits", A(id: id, download: download, upload: upload)) }
    }

    public func setSeeding(_ ids: [String], _ rule: SeedRule) {
        struct A: Encodable { let ids: [String]; let rule: SeedRule }
        run { try await self.backend.send("set_seeding", A(ids: ids, rule: rule)) }
    }

    // MARK: Trackers and web seeds

    /// Adds trackers as typed: an address to a line, an empty line between tiers.
    public func addTrackers(_ id: String, _ text: String) {
        let lines = text.components(separatedBy: .newlines).map { $0.trimmingCharacters(in: .whitespaces) }
        struct A: Encodable { let id: String; let trackers: [String] }
        Task {
            do {
                let n: Int = try await backend.call("add_trackers", A(id: id, trackers: lines))
                say(n == 0 ? strings.t("trackers.addedNone") : strings.plural("trackers.added", n))
                await refresh()
            } catch {
                say(error)
            }
        }
    }

    public func removeTracker(_ id: String, _ url: String) {
        struct A: Encodable { let id: String; let trackers: [String] }
        run { _ = try await self.backend.call("remove_trackers", A(id: id, trackers: [url]), as: Int.self) }
    }

    /// Puts a tracker in another tier (from 0; one past the last for a tier of its own).
    public func setTrackerTier(_ id: String, _ url: String, tier: UInt32) {
        struct A: Encodable { let id: String; let tracker: String; let tier: UInt32 }
        run { try await self.backend.send("set_tracker_tier", A(id: id, tracker: url, tier: tier)) }
    }

    /// Asks the torrent's trackers for peers now, or the one named.
    public func announce(_ id: String, tracker: String? = nil) {
        struct A: Encodable { let ids: [String]; let tracker: String? }
        Task {
            do {
                let n: Int = try await backend.call("announce", A(ids: [id], tracker: tracker))
                say(n == 0 ? strings.t("trackers.askedNone") : strings.plural("trackers.asked", n))
                await refresh()
            } catch {
                say(error)
            }
        }
    }

    public func addWebSeeds(_ id: String, _ text: String) {
        let lines = text.components(separatedBy: .newlines).map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
        struct A: Encodable { let id: String; let webSeeds: [String] }
        Task {
            do {
                let n: Int = try await backend.call("add_web_seeds", A(id: id, webSeeds: lines))
                say(n == 0 ? strings.t("webseeds.addedNone") : strings.plural("webseeds.added", n))
                await refresh()
            } catch {
                say(error)
            }
        }
    }

    public func removeWebSeed(_ id: String, _ url: String) {
        struct A: Encodable { let id: String; let webSeeds: [String] }
        run { _ = try await self.backend.call("remove_web_seeds", A(id: id, webSeeds: [url]), as: Int.self) }
    }

    // MARK: Tags and the move

    public func setTags(_ ids: [String], add: [String] = [], remove: [String] = []) {
        struct A: Encodable { let ids: [String]; let add: [String]; let remove: [String] }
        run { try await self.backend.send("set_tags", A(ids: ids, add: add, remove: remove)) }
    }

    /// Moves a torrent's files into a folder the person chooses; says what it came to. Files of
    /// its names found there are asked about first (`take`).
    public func chooseMove(_ t: TorrentSummary) {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        panel.title = strings.t("move.choose")
        panel.directoryURL = URL(filePath: t.outputFolder).deletingLastPathComponent()
        guard panel.runModal() == .OK, let url = panel.url else { return }
        move(t, to: url.path(percentEncoded: false), take: false)
    }

    public func move(_ t: TorrentSummary, to folder: String, take: Bool) {
        struct A: Encodable { let id: String; let folder: String; let takeFound: Bool }
        let s = strings
        Task {
            do {
                let o: MoveOutcome = try await backend.call("move_files", A(id: t.id, folder: folder, takeFound: take))
                await refresh()
                if let room = o.noRoom {
                    say(s.t("move.noRoom", ["name": t.name, "folder": o.folder, "free": Format.size(room.free, s), "need": Format.size(room.need, s)]))
                } else if !o.moved && o.foundFiles > 0 && !take {
                    pendingMove = PendingMove(torrent: t, folder: folder, found: o.foundFiles)
                } else if !o.moved {
                    say(s.t("move.already", ["name": t.name]))
                } else if o.leftBehind > 0 {
                    say(s.plural("move.leftBehind", o.leftBehind, ["name": t.name]))
                } else if let short = o.shortBy {
                    say(s.t("move.short", ["name": t.name, "folder": o.folder, "short": Format.size(short, s)]))
                } else if o.foundFiles > 0 {
                    say(s.t("move.found", ["name": t.name, "folder": o.folder]))
                } else {
                    say(s.t("move.done", ["name": t.name, "folder": o.folder]))
                }
            } catch {
                say(s.t("move.failed", ["name": t.name, "why": (error as? EngineError)?.message ?? error.localizedDescription]))
            }
        }
    }

    public func cancelMove(_ id: String) {
        struct A: Encodable { let id: String }
        run { try await self.backend.send("cancel_move", A(id: id)) }
    }

    // MARK: Files

    /// Opens a file with what the system opens it with: only once it is all on disk, and only
    /// what is looked at, listened to or read, never a program nor a link to elsewhere. The
    /// engine decides it on the disk itself (may_open.rs, the Tauri app's rules), so a file
    /// replaced since it was downloaded is not opened for what it was.
    public func open(_ id: String, _ file: FileEntry) {
        guard file.progressBytes >= file.length else {
            say(strings.t("mac.files.notYet"))
            return
        }
        struct A: Encodable { let id: String; let path: String }
        Task {
            do {
                let place: String? = try await backend.call("to_open", A(id: id, path: file.path))
                guard let place else {
                    say(strings.t("files.runs"))
                    return
                }
                NSWorkspace.shared.open(URL(filePath: place))
            } catch {
                say(error)
            }
        }
    }

    public func copyPath(_ id: String, _ path: String) {
        struct A: Encodable { let id: String; let path: String }
        Task {
            if let place: String = try? await backend.call("place_of", A(id: id, path: path)) { copy(place) }
        }
    }

    public func copyStreamAddress(_ id: String, file: Int) {
        struct A: Encodable { let id: String; let file: Int }
        Task {
            do {
                let address: String = try await backend.call("stream_url", A(id: id, file: file))
                copy(address)
            } catch {
                say(error)
            }
        }
    }
}

/// A move that met files of the torrent's names in the new folder: whether to take them.
public struct PendingMove: Identifiable, Sendable {
    public var torrent: TorrentSummary
    public var folder: String
    public var found: Int
    public var id: String { torrent.id + folder }
}

/// Which files are opened from the app: what is looked at, listened to or read.
public enum FileKinds {
    static let plain: Set<String> = [
        "mp4", "m4v", "mkv", "mov", "avi", "webm", "mpg", "mpeg", "ts", "wmv", "flv", "ogv",
        "mp3", "m4a", "flac", "wav", "aac", "ogg", "opus", "aiff", "alac", "ape", "wv", "dsf", "dff",
        "jpg", "jpeg", "png", "gif", "webp", "heic", "tif", "tiff", "bmp",
        "pdf", "epub", "txt", "md", "nfo", "srt", "ass", "ssa", "vtt", "sub", "cue", "log", "rtf",
    ]

    public static func mayOpen(_ f: FileEntry) -> Bool {
        f.kind != nil || plain.contains((f.name as NSString).pathExtension.lowercased())
    }
}
