import AppKit
import SwiftUI
import TorrentCore
import UniformTypeIdentifiers

/// The window (design: Transfers): the header across the top, the list on the left, the
/// inspector on the right, the session bar floating over the foot of the list, all on a ground
/// lit by what the client is doing.
public struct RootView: View {
    @Bindable var model: AppModel
    @State private var dropping = false
    @Environment(\.openSettings) private var openSettings

    public init(model: AppModel) {
        self.model = model
        BrandFonts.register()
    }

    public var body: some View {
        ZStack(alignment: .topLeading) {
            Backdrop(downloading: (model.snapshot?.session.downloadSpeed ?? 0) > 0, seeding: (model.snapshot?.session.uploadSpeed ?? 0) > 0)
            VStack(spacing: 0) {
                Header(model: model)
                HStack(alignment: .top, spacing: 36) {
                    ZStack(alignment: .bottom) {
                        Group {
                            switch model.screen {
                            case .transfers: TorrentList(model: model)
                            case .feeds: FeedList(model: model)
                            }
                        }
                        .transition(.opacity)
                        // The list fades out under the bar that floats over it.
                        LinearGradient(stops: [.init(color: Look.ground.opacity(0), location: 0), .init(color: Look.ground.opacity(0.94), location: 0.62)], startPoint: .top, endPoint: .bottom)
                            .frame(height: 140)
                            .allowsHitTesting(false)
                            // To the window's edge on the left; on the right it fades out
                            // across the gap before the inspector.
                            .padding(.leading, -44)
                            .padding(.trailing, -36)
                            .mask(LinearGradient(stops: [.init(color: .black, location: 0), .init(color: .black, location: 0.95), .init(color: .clear, location: 1)], startPoint: .leading, endPoint: .trailing))
                        SessionBar(model: model)
                            .padding(.bottom, 18)
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    Group {
                        switch model.screen {
                        case .transfers: Inspector(model: model)
                        case .feeds: FeedPanel(model: model)
                        }
                    }
                    .frame(width: 372)
                    .transition(.opacity)
                }
                .padding(.leading, 44)
                .padding(.trailing, 36)
                .padding(.top, 14)
            }
            if dropping {
                DropHint(text: model.strings.t("list.drop"))
            }
            if let toast = model.toast {
                Toast(text: toast)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottom)
                    .padding(.bottom, 92)
                    .transition(.opacity.combined(with: .offset(y: 10)))
            }
        }
        .animation(.smooth(duration: 0.25), value: model.toast)
        .foregroundStyle(Look.porcelain)
        .font(Look.font(.regular, 14))
        .preferredColorScheme(.dark)
        .ignoresSafeArea()
        .background(WindowSetup())
        .onDrop(of: [.fileURL, .url, .plainText], isTargeted: $dropping) { providers in
            take(providers)
        }
        .sheet(item: $model.adding) { flow in
            AddSheet(flow: flow, model: model)
        }
        .sheet(item: $model.creating) { flow in
            CreateSheet(flow: flow, model: model)
        }
        .sheet(item: $model.rule) { editor in
            RuleSheet(editor: editor, model: model)
        }
        // A move that found files of the torrent's names where it was to go: take them?
        .alert(model.strings.t("move.foundTitle"), isPresented: Binding(get: { model.pendingMove != nil }, set: { if !$0 { model.pendingMove = nil } })) {
            let p = model.pendingMove
            Button(model.strings.t("move.foundTake")) {
                if let p { model.move(p.torrent, to: p.folder, take: true) }
                model.pendingMove = nil
            }
            Button(model.strings.t("common.cancel"), role: .cancel) { model.pendingMove = nil }
        } message: {
            if let p = model.pendingMove {
                Text(model.strings.plural("move.foundAsk", p.found, ["folder": p.folder, "name": p.torrent.name]))
            }
        }
        .alert(removeTitle, isPresented: Binding(get: { model.removing != nil }, set: { if !$0 { model.removing = nil } })) {
            let ids = model.removing ?? []
            Button(model.strings.t("remove.keepFiles")) { model.remove(ids, deleteFiles: false) }
                .keyboardShortcut(.defaultAction)
            Button(model.strings.t("remove.deleteFiles"), role: .destructive) { model.remove(ids, deleteFiles: true) }
            Button(model.strings.t("common.cancel"), role: .cancel) { model.removing = nil }
        } message: {
            Text(model.strings.t("remove.text"))
        }
        .task {
            model.start()
            await showAsked()
        }
    }

