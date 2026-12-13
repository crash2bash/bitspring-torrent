import AppKit
import SwiftUI
import TorrentCore

/// What one torrent is doing, read like an instrument: its name, the display with its speed
/// and its pieces, what can be done to it, and its files, peers and trackers.
struct Inspector: View {
    @Bindable var model: AppModel
    /// (`-tab speed` and the like opens on that tab, for screenshots.)
    @State private var tab = UserDefaults.standard.string(forKey: "tab") ?? "files"
    /// How tall the card's top is, and how far it has scrolled: the tabs are pinned past it.
    @State private var headTall: CGFloat = 600
    @State private var scrolled: CGFloat = 0

    var body: some View {
        if let t = model.focused {
            let s = model.strings
            let d = model.details?.summary.id == t.id ? model.details : nil
            // The whole card scrolls; its tabs stay pinned to the top while the page under
            // them goes by, so a long page never hides where one is.
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0, pinnedViews: [.sectionHeaders]) {
                    VStack(alignment: .leading, spacing: 0) {
                        HStack(spacing: 7) {
                            Image(systemName: "folder").font(.system(size: 11.5))
                            if let c = t.category {
                                Text(c)
                                Text(s.t("mac.in")).foregroundStyle(Look.mistDim)
                            }
                            Text(shortFolder(t.outputFolder)).lineLimit(1).truncationMode(.head)
                        }
                        .font(Look.font(.regular, 13))
                        .foregroundStyle(Look.mist)
                        Text(t.name)
                            .font(Look.font(.figuresBold, 28))
                            .lineLimit(2)
                            .lineSpacing(-2)
                            .padding(.top, 8)
                            .textSelection(.enabled)
                        HStack(spacing: 14) {
                            Text(Format.size(t.totalBytes, s)).font(Look.font(.medium, 13.5)).foregroundStyle(Look.porcelain)
                            if let d { Text(s.plural("add.files", d.files.count)) }
                            if let d, d.private { Text(s.t("mac.private")) }
                        }
                        .font(Look.font(.regular, 13.5))
                        .foregroundStyle(Look.mist)
                        .padding(.top, 6)

                        Instrument(t: t, d: d, s: s)
                            .padding(.top, 16)
                        Actions(model: model, t: t, d: d)
                            .padding(.top, 14)
                    }
                    .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { headTall = $0 }
                    Section {
                        Group {
                            switch tab {
                            case "peers": CardPeers(model: model, t: t, d: d)
                            case "trackers": CardTrackers(model: model, t: t, d: d)
                            case "speed": CardSpeed(model: model, t: t)
                            case "info": CardInfo(model: model, t: t, d: d)
                            default: Files(model: model, t: t, d: d)
                            }
                        }
                        // A tab's page cross-fades into the next, carried by the pills' animation.
                        .id(tab)
                        .transition(.opacity)
                        .padding(.top, 10)
                        .padding(.bottom, 24)
                    } header: {
                        CardTabs(t: t, d: d, s: s, tab: $tab, pinned: scrolled > headTall + 1)
                    }
                }
            }
            .scrollIndicators(.never)
            .onScrollGeometryChange(for: CGFloat.self) { $0.contentOffset.y } action: { _, y in scrolled = y }
            .padding(.top, 2)
            .frame(maxHeight: .infinity, alignment: .top)
            .id(t.id)
            .transition(.opacity)
        } else {
            Text(model.strings.t("mac.noneSelected"))
                .foregroundStyle(Look.mistDim)
                .multilineTextAlignment(.center)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    /// The last two folders of a path: "Media / Films".
    private func shortFolder(_ path: String) -> String {
        path.split(separator: "/").suffix(2).joined(separator: " / ")
    }
}

// MARK: - The instrument

