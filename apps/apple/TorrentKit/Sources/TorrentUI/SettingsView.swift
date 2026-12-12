import AppKit
import SwiftUI
import TorrentCore

/// The settings, in the system's own Settings window (⌘,): a native form, applied as they are
/// changed, as a Mac app's settings are. The limits and their schedule are in the session
/// bar's popover, where the speeds are. Three tabs: General (the language first), Folders (the
/// watched ones and the recent ones), Network.
public struct SettingsView: View {
    @Bindable var model: AppModel
    /// The tab shown; `-settingsTab folders` opens on another, for screenshots.
    @State private var tab = UserDefaults.standard.string(forKey: "settingsTab") ?? "general"
    @State private var port = ""
    @State private var ratio = ""
    @State private var minutes = ""
    @State private var proxy = ""
    @State private var network = ""

    public init(model: AppModel) {
        self.model = model
    }

    public var body: some View {
        let s = model.strings
        Group {
            if let settings = model.settings {
                TabView(selection: $tab) {
                    Form {
                        Section {
                            Picker(s.t("settings.language"), selection: Binding(get: { model.language ?? "" }, set: { model.setLanguage($0.isEmpty ? nil : $0) })) {
                                Text(verbatim: "\(s.t("settings.systemLanguage")) (\(s.systemLanguage))").tag("")
                                Divider()
                                ForEach(Strings.languages, id: \.code) { Text(verbatim: $0.name).tag($0.code) }
                            }
                        } footer: {
                            Text(s.t("mac.languageNote")).foregroundStyle(.secondary)
                        }
                        Section(s.t("settings.downloads")) {
                            LabeledContent(s.t("settings.folder")) {
                                HStack {
                                    Text(settings.downloadFolder).lineLimit(1).truncationMode(.head).foregroundStyle(.secondary)
                                    Button(s.t("settings.choose")) { chooseFolder() }
                                }
                            }
                            Picker(s.t("settings.active"), selection: Binding(get: { settings.activeDownloads ?? 0 }, set: { v in model.change { $0.activeDownloads = v == 0 ? nil : v } })) {
                                Text(s.t("settings.activeAll")).tag(0)
                                ForEach([1, 2, 3, 4, 5, 6, 8, 10, 15, 20], id: \.self) { Text("\($0)").tag($0) }
                            }
                        }
                        Section(s.t("settings.seedStop")) {
                            TextField(s.t("settings.seedRatio"), text: $ratio, prompt: Text(s.t("seed.noLimit")))
                                .onSubmit { model.change { $0.seedRatio = Float(ratio.replacingOccurrences(of: ",", with: ".")).flatMap { $0 > 0 ? $0 : nil } } }
                            TextField(s.t("settings.seedMinutes"), text: $minutes, prompt: Text(s.t("seed.noLimit")))
                                .onSubmit { model.change { $0.seedMinutes = UInt32(minutes).flatMap { $0 > 0 ? $0 : nil } } }
                            Text(s.t("settings.seedNote")).font(.callout).foregroundStyle(.secondary)
                        }
                        Section(s.t("settings.playing")) {
                            LabeledContent(s.t("settings.player")) {
                                HStack {
                                    Text(settings.videoPlayer ?? s.t("settings.playerAuto")).lineLimit(1).truncationMode(.head).foregroundStyle(.secondary)
                                    Button(s.t("settings.choose")) { choosePlayer() }
                                    if settings.videoPlayer != nil {
                                        Button { model.change { $0.videoPlayer = nil } } label: { Image(systemName: "xmark.circle.fill") }
                                            .buttonStyle(.borderless)
                                    }
                                }
                            }
                        }
                    }
                    .formStyle(.grouped)
                    .tabItem { Label(s.t("settings.general"), systemImage: "gearshape") }
                    .tag("general")

                    folders(settings)
                        .tabItem { Label(s.t("mac.folders"), systemImage: "folder") }
                        .tag("folders")

                    Form {
                        Section {
                            TextField(s.t("settings.port"), text: $port)
                                .onSubmit {
                                    if let p = UInt16(port), p >= 1024 { model.change { $0.listenPort = p } } else { port = "\(settings.listenPort)" }
                                }
                            Picker(s.t("settings.peers"), selection: Binding(get: { settings.peersPerTorrent ?? 0 }, set: { v in model.change { $0.peersPerTorrent = v == 0 ? nil : v } })) {
                                Text(s.t("settings.auto")).tag(0)
                                ForEach([20, 50, 100, 200, 500], id: \.self) { Text("\($0)").tag($0) }
                            }
                            toggle(s.t("settings.upnp"), s.t("settings.upnpHint"), \.upnp)
                            toggle(s.t("settings.utp"), s.t("settings.utpHint"), \.utp)
                            toggle(s.t("settings.dht"), s.t("settings.dhtHint"), \.dht)
                            toggle(s.t("settings.lsd"), s.t("settings.lsdHint"), \.localDiscovery)
                            TextField(s.t("settings.proxy"), text: $proxy, prompt: Text(verbatim: "socks5://host:port"))
                                .onSubmit { model.change { $0.proxy = proxy.trimmingCharacters(in: .whitespaces).isEmpty ? nil : proxy } }
                            TextField(s.t("settings.network"), text: $network, prompt: Text(verbatim: "utun4, wg0, Wi-Fi"))
                                .autocorrectionDisabled()
                                .help(s.t("settings.networkHint"))
                                .onSubmit {
                                    let name = network.trimmingCharacters(in: .whitespaces)
                                    model.change { $0.network = name.isEmpty ? nil : name }
                                }
                        } footer: {
                            Text(s.t("settings.restartNote")).foregroundStyle(.secondary)
                        }
                        Section(s.t("trackers.address")) {
                            toggle(s.t("settings.everyTracker"), s.t("settings.everyTrackerHint"), \.announceEveryTracker)
                            toggle(s.t("settings.everyTier"), s.t("settings.everyTierHint"), \.announceEveryTier)
                            toggle(s.t("settings.localTrackers"), s.t("settings.localTrackersHint"), \.localTrackers)
                        }
                    }
                    .formStyle(.grouped)
                    .tabItem { Label(s.t("settings.network"), systemImage: "network") }
                    .tag("network")
                }
                .onAppear {
                    port = "\(settings.listenPort)"
                    ratio = settings.seedRatio.map { String(format: "%g", $0) } ?? ""
                    minutes = settings.seedMinutes.map { "\($0)" } ?? ""
                    proxy = settings.proxy ?? ""
                    network = settings.network ?? ""
                }
            } else {
                ProgressView().padding(60)
            }
        }
        .frame(width: 560, height: 520)
        .task { await model.loadSettings() }
    }

