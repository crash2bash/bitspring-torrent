import AppKit
import SwiftUI
import TorrentCore

/// The settings, in the system's own Settings window (⌘,): a native form, applied as they are
/// changed, as a Mac app's settings are. The limits and their schedule are in the session
/// bar's popover, where the speeds are.
public struct SettingsView: View {
    @Bindable var model: AppModel
    @State private var port = ""
    @State private var ratio = ""
    @State private var minutes = ""
    @State private var proxy = ""

    public init(model: AppModel) {
        self.model = model
    }

    public var body: some View {
        let s = model.strings
        Group {
            if let settings = model.settings {
                TabView {
                    Form {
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
                            TextField(s.t("settings.seedRatio"), text: $ratio)
                                .onSubmit { model.change { $0.seedRatio = Float(ratio.replacingOccurrences(of: ",", with: ".")).flatMap { $0 > 0 ? $0 : nil } } }
                            TextField(s.t("settings.seedMinutes"), text: $minutes)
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
                }
                .onAppear {
                    port = "\(settings.listenPort)"
                    ratio = settings.seedRatio.map { String(format: "%g", $0) } ?? ""
                    minutes = settings.seedMinutes.map { "\($0)" } ?? ""
                    proxy = settings.proxy ?? ""
                }
            } else {
                ProgressView().padding(60)
            }
        }
        .frame(width: 560, height: 520)
        .task { await model.loadSettings() }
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
