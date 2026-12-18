import AppKit
import SwiftUI
import TorrentCore

/// The list: the filters, the search and the category over it, then the rows, plain on the
/// ground (content, not chrome: no glass), each with a strip of its pieces.
struct TorrentList: View {
    @Bindable var model: AppModel
    @FocusState private var focused: Bool
    /// The torrents a new category is being named for, from a row's menu.
    /// The torrents a new category is being named for, kept while the prompt is up.
    @State private var namingFor: [String] = []
    @State private var naming = false

    var body: some View {
        GeometryReader { geo in
            let wide = geo.size.width >= 720
            VStack(alignment: .leading, spacing: 0) {
                FilterBar(model: model, wide: wide)
                if model.torrents.isEmpty, model.snapshot != nil {
                    Empty(model: model)
                } else {
                    let widths = Columns.shared.fitted(to: geo.size.width, wide: wide)
                    ListHead(model: model, wide: wide, width: geo.size.width, columns: widths)
                        .padding(.top, 18)
                    rows(wide: wide, widths: widths)
                }
            }
        }
        .modifier(NewCategory(asking: $naming, strings: model.strings) { name in
            model.setCategory(namingFor, name)
        })
    }

    @ViewBuilder
    private func rows(wide: Bool, widths: Columns.Fitted) -> some View {
        let rows = model.visible
        if rows.isEmpty {
            VStack(spacing: 12) {
                Text(model.strings.t("list.noMatch")).foregroundStyle(Look.mist)
                Button(model.strings.t("list.showAll")) {
                    model.filter = .all
                    model.category = nil
                    model.tag = nil
                    model.search = ""
                }
                .buttonStyle(PillButton())
            }
            .frame(maxWidth: .infinity)
            .padding(.top, 60)
            Spacer()
        } else {
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(Array(rows.enumerated()), id: \.element.id) { i, t in
                        let on = model.selection.contains(t.id)
                        let lineAbove = i > 0 && !on && !model.selection.contains(rows[i - 1].id)
                        Row(t: t, s: model.strings, wide: wide, on: on, columns: widths)
                            .overlay(alignment: .top) { if lineAbove { Rectangle().fill(Look.rule).frame(height: 1).padding(.horizontal, 6) } }
                            .contentShape(Rectangle())
                            .gesture(TapGesture(count: 2).onEnded { model.reveal(t.id) })
                            .simultaneousGesture(TapGesture().onEnded {
                                let flags = NSEvent.modifierFlags
                                model.pick(t.id, extend: flags.contains(.command), range: flags.contains(.shift))
                                focused = true
                            })
                            .contextMenu { RowMenu(model: model, t: t) { namingFor = $0; naming = true } }
                    }
                }
                .padding(.top, 4)
                // Room under the last row for the bar that floats over the list's foot.
                .padding(.bottom, 100)
            }
            .scrollIndicators(.automatic)
            .focusable()
            .focusEffectDisabled()
            .focused($focused)
            .onKeyPress(.delete) {
                let ids = model.chosenInSight.map(\.id)
                if !ids.isEmpty { model.removing = ids }
                return .handled
            }
            .onKeyPress(.space) {
                let chosen = model.chosenInSight
                if chosen.contains(where: { $0.state.isRunning }) { model.pause(chosen.map(\.id)) } else { model.resume(chosen.map(\.id)) }
                return .handled
            }
            .onKeyPress(.upArrow) { step(-1); return .handled }
            .onKeyPress(.downArrow) { step(1); return .handled }
        }
    }

    private func step(_ by: Int) {
        let rows = model.visible
        guard !rows.isEmpty else { return }
        let i = rows.firstIndex { $0.id == model.focus } ?? -1
        let next = rows[max(0, min(rows.count - 1, i + by))]
        model.pick(next.id, range: NSEvent.modifierFlags.contains(.shift))
    }
}

private struct Row: View {
    let t: TorrentSummary
    let s: Strings
    let wide: Bool
    let on: Bool
    let columns: Columns.Fitted