/// One pane of glass with a dark display set in it: the one bold thing of the window.
private struct Instrument: View {
    let t: TorrentSummary
    let d: TorrentDetails?
    let s: Strings

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 9) {
                Circle().fill(tone).frame(width: 7, height: 7).shadow(color: tone.opacity(0.7), radius: 4)
                Text(stateWords).font(Look.font(.semibold, 14)).foregroundStyle(tone)
                Spacer(minLength: 8)
                if t.state.isRunning {
                    Text(s.t("mac.peersOf", ["connected": t.peersConnected, "seen": max(t.peersSeen, t.peersConnected)]))
                        .font(Look.font(.regular, 13))
                        .foregroundStyle(Look.mist)
                }
            }
            VStack(alignment: .leading, spacing: 0) {
                HStack(alignment: .lastTextBaseline) {
                    let big = bigFigure
                    // No rolling digits, as in the session bar: a speed animated at every
                    // change kept a third of a core busy drawing.
                    HStack(alignment: .lastTextBaseline, spacing: 5) {
                        Text(big.number)
                            .font(Look.font(.figuresBold, 50))
                        Text(big.unit)
                            .font(Look.font(.figures, 18))
                            .foregroundStyle(Look.mist)
                    }
                    Spacer(minLength: 8)
                    VStack(alignment: .trailing, spacing: 2) {
                        if t.state == .downloading, t.etaSecs != nil {
                            (Text(Format.eta(t.etaSecs, s)).font(Look.font(.figuresBold, 17)).foregroundColor(Look.porcelain)
                                + Text(" " + s.t("mac.left")))
                        }
                        if t.uploadSpeed > 0 && t.state == .downloading {
                            (Text("↑ " + Format.speed(t.uploadSpeed, s)).font(Look.font(.figures, 13.5)).foregroundColor(Look.patina)
                                + Text(" " + s.t("mac.toOthers")))
                        }
                    }
                    .font(Look.font(.regular, 13))
                    .foregroundStyle(Look.mist)
                    .padding(.bottom, 3)
                }
                Mosaic(pieces: d?.pieces ?? t.pieces, chosen: d?.piecesChosen ?? [], fraction: t.fraction, tone: PieceTone.lit(t.state))
                    .frame(height: 9 * 5 + 8 * 1.5)
                    .padding(.top, 13)
                HStack {
                    legend(s.t("mac.received"), s.t("details.of", ["done": Format.size(t.progressBytes, s), "total": Format.size(t.totalBytes, s)]))
                    Spacer(minLength: 6)
                    legend(s.t("mac.sent"), Format.size(t.uploadedBytes, s))
                    Spacer(minLength: 6)
                    legend(s.t("mac.ratio"), ratio)
                }
                .padding(.top, 10)
            }
            .padding(.horizontal, 15)
            .padding(.top, 13)
            .padding(.bottom, 12)
            .sunk()
            .padding(.top, 11)
            if let line = promise {
                Text(line.text)
                    .font(Look.font(.regular, 13))
                    .foregroundStyle(line.color)
                    .lineLimit(3)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.top, 10)
            }
        }
        .padding(.horizontal, 16)
        .padding(.top, 13)
        .padding(.bottom, 14)
        .glassPane(in: RoundedRectangle(cornerRadius: 22, style: .continuous))
    }

    /// A figure under the display: on one line where there is room, its label above it where
    /// there is not.
    private func legend(_ label: String, _ value: String) -> some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 5) {
                Text(label).font(Look.font(.regular, 12)).foregroundStyle(Look.mistDim)
                Text(value).font(Look.font(.figures, 13)).foregroundStyle(Look.mist)
            }
            VStack(alignment: .leading, spacing: 0) {
                Text(label).font(Look.font(.regular, 12)).foregroundStyle(Look.mistDim)
                Text(value).font(Look.font(.figures, 13)).foregroundStyle(Look.mist)
            }
        }
        .lineLimit(1)
    }

    private var tone: Color {
        if t.isAway { return Look.mist }
        return switch t.state {
        case .downloading, .checking: Look.brass
        case .seeding: Look.patina
        case .error: Look.alarm
        case .completed: Look.porcelain
        default: Look.mistDim
        }
    }

    private var stateWords: String {
        if t.isAway { return s.t(t.awayKey.words) }
        if t.state == .downloading && t.inOrder { return s.t("mac.inOrder") }
        if t.state == .moving, let m = t.moving {
            return s.t("move.running", ["percent": Format.percent(m.movedBytes, m.totalBytes), "moved": Format.size(m.movedBytes, s), "total": Format.size(m.totalBytes, s)])
        }
        return s.t("state.\(t.state.rawValue)")
    }

    /// The figure the display is for: what arrives while it downloads, what is given while it
    /// seeds, how much is there when it stands still.
    private var bigFigure: (number: String, unit: String) {
        switch t.state {
        case .downloading: return Format.speedParts(t.downloadSpeed, s)
        case .seeding: return Format.speedParts(t.uploadSpeed, s)
        default:
            let p = Format.percent(t.progressBytes, t.totalBytes).replacingOccurrences(of: " %", with: "")
            return (p.isEmpty ? "0" : p, "%")
        }
    }

    private var ratio: String {
        let r = Format.ratio(t.uploadedBytes, max(t.progressBytes, 1), s)
        return r.isEmpty ? "0" : r
    }

    /// The line under the display: how much of a film is there from its start, or what is wrong.
    private var promise: (text: String, color: Color)? {
        if t.isAway { return (s.t(t.awayKey.hint), Look.mist) }
        if t.state == .error, let e = t.error { return (e, Look.alarm) }
        // Why nothing is coming, if nothing is: after how much of a film is there, which
        // is then all there is of it for now.
        let holdup = t.holdup.map { s.t("holdup.\($0.why)") }
        if t.inOrder, t.state == .downloading || t.state == .paused, let d, let file = d.playFile, let ahead = ahead(d, file: file), ahead > 0.005 {
            let there = s.t("mac.ahead", ["percent": "\(Int(ahead * 100)) %"])
            return (holdup.map { "\(there). \($0)" } ?? there, Look.brass)
        }
        return holdup.map { ($0, Look.mist) }
    }

    /// How much of a file is on disk in one run from its first byte, 0...1.
    private func ahead(_ d: TorrentDetails, file: Int) -> Double? {
        let files = d.files.sorted { $0.index < $1.index }
        guard let f = files.first(where: { $0.index == file }), f.length > 0, !d.pieces.isEmpty else { return nil }
        let total = files.reduce(UInt64(0)) { $0 + $1.length }
        let start = files.prefix { $0.index != file }.reduce(UInt64(0)) { $0 + $1.length }
        let per = Double(total) / Double(d.pieces.count)
        let first = Int(Double(start) / per)
        var run = first
        while run < d.pieces.count && d.pieces[run] == 255 { run += 1 }
        let bytes = Double(run) * per - Double(start)
        return min(1, max(0, bytes / Double(f.length)))
    }
}