    /// For screenshots: `-select <name>` picks the torrent whose name begins so, `-show add`,
    /// `limits`, `remove` or `settings` opens that; `tabs` walks the filters.
    private func showAsked() async {
        let d = UserDefaults.standard
        // `-feed <address>` adds a feed and shows it.
        if let feed = d.string(forKey: "feed") {
            model.screen = .feeds
            model.addFeed(feed)
        }
        // `-add <magnet link>` opens the add sheet on it; with `-commit YES` it is added as soon
        // as the engine has described it.
        if let link = d.string(forKey: "add") {
            model.add(.link(link))
            guard d.bool(forKey: "commit") else { return }
            for _ in 0..<240 {
                try? await Task.sleep(for: .milliseconds(500))
                if model.adding?.stage == .ready {
                    model.adding?.commit()
                    return
                }
            }
            return
        }
        // `-create <file or folder>` opens the sheet that makes a torrent of it; `-piece <bytes>`
        // sets the piece length, `-saveTo <file>` where the .torrent goes, and `-commit YES` makes
        // it as soon as it is measured.
        if let path = d.string(forKey: "create") {
            model.openCreate(of: URL(filePath: path))
            guard let flow = model.creating else { return }
            if d.integer(forKey: "piece") > 0 { flow.pieceLength = UInt32(d.integer(forKey: "piece")) }
            if let file = d.string(forKey: "saveTo") { flow.place = .chosen(URL(filePath: file)) }
            guard d.bool(forKey: "commit") else { return }
            for _ in 0..<100 {
                try? await Task.sleep(for: .milliseconds(200))
                if flow.canMake {
                    flow.make()
                    return
                }
            }
            return
        }
        guard d.string(forKey: "select") != nil || d.string(forKey: "show") != nil else { return }
        await model.refresh()
        if let name = d.string(forKey: "select"), let t = model.torrents.first(where: { $0.name.hasPrefix(name) }) {
            model.pick(t.id)
        }
        try? await Task.sleep(for: .seconds(1))
        switch d.string(forKey: "show") {
        case "add": model.add(.link("magnet:?xt=urn:btih:5e1f1e4a0f2d4c3b8a7e6d5c4b3a291807f6e5d4"))
        case "type": model.openAdd()
        case "limits": model.limitsOpen = true
        case "categories":
            // The design's: narrowed to Films and the first tag.
            model.category = model.snapshot?.categories.first { $0.name == "Films" }?.name
            model.tag = model.tags.first
            model.categoriesOpen = true
        case "remove": model.removing = model.focus.map { [$0] }
        case "settings": openSettings()
        case "feeds": model.screen = .feeds
        case "create", "creating", "made":
            // The design's Sintel, on the stand-in engine.
            let downloads = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first ?? URL(filePath: "/tmp")
            model.openCreate(of: downloads.appending(path: "Sintel"))
            guard let flow = model.creating else { return }
            flow.comment = "Sintel, the Durian Open Movie Project"
            flow.trackers = "udp://tracker.opentrackr.org:1337/announce\nudp://open.demonii.com:1337/announce\n\nwss://tracker.webtorrent.dev"
            flow.webSeeds = "https://webtorrent.io/torrents/"
            guard d.string(forKey: "show") != "create" else { return }
            try? await Task.sleep(for: .seconds(1))
            flow.make()
        case "rule":
            model.screen = .feeds
            await model.loadFeeds()
            model.editRule(model.feeds?.rules.first)
        case "tabs":
            // The pills' glass going from one to another, over and over.
            for f in Filter.allCases + Filter.allCases.reversed() {
                withAnimation(Motion.control) { model.filter = f }
                try? await Task.sleep(for: .seconds(1.2))
            }
        default: break
        }
    }

    private var removeTitle: String {
        let ids = model.removing ?? []
        if ids.count == 1, let t = model.torrents.first(where: { $0.id == ids[0] }) {
            return model.strings.t("remove.titleNamed", ["name": t.name])
        }
        return model.strings.plural("remove.title", ids.count)
    }

