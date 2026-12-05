import AppKit
import SwiftUI
import TorrentCore
import TorrentUI

/// The Mac app: starts the engine (or, with `-demo YES`, the stand-in) and shows the window.
/// Magnet links and .torrent files the system hands over open the add sheet.
@main
struct TorrentApp: App {
    @NSApplicationDelegateAdaptor private var delegate: AppDelegate
    private let started: Started

    enum Started {
        case ready(AppModel, any Backend)
        case failed(String)
    }

    init() {
        let strings = Strings.app
        let defaults = UserDefaults.standard
        do {
            let backend: any Backend
            if defaults.bool(forKey: "demo") {
                backend = DemoBackend()
            } else {
                let fm = FileManager.default
                // The Tauri app's folder for the shipping identifier, so nobody loses their
                // torrents; a debug build keeps its own (its identifier differs).
                let support = try fm.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
                let state = defaults.string(forKey: "state").map { URL(filePath: $0) } ?? support.appending(path: Bundle.main.bundleIdentifier ?? "dev.bitspring.torrent")
                let downloads = defaults.string(forKey: "downloads").map { URL(filePath: $0) } ?? fm.urls(for: .downloadsDirectory, in: .userDomainMask).first
                backend = try RustBackend.start(state: state, downloads: downloads)
            }
            let model = AppModel(backend: backend, strings: strings)
            started = .ready(model, backend)
            AppDelegate.receive { urls in
                for url in urls {
                    model.receive(url.isFileURL ? .path(url.path(percentEncoded: false)) : .link(url.absoluteString))
                }
            }
            NotificationCenter.default.addObserver(forName: NSApplication.willTerminateNotification, object: nil, queue: .main) { _ in
                backend.shutdown()
            }
        } catch {
            started = .failed((error as? EngineError)?.message ?? error.localizedDescription)
        }
    }

    /// 1280 × 800, as the design; `-windowSize 1040x660` for screenshots of other sizes.
    static var size: CGSize {
        let wh = UserDefaults.standard.string(forKey: "windowSize")?.split(separator: "x").compactMap { Double($0) } ?? []
        return wh.count == 2 ? CGSize(width: wh[0], height: wh[1]) : CGSize(width: 1280, height: 800)
    }

    var body: some Scene {
        Window("BitSpring Torrent", id: "main") {
            switch started {
            case .ready(let model, _):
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
            if case .ready(let model, _) = started {
                CommandGroup(replacing: .newItem) {
                    Button(model.strings.t("add.title") + "…") { model.openAdd() }
                        .keyboardShortcut("o")
                    Button(model.strings.t("mac.magnetHint")) { model.openAdd(clipboard: NSPasteboard.general.string(forType: .string)) }
                        .keyboardShortcut("v", modifiers: [.command, .shift])
                    Divider()
                    Button(Strings.app.t("create.open")) { model.openCreate() }
                        .keyboardShortcut("n")
                }
            }
        }
        SwiftUI.Settings {
            if case .ready(let model, _) = started {
                SettingsView(model: model)
            }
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