/// The torrent's pieces as a mosaic, first byte to last, read left to right and down: brass
/// where they are on disk, a lit edge where a piece is arriving, faint where nobody asked.
struct Mosaic: View {
    let pieces: [UInt8]
    let chosen: [Bool]
    let fraction: Double
    var tone: Color = Look.brass
    var columns = 46
    var rows = 9

    var body: some View {
        Canvas { ctx, size in
            let gap: CGFloat = 1.5
            let n = columns * rows
            let w = (size.width - gap * CGFloat(columns - 1)) / CGFloat(columns)
            let h = (size.height - gap * CGFloat(rows - 1)) / CGFloat(rows)
            let values = pieces.isEmpty ? (0..<n).map { Double($0) < fraction * Double(n) ? 1.0 : 0 } : resample(pieces, to: n)
            // A cell is left out (a thin line) where nothing in it was chosen and nothing is there.
            let left: (Int) -> Bool = { i in
                guard !chosen.isEmpty else { return false }
                let a = i * chosen.count / n, b = max(a + 1, (i + 1) * chosen.count / n)
                return !chosen[a..<min(b, chosen.count)].contains(true)
            }
            for i in 0..<n {
                let r = CGRect(x: CGFloat(i % columns) * (w + gap), y: CGFloat(i / columns) * (h + gap), width: w, height: h)
                if values[i] <= 0 && left(i) {
                    ctx.fill(Path(CGRect(x: r.minX, y: r.midY - 1, width: r.width + gap, height: 2)), with: .color(PieceTone.left))
                } else {
                    ctx.fill(Path(roundedRect: r, cornerRadius: 1), with: .color(PieceTone.cell(values[i], tone)))
                }
            }
        }
        .animation(.easeOut(duration: 0.5), value: pieces)
        .accessibilityElement()
        .accessibilityLabel(Text("\(Int(fraction * 100)) %"))
    }
}