    /// A .torrent file or a magnet link dropped on the window: the add sheet opens on it. Any
    /// other file or a folder: the sheet that makes a torrent of it.
    private func take(_ providers: [NSItemProvider]) -> Bool {
        guard let p = providers.first else { return false }
        if p.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
            _ = p.loadObject(ofClass: URL.self) { url, _ in
                guard let url else { return }
                // A .torrent file is added; anything else is made into one.
                let torrent = url.pathExtension.lowercased() == "torrent"
                Task { @MainActor in
                    if torrent { model.add(.path(url.path(percentEncoded: false))) } else { model.openCreate(of: url) }
                }
            }
            return true
        }
        _ = p.loadObject(ofClass: String.self) { text, _ in
            guard let text, text.lowercased().hasPrefix("magnet:") || text.lowercased().hasPrefix("http") else { return }
            Task { @MainActor in model.add(.link(text)) }
        }
        return true
    }
}

/// The ground: lit from the upper left in brass while pieces arrive, from the lower right in
/// patina while they are given, the night blue of the family between.
struct Backdrop: View {
    var downloading: Bool
    var seeding: Bool

    var body: some View {
        GeometryReader { geo in
            let w = geo.size.width, h = geo.size.height
            ZStack {
                Look.ground
                RadialGradient(colors: [Color(hex: 0x223A60, opacity: 0.42), .clear], center: UnitPoint(x: 0.88, y: 0.2), startRadius: 0, endRadius: w * 0.55)
                RadialGradient(colors: [Look.brass.opacity(downloading ? 0.2 : 0.06), .clear], center: UnitPoint(x: 0.2, y: 0.3), startRadius: 0, endRadius: w * 0.45)
                RadialGradient(colors: [Look.patina.opacity(seeding ? 0.16 : 0.05), .clear], center: UnitPoint(x: 0.82, y: 1.02), startRadius: 0, endRadius: w * 0.5)
                RadialGradient(colors: [Color(hex: 0x142230, opacity: 0.9), .clear], center: UnitPoint(x: 0.45, y: 1.1), startRadius: 0, endRadius: h * 0.8)
            }
            .blur(radius: 30)
            .animation(.easeInOut(duration: 1.2), value: downloading)
            .animation(.easeInOut(duration: 1.2), value: seeding)
        }
        .ignoresSafeArea()
    }
}

struct Toast: View {
    let text: String

    var body: some View {
        Text(text)
            .font(Look.font(.medium, 13.5))
            .lineLimit(12)
            .multilineTextAlignment(.center)
            .padding(.horizontal, 18)
            .padding(.vertical, 10)
            .glassPane(in: Capsule(), tint: Color(hex: 0x161E26, opacity: 0.8))
            .frame(maxWidth: 560)
    }
}

struct DropHint: View {
    let text: String

    var body: some View {
        ZStack {
            Color.black.opacity(0.35)
            RoundedRectangle(cornerRadius: 22, style: .continuous)
                .strokeBorder(Look.brass.opacity(0.8), style: StrokeStyle(lineWidth: 1.5, dash: [7, 6]))
                .padding(24)
            Text(text).font(Look.font(.semibold, 18)).foregroundStyle(Look.brass)
        }
        .allowsHitTesting(false)
        .ignoresSafeArea()
    }
}

// MARK: - The window itself

/// The window under the design: a see-through title bar the header covers, the traffic
/// lights centred on the 60-point header, no smaller than the list and the inspector need.
struct WindowSetup: NSViewRepresentable {
    func makeNSView(context: Context) -> NSView {
        let view = NSView()
        DispatchQueue.main.async {
            guard let window = view.window else { return }
            window.titlebarAppearsTransparent = true
            window.titleVisibility = .hidden
            window.styleMask.insert(.fullSizeContentView)
            window.contentMinSize = NSSize(width: 1040, height: 620)
            window.isMovableByWindowBackground = false
            window.backgroundColor = NSColor(srgbRed: 11 / 255, green: 18 / 255, blue: 23 / 255, alpha: 1)
            TrafficLights.follow(window)
            // Nothing typed into at start: the search field would take the keys the list
            // answers (space, delete, the arrows).
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) { window.makeFirstResponder(nil) }
            // For screenshots: `-windowSize 1040x660`, set once the window has its restored
            // frame (SwiftUI puts that back after this first pass).
            if let size = UserDefaults.standard.string(forKey: "windowSize")?.split(separator: "x").compactMap({ Double($0) }), size.count == 2 {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) {
                    window.setContentSize(NSSize(width: size[0], height: size[1]))
                    window.center()
                    TrafficLights.place(window)
                }
            }
        }
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {}
}