    var body: some View {
        HStack(spacing: 12) {
            StateGlyph(state: t.state, away: t.isAway, gone: t.isGone)
                .frame(width: 18)
            HStack(alignment: .firstTextBaseline, spacing: 9) {
                Text(t.name)
                    .font(Look.font(.medium, 14))
                    .foregroundStyle(t.state == .paused || t.state == .queued ? Look.mist : Look.porcelain)
                    .lineLimit(1)
                    .truncationMode(.middle)
                if let c = t.category {
                    Text(c).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mistDim).lineLimit(1).fixedSize()
                }
                if t.priority != .normal {
                    PriorityCells(priority: t.priority).help(s.t("priority.mark", ["priority": s.t("priority.\(t.priority.rawValue)").lowercased()]))
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if wide { figure(Format.size(t.totalBytes, s)).frame(width: columns[.size], alignment: .trailing) }
            PieceStrip(pieces: t.pieces, fraction: t.fraction, cells: cells, lit: PieceTone.lit(t.state))
                .frame(width: columns[.map], height: 8)
            figure(Format.percent(t.progressBytes, t.totalBytes)).frame(width: Columns.done, alignment: .trailing)
            if t.isAway {
                // A disk that is away is waited for: nothing is wrong that is to be put right.
                // Files gone from a disk that is there are waited for too, said as they are.
                note(s.t(t.awayKey.words), Look.mist, help: s.t(t.awayKey.hint))
            } else if t.state == .error {
                note(t.error ?? s.t("state.error"), Look.alarm, help: t.error ?? "")
            } else if let holdup = t.holdup, t.uploadSpeed == 0 {
                // Why nothing is coming, where speeds of nothing would be.
                note(s.t("holdup.\(holdup.why)"), Look.mistDim, help: s.t("holdup.\(holdup.why)"))
            } else {
                // One that gives while nothing comes keeps its speeds, and says why by the one that is nothing.
                figure(Format.speed(t.downloadSpeed, s), Look.brass).frame(width: columns[.down], alignment: .trailing)
                    .help(t.holdup.map { s.t("holdup.\($0.why)") } ?? "")
                if wide { figure(Format.speed(t.uploadSpeed, s), Look.patina).frame(width: columns[.up], alignment: .trailing) }
                figure(left, Look.mist).frame(width: columns[.eta], alignment: .trailing)
            }
        }
        .padding(.leading, 10)
        .padding(.trailing, 12)
        .frame(height: 40)
        .background(RoundedRectangle(cornerRadius: 9, style: .continuous).fill(Color.white.opacity(on ? 0.075 : 0)))
        .modifier(Hovering())
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(on ? .isSelected : [])
    }

    /// As many cells as the map's width holds at the size the design gives them (112 points, 32).
    private var cells: Int { max(8, Int((columns[.map] / 3.5).rounded())) }

    private var left: String {
        switch t.state {
        case .queued: s.t("state.queued")
        case .checking: s.t("state.checking")
        case .moving: s.t("state.moving")
        case .downloading: Format.eta(t.etaSecs, s)
        default: ""
        }
    }

    /// Words where the speeds would be: what is wrong, or what is waited for.
    private func note(_ text: String, _ color: Color, help: String) -> some View {
        Text(text)
            .font(Look.font(.regular, 13))
            .foregroundStyle(color)
            .lineLimit(1)
            .truncationMode(.tail)
            .frame(width: columns[.down] + columns[.eta] + 12 + (wide ? columns[.up] + 12 : 0), alignment: .leading)
            .help(help)
    }

    private func figure(_ text: String, _ color: Color = Look.mist) -> some View {
        Text(text)
            .font(Look.font(.figures, 13.5))
            .foregroundStyle(color)
            .lineLimit(1)
    }
}

/// What a torrent is doing, as a glyph in the colour of its data.
struct StateGlyph: View {
    let state: TorrentState
    /// Its disk is away: it is waited for, and nothing is wrong that is to be put right.
    var away = false
    /// Its files are gone from a disk that is there: waited for as well.
    var gone = false

    var body: some View {
        Image(systemName: symbol)
            .font(.system(size: 12.5, weight: .semibold))
            .foregroundStyle(color)
    }

