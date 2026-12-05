import AppKit
import SwiftUI
import TorrentCore
import UniformTypeIdentifiers

/// Making a torrent (design: Make a torrent): of what, where the file goes, the pieces, a
/// comment, the trackers and web seeds, private or not, seeded at once or not; then the reading,
/// and the torrent made with its info hash, its magnet link and its file.
struct CreateSheet: View {
    @Bindable var flow: CreateFlow
    let model: AppModel
    @State private var dropping = false

    var body: some View {
        Group {
            switch flow.stage {
            case .setting, .reading: form
            case .made(let made): result(made)
            }
        }
        .padding(.horizontal, 24)
        .padding(.top, 22)
        .padding(.bottom, 20)
        .frame(width: 640)
        .foregroundStyle(Look.porcelain)
        .preferredColorScheme(.dark)
        .animation(.smooth(duration: 0.3), value: flow.stage)
        .onDrop(of: [.fileURL], isTargeted: $dropping) { providers in
            guard flow.stage == .setting, let p = providers.first else { return false }
            _ = p.loadObject(ofClass: URL.self) { url, _ in
                guard let url else { return }
                Task { @MainActor in flow.take(url) }
            }
            return true
        }
        .overlay {
            if dropping {
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .strokeBorder(Look.patina.opacity(0.8), style: StrokeStyle(lineWidth: 1.5, dash: [7, 6]))
                    .padding(8)
                    .allowsHitTesting(false)
            }
        }
    }

    private var s: Strings { model.strings }

    // MARK: Setting and reading

    private var form: some View {
        VStack(alignment: .leading, spacing: 0) {
            top(icon: "square.grid.2x2", title: s.t("create.title"), line: topLine)
            VStack(alignment: .leading, spacing: 0) {
                fields.padding(.top, 18)
                addresses.padding(.top, 16)
                options.padding(.top, 10)
            }
            .disabled(flow.stage == .reading)
            .opacity(flow.stage == .reading ? 0.5 : 1)
            if flow.stage == .reading {
                reading
            } else {
                foot
            }
        }
    }

    private var topLine: AttributedString {
        guard let m = flow.measured else { return Lit.plain(s.t("mac.create.none")) }
        return Lit.line(s.t("mac.create.measured"), [
            "name": .plain(m.name),
            "size": .lit(Format.size(m.totalBytes, s)),
            "files": .lit(s.plural("create.files", m.files)),
        ])
    }

