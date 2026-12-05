import SwiftUI
import TorrentCore

/// The speed limits for all torrents (design: Speed limits): which set holds, each set's
/// limits on a scale, and the hours of the week the second set holds by the clock.
struct LimitsPopover: View {
    @Bindable var model: AppModel

    var body: some View {
        let s = model.strings
        let session = model.snapshot?.session
        let second = session?.altLimits ?? false
        VStack(alignment: .leading, spacing: 0) {
            Text(s.t("mac.limitsTitle")).font(Look.font(.figuresBold, 21))
            Text(holdsLine(session)).font(Look.font(.regular, 13)).foregroundStyle(Look.mist).padding(.top, 4)
                .fixedSize(horizontal: false, vertical: true)

            HStack(spacing: 8) {
                setCard(s.t("limit.usual"), on: !second, down: usual.down, up: usual.up) { model.setAltLimits(false) }
                setCard(s.t("limit.second"), on: second, down: alt.down, up: alt.up) { model.setAltLimits(true) }
            }
            .padding(.top, 14)

            let set = s.t(second ? "limit.second" : "limit.usual").lowercased()
            LimitScale(title: s.t("mac.setDown", ["set": set]), value: second ? alt.down : usual.down, color: Look.brass, s: s) { v in
                model.change { second ? ($0.altDownloadLimit = v) : ($0.downloadLimit = v) }
            }
            .padding(.top, 16)
            LimitScale(title: s.t("mac.setUp", ["set": set]), value: second ? alt.up : usual.up, color: Look.patina, s: s) { v in
                model.change { second ? ($0.altUploadLimit = v) : ($0.uploadLimit = v) }
            }
            .padding(.top, 14)

            VStack(alignment: .leading, spacing: 0) {
                Toggle(isOn: Binding(get: { model.settings?.altSchedule.on ?? false }, set: { on in model.change { $0.altSchedule.on = on } })) {
                    Text(s.t("mac.byClock")).font(Look.font(.medium, 14))
                }
                .toggleStyle(.switch)
                .tint(Look.porcelain)
                Week(schedule: model.settings?.altSchedule ?? Schedule(), locale: s.locale) { schedule in
                    model.change { $0.altSchedule.spans = schedule.spans }
                }
                .padding(.top, 10)
                .opacity(model.settings?.altSchedule.on == true ? 1 : 0.45)
                Text(s.t("mac.hoursHint")).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mist).padding(.top, 10)
            }
            .padding(.top, 14)
            .overlay(alignment: .top) { Rectangle().fill(Color.white.opacity(0.07)).frame(height: 1) }
            .padding(.top, 16)
        }
        .padding(.horizontal, 20)
        .padding(.top, 18)
        .padding(.bottom, 16)
        .frame(width: 408)
        // Thick enough that the bright display behind does not show through.
        .presentationBackground(Color(hex: 0x18202A, opacity: 0.86))
        .foregroundStyle(Look.porcelain)
        .preferredColorScheme(.dark)
        .task { await model.loadSettings() }
    }

    private var usual: (down: UInt32?, up: UInt32?) { (model.settings?.downloadLimit, model.settings?.uploadLimit) }
    private var alt: (down: UInt32?, up: UInt32?) { (model.settings?.altDownloadLimit, model.settings?.altUploadLimit) }

    private func holdsLine(_ session: SessionSummary?) -> String {
        let s = model.strings
        let second = session?.altLimits ?? false
        var line = s.t(second ? "mac.holdsSecond" : "mac.holdsUsual")
        if let at = session?.altSwitchAt {
            line += " " + s.t(second ? "limit.clockUsual" : "limit.clockSecond", ["time": Format.clock(at, s)])
        }
        return line
    }

    private func setCard(_ name: String, on: Bool, down: UInt32?, up: UInt32?, pick: @escaping () -> Void) -> some View {
        let s = model.strings
        return Button(action: pick) {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 8) {
                    Circle().strokeBorder(on ? Look.porcelain : Color.white.opacity(0.35), lineWidth: on ? 4 : 1.5).frame(width: 14, height: 14)
                    Text(name).font(Look.font(.medium, 14))
                }
                HStack(spacing: 12) {
                    Text("↓ " + (down.map { Format.rate(UInt64($0), s) } ?? s.t("limit.none").lowercased())).foregroundStyle(Look.brass)
                    Text("↑ " + (up.map { Format.rate(UInt64($0), s) } ?? s.t("limit.none").lowercased())).foregroundStyle(Look.patina)
                }
                .font(Look.font(.figures, 13.5))
                .lineLimit(1)
                .opacity(on ? 1 : 0.8)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(RoundedRectangle(cornerRadius: 14, style: .continuous).fill(Color.white.opacity(on ? 0.12 : 0.04)))
            .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Color.white.opacity(on ? 0.2 : 0.08), lineWidth: 1))
            .contentShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(on ? .isSelected : [])
    }
}

/// A limit on a scale of round steps, the last of which is no limit at all.
struct LimitScale: View {
    let title: String
    let value: UInt32?
    let color: Color
    let s: Strings
    let set: (UInt32?) -> Void

