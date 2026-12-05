import SwiftUI
import TorrentCore

/// The widths of the list's columns where they have been dragged, as the web interface's
/// lib/columns.svelte.ts keeps them: for the next launch too. A column nobody has touched keeps
/// the design's width; the name takes whatever the others leave.
@MainActor
@Observable
final class Columns {
    static let shared = Columns()

    /// The columns that have a width of their own.
    enum Sized: String, CaseIterable {
        case size, map, down, up, eta

        /// Narrower than this a column cannot show what is in it; wider is of no use.
        var limits: ClosedRange<CGFloat> {
            switch self {
            case .size: 52...160
            case .map: 48...640
            case .down, .up: 56...180
            case .eta: 56...200
            }
        }

        /// The design's width.
        var usual: CGFloat {
            switch self {
            case .size: 66
            case .map: 112
            default: 76
            }
        }
    }

    /// The percent beside the map: as wide as "100 %" needs, no more.
    nonisolated static let done: CGFloat = 46
    /// What the name keeps for itself however the others are dragged.
    nonisolated static let nameLeast: CGFloat = 160

    private var widths: [Sized: CGFloat]

    private init() {
        let saved = UserDefaults.standard.dictionary(forKey: "columns") ?? [:]
        widths = Dictionary(uniqueKeysWithValues: saved.compactMap { key, value in
            // A number as the app saves it, or a word as `-columns '{map = 200;}'` gives it.
            guard let column = Sized(rawValue: key), let width = (value as? NSNumber)?.doubleValue ?? (value as? String).flatMap(Double.init) else { return nil }
            return (column, Self.fit(column, CGFloat(width)))
        })
    }

    subscript(_ column: Sized) -> CGFloat { widths[column] ?? column.usual }

    /// While it is dragged: `most` is the widest it may get without squeezing the name.
    func set(_ column: Sized, _ width: CGFloat, most: CGFloat = .infinity) {
        widths[column] = Self.fit(column, width, most: most)
    }

    /// Back to the design's width.
    func reset(_ column: Sized) {
        widths[column] = nil
        save()
    }

    /// The widths as the list draws them in `width`: where the window is too narrow for what was
    /// dragged, a widened column gives back what it was widened by (the map first, the widest),
    /// until the name has its least again. The design's widths are never cut.
    func fitted(to width: CGFloat, wide: Bool) -> Fitted {
        let shown = Sized.allCases.filter { wide || ($0 != .size && $0 != .up) }
        var w = Dictionary(uniqueKeysWithValues: shown.map { ($0, self[$0]) })
        var over = Self.fixed + shown.reduce(0) { $0 + w[$1]! + 12 } - width
        for c in [Sized.map, .eta, .down, .up, .size] where over > 0 {
            guard let now = w[c] else { continue }
            let give = min(over, max(0, now - min(c.usual, now)))
            w[c] = now - give
            over -= give
        }
        return Fitted(widths: w)
    }

    /// What every row takes besides the sized columns: its paddings, the state's glyph, the
    /// name's least and the percent, with the gaps between them.
    nonisolated static let fixed: CGFloat = 10 + 12 + 18 + 12 + nameLeast + done + 12

    struct Fitted: Equatable {
        fileprivate var widths: [Sized: CGFloat]
        subscript(_ column: Sized) -> CGFloat { widths[column] ?? column.usual }
        /// How much wider the columns may get together before the name is down to its least.
        func spare(in width: CGFloat) -> CGFloat {
            max(0, width - Columns.fixed - widths.values.reduce(0) { $0 + $1 + 12 })
        }
    }

    func save() {
        UserDefaults.standard.set(Dictionary(uniqueKeysWithValues: widths.map { ($0.key.rawValue, Double($0.value)) }), forKey: "columns")
    }

    private static func fit(_ column: Sized, _ width: CGFloat, most: CGFloat = .infinity) -> CGFloat {
        // Never narrower than the least: a window too narrow for all keeps the column whole.
        max(column.limits.lowerBound, min(column.limits.upperBound, most, width)).rounded()
    }
}

/// The names of the list's columns: each a key that sorts the list by it (again, the other way
/// round; a third time, the queue's order back), and at the starting edge of each but the name,
/// a grip that sizes it. The edge follows the pointer and the name gives or takes the difference,
/// as the list ends at the window's edge.
struct ListHead: View {
    @Bindable var model: AppModel
    let wide: Bool
    /// The list's width, to know how much the name can give.
    let width: CGFloat
    /// The widths as drawn in it.
    let columns: Columns.Fitted

    private var s: Strings { model.strings }