    private var fields: some View {
        Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 10) {
            GridRow {
                label(s.t("create.of"))
                HStack(spacing: 12) {
                Button(action: choose) {
                    HStack(spacing: 9) {
                        Image(systemName: "folder").font(.system(size: 13))
                        if let path = flow.path {
                            Text(Self.shortPath(path)).lineLimit(1).truncationMode(.head)
                        } else {
                            Text(s.t("create.pathHint")).foregroundStyle(Look.mist)
                        }
                        Spacer(minLength: 6)
                        if let m = flow.measured {
                            Text(s.plural("create.files", m.files)).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mist)
                        }
                    }
                    .frame(maxWidth: .infinity)
                }
                .buttonStyle(FieldKey())
                .help(flow.path ?? s.t("create.pathHint"))
                Button(s.t("mac.create.choose"), action: choose)
                    .buttonStyle(FieldKey())
                    .fixedSize()
                }
                .gridCellColumns(2)
            }
            GridRow {
                label(s.t("mac.create.saveAs"))
                saveMenu.gridCellColumns(2)
            }
            GridRow {
                label(s.t("mac.create.pieces"))
                HStack(spacing: 12) {
                    pieceMenu
                    if let n = flow.pieces {
                        Text(Lit.figures(s.plural("create.pieces", n), size: 12.5)).foregroundStyle(Look.mist)
                    }
                }
                .gridCellColumns(2)
            }
            GridRow {
                label(s.t("create.comment"))
                TextField("", text: $flow.comment)
                    .textFieldStyle(.plain)
                    .font(Look.font(.regular, 13.5))
                    .padding(.horizontal, 14)
                    .frame(height: 34)
                    .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Color.white.opacity(0.07)))
                    .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Look.edge, lineWidth: 1))
                    .gridCellColumns(2)
            }
        }
    }

    private var saveMenu: some View {
        Menu {
            placeButton(.beside, "mac.create.beside").disabled(flow.path == nil)
            placeButton(.desktop, "mac.create.desktop")
            placeButton(.downloads, "mac.create.downloads")
            Button(s.t("mac.create.elsewhere")) { saveElsewhere() }
            Divider()
            placeButton(.nowhere, "mac.create.noFile")
        } label: {
            HStack(spacing: 9) {
                Image(systemName: flow.file == nil ? "doc.badge.ellipsis" : "doc").font(.system(size: 13))
                if let file = flow.file {
                    Text(Self.shortPath(file.path(percentEncoded: false))).lineLimit(1).truncationMode(.head)
                } else {
                    Text(s.t("mac.create.noFile")).foregroundStyle(Look.mist)
                }
                Spacer(minLength: 6)
                Image(systemName: "chevron.down").font(.system(size: 10, weight: .semibold)).foregroundStyle(Look.mist)
            }
            .frame(maxWidth: .infinity)
        }
        .menuStyle(.button)
        .menuIndicator(.hidden)
        .buttonStyle(FieldKey())
        .help(flow.file?.path(percentEncoded: false) ?? "")
    }

    private func placeButton(_ place: CreateFlow.Place, _ key: String) -> some View {
        Toggle(s.t(key), isOn: Binding(get: { flow.place == place }, set: { if $0 { flow.place = place } }))
    }

    private var pieceMenu: some View {
        Menu {
            Toggle(s.t("create.pieceAuto"), isOn: Binding(get: { flow.pieceLength == nil }, set: { if $0 { flow.pieceLength = nil } }))
            Divider()
            ForEach(pieceLengths, id: \.self) { l in
                Toggle(Format.round(UInt64(l), s), isOn: Binding(get: { flow.pieceLength == l }, set: { if $0 { flow.pieceLength = l } }))
            }
        } label: {
            HStack(spacing: 9) {
                if let l = flow.pieceLength {
                    Text(Format.round(UInt64(l), s))
                } else {
                    Text(s.t("create.pieceAuto"))
                    if let l = flow.measured?.pieceLength {
                        Text(Format.round(UInt64(l), s)).font(Look.font(.figures, 12.5)).foregroundStyle(Look.mist)
                    }
                }
                Image(systemName: "chevron.down").font(.system(size: 10, weight: .semibold)).foregroundStyle(Look.mist)
            }
        }
        .menuStyle(.button)
        .menuIndicator(.hidden)
        .buttonStyle(FieldKey())
        .fixedSize()
    }

    /// The trackers (an empty line begins the next tier) and the web seeds, in one well.
    private var addresses: some View {
        let tiers = flow.tiers
        let trackers = tiers.reduce(0) { $0 + $1.count }
        let servers = flow.seedServers.count
        return VStack(spacing: 0) {
            part(
                s.t("create.trackers"),
                count: trackers == 0 ? nil : tiers.count > 1
                    ? count("mac.create.trackerCount", trackers) + " " + count("mac.create.inTiers", tiers.count)
                    : count("mac.create.trackerCount", trackers),
                text: $flow.trackers, hint: s.t("create.trackersHint"), lines: 4
            )
            Rectangle().fill(Color.white.opacity(0.06)).frame(height: 1)
            part(s.t("create.webSeeds"), count: servers == 0 ? nil : count("mac.create.servers", servers), text: $flow.webSeeds, hint: s.t("webseeds.addLabel"), lines: 2)
        }
        .padding(6)
        .background(RoundedRectangle(cornerRadius: 14, style: .continuous).fill(Color(hex: 0x04080C, opacity: 0.42)))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Color.white.opacity(0.06), lineWidth: 1))
    }

    /// "3 trackers": the count in figures, the word around it quiet.
    private func count(_ key: String, _ n: Int) -> String {
        s.plural(key, n)
    }

    private func part(_ title: String, count: String?, text: Binding<String>, hint: String, lines: Int) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline) {
                Text(title)
                Spacer()
                if let count {
                    Text(Lit.figures(count, size: 12.5))
                }
            }
            .font(Look.font(.regular, 12.5))
            .foregroundStyle(Look.mistDim)
            ZStack(alignment: .topLeading) {
                if text.wrappedValue.isEmpty {
                    Text(hint)
                        .font(Look.font(.regular, 13))
                        .foregroundStyle(Look.mistDim)
                        .lineLimit(lines)
                        .padding(.leading, 5)
                        .allowsHitTesting(false)
                }
                TextEditor(text: text)
                    .font(Look.font(.regular, 13.5))
                    .scrollContentBackground(.hidden)
                    .scrollIndicators(.never)
                    .autocorrectionDisabled()
            }
            .frame(height: CGFloat(lines) * 21)
        }
        .padding(.horizontal, 10)
        .padding(.top, 8)
        .padding(.bottom, 8)
    }

    private var options: some View {
        VStack(spacing: 0) {
            option(s.t("create.private"), s.t("create.privateHint"), isOn: $flow.isPrivate, first: true)
            if flow.isPrivate {
                HStack(spacing: 12) {
                    label(s.t("create.source"))
                    TextField("", text: $flow.source, prompt: Text(s.t("create.sourceHint")).foregroundStyle(Look.mistDim))
                        .textFieldStyle(.plain)
                        .font(Look.font(.regular, 13.5))
                        .padding(.horizontal, 14)
                        .frame(height: 32)
                        .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Color.white.opacity(0.07)))
                        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Look.edge, lineWidth: 1))
                }
                .padding(.leading, 4)
                .padding(.bottom, 9)
                .transition(.opacity.combined(with: .move(edge: .top)))
            }
            option(s.t("create.seed"), s.t("create.seedHint"), isOn: $flow.seed)
        }
        .animation(.smooth(duration: 0.25), value: flow.isPrivate)
    }

    private var foot: some View {
        HStack(spacing: 10) {
            Group {
                if let problem = flow.problem {
                    Text(problem).foregroundStyle(Look.alarm).textSelection(.enabled)
                } else if flow.measured != nil, let hold = flow.hold {
                    Text(s.t(hold)).foregroundStyle(Look.mist)
                }
            }
            .font(Look.font(.regular, 12.5))
            .lineLimit(3)
            .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 8)
            Button(s.t("common.cancel")) { flow.close() }
                .buttonStyle(PillButton())
                .keyboardShortcut(.cancelAction)
            Button(s.t("create.do")) { flow.make() }
                .buttonStyle(PillButton(kind: .main))
                .keyboardShortcut(.defaultAction)
                .disabled(!flow.canMake)
        }
        .padding(.top, 14)
    }

    private var reading: some View {
        let p = flow.progress ?? CreateProgress(hashedBytes: 0, totalBytes: flow.measured?.totalBytes ?? 0)
        let read = s.t("mac.create.read", ["percent": Format.percent(p.hashedBytes, p.totalBytes), "done": Format.size(p.hashedBytes, s), "total": Format.size(p.totalBytes, s)])
        let what = flow.left().map { s.t("mac.create.left", ["time": Format.eta($0, s)]) } ?? s.t("mac.create.reading")
        return VStack(alignment: .leading, spacing: 0) {
            ReadStrip(fraction: p.fraction)
                .frame(height: 8)
                .padding(.top, 16)
                .accessibilityElement()
                .accessibilityLabel(s.t("create.reading", ["percent": Format.percent(p.hashedBytes, p.totalBytes), "done": Format.size(p.hashedBytes, s), "total": Format.size(p.totalBytes, s)]))
                .accessibilityValue(Format.percent(p.hashedBytes, p.totalBytes))
            HStack(spacing: 10) {
                Text(read).font(Look.font(.figures, 13.5)).monospacedDigit().contentTransition(.numericText())
                Text(what).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mist).lineLimit(1)
                Spacer(minLength: 8)
                Button(s.t("mac.create.stop")) { flow.stop() }
                    .buttonStyle(PillButton())
                    .keyboardShortcut(.cancelAction)
            }
            .padding(.top, 14)
        }
    }

    // MARK: Made

    private func result(_ made: CreatedTorrent) -> some View {
        var line = Lit.line(s.t("mac.create.made"), [
            "pieces": .lit(s.plural("create.pieces", Int(made.pieces))),
            "size": .lit(Format.round(UInt64(made.pieceLength), s)),
            "files": .lit(s.plural("create.files", made.files)),
            "total": .lit(Format.size(made.totalBytes, s)),
        ])
        if made.seeding { line += Lit.plain(" " + s.t("mac.create.seeding")) }
        return VStack(alignment: .leading, spacing: 0) {
            top(icon: "checkmark", title: made.name, line: line)
            MadeRows(made: made, s: s)
                .padding(.top, 18)
            HStack(spacing: 10) {
                Spacer()
                Button(s.t("mac.create.another")) { flow.another() }
                    .buttonStyle(PillButton())
                Button(s.t("mac.create.done")) { flow.close() }
                    .buttonStyle(PillButton(kind: .main))
                    .keyboardShortcut(.defaultAction)
            }
            .padding(.top, 14)
        }
    }

    // MARK: Parts

    private func top(icon: String, title: String, line: AttributedString) -> some View {
        HStack(alignment: .top, spacing: 14) {
            Image(systemName: icon)
                .font(.system(size: 18, weight: .medium))
                .foregroundStyle(Look.patina)
                .frame(width: 44, height: 44)
                .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Look.patina.opacity(0.12)))
                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Look.patina.opacity(0.38), lineWidth: 1))
                .contentTransition(.symbolEffect(.replace))
            VStack(alignment: .leading, spacing: 4) {
                Text(title).font(Look.font(.figuresBold, 24)).lineLimit(2)
                Text(line).foregroundStyle(Look.mist).fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private func label(_ text: String) -> some View {
        Text(text).font(Look.font(.regular, 13)).foregroundStyle(Look.mist).fixedSize()
    }

    private func option(_ title: String, _ note: String, isOn: Binding<Bool>, first: Bool = false) -> some View {
        HStack(spacing: 16) {
            VStack(alignment: .leading, spacing: 1) {
                Text(title).font(Look.font(.medium, 14))
                Text(note).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mist).fixedSize(horizontal: false, vertical: true)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            Toggle("", isOn: isOn).labelsHidden().toggleStyle(.switch).tint(Look.porcelain)
        }
        .padding(.vertical, 9)
        .padding(.horizontal, 4)
        .overlay(alignment: .top) { if !first { Rectangle().fill(Color.white.opacity(0.06)).frame(height: 1) } }
    }

    /// The last two parts of a path: "Downloads / Sintel".
    static func shortPath(_ path: String) -> String {
        path.split(separator: "/").suffix(2).joined(separator: " / ")
    }

    private func choose() {
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = false
        panel.title = s.t("create.title")
        panel.prompt = s.t("mac.create.choose").trimmingCharacters(in: CharacterSet(charactersIn: "…"))
        if panel.runModal() == .OK, let url = panel.url {
            flow.take(url)
        }
    }

    private func saveElsewhere() {
        let panel = NSSavePanel()
        panel.title = s.t("create.saveTitle")
        panel.nameFieldStringValue = (flow.measured?.name ?? "torrent") + ".torrent"
        panel.allowedContentTypes = [UTType(filenameExtension: "torrent") ?? .data]
        panel.canCreateDirectories = true
        if let folder = flow.file?.deletingLastPathComponent() { panel.directoryURL = folder }
        if panel.runModal() == .OK, let url = panel.url {
            flow.place = .chosen(url)
        }
    }
}