    private var symbol: String {
        if gone { return "questionmark.folder" }
        if away { return "externaldrive.badge.xmark" }
        return switch state {
        case .downloading: "arrow.down"
        case .seeding: "arrow.up"
        case .paused: "pause"
        case .completed: "checkmark"
        case .queued: "line.3.horizontal"
        case .checking: "magnifyingglass"
        case .moving: "folder"
        case .error: "exclamationmark.triangle"
        }
    }

    private var color: Color {
        if away { return Look.mist }
        return switch state {
        case .downloading, .checking: Look.brass
        case .seeding: Look.patina
        case .completed: Look.porcelain
        case .error: Look.alarm
        default: Look.mistDim
        }
    }
}

/// A torrent's priority as three cells, lit to its height: one low, two normal, three high.
struct PriorityCells: View {
    let priority: Priority?

    var body: some View {
        let lit = switch priority {
        case .high: 3
        case .normal: 1
        case .low: 0
        case nil: 0
        }
        HStack(spacing: 2) {
            ForEach(0..<3, id: \.self) { i in
                RoundedRectangle(cornerRadius: 1.5).fill(i < lit ? Look.porcelain : Color.white.opacity(0.12))
                    .frame(width: 6, height: 11)
            }
        }
        .opacity(priority == .low ? 0.7 : 1)
    }
}

/// The pieces as a row of cells: brass where they are on disk, faint brass where part of a
/// stretch is, empty where nothing is.
struct PieceStrip: View {
    let pieces: [UInt8]
    let fraction: Double
    let cells: Int
    var lit: Color = Look.brass

    var body: some View {
        Canvas { ctx, size in
            let gap: CGFloat = 1.5
            let w = (size.width - gap * CGFloat(cells - 1)) / CGFloat(cells)
            let values = pieces.isEmpty ? (0..<cells).map { Double($0) < fraction * Double(cells) ? 1.0 : 0 } : resample(pieces, to: cells)
            for (i, v) in values.enumerated() {
                let r = CGRect(x: CGFloat(i) * (w + gap), y: 0, width: w, height: size.height)
                ctx.fill(Path(roundedRect: r, cornerRadius: 1), with: .color(PieceTone.cell(v, lit)))
            }
        }
        .accessibilityHidden(true)
    }
}

/// The colours of a piece map, as the web interface's PieceMap.svelte has them: the torrent's
/// tone where data is (brass arriving, patina given, mist standing still, alarm), as bright as
/// the stretch is full, from 30 % for the faintest lit cell to the whole colour.
enum PieceTone {
    static let unlit = Color(hex: 0xE8EDEA, opacity: 0.11)
    /// Where a file not chosen for download is: a thin line, not a cell.
    static let left = Color(hex: 0xE8EDEA, opacity: 0.24)

    static func lit(_ state: TorrentState) -> Color {
        switch state {
        case .downloading: Look.brass
        case .seeding: Look.patina
        case .error: Look.alarm
        default: Look.mist
        }
    }

