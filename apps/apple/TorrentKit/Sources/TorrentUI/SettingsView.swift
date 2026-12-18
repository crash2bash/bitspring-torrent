import AppKit
import SwiftUI
import TorrentCore

/// The settings, in the system's own Settings window (⌘,): a native form, applied as they are
/// changed, as a Mac app's settings are. The limits and their schedule are in the session
/// bar's popover, where the speeds are. Four tabs: General (the language first), Folders (the
/// watched ones and the recent ones), Network, and Privacy (what is hidden between peers,
/// and the addresses kept out).
public struct SettingsView: View {
    @Bindable var model: AppModel
    /// The tab shown; `-settingsTab folders` opens on another, for screenshots.
    @State private var tab = UserDefaults.standard.string(forKey: "settingsTab") ?? "general"
    @State private var port = ""
    @State private var ratio = ""
    @State private var minutes = ""
    @State private var proxy = ""
    @State private var network = ""
    @State private var idle = ""
    @State private var slowDownload = ""
    @State private var slowUpload = ""
    @State private var slowSecs = ""
    @State private var dscp = ""
    /// How trackers are asked ("same", "direct" or "own"), and the address of a proxy of
    /// their own, as it is being typed.
    @State private var trackersVia = "same"
    @State private var trackersProxy = ""
    /// Lists typed a line under another, saved when their box is left: the trackers every
    /// new torrent is given, and the names of files that are not fetched unasked.
    @State private var trackersForNew = ""
    @State private var skippedNames = ""
    @FocusState private var typing: Typed?