/// The torrent made: its info hash, its magnet link and its file, each with what can be done
/// with it, on one grid so the values start together.
private struct MadeRows: View {
    let made: CreatedTorrent
    let s: Strings
    @State private var copied: String?

    var body: some View {
        Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 0) {
            row(s.t("mac.create.hash")) {
                Text(made.id).font(Look.font(.figures, 14.5)).foregroundStyle(Look.brass).textSelection(.enabled)
            } act: { copyKey("hash", made.id) }
            rule
            row(s.t("mac.create.magnet")) {
                Text(made.magnet).font(Look.font(.regular, 13.5)).foregroundStyle(Look.mist).textSelection(.enabled)
            } act: { copyKey("magnet", made.magnet) }
            if let saved = made.savedTo {
                let url = URL(filePath: saved)
                rule
                row(s.t("mac.create.file")) {
                    HStack(spacing: 8) {
                        Text(url.lastPathComponent).font(Look.font(.regular, 13.5))
                        Text(FileManager.default.displayName(atPath: url.deletingLastPathComponent().path(percentEncoded: false)))
                            .font(Look.font(.regular, 12.5)).foregroundStyle(Look.mist)
                    }
                    .help(saved)
                } act: {
                    Button(s.t("mac.create.reveal")) { NSWorkspace.shared.activateFileViewerSelecting([url]) }
                        .buttonStyle(SmallKey())
                }
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 4)
        .background(RoundedRectangle(cornerRadius: 14, style: .continuous).fill(Color(hex: 0x04080C, opacity: 0.42)))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Color.white.opacity(0.06), lineWidth: 1))
    }

    /// A line between rows, across the grid.
    private var rule: some View {
        Rectangle().fill(Color.white.opacity(0.06)).frame(height: 1).padding(.horizontal, -10)
    }

    private func row(_ key: String, @ViewBuilder value: () -> some View, @ViewBuilder act: () -> some View) -> some View {
        GridRow {
            Text(key).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mistDim).frame(minHeight: 48)
            value().lineLimit(1).truncationMode(.middle).frame(maxWidth: .infinity, alignment: .leading)
            act().gridColumnAlignment(.trailing)
        }
    }

    @ViewBuilder
    private func copyKey(_ id: String, _ text: String) -> some View {
        if copied == id {
            Label(s.t("toast.copied"), systemImage: "checkmark")
                .labelStyle(KeyLabel())
                .font(Look.font(.regular, 12.5))
                .foregroundStyle(Look.patina)
                .padding(.trailing, 13)
                .transition(.opacity)
        } else {
            Button(s.t("mac.create.copy")) {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(text, forType: .string)
                withAnimation(Motion.fade) { copied = id }
                Task {
                    try? await Task.sleep(for: .seconds(2))
                    withAnimation(Motion.fade) { if copied == id { copied = nil } }
                }
            }
            .buttonStyle(SmallKey())
        }
    }
}

