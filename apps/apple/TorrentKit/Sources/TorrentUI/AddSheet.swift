import AppKit
import SwiftUI
import TorrentCore
import UniformTypeIdentifiers

/// Adding a torrent (design: Add a torrent): a link typed or a file chosen, then what is in it,
/// where it goes, which files and how.
struct AddSheet: View {
    @Bindable var flow: AddFlow
    let model: AppModel

    var body: some View {
        Group {
            switch flow.stage {
            case .typing: typing
            case .looking: looking
            case .failed(let why): failed(why)
            case .ready, .adding: ready
            }
        }
        .padding(.horizontal, 24)
        .padding(.top, 22)
        .padding(.bottom, 20)
        .frame(width: 640)
        .foregroundStyle(Look.porcelain)
        .preferredColorScheme(.dark)
        .animation(.smooth(duration: 0.3), value: flow.stage)
    }

    private var s: Strings { model.strings }

    // MARK: Stages

    private var typing: some View {
        VStack(alignment: .leading, spacing: 16) {
            top(title: s.t("add.title"), line: s.t("add.linkLabel"))
            TextField("magnet:?xt=urn:btih:…", text: $flow.link, axis: .vertical)
                .textFieldStyle(.plain)
                .font(Look.font(.figures, 14))
                .lineLimit(1...4)
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Color.white.opacity(0.07)))
                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Color.white.opacity(0.13), lineWidth: 1))
                .onSubmit { flow.lookAtLink() }
            HStack(spacing: 10) {
                Button {
                    chooseFile()
                } label: {
                    Label(s.t("add.chooseFile"), systemImage: "doc.badge.plus").labelStyle(KeyLabel())
                }
                .buttonStyle(PillButton())
                Text(s.t("add.dropHint")).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mistDim)
                Spacer()
                Button(s.t("common.cancel")) { flow.cancel() }
                    .buttonStyle(PillButton())
                    .keyboardShortcut(.cancelAction)
                Button(s.t("add.continue")) { flow.lookAtLink() }
                    .buttonStyle(PillButton(kind: .main))
                    .keyboardShortcut(.defaultAction)
                    .disabled(flow.link.trimmingCharacters(in: .whitespaces).isEmpty)
            }
        }
    }

    private var looking: some View {
        VStack(alignment: .leading, spacing: 18) {
            top(title: s.t("add.title"), line: s.t("add.looking"))
            LookingStrip()
                .frame(height: 8)
            HStack {
                Spacer()
                Button(s.t("common.cancel")) { flow.cancel() }
                    .buttonStyle(PillButton())
                    .keyboardShortcut(.cancelAction)
            }
        }
    }

    private func failed(_ why: String) -> some View {
        VStack(alignment: .leading, spacing: 16) {
            top(title: s.t("add.title"), line: nil)
            Text(why).foregroundStyle(Look.alarm).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            HStack {
                Spacer()
                Button(s.t("common.back")) { flow.retry() }.buttonStyle(PillButton())
                Button(s.t("common.cancel")) { flow.cancel() }
                    .buttonStyle(PillButton(kind: .main))
                    .keyboardShortcut(.cancelAction)
            }
        }
    }

    @ViewBuilder
    private var ready: some View {
        if let p = flow.preview {
            VStack(alignment: .leading, spacing: 0) {
                top(title: p.name, line: s.t(flow.fromFile ? "mac.fromFile" : "mac.fromLink") + " " + s.plural("add.files", p.files.count) + ", " + Format.size(p.totalBytes, s) + ".")
                Where(flow: flow, model: model)
                    .padding(.top, 18)
                FileTree(flow: flow, s: s, files: p.files)
                    .padding(.top, 18)
                if !flow.existing.isEmpty {
                    Toggle(isOn: $flow.overExisting) {
                        VStack(alignment: .leading, spacing: 1) {
                            Text(s.plural("add.existing", flow.existing.count)).font(Look.font(.medium, 13.5)).foregroundStyle(Look.brass)
                            Text(s.t("add.overExisting")).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mist)
                        }
                    }
                    .toggleStyle(.checkbox)
                    .padding(.top, 12)
                }
                VStack(spacing: 0) {
                    option(s.t("order.inOrder"), s.t("mac.inOrderNote"), isOn: $flow.inOrder)
                    option(s.t("mac.rarest"), flow.inOrder ? s.t("mac.rarestOff") : s.t("order.note"), isOn: Binding(get: { !flow.inOrder }, set: { flow.inOrder = !$0 }), quiet: flow.inOrder)
                    option(s.t("add.startNow"), s.t("mac.startNote"), isOn: $flow.startNow)
                }
                .padding(.top, 14)
                HStack(spacing: 10) {
                    footNote
                    Spacer(minLength: 8)
                    // Once it is being added there is no taking it back from here.
                    Button(s.t("common.cancel")) { flow.cancel() }
                        .buttonStyle(PillButton())
                        .keyboardShortcut(.cancelAction)
                        .disabled(flow.stage == .adding)
                    if p.playFile != nil, p.files.contains(where: { $0.kind == .video && flow.chosen.contains($0.index) }) {
                        Button {
                            flow.commit(watch: true)
                        } label: {
                            Label(s.t("mac.addAndWatch"), systemImage: "play.fill").labelStyle(KeyLabel())
                        }
                        .buttonStyle(PillButton(kind: .watch))
                        .disabled(!flow.canAdd)
                    }
                    Button(s.t("mac.add")) { flow.commit() }
                        .buttonStyle(PillButton(kind: .main))
                        .keyboardShortcut(.defaultAction)
                        .disabled(!flow.canAdd)
                }
                .padding(.top, 16)
            }
        }
    }

    @ViewBuilder
    private var footNote: some View {
        if let free = Disk.free(at: flow.shownFolder) {
            let left = Int64(free) - Int64(flow.chosenBytes)
            if left < 0 {
                Text(s.t("mac.notEnough", ["free": Format.size(free, s)])).foregroundStyle(Look.alarm)
                    .font(Look.font(.regular, 12.5))
            } else {
                Text(s.t("mac.freeAfter", ["free": Format.size(UInt64(left), s)]))
                    .font(Look.font(.regular, 12.5))
                    .foregroundStyle(Look.mist)
            }
        }
    }

    // MARK: Parts

    private func top(title: String, line: String?) -> some View {
        HStack(alignment: .top, spacing: 14) {
            Image(systemName: "link")
                .font(.system(size: 18, weight: .medium))
                .foregroundStyle(Look.brass)
                .frame(width: 44, height: 44)
                .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Look.brass.opacity(0.12)))
                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Look.brass.opacity(0.35), lineWidth: 1))
            VStack(alignment: .leading, spacing: 4) {
                Text(title).font(Look.font(.figuresBold, 24)).lineLimit(2)
                if let line {
                    Text(line).font(Look.font(.regular, 13.5)).foregroundStyle(Look.mist).fixedSize(horizontal: false, vertical: true)
                }
            }
        }
    }

    private func option(_ title: String, _ note: String, isOn: Binding<Bool>, quiet: Bool = false) -> some View {
        HStack(spacing: 16) {
            VStack(alignment: .leading, spacing: 1) {
                Text(title).font(Look.font(.medium, 14)).foregroundStyle(quiet ? Look.mistDim : Look.porcelain)
                Text(note).font(Look.font(.regular, 12.5)).foregroundStyle(quiet ? Look.mistDim : Look.mist)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            Toggle("", isOn: isOn).labelsHidden().toggleStyle(.switch).tint(Look.porcelain)
        }
        .padding(.vertical, 9)
        .padding(.horizontal, 4)
        .overlay(alignment: .top) { Rectangle().fill(Color.white.opacity(0.06)).frame(height: 1) }
    }

    private func chooseFile() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [UTType(filenameExtension: "torrent") ?? .data]
        panel.allowsMultipleSelection = false
        panel.title = s.t("add.chooseFile")
        if panel.runModal() == .OK, let url = panel.url {
            flow.lookAt(file: url)
        }
    }
}