// MARK: - What can be done

private struct Actions: View {
    let model: AppModel
    let t: TorrentSummary
    let d: TorrentDetails?
    /// The torrents a new category is being named for, kept while the prompt is up.
    @State private var namingFor: [String] = []
    @State private var naming = false

    var body: some View {
        let s = model.strings
        HStack(spacing: 9) {
            if let d, let file = d.playFile, d.files.first(where: { $0.index == file })?.kind == .video {
                Button {
                    model.play(t.id, file: file)
                } label: {
                    // "Watch in BitSpring Video", or just "Watch" where that does not fit.
                    ViewThatFits(in: .horizontal) {
                        Label(s.t("mac.watchIn"), systemImage: "play.fill").labelStyle(KeyLabel()).fixedSize()
                        Label(s.t("action.watch"), systemImage: "play.fill").labelStyle(KeyLabel()).fixedSize()
                    }
                    .frame(maxWidth: .infinity)
                }
                .buttonStyle(PillButton(kind: .watch))
                .frame(height: 40)
                pauseKey(s, round: true)
            } else {
                pauseKey(s, round: false)
            }
            Button { model.reveal(t.id) } label: { Image(systemName: "folder").font(.system(size: 14)) }
                .buttonStyle(GlassKey(height: 40, round: true))
                .help(s.t("action.reveal"))
                .accessibilityLabel(s.t("action.reveal"))
            Menu {
                RowMenu(model: model, t: t) { namingFor = $0; naming = true }
            } label: {
                Image(systemName: "ellipsis").font(.system(size: 14, weight: .semibold))
            }
            .menuStyle(.button)
            .menuIndicator(.hidden)
            .buttonStyle(GlassKey(height: 40, round: true))
            .fixedSize()
        }
        .modifier(NewCategory(asking: $naming, strings: s) { name in model.setCategory(namingFor, name) })
    }

    @ViewBuilder
    private func pauseKey(_ s: Strings, round: Bool) -> some View {
        let running = t.state.isRunning || t.state == .queued
        let title = s.t(running ? "action.pause" : "action.resume")
        let symbol = running ? "pause.fill" : "play.fill"
        Button {
            running ? model.pause([t.id]) : model.resume([t.id])
        } label: {
            if round {
                Image(systemName: symbol).font(.system(size: 13))
            } else {
                Label(title, systemImage: symbol).labelStyle(KeyLabel()).frame(maxWidth: .infinity)
            }
        }
        .buttonStyle(GlassKey(height: 40, round: round))
        .help(title)
        .accessibilityLabel(title)
    }
}

// MARK: - The tabs

private struct Files: View {
    let model: AppModel
    let t: TorrentSummary
    let d: TorrentDetails?
    @State private var find = ""

    /// The files shown: those whose name or folder has what is looked for.
    private var shown: [FileEntry] {
        let words = find.lowercased().split(separator: " ")
        return (d?.files ?? []).filter { f in words.allSatisfy { f.path.lowercased().contains($0) } }
    }