    var body: some View {
        HStack(spacing: 12) {
            Color.clear.frame(width: 18, height: 1)
            head(s.t("mac.col.name"), .name).frame(maxWidth: .infinity, alignment: .leading)
            if wide {
                head(s.t("mac.col.size"), .size)
                    .frame(width: columns[.size], alignment: .trailing)
                    .overlay(alignment: .leading) { grip(.size, s.t("mac.col.size")) }
            }
            Text(s.t("details.pieces"))
                .frame(width: columns[.map], alignment: .leading)
                .overlay(alignment: .leading) { grip(.map, s.t("details.pieces")) }
            head(s.t("mac.col.done"), .progress).frame(width: Columns.done, alignment: .trailing)
            head(s.t("mac.col.down"), .down)
                .frame(width: columns[.down], alignment: .trailing)
                .overlay(alignment: .leading) { grip(.down, s.t("mac.col.down")) }
            if wide {
                head(s.t("mac.col.up"), .up)
                    .frame(width: columns[.up], alignment: .trailing)
                    .overlay(alignment: .leading) { grip(.up, s.t("mac.col.up")) }
            }
            head(s.t("mac.col.left"), .eta)
                .frame(width: columns[.eta], alignment: .trailing)
                .overlay(alignment: .leading) { grip(.eta, s.t("mac.col.left")) }
        }
        .font(Look.font(.regular, 12))
        .foregroundStyle(Look.mistDim)
        .lineLimit(1)
        .frame(height: 20)
        .padding(.leading, 10)
        .padding(.trailing, 12)
        .padding(.bottom, 5)
        .overlay(alignment: .bottom) { Rectangle().fill(Color.white.opacity(0.08)).frame(height: 1) }
    }

    private func head(_ title: String, _ key: SortKey) -> some View {
        let on = model.sort == key
        return Button {
            withAnimation(.smooth(duration: 0.32)) { model.sortBy(key) }
        } label: {
            HStack(spacing: 3) {
                Text(title)
                if on {
                    Image(systemName: model.descending ? "chevron.down" : "chevron.up")
                        .font(.system(size: 8.5, weight: .bold))
                        .transition(.opacity)
                }
            }
            .font(Look.font(on ? .medium : .regular, 12))
            .foregroundStyle(on ? Look.porcelain : Look.mistDim)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(s.t("sort.by", ["column": title]))
        .accessibilityLabel(s.t("sort.by", ["column": title]))
        .accessibilityAddTraits(on ? .isSelected : [])
    }

    private func grip(_ column: Columns.Sized, _ title: String) -> some View {
        Grip(column: column, now: columns[column], spare: columns.spare(in: width), label: s.t("col.width", ["column": title]), hint: s.t("col.widthHint"))
            // Its middle in the gap before the column.
            .offset(x: -11)
    }

}

/// The grip at a column's starting edge: there to be found under the pointer, lit while held.
/// Double-click puts the column back to the design's width; with VoiceOver, it is adjusted.
private struct Grip: View {
    let column: Columns.Sized
    /// Its width as drawn, and how much wider it may get.
    let now: CGFloat
    let spare: CGFloat
    let label: String
    let hint: String
    @State private var from: CGFloat?
    @State private var most: CGFloat = .infinity
    @State private var hovering = false

    var body: some View {
        let columns = Columns.shared
        Color.clear
            .frame(width: 10, height: 20)
            .overlay {
                Capsule()
                    .fill(Look.porcelain.opacity(from != nil ? 1 : hovering ? 0.35 : 0))
                    .frame(width: 2, height: 16)
            }
            .contentShape(Rectangle())
            .pointerStyle(.columnResize)
            .onHover { hovering = $0 }
            .onTapGesture(count: 2) { columns.reset(column) }
            .gesture(
                DragGesture(minimumDistance: 1, coordinateSpace: .global)
                    .onChanged { drag in
                        if from == nil {
                            from = now
                            most = now + spare
                        }
                        // The edge moves with the pointer: leftwards makes the column wider.
                        columns.set(column, (from ?? 0) - drag.translation.width, most: most)
                    }
                    .onEnded { _ in
                        from = nil
                        columns.save()
                    }
            )
            .animation(.easeOut(duration: 0.15), value: hovering)
            .help(hint)
            .accessibilityElement()
            .accessibilityLabel(label)
            .accessibilityValue("\(Int(now))")
            .accessibilityAdjustableAction { direction in
                let step: CGFloat = direction == .increment ? 8 : -8
                columns.set(column, now + step, most: now + spare)
                columns.save()
            }
    }
}
