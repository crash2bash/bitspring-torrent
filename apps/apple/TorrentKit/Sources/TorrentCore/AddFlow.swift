import Foundation
import Observation

/// The add sheet's work: a link or a file is looked at (the engine asks peers what is in it),
/// files are chosen, a folder and a category, and the torrent is added.
@MainActor
@Observable
public final class AddFlow: Identifiable {
    public enum Stage: Equatable {
        /// Nothing given yet: a link is typed or a file chosen.
        case typing
        /// The engine is asking peers what is in the torrent.
        case looking
        case ready
        case adding
        case failed(String)
    }

    public let id = UUID()
    private weak var model: AppModel?

    public var link = ""
    public private(set) var stage: Stage = .typing
    /// It came as a .torrent file, not a link.
    public var fromFile: Bool {
        if case .path = source { return true }
        return false
    }
    public private(set) var preview: Preview?
    /// Files to download, by index.
    public var chosen: Set<Int> = []
    /// Files given a priority other than normal.
    public var priorities: [Int: Priority] = [:]
    /// The folder to save into; nil for the one the engine would choose.
    public var folder: String? {
        didSet { if folder != oldValue { lookForExisting() } }
    }
    public var category: String?
    public var inOrder = false
    public var startNow = true
    public var overExisting = false
    /// Told the new torrent's id once it is in the list (an entry of a feed is marked added).
    public var onAdded: ((String) -> Void)?
    /// Files already in the folder it would be saved into, by index.
    public private(set) var existing: [Int] = []

    init(model: AppModel, source: Source?) {
        self.model = model
        if let source {
            self.source = source
            stage = .looking
        }
        category = model.category
    }

    private var source: Source?

    init(model: AppModel) {
        self.model = model
        category = model.category
    }

    /// The sheet opened with nothing to look at yet.
    public static func empty(_ model: AppModel) -> AddFlow {
        AddFlow(model: model)
    }

    /// Looks at what was typed.
    public func lookAtLink() {
        let typed = link.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !typed.isEmpty else { return }
        source = .link(typed)
        look()
    }

    public func lookAt(file: URL) {
        source = .path(file.path(percentEncoded: false))
        look()
    }

    func look() {
        guard let source, let model else { return }
        stage = .looking
        struct A: Encodable { let source: Source }
        Task {
            do {
                let p: Preview = try await model.backend.call("preview", A(source: source))
                preview = p
                chosen = Set(p.files.map(\.index))
                existing = p.existingFiles
                // What is to be watched comes in order, from its first minute on.
                inOrder = p.playFile != nil && p.files.contains { $0.kind == .video }
                stage = .ready
            } catch {
                stage = .failed((error as? EngineError)?.message ?? error.localizedDescription)
            }
        }
    }

    private func lookForExisting() {
        guard let preview, let model else { return }
        struct A: Encodable { let id: String; let folder: String? }
        Task {
            existing = (try? await model.backend.call("existing_files", A(id: preview.id, folder: folder))) ?? []
            if existing.isEmpty { overExisting = false }
        }
    }

    /// The bytes of what is chosen.
    public var chosenBytes: UInt64 {
        preview?.files.filter { chosen.contains($0.index) }.reduce(0) { $0 + $1.length } ?? 0
    }

    /// Where it goes: the folder chosen, or the engine's.
    public var shownFolder: String { folder ?? preview?.outputFolder ?? "" }

    public var canAdd: Bool { stage == .ready && !chosen.isEmpty && (existing.isEmpty || overExisting) }

    /// Adds it; `watch`: and starts the player on its film as soon as it is in.
    public func commit(watch: Bool = false) {
        guard let preview, let model, canAdd else { return }
        stage = .adding
        let all = chosen.count == preview.files.count
        let options = AddOptions(
            folder: folder,
            onlyFiles: all ? nil : chosen.sorted(),
            paused: !startNow && !watch,
            overExisting: overExisting,
            inOrder: inOrder || watch,
            category: category
        )
        struct A: Encodable { let source: Source; let options: AddOptions }
        let raised = priorities.filter { chosen.contains($0.key) && $0.value != .normal }
        Task {
            do {
                let outcome: AddOutcome = try await model.backend.call("add", A(source: .previewed(preview.id), options: options))
                for p in Priority.allCases {
                    let files = raised.filter { $0.value == p }.map(\.key).sorted()
                    guard !files.isEmpty else { continue }
                    struct P: Encodable { let id: String; let files: [Int]; let priority: Priority }
                    try? await model.backend.send("set_file_priority", P(id: outcome.id, files: files, priority: p))
                }
                model.adding = nil
                onAdded?(outcome.id)
                model.filter = .all
                model.pick(outcome.id)
                if outcome.alreadyPresent {
                    model.say(model.strings.t("mac.already", ["name": preview.name]))
                }
                if watch, let file = preview.playFile {
                    model.play(outcome.id, file: file)
                }
                await model.refresh()
            } catch {
                stage = .failed((error as? EngineError)?.message ?? error.localizedDescription)
            }
        }
    }

    public func cancel() {
        guard let model else { return }
        model.adding = nil
        Task { try? await model.backend.send("cancel_pending") }
    }

    /// Back from a failure to typing a link again.
    public func retry() {
        stage = .typing
        preview = nil
    }
}

extension AppModel {
    /// The add sheet with nothing in it yet; a magnet link on the clipboard is looked at
    /// straight away.
    public func openAdd(clipboard: String? = nil) {
        let flow = AddFlow.empty(self)
        if let clip = clipboard?.trimmingCharacters(in: .whitespacesAndNewlines), clip.lowercased().hasPrefix("magnet:") {
            flow.link = clip
            adding = flow
            flow.lookAtLink()
        } else {
            adding = flow
        }
    }
}