    var body: some View {
        let s = model.strings
        // A torrent of many files gets a field to find one in it.
        if (d?.files.count ?? 0) >= 20 {
            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass").font(.system(size: 12, weight: .medium)).foregroundStyle(Look.mistDim)
                TextField(s.t("tree.find"), text: $find).textFieldStyle(.plain).font(Look.font(.regular, 13.5))
                if !find.isEmpty {
                    Text(s.plural("tree.found", shown.count)).font(Look.font(.regular, 12)).foregroundStyle(Look.mistDim)
                }
            }
            .padding(.horizontal, 12)
            .frame(height: 32)
            .glassSurface(Capsule())
            .padding(.bottom, 6)
            if shown.isEmpty {
                Text(s.t("tree.nothing")).font(Look.font(.regular, 13.5)).foregroundStyle(Look.mist).padding(.horizontal, 6).padding(.top, 8)
            }
        }
        LazyVStack(spacing: 0) {
            ForEach(Array(shown.enumerated()), id: \.element.id) { i, f in
                HStack(spacing: 10) {
                    Image(systemName: icon(f)).font(.system(size: 13)).foregroundStyle(Look.mistDim).frame(width: 16)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(f.name)
                            .font(Look.font(.regular, 13.5))
                            .foregroundStyle(f.included ? Look.porcelain : Look.mistDim)
                            .strikethrough(!f.included, color: .white.opacity(0.25))
                            .lineLimit(1)
                            .truncationMode(.middle)
                        if f.path.contains("/") {
                            Text(f.path.split(separator: "/").dropLast().joined(separator: " / "))
                                .font(Look.font(.regular, 11.5)).foregroundStyle(Look.mistDim).lineLimit(1)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    Text(f.included && f.length > 0 && f.progressBytes < f.length ? Format.percent(f.progressBytes, f.length) : Format.size(f.length, s))
                        .font(Look.font(.figures, 13)).foregroundStyle(Look.mist).lineLimit(1)
                    Menu {
                        ForEach([Priority.high, .normal, .low], id: \.self) { p in
                            Toggle(s.t("priority.\(p.rawValue)"), isOn: Binding(get: { f.included && f.priority == p }, set: { _ in model.setFile(t.id, f, priority: p) }))
                        }
                        Divider()
                        Toggle(s.t("mac.skip"), isOn: Binding(get: { !f.included }, set: { _ in model.setFile(t.id, f, priority: nil) }))
                    } label: {
                        PriorityCells(priority: f.included ? f.priority : nil)
                    }
                    .menuStyle(.button)
                    .menuIndicator(.hidden)
                    .buttonStyle(.plain)
                    .fixedSize()
                    .frame(width: 30, alignment: .trailing)
                    .help(s.t("priority.ofFile", ["name": f.name]))
                }
                .padding(.horizontal, 6)
                .frame(minHeight: 38)
                .overlay(alignment: .top) { if i > 0 { Rectangle().fill(Look.rule).frame(height: 1) } }
                .contentShape(Rectangle())
                .contextMenu {
                    if f.kind == .video, f.included {
                        Button(s.t("action.watch")) { model.play(t.id, file: f.index) }
                    }
                    if FileKinds.mayOpen(f) {
                        Button(s.t("files.open")) { model.open(t.id, f) }
                            .disabled(f.progressBytes < f.length)
                    }
                    Button(s.t("action.reveal")) { model.reveal(t.id, path: f.path) }
                    Divider()
                    if f.kind != nil, f.included {
                        Button(s.t("action.stream")) { model.copyStreamAddress(t.id, file: f.index) }
                    }
                    Button(s.t("files.copyPath")) { model.copyPath(t.id, f.path) }
                    Button(s.t("files.copyName")) { model.copy(f.name) }
                }
            }
        }
    }

    private func icon(_ f: FileEntry) -> String {
        switch f.kind {
        case .video: return "film"
        case .audio: return "waveform"
        case nil:
            let ext = (f.name as NSString).pathExtension.lowercased()
            if ["png", "jpg", "jpeg", "gif", "webp", "heic"].contains(ext) { return "photo" }
            if ["srt", "ass", "vtt", "sub", "txt", "nfo", "md"].contains(ext) { return "doc.text" }
            if ["iso", "dmg", "img"].contains(ext) { return "opticaldisc" }
            return "doc"
        }
    }
}