/// Where it goes: the folder (with what is free there) and the category.
private struct Where: View {
    @Bindable var flow: AddFlow
    let model: AppModel
    @State private var newCategory = false

    var body: some View {
        let s = model.strings
        HStack(spacing: 12) {
            Text(s.t("add.saveTo")).font(Look.font(.regular, 13)).foregroundStyle(Look.mist)
            Menu {
                if let d = model.settings?.downloadFolder {
                    Button(d) { flow.folder = d }
                }
                let recent = model.settings?.recentFolders ?? []
                if !recent.isEmpty {
                    Section(s.t("add.recent")) {
                        ForEach(recent, id: \.self) { f in Button(f) { flow.folder = f } }
                    }
                }
                Divider()
                Button(s.t("mac.chooseFolder")) { choose() }
            } label: {
                HStack(spacing: 9) {
                    Image(systemName: "folder").font(.system(size: 13))
                    Text(flow.shownFolder.split(separator: "/").suffix(2).joined(separator: " / ")).lineLimit(1).truncationMode(.head)
                    Spacer(minLength: 6)
                    if let free = Disk.free(at: flow.shownFolder) {
                        Text(s.t("mac.free", ["free": Format.size(free, s)])).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mist)
                    }
                }
                .frame(maxWidth: .infinity)
            }
            .menuStyle(.button)
            .menuIndicator(.hidden)
            .buttonStyle(FieldKey())
            .help(flow.shownFolder)
            Text(s.t("category.of")).font(Look.font(.regular, 13)).foregroundStyle(Look.mist)
            Menu {
                Button(s.t("category.none")) { flow.category = nil }
                ForEach(model.snapshot?.categories ?? []) { c in Button(c.name) { flow.category = c.name } }
                Divider()
                Button(s.t("category.add")) { newCategory = true }
            } label: {
                HStack(spacing: 7) {
                    Text(flow.category ?? s.t("category.none")).lineLimit(1)
                    Image(systemName: "chevron.down").font(.system(size: 10, weight: .semibold))
                }
            }
            .menuStyle(.button)
            .menuIndicator(.hidden)
            .modifier(NewCategory(asking: $newCategory, strings: s) { name in
                model.nameCategory(nil, name) { flow.category = $0 }
            })
            .buttonStyle(FieldKey())
            .fixedSize()
        }
    }

    private func choose() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        panel.directoryURL = URL(filePath: flow.shownFolder)
        if panel.runModal() == .OK, let url = panel.url {
            flow.folder = url.path(percentEncoded: false)
        }
    }
}