    /// Bytes per second; the step past the last is "none".
    static let steps: [UInt32] = [100, 250, 500, 1024, 2048, 5120, 10240, 25600, 51200, 102_400].map { $0 * 1024 }
    @State private var dragging: Double?

    var body: some View {
        let index = dragging ?? Double(Self.index(of: value))
        // The limit as it is set, whatever step the stop stands nearest; a step's while dragged.
        let shown = dragging == nil ? value : Self.value(at: Int(index.rounded()))
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline) {
                Text(title).font(Look.font(.regular, 13)).foregroundStyle(Look.mist)
                Spacer()
                Text(shown.map { Format.rate(UInt64($0), s) } ?? s.t("limit.none"))
                    .font(Look.font(.figuresBold, 16))
                    .foregroundStyle(color)
            }
            Slider(value: Binding(get: { index }, set: { dragging = $0 }), in: 0...Double(Self.steps.count), step: 1) { editing in
                if !editing, let d = dragging {
                    set(Self.value(at: Int(d.rounded())))
                    dragging = nil
                }
            }
            .tint(color)
            .controlSize(.small)
            .accessibilityLabel(title)
            .accessibilityValue(shown.map { Format.rate(UInt64($0), s) } ?? s.t("limit.none"))
        }
    }

    static func index(of v: UInt32?) -> Int {
        guard let v else { return steps.count }
        return steps.enumerated().min { abs(Int64($0.element) - Int64(v)) < abs(Int64($1.element) - Int64(v)) }?.offset ?? steps.count
    }

    static func value(at i: Int) -> UInt32? { i < steps.count ? steps[i] : nil }
}

/// The week as seven rows of 24 hours, lit where the second set holds. A click switches an
/// hour; a drag paints the hours it passes with what the first one became.
struct Week: View {
    let schedule: Schedule
    let locale: String
    let save: (Schedule) -> Void
    @State private var grid: [[Bool]]?
    @State private var paint: Bool?

    var body: some View {
        let cells = grid ?? Self.grid(of: schedule)
        let days = Self.dayNames(locale)
        VStack(alignment: .leading, spacing: 2) {
            GeometryReader { geo in
                let label: CGFloat = 28
                let w = (geo.size.width - label) / 24
                VStack(spacing: 2) {
                    ForEach(0..<7, id: \.self) { d in
                        HStack(spacing: 0) {
                            Text(days[d]).font(Look.font(.regular, 11.5)).foregroundStyle(Look.mistDim).frame(width: label, alignment: .leading)
                            HStack(spacing: 2) {
                                ForEach(0..<24, id: \.self) { h in
                                    RoundedRectangle(cornerRadius: 2)
                                        .fill(cells[d][h] ? Look.porcelain.opacity(0.62) : Color.white.opacity(0.07))
                                }
                            }
                        }
                        .frame(height: 10)
                    }
                }
                .contentShape(Rectangle())
                .gesture(DragGesture(minimumDistance: 0).onChanged { g in
                    let h = Int((g.location.x - label) / w), d = Int(g.location.y / 12)
                    guard (0..<24).contains(h), (0..<7).contains(d) else { return }
                    var next = grid ?? Self.grid(of: schedule)
                    let to = paint ?? !next[d][h]
                    paint = to
                    next[d][h] = to
                    grid = next
                }.onEnded { _ in
                    if let grid { save(schedule.edited(to: grid)) }
                    paint = nil
                    // The new hours stay drawn until the settings come back with them.
                    Task { try? await Task.sleep(for: .seconds(1.5)); grid = nil }
                })
            }
            .frame(height: 7 * 12 - 2)
            HStack {
                ForEach(["0", "6", "12", "18", "24"], id: \.self) { Text($0); if $0 != "24" { Spacer() } }
            }
            .font(Look.font(.figures, 11))
            .foregroundStyle(Look.mistDim)
            .padding(.leading, 28)
            .padding(.top, 3)
        }
    }

    static func grid(of schedule: Schedule) -> [[Bool]] { schedule.hourGrid() }

    /// A stretch for each run of hours in a day (a run to midnight ends at 00:00).
    static func schedule(of grid: [[Bool]], on: Bool) -> Schedule {
        var spans: [Span] = []
        for d in 0..<7 {
            var h = 0
            while h < 24 {
                guard grid[d][h] else { h += 1; continue }
                var end = h
                while end < 24 && grid[d][end] { end += 1 }
                var days = Array(repeating: false, count: 7)
                days[d] = true
                spans.append(Span(days: days, from: UInt16(h * 60), to: UInt16(end == 24 ? 0 : end * 60)))
                h = end
            }
        }
        // A run of the whole day is "from 00:00 to 00:00", which the engine reads as the
        // whole day: fine. A run from h to midnight is "from h to 00:00", past midnight by
        // nothing: also fine.
        return Schedule(on: on, spans: spans)
    }

    /// Monday first, short: "Mon", "Пн".
    static func dayNames(_ locale: String) -> [String] {
        var cal = Calendar(identifier: .gregorian)
        cal.locale = Locale(identifier: locale)
        let names = cal.shortStandaloneWeekdaySymbols
        return Array(names[1...]) + [names[0]]
    }
}