    static func cell(_ fill: Double, _ lit: Color) -> Color {
        fill <= 0 ? unlit : unlit.mix(with: lit, by: 0.3 + 0.7 * min(1, fill))
    }
}

/// `values` (0-255) averaged into `n` cells, 0...1.
func resample(_ values: [UInt8], to n: Int) -> [Double] {
    guard !values.isEmpty else { return Array(repeating: 0, count: n) }
    return (0..<n).map { i in
        let a = i * values.count / n
        let b = max(a + 1, (i + 1) * values.count / n)
        let slice = values[a..<min(b, values.count)]
        return slice.reduce(0.0) { $0 + Double($1) } / Double(slice.count) / 255
    }
}

/// The filters, the search and the category. Where the words are long (Russian) and the list
/// narrow, the category and then the search become round keys, so nothing runs into the
/// inspector.
private struct FilterBar: View {
    @Bindable var model: AppModel
    let wide: Bool
    @State private var searching = false

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 12) { segments; searchField; category(compact: false); Spacer(minLength: 0) }
            HStack(spacing: 12) { segments; searchField; category(compact: true); Spacer(minLength: 0) }
            HStack(spacing: 12) { segments; searchKey; category(compact: true); Spacer(minLength: 0) }
            HStack(spacing: 12) { filterMenu; searchField; category(compact: true); Spacer(minLength: 0) }
        }
    }

    /// The filters as one key with a menu, where their pills do not fit.
    private var filterMenu: some View {
        Menu {
            ForEach(Filter.allCases.filter { $0 != .error || model.count(.error) > 0 }, id: \.self) { f in
                Toggle("\(title(f))  \(model.count(f))", isOn: Binding(get: { model.filter == f }, set: { _ in model.filter = f }))
            }
        } label: {
            HStack(spacing: 7) {
                Text(title(model.filter)).lineLimit(1)
                Text("\(model.count(model.filter))").font(Look.font(.figures, 12.5)).foregroundStyle(Look.mist)
                Image(systemName: "chevron.down").font(.system(size: 10, weight: .semibold))
            }
        }
        .menuStyle(.button)
        .menuIndicator(.hidden)
        .buttonStyle(GlassKey(height: 34))
        .fixedSize()
    }

    private func title(_ f: Filter) -> String { f == .all ? s.t("mac.all") : s.t("filter.\(f.rawValue)") }

    private var s: Strings { model.strings }

    private var segments: some View {
        GlassGroup(spacing: 12) {
            Segments(
                items: Filter.allCases.filter { $0 != .error || model.count(.error) > 0 }.map { f in
                    let n = model.count(f)
                    return .init(id: f.rawValue, title: f == .all ? s.t("mac.all") : s.t("filter.\(f.rawValue)"), badge: n > 0 ? "\(n)" : nil, alarm: f == .error)
                },
                picked: model.filter.rawValue,
                small: true
            ) { model.filter = Filter(rawValue: $0) ?? .all }
            .fixedSize()
        }
    }

    private var field: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass").font(.system(size: 12, weight: .medium)).foregroundStyle(Look.mistDim)
            TextField(s.t("mac.search"), text: $model.search)
                .textFieldStyle(.plain)
                .font(Look.font(.regular, 13.5))
            if !model.search.isEmpty {
                Button { model.search = "" } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(Look.mistDim) }
                    .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 13)
        .frame(height: 34)
    }

    private var searchField: some View {
        field
            .frame(minWidth: 150, maxWidth: 220)
            .glassPane(in: Capsule())
    }

    private var searchKey: some View {
        Button { searching.toggle() } label: {
            Image(systemName: "magnifyingglass").font(.system(size: 13, weight: .medium))
                .foregroundStyle(model.search.isEmpty ? Look.porcelain : Look.brass)
        }
        .buttonStyle(GlassKey(height: 34, round: true))
        .help(s.t("action.search"))
        .accessibilityLabel(s.t("action.search"))
        .popover(isPresented: $searching, arrowEdge: .bottom) {
            field.frame(width: 260).padding(6).preferredColorScheme(.dark)
        }
    }

    /// The key to the categories and the tags: what narrows the list now, and the popover
    /// where they are picked, made, named and done away with.
    private func category(compact: Bool) -> some View {
        Button { model.categoriesOpen.toggle() } label: {
            if compact {
                Image(systemName: model.category == nil && model.tag == nil ? "tag" : "tag.fill").font(.system(size: 13, weight: .medium))
            } else {
                HStack(spacing: 7) {
                    Text(model.category ?? s.t("mac.anyCategory")).lineLimit(1)
                    if let tag = model.tag {
                        Text(tag)
                            .font(Look.font(.figures, 12.5))
                            .padding(.horizontal, 7)
                            .padding(.vertical, 1)
                            .background(Capsule().fill(Look.porcelain.opacity(0.16)))
                            .foregroundStyle(Look.porcelain)
                            .lineLimit(1)
                    }
                    Image(systemName: model.categoriesOpen ? "chevron.up" : "chevron.down").font(.system(size: 10, weight: .semibold))
                }
            }
        }
        .buttonStyle(GlassKey(height: 34, round: compact, quiet: model.category == nil && model.tag == nil))
        .fixedSize()
        .help([model.category ?? s.t("mac.anyCategory"), model.tag].compactMap { $0 }.joined(separator: ", "))
        .accessibilityLabel(s.t("category.title"))
        .popover(isPresented: $model.categoriesOpen, arrowEdge: .bottom) {
            CategoriesPopover(model: model)
        }
    }
}