/// A small key on a row: a faint pane with a fine edge, 30 points tall.
private struct SmallKey: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(Look.font(.medium, 13))
            .lineLimit(1)
            .fixedSize()
            .padding(.horizontal, 13)
            .frame(height: 30)
            .background(Capsule().fill(Color.white.opacity(configuration.isPressed ? 0.1 : 0.06)))
            .overlay(Capsule().strokeBorder(Look.edge, lineWidth: 1))
            .contentShape(Capsule())
    }
}

/// How much of it has been read: a strip of cells lit in patina from the start, the cell being
/// read half lit.
private struct ReadStrip: View {
    let fraction: Double

    var body: some View {
        Canvas { ctx, size in
            let n = 48, gap: CGFloat = 1.5
            let w = (size.width - gap * CGFloat(n - 1)) / CGFloat(n)
            let lit = fraction * Double(n)
            for i in 0..<n {
                let fill: Color = Double(i + 1) <= lit ? Look.patina : Double(i) < lit ? Look.patina.opacity(0.55) : Look.empty
                ctx.fill(Path(roundedRect: CGRect(x: CGFloat(i) * (w + gap), y: 0, width: w, height: size.height), cornerRadius: 1), with: .color(fill))
            }
        }
        .animation(.linear(duration: 0.25), value: fraction)
    }
}

