import Foundation
import TorrentFFI

/// What went wrong in the engine, in its words: "adding the torrent: ...".
public struct EngineError: Error, Sendable, CustomStringConvertible {
    public let message: String
    public init(_ message: String) { self.message = message }
    public var description: String { message }
}

/// The engine, by the commands crates/apple/src/commands.rs answers: the real one
/// (``RustBackend``) or the stand-in (``DemoBackend``).
public protocol Backend: Sendable {
    /// Runs a command with its arguments as JSON; the answer as JSON.
    func invoke(_ command: String, argsJSON: Data) async throws -> Data
    /// The app is about to quit.
    func shutdown()
}

/// JSON as the engine writes it: snake_case keys.
public enum Wire {
    public static func decoder() -> JSONDecoder {
        let d = JSONDecoder()
        d.keyDecodingStrategy = .convertFromSnakeCase
        return d
    }

    public static func encoder() -> JSONEncoder {
        let e = JSONEncoder()
        e.keyEncodingStrategy = .convertToSnakeCase
        return e
    }
}

/// No arguments.
public struct NoArgs: Encodable, Sendable {
    public init() {}
}

/// What a command gives back when it gives nothing.
public struct Nothing: Decodable, Sendable {
    public init(from decoder: any Decoder) throws {}
}

extension Backend {
    /// A command and its answer, typed.
    public func call<T: Decodable & Sendable>(_ command: String, _ args: some Encodable = NoArgs(), as: T.Type = T.self) async throws -> T {
        let data = try await invoke(command, argsJSON: Wire.encoder().encode(args))
        do {
            return try Wire.decoder().decode(T.self, from: data)
        } catch {
            throw EngineError("\(command): an answer that doesn't fit: \(error)")
        }
    }

    /// A command whose answer is not needed.
    public func send(_ command: String, _ args: some Encodable = NoArgs()) async throws {
        _ = try await invoke(command, argsJSON: Wire.encoder().encode(args))
    }
}

/// The Rust engine through its C door (bitspring_torrent.h).
public final class RustBackend: Backend {
    /// Where the blocking C calls run: off the main thread and off Swift's cooperative pool (a
    /// call may block for long: a magnet link's description, a move to another disk).
    private static let calls = DispatchQueue(label: "dev.bitspring.torrent.engine", qos: .userInitiated, attributes: .concurrent)

    private init() {}

    /// Starts the engine: once per process. `state`: settings, the list and resume data;
    /// `downloads`: where downloads go on a first start.
    public static func start(state: URL, downloads: URL?) throws -> RustBackend {
        let error = bst_start(state.path(percentEncoded: false), downloads?.path(percentEncoded: false))
        if let error {
            throw EngineError(message(take(error)))
        }
        return RustBackend()
    }

    public func invoke(_ command: String, argsJSON: Data) async throws -> Data {
        let args = String(decoding: argsJSON, as: UTF8.self)
        return try await withCheckedThrowingContinuation { continuation in
            Self.calls.async {
                var ok = false
                let answer = take(bst_invoke(command, args, &ok))
                if ok {
                    continuation.resume(returning: answer)
                } else {
                    continuation.resume(throwing: EngineError(message(answer)))
                }
            }
        }
    }

    public func shutdown() {
        bst_shutdown()
    }
}

/// A string the door returned, as bytes, given back to it.
private func take(_ pointer: UnsafeMutablePointer<CChar>) -> Data {
    defer { bst_free(pointer) }
    return Data(bytes: pointer, count: strlen(pointer))
}

/// An error the door returned (a JSON string), as text.
private func message(_ data: Data) -> String {
    (try? JSONDecoder().decode(String.self, from: data)) ?? String(decoding: data, as: UTF8.self)
}
