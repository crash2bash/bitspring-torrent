import AppKit
import SwiftUI
import TorrentCore
import TorrentUI

/// The Mac app: shows its window at once and starts the engine (or, with `-demo YES`, the
/// stand-in) off the main thread meanwhile: picking up a long list of torrents from the last
/// run, on a slow disk, does not hold the app up. Magnet links and .torrent files the system
/// hands over wait for it, then open the add sheet.
@main
struct TorrentApp: App {
    @NSApplicationDelegateAdaptor private var delegate: AppDelegate
    @State private var launch = Launch()

    /// 1280 × 800, as the design; `-windowSize 1040x660` for screenshots of other sizes.
    static var size: CGSize {
        let wh = UserDefaults.standard.string(forKey: "windowSize")?.split(separator: "x").compactMap { Double($0) } ?? []
        return wh.count == 2 ? CGSize(width: wh[0], height: wh[1]) : CGSize(width: 1280, height: 800)
    }

    var body: some Scene {
        Window("BitSpring Torrent", id: "main") {
            switch launch.state {
            case .starting:
                Opening(strings: Strings.app)
            case .ready(let model):
                RootView(model: model)
                    .onChange(of: model.snapshot?.session.downloadSpeed) { _, speed in
                        DockSpeed.show(speed ?? 0, model.strings)
                    }
            case .failed(let why):
                StartFailed(why: why, strings: Strings.app)
            }
        }
        .defaultSize(Self.size)
        .windowStyle(.hiddenTitleBar)
        .commands {
            CommandGroup(replacing: .newItem) {
                let s = Strings.app
                Button(s.t("add.title") + "…") { launch.model?.openAdd() }
                    .keyboardShortcut("o")
                    .disabled(launch.model == nil)
                Button(s.t("mac.magnetHint")) { launch.model?.openAdd(clipboard: NSPasteboard.general.string(forType: .string)) }
                    .keyboardShortcut("v", modifiers: [.command, .shift])
                    .disabled(launch.model == nil)
                Divider()
                Button(s.t("create.open")) { launch.model?.openCreate() }
                    .keyboardShortcut("n")
                    .disabled(launch.model == nil)
            }
        }
        SwiftUI.Settings {
            if let model = launch.model {
                SettingsView(model: model)
            }
        }
    }
}

/// The engine being started, and then the app's model over it, or why it did not start.
@MainActor
@Observable
final class Launch {
    enum State {
        case starting
        case ready(AppModel)
        case failed(String)
    }

    private(set) var state: State = .starting

    var model: AppModel? {
        if case .ready(let model) = state { return model }
        return nil
    }

    init() {
        let defaults = UserDefaults.standard
        if defaults.bool(forKey: "demo") {
            finish(.success(DemoBackend()))
            return
        }
        let state = defaults.string(forKey: "state")
        let downloads = defaults.string(forKey: "downloads")
        let identifier = Bundle.main.bundleIdentifier ?? "dev.bitspring.torrent"
        Task.detached(priority: .userInitiated) {
            let result = Result<any Backend, Error> {
                let fm = FileManager.default
                // The Tauri app's folder for the shipping identifier, so nobody loses their
                // torrents; a debug build keeps its own (its identifier differs).
                let support = try fm.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
                return try RustBackend.start(
                    state: state.map { URL(filePath: $0) } ?? support.appending(path: identifier),
                    downloads: downloads.map { URL(filePath: $0) } ?? fm.urls(for: .downloadsDirectory, in: .userDomainMask).first
                )
            }
            await self.finish(result)
        }
    }

    private func finish(_ result: Result<any Backend, Error>) {
        switch result {
        case .success(let backend):
            let model = AppModel(backend: backend, strings: Strings.app)
            AppDelegate.receive { urls in
                for url in urls {
                    model.receive(url.isFileURL ? .path(url.path(percentEncoded: false)) : .link(url.absoluteString))
                }
            }
            NotificationCenter.default.addObserver(forName: NSApplication.willTerminateNotification, object: nil, queue: .main) { _ in
                backend.shutdown()
            }
            state = .ready(model)
        case .failure(let error):
            state = .failed((error as? EngineError)?.message ?? error.localizedDescription)
        }
    }
}

/// The download speed on the app's icon in the Dock, as the Tauri app had it: nothing while
/// nothing arrives.
@MainActor
enum DockSpeed {
    static func show(_ speed: UInt64, _ s: Strings) {
        NSApp.dockTile.badgeLabel = speed > 0 ? Format.speed(speed, s) : nil
    }
}

/// The engine did not start: why, and nothing else to do but quit.
struct StartFailed: View {
    let why: String
    let strings: Strings

    var body: some View {
        VStack(spacing: 12) {
            Text(strings.t("engine.failed")).font(.title2.weight(.semibold))
            Text(why).foregroundStyle(.secondary).textSelection(.enabled).multilineTextAlignment(.center)
            Button(strings.t("common.close")) { NSApp.terminate(nil) }.keyboardShortcut(.defaultAction)
        }
        .padding(40)
        .frame(minWidth: 520, minHeight: 300)
    }
}

/// One window: closing it quits the app, which writes the engine's resume data on the way out.
/// Links and files the system hands over wait until the model is there to take them.
final class AppDelegate: NSObject, NSApplicationDelegate {
    @MainActor private static var handler: (([URL]) -> Void)?
    @MainActor private static var waiting: [URL] = []

    @MainActor static func receive(_ handler: @escaping ([URL]) -> Void) {
        self.handler = handler
        if !waiting.isEmpty {
            handler(waiting)
            waiting = []
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }

    func application(_ application: NSApplication, open urls: [URL]) {
        MainActor.assumeIsolated {
            if let handler = Self.handler {
                handler(urls)
            } else {
                Self.waiting += urls
            }
        }
    }
}