/// A key inside a sheet: a faint pane with a fine edge.
struct FieldKey: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(Look.font(.medium, 13.5))
            .padding(.horizontal, 13)
            .frame(height: 34)
            .background(Capsule().fill(Color.white.opacity(configuration.isPressed ? 0.1 : 0.06)))
            .overlay(Capsule().strokeBorder(Look.edge, lineWidth: 1))
            .contentShape(Capsule())
    }
}

/// The torrent's files as folders and files, each with a box to take it or leave it, and a
/// file's priority.
private struct FileTree: View {
    @Bindable var flow: AddFlow
    let s: Strings
    let files: [FileEntry]
    @State private var closed: Set<String> = []

    struct Line: Identifiable {
        var id: String
        var depth: Int
        var name: String
        var folder: Bool
        var files: [FileEntry]
    }

    var body: some View {
        let lines = Self.lines(files, closed: closed)
        let total = files.reduce(UInt64(0)) { $0 + $1.length }
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text(s.t("details.files"))
                Spacer()
                Text(s.t("mac.chosen", ["chosen": Format.size(flow.chosenBytes, s), "total": Format.size(total, s)]))
                    .font(Look.font(.figures, 13))
                    .foregroundStyle(Look.mist)
            }
            .font(Look.font(.regular, 12.5))
            .foregroundStyle(Look.mistDim)
            .padding(.horizontal, 10)
            .padding(.top, 6)
            .padding(.bottom, 8)
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(Array(lines.enumerated()), id: \.element.id) { i, line in
                        row(line)
                            .overlay(alignment: .top) { if i > 0 { Rectangle().fill(Color.white.opacity(0.05)).frame(height: 1) } }
                    }
                }
            }
            .frame(maxHeight: min(CGFloat(lines.count) * 36, 36 * 6.5))
        }
        .padding(6)
        .background(RoundedRectangle(cornerRadius: 14, style: .continuous).fill(Color(hex: 0x04080C, opacity: 0.42)))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Color.white.opacity(0.06), lineWidth: 1))
    }

    private func row(_ line: Line) -> some View {
        let indices = Set(line.files.map(\.index))
        let taken = indices.intersection(flow.chosen)
        let all = taken.count == indices.count, none = taken.isEmpty
        let bytes = line.files.reduce(UInt64(0)) { $0 + $1.length }
        return HStack(spacing: 9) {
            Button {
                if all { flow.chosen.subtract(indices) } else { flow.chosen.formUnion(indices) }
            } label: {
                CheckBox(state: all ? .on : none ? .off : .mixed)
            }
            .buttonStyle(.plain)
            Group {
                if line.folder {
                    Button {
                        if closed.contains(line.id) { closed.remove(line.id) } else { closed.insert(line.id) }
                    } label: {
                        Image(systemName: closed.contains(line.id) ? "chevron.right" : "chevron.down").font(.system(size: 10, weight: .semibold))
                    }
                    .buttonStyle(.plain)
                } else {
                    Color.clear
                }
            }
            .frame(width: 14)
            .foregroundStyle(Look.mistDim)
            Image(systemName: line.folder ? "folder" : line.files.first?.kind == .video ? "film" : line.files.first?.kind == .audio ? "waveform" : "doc")
                .font(.system(size: 12.5))
                .foregroundStyle(Look.mistDim)
                .frame(width: 16)
            HStack(spacing: 8) {
                Text(line.name).lineLimit(1).truncationMode(.middle)
                    .foregroundStyle(none ? Look.mistDim : Look.porcelain)
                if line.folder {
                    Text(s.plural("mac.items", line.files.count)).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mistDim).fixedSize()
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            Text(Format.size(bytes, s)).font(Look.font(.figures, 13.5)).foregroundStyle(none ? Look.mistDim : Look.mist)
                .frame(width: 70, alignment: .trailing)
            Group {
                if !line.folder, let f = line.files.first {
                    Menu {
                        ForEach([Priority.high, .normal, .low], id: \.self) { p in
                            Toggle(s.t("priority.\(p.rawValue)"), isOn: Binding(get: { (flow.priorities[f.index] ?? .normal) == p }, set: { _ in
                                flow.priorities[f.index] = p
                                flow.chosen.insert(f.index)
                            }))
                        }
                    } label: {
                        PriorityCells(priority: none ? nil : flow.priorities[f.index] ?? .normal)
                    }
                    .menuStyle(.button)
                    .menuIndicator(.hidden)
                    .buttonStyle(.plain)
                    .fixedSize()
                    .help(s.t("priority.ofFile", ["name": f.name]))
                } else {
                    Color.clear
                }
            }
            .frame(width: 30, alignment: .trailing)
        }
        .font(Look.font(.regular, 13.5))
        .padding(.leading, 10 + CGFloat(line.depth) * 24)
        .padding(.trailing, 10)
        .frame(height: 36)
    }

    /// The tree as lines, folders before what is in them, closed folders' insides left out.
    static func lines(_ files: [FileEntry], closed: Set<String>) -> [Line] {
        var out: [Line] = []
        func walk(_ entries: [(parts: [Substring], file: FileEntry)], depth: Int, prefix: String) {
            var folders: [String: [(parts: [Substring], file: FileEntry)]] = [:]
            var order: [String] = []
            var leaves: [FileEntry] = []
            for e in entries {
                if e.parts.count > 1 {
                    let name = String(e.parts[0])
                    if folders[name] == nil { order.append(name) }
                    folders[name, default: []].append((Array(e.parts.dropFirst()), e.file))
                } else {
                    leaves.append(e.file)
                }
            }
            for name in order {
                let inside = folders[name]!
                let id = prefix + "/" + name
                out.append(Line(id: id, depth: depth, name: name, folder: true, files: inside.map(\.file)))
                if !closed.contains(id) { walk(inside, depth: depth + 1, prefix: id) }
            }
            for f in leaves {
                out.append(Line(id: "#\(f.index)", depth: depth, name: f.name, folder: false, files: [f]))
            }
        }
        walk(files.map { ($0.path.split(separator: "/"), $0) }, depth: 0, prefix: "")
        return out
    }
}