/// A line of words with some of its parts lit: the figures in porcelain, the rest as it is.
enum Lit {
    enum Part {
        case plain(String)
        case lit(String)
    }

    static func plain(_ text: String, size: CGFloat = 13.5) -> AttributedString {
        var a = AttributedString(text)
        a.font = Look.font(.regular, size)
        return a
    }

    /// `template` with each `{name}` filled from `parts`.
    static func line(_ template: String, _ parts: [String: Part], size: CGFloat = 13.5) -> AttributedString {
        var out = AttributedString()
        var rest = Substring(template)
        while let open = rest.firstIndex(of: "{"), let close = rest[open...].firstIndex(of: "}") {
            out += plain(String(rest[..<open]), size: size)
            let key = String(rest[rest.index(after: open)..<close])
            switch parts[key] {
            case .plain(let text): out += plain(text, size: size)
            case .lit(let text): out += figures(text, size: size)
            case nil: out += plain("{\(key)}", size: size)
            }
            rest = rest[rest.index(after: close)...]
        }
        out += plain(String(rest), size: size)
        return out
    }

    /// "987 pieces": the number lit in figures, the word around it quiet.
    static func figures(_ text: String, size: CGFloat = 13.5) -> AttributedString {
        var out = AttributedString()
        var run = ""
        var inNumber = false
        func flush() {
            guard !run.isEmpty else { return }
            var a = AttributedString(run)
            if inNumber {
                a.font = Look.font(.figures, size + 1)
                a.foregroundColor = Look.porcelain
            } else {
                a.font = Look.font(.regular, size)
            }
            out += a
            run = ""
        }
        for ch in text {
            let digit = ch.isNumber || ((ch == "." || ch == "," || ch == "\u{a0}" || ch == " ") && inNumber && run.last?.isNumber == true)
            if digit != inNumber {
                // A space after a number ends it, not a thousands' gap.
                flush()
                inNumber = digit
            }
            run.append(ch)
        }
        flush()
        return out
    }
}
