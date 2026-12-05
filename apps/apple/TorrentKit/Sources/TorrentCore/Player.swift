import Foundation

/// Starting the video player on a stream's address, as the Tauri app's player.rs did: the
/// player the settings name, else BitSpring Video wherever it is installed. It is started with
/// the address as its only argument.
public enum Player {
    static let program = "bitspring-video"

    public static func start(address: String, chosen: String?) throws {
        let player = try find(chosen)
        let process = Process()
        process.executableURL = player
        process.arguments = [address]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
        } catch {
            throw EngineError("\(player.path(percentEncoded: false)): \(error.localizedDescription)")
        }
    }

    static func find(_ chosen: String?) throws -> URL {
        if let chosen {
            guard let program = programOf(URL(filePath: chosen)) else { throw EngineError("\(chosen): no player here") }
            return program
        }
        var places = [URL(filePath: "/Applications/BitSpring Video.app"), FileManager.default.homeDirectoryForCurrentUser.appending(path: "Applications/BitSpring Video.app")]
        places += (ProcessInfo.processInfo.environment["PATH"] ?? "").split(separator: ":").map { URL(filePath: String($0)).appending(path: program) }
        guard let found = places.lazy.compactMap(programOf).first else {
            throw EngineError("BitSpring Video was not found. Choose the player in the settings.")
        }
        return found
    }

    /// The program itself: the file, or the one inside an app's Contents/MacOS (by our name,
    /// else the only one there).
    static func programOf(_ place: URL) -> URL? {
        let fm = FileManager.default
        var folder: ObjCBool = false
        guard fm.fileExists(atPath: place.path(percentEncoded: false), isDirectory: &folder) else { return nil }
        if !folder.boolValue { return place }
        let inside = place.appending(path: "Contents/MacOS")
        let named = inside.appending(path: program)
        if fm.fileExists(atPath: named.path(percentEncoded: false)) { return named }
        let programs = (try? fm.contentsOfDirectory(at: inside, includingPropertiesForKeys: nil)) ?? []
        return programs.count == 1 ? programs[0] : nil
    }
}