private struct CheckBox: View {
    enum State { case on, off, mixed }
    let state: State

    var body: some View {
        RoundedRectangle(cornerRadius: 4.5, style: .continuous)
            .fill(state == .off ? Color.clear : Look.porcelain)
            .overlay(RoundedRectangle(cornerRadius: 4.5, style: .continuous).strokeBorder(state == .off ? Color.white.opacity(0.28) : Look.porcelain, lineWidth: 1))
            .overlay {
                if state != .off {
                    Image(systemName: state == .on ? "checkmark" : "minus").font(.system(size: 9, weight: .heavy)).foregroundStyle(Look.ink)
                }
            }
            .frame(width: 16, height: 16)
            .contentShape(Rectangle())
    }
}

/// Peers being asked: a strip of cells lit one after another.
private struct LookingStrip: View {
    var body: some View {
        TimelineView(.animation) { time in
            let t = time.date.timeIntervalSinceReferenceDate
            Canvas { ctx, size in
                let n = 40, gap: CGFloat = 1.5
                let w = (size.width - gap * CGFloat(n - 1)) / CGFloat(n)
                let head = Int(t * 14) % (n + 8)
                for i in 0..<n {
                    let d = head - i
                    let lit = d >= 0 && d < 8 ? 1 - Double(d) / 8 : 0
                    ctx.fill(Path(roundedRect: CGRect(x: CGFloat(i) * (w + gap), y: 0, width: w, height: size.height), cornerRadius: 1), with: .color(lit > 0 ? Look.brass.opacity(0.2 + 0.8 * lit) : Color.white.opacity(0.085)))
                }
            }
        }
        .accessibilityHidden(true)
    }
}

/// What is free on the disk a folder is on (the nearest folder of it that is there).
enum Disk {
    static func free(at path: String) -> UInt64? {
        guard !path.isEmpty else { return nil }
        var url = URL(filePath: path)
        while !FileManager.default.fileExists(atPath: url.path(percentEncoded: false)) && url.pathComponents.count > 1 {
            url.deleteLastPathComponent()
        }
        guard let values = try? url.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey]),
              let free = values.volumeAvailableCapacityForImportantUsage else { return nil }
        return UInt64(max(0, free))
    }
}