    /// The watched folders, each with the category its torrents go to, and the folders saved
    /// into of late, as the add sheet offers them.
    private func folders(_ settings: TorrentCore.Settings) -> some View {
        let s = model.strings
        // The categories there are now (they are made where they are used), and any a watched
        // folder names that has gone since, so its picker still shows it.
        var categories = (model.snapshot?.categories ?? settings.categories).map(\.name)
        for w in settings.watch { if let c = w.category, !categories.contains(c) { categories.append(c) } }
        return Form {
            Section {
                if settings.watch.isEmpty {
                    Text(s.t("mac.watchNone")).foregroundStyle(.secondary)
                }
                ForEach(settings.watch, id: \.folder) { w in
                    HStack(spacing: 8) {
                        folderLine(w.folder)
                        if !categories.isEmpty {
                            Picker(s.t("category.of"), selection: Binding(get: { w.category ?? "" }, set: { v in
                                model.change { all in
                                    if let i = all.watch.firstIndex(where: { $0.folder == w.folder }) { all.watch[i].category = v.isEmpty ? nil : v }
                                }
                            })) {
                                Text(s.t("category.none")).tag("")
                                Divider()
                                ForEach(categories, id: \.self) { Text(verbatim: $0).tag($0) }
                            }
                            .labelsHidden()
                            .fixedSize()
                        }
                        Button { model.change { $0.watch.removeAll { $0.folder == w.folder } } } label: {
                            Image(systemName: "minus.circle.fill").foregroundStyle(.secondary)
                        }
                        .buttonStyle(.borderless)
                        .help(s.t("watch.removeOne"))
                        .accessibilityLabel(s.t("watch.remove", ["folder": w.folder]))
                    }
                }
                Button { watchFolder() } label: { Label(s.t("watch.add"), systemImage: "plus") }
                    .buttonStyle(.borderless)
                    .foregroundStyle(.tint)
            } header: {
                Text(s.t("watch.title"))
            } footer: {
                Text(s.t("watch.note")).foregroundStyle(.secondary)
            }

            Section {
                if settings.recentFolders.isEmpty {
                    Text(s.t("mac.recentNone")).foregroundStyle(.secondary)
                }
                ForEach(settings.recentFolders, id: \.self) { f in
                    HStack(spacing: 8) {
                        folderLine(f)
                        Button { model.forgetFolders(f) } label: {
                            Label(s.t("mac.forget"), systemImage: "xmark.circle.fill")
                        }
                        .buttonStyle(.borderless)
                        .foregroundStyle(.secondary)
                        .accessibilityLabel(s.t("mac.forgetFolder", ["folder": f]))
                    }
                }
            } header: {
                HStack {
                    Text(s.t("add.recent"))
                    Spacer()
                    if !settings.recentFolders.isEmpty {
                        Button(s.t("add.forgetRecent")) { model.forgetFolders(nil) }
                            .controlSize(.small)
                    }
                }
            } footer: {
                Text(s.t("mac.recentNote")).foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
    }

    /// A folder as Finder would name it: the home folder as ~, the parents dimmed, the folder
    /// itself plain; cut at the start when long, so its own name stays.
    private func folderLine(_ path: String) -> some View {
        let short = (path as NSString).abbreviatingWithTildeInPath
        let name = (short as NSString).lastPathComponent
        let parent = String(short.dropLast(name.count))
        return HStack(spacing: 8) {
            Image(systemName: "folder.fill").foregroundStyle(.blue)
            (Text(verbatim: parent).foregroundStyle(.secondary) + Text(verbatim: name))
                .lineLimit(1)
                .truncationMode(.head)
                .help(path)
            Spacer(minLength: 0)
        }
    }

    private func watchFolder() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        panel.message = model.strings.t("watch.choose")
        if panel.runModal() == .OK, let url = panel.url {
            let path = url.path(percentEncoded: false)
            let folder = path.count > 1 && path.hasSuffix("/") ? String(path.dropLast()) : path
            model.change { s in
                if !s.watch.contains(where: { $0.folder == folder }) { s.watch.append(WatchFolder(folder: folder)) }
            }
        }
    }

    private func toggle(_ title: String, _ hint: String, _ key: WritableKeyPath<TorrentCore.Settings, Bool>) -> some View {
        Toggle(isOn: Binding(get: { model.settings?[keyPath: key] ?? false }, set: { v in model.change { $0[keyPath: key] = v } })) {
            Text(title)
            Text(hint)
        }
    }

    private func chooseFolder() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        if panel.runModal() == .OK, let url = panel.url {
            model.change { $0.downloadFolder = url.path(percentEncoded: false) }
        }
    }

    private func choosePlayer() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.application, .unixExecutable]
        panel.directoryURL = URL(filePath: "/Applications")
        if panel.runModal() == .OK, let url = panel.url {
            model.change { $0.videoPlayer = url.path(percentEncoded: false) }
        }
    }
}