    private enum Typed { case trackers, skipped }
    /// An address to keep out, as it is being typed, and what the engine said of the last.
    @State private var toBan = ""
    @State private var banError: String?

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
                            Toggle(isOn: Binding(get: { settings.preallocate }, set: { v in model.change { $0.preallocate = v } })) {
                                Text(s.t("settings.preallocate"))
                                Text("\(s.t("settings.preallocateHint")) \(s.t("settings.afterRestart"))")
                            }
                            toggle(s.t("settings.markUnfinished"), "\(s.t("settings.markUnfinishedHint")) \(s.t("settings.afterRestart"))", \.markUnfinished)
                            lines(s.t("settings.skippedNames"), s.t("settings.skippedNamesHint"), $skippedNames, .skipped)
                        }
                        Section(s.t("settings.queue")) {
                            Picker(s.t("settings.active"), selection: Binding(get: { settings.activeDownloads ?? 0 }, set: { v in model.change { $0.activeDownloads = v == 0 ? nil : v } })) {
                                Text(s.t("settings.activeAll")).tag(0)
                                ForEach([1, 2, 3, 4, 5, 6, 8, 10, 15, 20], id: \.self) { Text("\($0)").tag($0) }
                            }
                            count(s.t("settings.activeUploads"), s.t("settings.activeUploadsHint"), none: s.t("settings.activeAll"), [1, 2, 3, 4, 5, 6, 8, 10, 15, 20], \.activeUploads)
                            count(s.t("settings.activeTorrents"), s.t("settings.activeTorrentsHint"), none: s.t("seed.noLimit"), [1, 2, 3, 4, 5, 6, 8, 10, 15, 20, 30, 50], \.activeTorrents)
                            // Switched on, it is as the engine would have it: under 2 KiB/s for a minute.
                            Toggle(isOn: Binding(get: { settings.slow != nil }, set: { on in model.change { $0.slow = on ? $0.slow ?? Slow() : nil } })) {
                                Text(s.t("settings.slow"))
                                Text(s.t("settings.slowHint"))
                            }
                            if settings.slow != nil {
                                TextField(s.t("settings.slowDownload"), text: $slowDownload)
                                    .onSubmit { slow { $0.download = kib(slowDownload) ?? $0.download } }
                                TextField(s.t("settings.slowUpload"), text: $slowUpload)
                                    .onSubmit { slow { $0.upload = kib(slowUpload) ?? $0.upload } }
                                TextField(s.t("settings.slowSecs"), text: $slowSecs)
                                    .onSubmit { slow { $0.secs = UInt32(slowSecs).flatMap { $0 > 0 ? $0 : nil } ?? $0.secs } }
                            }
                        }
                        Section(s.t("settings.seedStop")) {
                            TextField(s.t("settings.seedRatio"), text: $ratio, prompt: Text(s.t("seed.noLimit")))
                                .onSubmit { model.change { $0.seedRatio = Float(ratio.replacingOccurrences(of: ",", with: ".")).flatMap { $0 > 0 ? $0 : nil } } }
                            TextField(s.t("settings.seedMinutes"), text: $minutes, prompt: Text(s.t("seed.noLimit")))
                                .onSubmit { model.change { $0.seedMinutes = UInt32(minutes).flatMap { $0 > 0 ? $0 : nil } } }
                            TextField(s.t("settings.seedIdle"), text: $idle, prompt: Text(s.t("seed.noLimit")))
                                .help(s.t("settings.seedIdleHint"))
                                .onSubmit { model.change { $0.seedIdleMinutes = UInt32(idle).flatMap { $0 > 0 ? $0 : nil } } }
                            Text(s.t("settings.seedNote")).font(.callout).foregroundStyle(.secondary)
                            Picker(s.t("settings.seededThen"), selection: Binding(get: { settings.seededThen }, set: { v in model.change { $0.seededThen = v } })) {
                                ForEach(["stop", "remove", "remove_with_files", "super_seed"], id: \.self) { Text(s.t("settings.seededThen.\($0)")).tag($0) }
                            }
                            // Files deleted with nobody asked: said for as long as it is chosen.
                            if settings.seededThen == "remove_with_files" {
                                Label(s.t("settings.seededThenWarn"), systemImage: "exclamationmark.triangle.fill")
                                    .font(.callout)
                                    .foregroundStyle(.red)
                            }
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
                            count(s.t("settings.connections"), s.t("settings.connectionsHint"), none: s.t("settings.auto"), [100, 200, 300, 500, 1000, 2000], \.connections)
                            count(s.t("settings.uploadSlots"), s.t("settings.uploadSlotsHint"), none: s.t("settings.auto"), [2, 4, 6, 8, 12, 20], \.uploadSlots)
                            count(s.t("settings.uploadSlotsAll"), s.t("settings.uploadSlotsAllHint"), none: s.t("seed.noLimit"), [4, 8, 12, 20, 30, 50, 100], \.uploadSlotsAll)
                            TextField(text: $dscp, prompt: Text(s.t("settings.dscpNone"))) {
                                Text(s.t("settings.dscp"))
                                Text(s.t("settings.dscpHint"))
                            }
                            .onSubmit { model.change { $0.dscp = Int(dscp.trimmingCharacters(in: .whitespaces)).map { min(max($0, 0), 63) } } }
                            toggle(s.t("settings.upnp"), s.t("settings.upnpHint"), \.upnp)
                            toggle(s.t("settings.utp"), s.t("settings.utpHint"), \.utp)
                            toggle(s.t("settings.dht"), s.t("settings.dhtHint"), \.dht)
                            toggle(s.t("settings.lsd"), s.t("settings.lsdHint"), \.localDiscovery)
                            TextField(s.t("settings.proxy"), text: $proxy, prompt: Text(verbatim: "socks5://host:port"))
                                .autocorrectionDisabled()
                                .help(s.t("settings.proxyHint"))
                                .onSubmit { model.change { $0.proxy = proxy.trimmingCharacters(in: .whitespaces).isEmpty ? nil : proxy } }
                            Picker(selection: Binding(get: { trackersVia }, set: { way in
                                trackersVia = way
                                sayTrackers()
                            })) {
                                ForEach(["same", "direct", "own"], id: \.self) { Text(s.t("settings.proxyTrackers.\($0)")).tag($0) }
                            } label: {
                                Text(s.t("settings.proxyTrackers"))
                                Text(s.t("settings.proxyTrackersHint"))
                            }
                            if trackersVia == "own" {
                                TextField(s.t("settings.proxyTrackersAddress"), text: $trackersProxy, prompt: Text(verbatim: "socks5://host:port"))
                                    .autocorrectionDisabled()
                                    .help(s.t("settings.proxyHint"))
                                    .onSubmit { sayTrackers() }
                            }
                            TextField(s.t("settings.network"), text: $network, prompt: Text(verbatim: "utun4, wg0, Wi-Fi"))
                                .autocorrectionDisabled()
                                .help(s.t("settings.networkHint"))
                                .onSubmit {
                                    let name = network.trimmingCharacters(in: .whitespaces)
                                    model.change { $0.network = name.isEmpty ? nil : name }
                                }
                        } footer: {
                            Text(s.t(model.restartPending ? "settings.restartPending" : "settings.restartNote")).foregroundStyle(.secondary)
                        }
                        Section(s.t("trackers.address")) {
                            toggle(s.t("settings.everyTracker"), s.t("settings.everyTrackerHint"), \.announceEveryTracker)
                            toggle(s.t("settings.everyTier"), s.t("settings.everyTierHint"), \.announceEveryTier)
                            toggle(s.t("settings.localTrackers"), s.t("settings.localTrackersHint"), \.localTrackers)
                            lines(s.t("settings.trackersForNew"), s.t("settings.trackersForNewHint"), $trackersForNew, .trackers)
                        }
                    }
                    .formStyle(.grouped)
                    .tabItem { Label(s.t("settings.network"), systemImage: "network") }
                    .tag("network")

                    privacy(settings)
                        .tabItem { Label(s.t("settings.privacy"), systemImage: "hand.raised") }
                        .tag("privacy")
                }
                .onAppear { fill(settings) }
                // A list is saved when its box is left, and when the window is.
                .onChange(of: typing) { was, _ in save(was) }
                .onDisappear { save(.trackers); save(.skipped) }
                // What the engine came to have, when it answers: the boxes say that, and not
                // what was typed into them.
                .onChange(of: settings) { _, now in fill(now) }
            } else {
                ProgressView().padding(60)
            }
        }
        .frame(width: 560, height: 520)
        .task { await model.loadSettings() }
    }

    /// A list typed a line under another, with what it is for under it.
    private func lines(_ title: String, _ hint: String, _ text: Binding<String>, _ box: Typed) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(title)
            TextEditor(text: text)
                .font(.system(.body, design: .monospaced))
                .autocorrectionDisabled()
                .scrollContentBackground(.hidden)
                .padding(.vertical, 4)
                .frame(minHeight: 60, maxHeight: 120)
                .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 6))
                .focused($typing, equals: box)
                .accessibilityLabel(title)
            Text(hint).font(.callout).foregroundStyle(.secondary)
        }
    }

    /// How trackers are asked, said to the engine: a proxy of their own once its address
    /// is typed, and till then nothing.
    private func sayTrackers() {
        model.change { $0.proxyTrackers = Format.proxyTrackers(way: trackersVia, address: trackersProxy, was: $0.proxyTrackers) }
    }

    /// The list typed in a box, said to the engine as it is now. Nothing is said of one
    /// that is as the engine has it.
    private func save(_ box: Typed?) {
        switch box {
        case .trackers: model.change { $0.trackersForNew = Format.lines(trackersForNew, kept: true) }
        case .skipped: model.change { $0.skippedNames = Format.lines(skippedNames) }
        case nil: break
        }
    }

    /// The boxes that are typed into, as the settings have them.
    private func fill(_ settings: TorrentCore.Settings) {
        dscp = settings.dscp.map { "\($0)" } ?? ""
        // Not under the hands of whoever is typing in one.
        if typing != .trackers { trackersForNew = settings.trackersForNew.joined(separator: "\n") }
        if typing != .skipped { skippedNames = settings.skippedNames.joined(separator: "\n") }
        port = "\(settings.listenPort)"
        ratio = settings.seedRatio.map { String(format: "%g", $0) } ?? ""
        minutes = settings.seedMinutes.map { "\($0)" } ?? ""
        idle = settings.seedIdleMinutes.map { "\($0)" } ?? ""
        proxy = settings.proxy ?? ""
        // A proxy of their own chosen and its address not typed yet is left as it is chosen.
        if !(trackersVia == "own" && trackersProxy.trimmingCharacters(in: .whitespaces).isEmpty) {
            trackersVia = Format.trackersVia(settings.proxyTrackers)
            trackersProxy = trackersVia == "own" ? settings.proxyTrackers ?? "" : ""
        }
        network = settings.network ?? ""
        let slow = settings.slow ?? Slow()
        slowDownload = String(format: "%g", Double(slow.download) / 1024)
        slowUpload = String(format: "%g", Double(slow.upload) / 1024)
        slowSecs = "\(slow.secs)"
    }

    /// One thing about what counts as slow is changed, where slow is counted at all. What
    /// was typed and is no number leaves it as it was.
    private func slow(_ change: @escaping (inout Slow) -> Void) {
        model.change { settings in
            guard var slow = settings.slow else { return }
            change(&slow)
            settings.slow = slow
        }
    }

    /// A speed typed in KiB/s, as bytes; nil for nothing that is a number.
    private func kib(_ text: String) -> UInt32? {
        guard let k = Double(text.replacingOccurrences(of: ",", with: ".")), k >= 0, k < 4_000_000 else { return nil }
        return UInt32(k * 1024)
    }

    /// How many of something, or as many as there are (`none`): the round numbers, and the
    /// one the settings have if it is none of them.
    private func count(_ title: String, _ hint: String, none: String, _ round: [Int], _ key: WritableKeyPath<TorrentCore.Settings, Int?>) -> some View {
        let now = model.settings?[keyPath: key] ?? nil
        let values = (round + (now.map { [$0] } ?? [])).reduce(into: [Int]()) { all, n in if !all.contains(n) { all.append(n) } }.sorted()
        return Picker(selection: Binding(get: { now ?? 0 }, set: { v in model.change { $0[keyPath: key] = v == 0 ? nil : v } })) {
            Text(none).tag(0)
            ForEach(values, id: \.self) { Text("\($0)").tag($0) }
        } label: {
            Text(title)
            Text(hint)
        }
    }

    /// What is hidden between peers and us, and the addresses kept out: by a list somebody
    /// else keeps, and by hand.
    private func privacy(_ settings: TorrentCore.Settings) -> some View {
        let s = model.strings
        let session = model.snapshot?.session
        return Form {
            Section {
                Picker(selection: Binding(get: { settings.encryption }, set: { v in model.change { $0.encryption = v } })) {
                    ForEach(["preferred", "required", "off"], id: \.self) { Text(s.t("settings.encryption.\($0)")).tag($0) }
                } label: {
                    Text(s.t("settings.encryption"))
                    Text(s.t("settings.encryptionHint"))
                }
                toggle(s.t("settings.anonymous"), s.t("settings.anonymousHint"), \.anonymous)
            } footer: {
                Text(s.t(model.restartPending ? "settings.restartPending" : "settings.afterRestart")).foregroundStyle(.secondary)
            }

            Section {
                LabeledContent(s.t("settings.ipFilter")) {
                    HStack {
                        Text(settings.ipFilter.map { ($0 as NSString).abbreviatingWithTildeInPath } ?? s.t("settings.ipFilterNone"))
                            .lineLimit(1).truncationMode(.head).foregroundStyle(.secondary)
                            .help(settings.ipFilter ?? "")
                        Button(s.t("settings.choose")) { chooseIpFilter() }
                        if settings.ipFilter != nil {
                            Button { model.readIpFilterAgain() } label: { Image(systemName: "arrow.clockwise") }
                                .buttonStyle(.borderless)
                                .help(s.t("settings.ipFilterReloadHint"))
                                .accessibilityLabel(s.t("settings.ipFilterReload"))
                            Button { model.change { $0.ipFilter = nil } } label: { Image(systemName: "xmark.circle.fill") }
                                .buttonStyle(.borderless)
                                .accessibilityLabel(s.t("settings.ipFilterClear"))
                        }
                    }
                }
                if let why = session?.ipFilterFailed {
                    Label(s.t("settings.ipFilterFailed", ["why": why]), systemImage: "exclamationmark.triangle.fill")
                        .font(.callout)
                        .foregroundStyle(.red)
                }
                VStack(alignment: .leading, spacing: 2) {
                    Text((session?.keptOut ?? 0) > 0 ? s.plural("settings.keptOut", session?.keptOut ?? 0) : s.t("settings.keptOutNone"))
                    if let unread = session?.ipFilterLinesUnread, unread > 0 {
                        Text(s.plural("settings.ipFilterUnread", unread))
                    }
                }
                .font(.callout)
                .foregroundStyle(.secondary)
            } header: {
                Text(s.t("settings.keptOutTitle"))
            } footer: {
                Text(s.t("settings.ipFilterHint")).foregroundStyle(.secondary)
            }

            Section {
                if settings.banned.isEmpty {
                    Text(s.t("settings.bannedNone")).foregroundStyle(.secondary)
                }
                ForEach(settings.banned, id: \.self) { address in
                    HStack(spacing: 8) {
                        Text(verbatim: address).monospacedDigit().textSelection(.enabled)
                        Spacer(minLength: 0)
                        Button { keepOut([address], letIn: true) } label: {
                            Image(systemName: "minus.circle.fill").foregroundStyle(.secondary)
                        }
                        .buttonStyle(.borderless)
                        .help(s.t("settings.unban"))
                        .accessibilityLabel(s.t("settings.unbanOne", ["address": address]))
                    }
                }
                HStack(spacing: 8) {
                    TextField(s.t("settings.ban"), text: $toBan, prompt: Text(verbatim: "1.2.3.4, 1.2.3.0/24"))
                        .labelsHidden()
                        .autocorrectionDisabled()
                        .onSubmit { ban() }
                    Button(s.t("settings.ban")) { ban() }
                        .disabled(toBan.trimmingCharacters(in: .whitespaces).isEmpty)
                }
                if let banError {
                    Text(banError).font(.callout).foregroundStyle(.red)
                }
            } header: {
                Text(s.t("settings.banned"))
            } footer: {
                Text("\(s.t("settings.bannedHint")) \(s.t("settings.keptOutNote"))").foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
    }

    /// Those typed are named to the engine at once; the box keeps what it would not take.
    private func ban() {
        keepOut(toBan.split(separator: ",").map(String.init), letIn: false)
    }

    private func keepOut(_ addresses: [String], letIn: Bool) {
        Task {
            banError = await model.keepOut(addresses, letIn: letIn)
            if banError == nil, !letIn { toBan = "" }
        }
    }

    private func chooseIpFilter() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = false
        panel.canChooseFiles = true
        panel.message = model.strings.t("settings.ipFilterHint")
        if panel.runModal() == .OK, let url = panel.url {
            model.change { $0.ipFilter = url.path(percentEncoded: false) }
        }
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