/// The traffic lights in the header's middle: 12-point lights 20 apart from 20 in, centred on
/// the 60-point header, placed again after every resize and after full screen.
@MainActor
enum TrafficLights {
    static let centreX: CGFloat = 26
    static let centreY: CGFloat = 30
    private static var watched: Set<ObjectIdentifier> = []

    static func follow(_ window: NSWindow) {
        place(window)
        guard watched.insert(ObjectIdentifier(window)).inserted else { return }
        for name in [NSWindow.didResizeNotification, NSWindow.didEndLiveResizeNotification, NSWindow.didExitFullScreenNotification, NSWindow.didBecomeKeyNotification] {
            NotificationCenter.default.addObserver(forName: name, object: window, queue: .main) { [weak window] _ in
                MainActor.assumeIsolated {
                    if let window { place(window) }
                }
            }
        }
    }

    static func place(_ window: NSWindow) {
        guard !window.styleMask.contains(.fullScreen),
              let close = window.standardWindowButton(.closeButton),
              let mini = window.standardWindowButton(.miniaturizeButton),
              let zoom = window.standardWindowButton(.zoomButton),
              let container = close.superview?.superview
        else { return }
        let bar = centreY + close.frame.height / 2
        var frame = container.frame
        frame.size.height = bar
        frame.origin.y = window.frame.height - bar
        container.frame = frame
        for (i, button) in [close, mini, zoom].enumerated() {
            button.setFrameOrigin(NSPoint(x: centreX + 20 * CGFloat(i) - button.frame.width / 2, y: 0))
        }
    }
}

/// Where the window is dragged from: the header's empty space and the wordmark. A double
/// click zooms or minimises it, as the system's setting says for a title bar.
struct WindowDragArea: NSViewRepresentable {
    final class DragView: NSView {
        override func mouseDown(with event: NSEvent) {
            guard let window else { return }
            if event.clickCount == 2 {
                let action = UserDefaults.standard.string(forKey: "AppleActionOnDoubleClick") ?? "Maximize"
                if action == "Minimize" {
                    window.performMiniaturize(nil)
                } else if action != "None" {
                    window.performZoom(nil)
                }
                return
            }
            window.performDrag(with: event)
        }

        override var mouseDownCanMoveWindow: Bool { true }
    }

    func makeNSView(context: Context) -> DragView { DragView() }
    func updateNSView(_ nsView: DragView, context: Context) {}
}

/// The window while the engine picks up the torrents of the last run: the ground, the
/// wordmark, a strip of cells lit one after another.
public struct Opening: View {
    let strings: Strings

    public init(strings: Strings) {
        self.strings = strings
        BrandFonts.register()
    }

    public var body: some View {
        ZStack {
            Backdrop(downloading: false, seeding: false)
            VStack(spacing: 18) {
                Text(verbatim: "BitSpring Torrent").font(Look.font(.figuresBold, 26))
                OpeningStrip().frame(width: 240, height: 8)
                Text(strings.t("mac.opening")).font(Look.font(.regular, 13.5)).foregroundStyle(Look.mist)
            }
        }
        .foregroundStyle(Look.porcelain)
        .preferredColorScheme(.dark)
        .ignoresSafeArea()
        .background(WindowSetup())
    }
}

private struct OpeningStrip: View {
    var body: some View {
        TimelineView(.animation) { time in
            let t = time.date.timeIntervalSinceReferenceDate
            Canvas { ctx, size in
                let n = 32, gap: CGFloat = 1.5
                let w = (size.width - gap * CGFloat(n - 1)) / CGFloat(n)
                let head = Int(t * 14) % (n + 8)
                for i in 0..<n {
                    let d = head - i
                    let lit = d >= 0 && d < 8 ? 1 - Double(d) / 8 : 0
                    ctx.fill(Path(roundedRect: CGRect(x: CGFloat(i) * (w + gap), y: 0, width: w, height: size.height), cornerRadius: 1),
                             with: .color(lit > 0 ? Look.brass.opacity(0.2 + 0.8 * lit) : Color.white.opacity(0.085)))
                }
            }
        }
        .accessibilityHidden(true)
    }
}