/// The list with nothing in it: what to do.
private struct Empty: View {
    let model: AppModel

    var body: some View {
        VStack(spacing: 14) {
            PieceStrip(pieces: [], fraction: 0, cells: 40)
                .frame(width: 300, height: 8)
                .padding(.bottom, 8)
            Text(model.strings.t("list.empty.title")).font(Look.font(.figuresBold, 26))
            Text(model.strings.t("list.empty.text")).foregroundStyle(Look.mist).multilineTextAlignment(.center)
            Button {
                model.openAdd(clipboard: NSPasteboard.general.string(forType: .string))
            } label: {
                Label(model.strings.t("action.add"), systemImage: "plus").labelStyle(KeyLabel())
            }
            .buttonStyle(PillButton(kind: .main))
            .padding(.top, 6)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .padding(.bottom, 80)
    }
}

/// What can be done to the torrents a right click is on (all those picked, when it is on one
/// of them).
struct RowMenu: View {
    let model: AppModel
    let t: TorrentSummary
    /// A new category to be named for these torrents.
    let newCategory: ([String]) -> Void

    var body: some View {
        let s = model.strings
        // The rows picked that are in sight: a filter or a search may hide some of them, and
        // what is done here (Remove above all) is done to what is seen.
        let ids = model.selection.contains(t.id) ? model.chosenInSight.map(\.id) : [t.id]
        let these = model.torrents.filter { ids.contains($0.id) }
        if these.contains(where: { !$0.state.isRunning }) {
            Button(s.t("action.resume")) { model.resume(ids) }
        }
        if these.contains(where: { $0.state.isRunning }) {
            Button(s.t("action.pause")) { model.pause(ids) }
        }
        if these.contains(where: { $0.state == .queued }) {
            Button(s.t("action.startNow")) { Task { try? await model.backend.send("start_now", ["ids": ids]); await model.refresh() } }
        }
        Button(s.t("action.reveal")) { model.reveal(t.id) }
        Divider()
        Menu(s.t("priority.title")) {
            ForEach([Priority.high, .normal, .low], id: \.self) { p in
                Toggle(s.t("priority.\(p.rawValue)"), isOn: Binding(get: { these.allSatisfy { $0.priority == p } }, set: { _ in model.setPriority(ids, p) }))
            }
        }
        Toggle(s.t("mac.orderOn"), isOn: Binding(get: { these.allSatisfy(\.inOrder) }, set: { model.setInOrder(ids, $0) }))
        // Only one that has everything has it to show a piece at a time.
        if these.allSatisfy(\.hasEverything) {
            Toggle(s.t("menu.superSeed"), isOn: Binding(get: { these.allSatisfy { $0.superSeed == true } }, set: { model.setSuperSeed(ids, $0) }))
                .help(s.t("menu.superSeedHint"))
        }
        Menu(s.t("category.of")) {
            Toggle(s.t("category.none"), isOn: Binding(get: { these.allSatisfy { $0.category == nil } }, set: { _ in model.setCategory(ids, nil) }))
            ForEach(model.snapshot?.categories ?? []) { c in
                Toggle(c.name, isOn: Binding(get: { these.allSatisfy { $0.category == c.name } }, set: { _ in model.setCategory(ids, c.name) }))
            }
            Divider()
            Button(s.t("category.add")) { newCategory(ids) }
        }
        Button(s.t("mac.recheck")) { model.recheck(ids) }
        Button(s.t("mac.copyMagnet")) {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(ids.joined(separator: "\n"), forType: .string)
        }
        Divider()
        Button(s.t("action.remove") + "…", role: .destructive) { model.removing = ids }
    }
}
