import AppKit
import SwiftUI
import TorrentCore

/// The card's tabs, pinned over its pages: the words and counts where they fit, the words alone
/// where not, and symbols where not even those fit (Russian, a narrow window).
struct CardTabs: View {
    let t: TorrentSummary
    let d: TorrentDetails?
    let s: Strings
    @Binding var tab: String
    /// Stuck to the card's top, with the page going by under it.
    var pinned = false

    var body: some View {
        ViewThatFits(in: .horizontal) {
            pills(counts: true, symbols: false)
            pills(counts: false, symbols: false)
            pills(counts: false, symbols: true, wordForPicked: true)
            pills(counts: false, symbols: true)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.vertical, 8)
        // Over the page that scrolls under it, once pinned: the ground, fading out below.
        .background {
            LinearGradient(stops: [.init(color: Look.ground.opacity(0.96), location: 0), .init(color: Look.ground.opacity(0.9), location: 0.8), .init(color: Look.ground.opacity(0), location: 1)], startPoint: .top, endPoint: .bottom)
                .padding(.horizontal, -8)
                .padding(.bottom, -10)
                .opacity(pinned ? 1 : 0)
                .animation(Motion.hover, value: pinned)
        }
    }

    private func pills(counts: Bool, symbols: Bool, wordForPicked: Bool = false) -> some View {
        func symbol(_ id: String, _ name: String) -> String? {
            symbols && !(wordForPicked && id == tab) ? name : nil
        }
        let trackers = d.map { $0.trackers.count } ?? 0
        return Segments(
            items: [
                .init(id: "files", title: s.t("details.files"), badge: counts ? d.map { "\($0.files.count)" } : nil, symbol: symbol("files", "doc.on.doc")),
                .init(id: "peers", title: s.t("details.peers"), badge: counts && t.peersConnected > 0 ? "\(t.peersConnected)" : nil, symbol: symbol("peers", "person.2")),
                .init(id: "trackers", title: s.t("details.trackers"), badge: counts && trackers > 0 ? "\(trackers)" : nil, symbol: symbol("trackers", "antenna.radiowaves.left.and.right")),
                .init(id: "speed", title: s.t("details.speedTab"), symbol: symbol("speed", "gauge.with.dots.needle.33percent")),
                .init(id: "info", title: s.t("mac.info"), symbol: symbol("info", "info.circle")),
            ],
            picked: tab,
            small: true
        ) { tab = $0 }
        .fixedSize()
    }
}

// MARK: - Parts the pages share

/// A heading of a part of a page, with a word beside it.
private struct Heading: View {
    let title: String
    var note: String? = nil

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(title).font(Look.font(.figuresBold, 16))
            if let note { Text(note).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mistDim).lineLimit(1) }
        }
        .padding(.bottom, 8)
    }
}

private func noteText(_ text: String) -> some View {
    Text(text)
        .font(Look.font(.regular, 12.5))
        .foregroundStyle(Look.mist)
        .fixedSize(horizontal: false, vertical: true)
        .padding(.top, 6)
}

/// One of a few, on a dark well (the design's `.seg`): the chosen one lit, its light carried to a
/// new choice.
struct WellSegments<Value: Hashable>: View {
    let choices: [(Value, String)]
    let picked: Value
    let pick: (Value) -> Void
    @Namespace private var lit
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        HStack(spacing: 0) {
            ForEach(choices, id: \.0) { value, name in
                let on = value == picked
                Button {
                    guard !on else { return }
                    withAnimation(Motion.or(Motion.control, reduceMotion)) { pick(value) }
                } label: {
                    Text(name)
                        .font(Look.font(.medium, 13))
                        .lineLimit(1)
                        .minimumScaleFactor(0.85)
                        .foregroundStyle(on ? Look.porcelain : Look.mist)
                        .frame(maxWidth: .infinity)
                        .frame(height: 28)
                        .background {
                            if on {
                                RoundedRectangle(cornerRadius: 9, style: .continuous).fill(Color.white.opacity(0.15))
                                    .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(LinearGradient(colors: [.white.opacity(0.16), .clear], startPoint: .top, endPoint: .center), lineWidth: 1))
                                    .matchedGeometryEffect(id: "lit", in: lit)
                            }
                        }
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(on ? .isSelected : [])
            }
        }
        .padding(3)
        .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Color.black.opacity(0.26)))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Color.white.opacity(0.06), lineWidth: 1))
    }
}

/// A text area for addresses, one to a line, with a placeholder.
private struct Addresses: View {
    @Binding var text: String
    let placeholder: String

    var body: some View {
        ZStack(alignment: .topLeading) {
            if text.isEmpty {
                Text(placeholder).font(Look.font(.figures, 13)).foregroundStyle(Look.mistDim).padding(.top, 8).padding(.leading, 5)
            }
            TextEditor(text: $text)
                .font(Look.font(.figures, 13))
                .scrollContentBackground(.hidden)
                .padding(.top, 8)
        }
        .padding(.horizontal, 8)
        .frame(minHeight: 62, maxHeight: 120)
        .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Color.white.opacity(0.07)))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Color.white.opacity(0.13), lineWidth: 1))
    }
}

private func toggleRow(_ title: String, _ note: String, _ on: Binding<Bool>) -> some View {
    HStack(spacing: 14) {
        VStack(alignment: .leading, spacing: 1) {
            Text(title).font(Look.font(.medium, 14))
            Text(note).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mist).fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        Toggle("", isOn: on).labelsHidden().toggleStyle(.switch).tint(Look.porcelain)
    }
    .padding(.vertical, 6)
}

// MARK: - Speed

/// The torrent's own limits, priority, order and seeding (design: Card: Speed).
struct CardSpeed: View {
    let model: AppModel
    let t: TorrentSummary
    @State private var ratio = ""
    @State private var minutes = ""

    var body: some View {
        let s = model.strings
        VStack(alignment: .leading, spacing: 20) {
            VStack(alignment: .leading, spacing: 10) {
                Heading(title: s.t("mac.card.ownLimits"))
                LimitScale(title: s.t("limit.down"), value: t.downloadLimit, color: Look.brass, s: s) { v in
                    model.setTorrentLimits(t.id, download: v, upload: t.uploadLimit)
                }
                LimitScale(title: s.t("limit.up"), value: t.uploadLimit, color: Look.patina, s: s) { v in
                    model.setTorrentLimits(t.id, download: t.downloadLimit, upload: v)
                }
                if let share = t.downloadShare, let all = model.snapshot?.session.downloadLimit {
                    noteText(s.t("limit.share", ["speed": Format.rate(share, s)]) + ". " + s.t("limit.all", ["speed": Format.rate(UInt64(all), s)]))
                }
            }
            VStack(alignment: .leading, spacing: 0) {
                Heading(title: s.t("priority.title"))
                WellSegments(choices: [Priority.low, .normal, .high].map { ($0, s.t("priority.\($0.rawValue)")) }, picked: t.priority) { model.setPriority([t.id], $0) }
                noteText(t.state == .queued ? s.t("queue.waiting") : s.t("priority.note"))
            }
            toggleRow(s.t("order.inOrder"), s.t("order.note"), Binding(get: { t.inOrder }, set: { model.setInOrder([t.id], $0) }))
            VStack(alignment: .leading, spacing: 0) {
                Heading(title: s.t("seed.title"), note: s.t("mac.card.seedingWhen"))
                WellSegments(choices: [("common", s.t("seed.common")), ("forever", s.t("seed.forever")), ("own", s.t("seed.own"))], picked: kind) { k in
                    switch k {
                    case "forever": model.setSeeding([t.id], .forever)
                    case "own": model.setSeeding([t.id], .own(ratio: t.seedRatio ?? 2, minutes: t.seedMinutes))
                    default: model.setSeeding([t.id], .common)
                    }
                }
                if kind == "own" {
                    HStack(spacing: 10) {
                        field(s.t("seed.ratio"), $ratio, placeholder: s.t("seed.noLimit"))
                        field(s.t("seed.minutes"), $minutes, placeholder: s.t("seed.noLimit"))
                    }
                    .padding(.top, 10)
                }
                noteText(seedLine)
            }
        }
        .padding(.horizontal, 2)
        .onAppear(perform: fill)
        .onChange(of: t.seeding) { fill() }
    }

    private var kind: String {
        switch t.seeding {
        case .common: "common"
        case .forever: "forever"
        case .own: "own"
        }
    }

    private func fill() {
        if case .own(let r, let m) = t.seeding {
            ratio = r.map { String(format: "%.2f", $0) } ?? ""
            minutes = m.map { "\($0)" } ?? ""
        }
    }

    private func field(_ label: String, _ text: Binding<String>, placeholder: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label).font(Look.font(.regular, 12)).foregroundStyle(Look.mist)
            TextField(placeholder, text: text)
                .textFieldStyle(.plain)
                .font(Look.font(.figures, 14))
                .padding(.horizontal, 12)
                .frame(height: 34)
                .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.white.opacity(0.07)))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Color.white.opacity(0.13), lineWidth: 1))
                .onSubmit(saveOwn)
        }
        .frame(maxWidth: .infinity)
    }

    private func saveOwn() {
        let r = Float(ratio.replacingOccurrences(of: ",", with: ".").trimmingCharacters(in: .whitespaces)).flatMap { $0 > 0 ? $0 : nil }
        let m = UInt32(minutes.trimmingCharacters(in: .whitespaces)).flatMap { $0 > 0 ? $0 : nil }
        model.setSeeding([t.id], .own(ratio: r, minutes: m))
    }

    /// What holds now: the limits it stops at, how long it has seeded, whether it has stopped.
    private var seedLine: String {
        let s = model.strings
        if t.seededEnough { return s.t("seed.enough") }
        let limits = [t.seedRatio.map { s.t("seed.toRatio", ["ratio": String(format: "%.2f", $0)]) }, t.seedMinutes.map { s.t("seed.toTime", ["time": Format.eta(UInt64($0) * 60, s)]) }].compactMap { $0 }
        var line = limits.isEmpty ? s.t("mac.card.noLimitSeed") : s.t("seed.holds", ["limits": limits.joined(separator: s.t("seed.or"))])
        if t.seededSecs > 0 { line += " " + s.t("seed.for", ["time": Format.eta(t.seededSecs, s)]) + "." }
        return line
    }
}

// MARK: - Trackers

/// The trackers by tier, each with what it said; one picked shows what can be done to it
/// (design: Card: Trackers).
struct CardTrackers: View {
    let model: AppModel
    let t: TorrentSummary
    let d: TorrentDetails?
    @State private var picked: String?
    @State private var adding = ""

    var body: some View {
        let s = model.strings
        let trackers = d?.trackers ?? []
        let tiers = Dictionary(grouping: trackers, by: \.tier).sorted { $0.key < $1.key }
        VStack(alignment: .leading, spacing: 20) {
            VStack(alignment: .leading, spacing: 0) {
                Heading(title: s.t("details.trackers"), note: s.t(model.settings?.announceEveryTracker == true ? "mac.card.everyTracker" : "mac.card.byTier"))
                if let d, trackers.isEmpty {
                    noteText(s.t(d.private ? "trackers.nonePrivate" : "trackers.none"))
                } else if d?.private == true {
                    noteText(s.t("trackers.private")).padding(.bottom, 4)
                }
                ForEach(tiers, id: \.key) { tier, list in
                    HStack(spacing: 8) {
                        Text(s.t("mac.card.tierN", ["n": tier + 1])).font(Look.font(.regular, 11.5)).foregroundStyle(Look.mistDim)
                        Rectangle().fill(Color.white.opacity(0.06)).frame(height: 1)
                    }
                    .padding(.top, 10)
                    .padding(.bottom, 2)
                    ForEach(list) { tr in row(tr, tiers: tiers.count) }
                }
            }
            VStack(alignment: .leading, spacing: 0) {
                Heading(title: s.t("trackers.add"))
                Addresses(text: $adding, placeholder: "udp://tracker.example.org:6969/announce")
                noteText(s.t("mac.card.addresses"))
                HStack(spacing: 8) {
                    Button(s.t("trackers.addDo")) {
                        model.addTrackers(t.id, adding)
                        adding = ""
                    }
                    .buttonStyle(SheetKey())
                    .disabled(adding.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    Button(s.t("trackers.askAll")) { model.announce(t.id) }
                        .buttonStyle(SheetKey())
                        .disabled(!t.state.isRunning)
                }
                .padding(.top, 10)
            }
        }
        .padding(.horizontal, 2)
        .animation(Motion.control, value: picked)
    }

    private func row(_ tr: TrackerEntry, tiers: Int) -> some View {
        let s = model.strings
        let on = picked == tr.url
        return VStack(alignment: .leading, spacing: 2) {
            HStack(alignment: .firstTextBaseline) {
                Text(URL(string: tr.url)?.host() ?? tr.url).font(Look.font(.medium, 13.5)).lineLimit(1).truncationMode(.middle)
                Spacer(minLength: 8)
                Text(s.t("trackers.is.\(tr.status.rawValue)")).font(Look.font(.medium, 12.5)).foregroundStyle(color(tr.status))
            }
            HStack(alignment: .firstTextBaseline) {
                Text(line(tr)).font(Look.font(.regular, 12)).foregroundStyle(Look.mistDim).lineLimit(on ? 3 : 1).truncationMode(.tail)
                Spacer(minLength: 8)
                if let seeds = tr.seeders, let leeches = tr.leechers {
                    Text("\(seeds) / \(leeches)").font(Look.font(.figures, 12)).foregroundStyle(Look.mistDim)
                        .help("\(s.t("trackers.seeds")) / \(s.t("trackers.leeches"))")
                }
                // Known of a tracker that was asked how the swarm stands, and said.
                if let fetched = tr.downloaded {
                    Text(s.t("trackers.downloadedN", ["n": fetched])).font(Look.font(.figures, 12)).foregroundStyle(Look.mistDim)
                        .help(s.t("trackers.downloadedHint"))
                }
            }
            if on {
                HStack(spacing: 6) {
                    Button(s.t("trackers.ask")) { model.announce(t.id, tracker: tr.url) }
                        .disabled(!t.state.isRunning)
                    Menu {
                        ForEach(0..<UInt32(tiers), id: \.self) { n in
                            Button(s.t("mac.card.tierN", ["n": n + 1])) { model.setTrackerTier(t.id, tr.url, tier: n) }
                                .disabled(n == tr.tier)
                        }
                        Divider()
                        Button(s.t("trackers.tierNew")) { model.setTrackerTier(t.id, tr.url, tier: UInt32(tiers)) }
                    } label: {
                        HStack(spacing: 6) {
                            Text(s.t("mac.card.tierN", ["n": tr.tier + 1]))
                            Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold))
                        }
                    }
                    .menuStyle(.button)
                    .menuIndicator(.hidden)
                    .fixedSize()
                    Button(s.t("trackers.removeDo")) { model.removeTracker(t.id, tr.url) }
                        .foregroundStyle(Look.alarm)
                }
                .buttonStyle(SheetKey())
                .padding(.top, 6)
                .transition(.opacity)
            }
        }
        .padding(8)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.white.opacity(on ? 0.075 : 0)))
        .contentShape(Rectangle())
        .onTapGesture { picked = on ? nil : tr.url }
        .help(tr.url)
    }

    /// What it said, or when it is asked next, or why it is not asked.
    private func line(_ tr: TrackerEntry) -> String {
        let s = model.strings
        let scheme = URL(string: tr.url)?.scheme ?? ""
        let why: String? = switch tr.status {
        case .refused: s.t("trackers.refusedWhy")
        case .unsupported: s.t("trackers.unsupportedWhy")
        case .standby: s.t("trackers.standbyTier")
        default: tr.message ?? tr.nextInSecs.map { $0 == 0 ? s.t("trackers.now") : s.t("mac.card.nextIn", ["time": Format.eta($0, s)]) }
        }
        return [scheme, why].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: ", ")
    }

    private func color(_ status: TrackerStatus) -> Color {
        switch status {
        case .working: Look.patina
        case .failed: Look.alarm
        case .asking: Look.brass
        default: Look.mistDim
        }
    }
}

// MARK: - Peers and web seeds

/// The peers, and the servers that have the files (design: Card: Peers).
struct CardPeers: View {
    let model: AppModel
    let t: TorrentSummary
    let d: TorrentDetails?
    @State private var adding = ""

    var body: some View {
        let s = model.strings
        let more = Int(t.peersSeen) - Int(t.peersConnected)
        VStack(alignment: .leading, spacing: 20) {
            VStack(alignment: .leading, spacing: 0) {
                Heading(title: s.plural("mac.card.peers", Int(t.peersConnected)), note: more > 0 ? s.t("mac.card.knownMore", ["n": more]) : nil)
                if !t.state.isRunning {
                    noteText(s.t("peers.stopped"))
                } else if (d?.peers ?? []).isEmpty {
                    noteText(s.t("peers.none"))
                }
                ForEach(Array((d?.peers ?? []).enumerated()), id: \.element.id) { i, p in
                    HStack(spacing: 10) {
                        VStack(alignment: .leading, spacing: 1) {
                            Text(p.address).font(Look.font(.figures, 13.5)).lineLimit(1).textSelection(.enabled)
                            Text([p.client, p.connection?.uppercased()].compactMap { $0 }.joined(separator: ", "))
                                .font(Look.font(.regular, 12)).foregroundStyle(Look.mistDim).lineLimit(1)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        VStack(alignment: .trailing, spacing: 1) {
                            Text("↓ " + Format.size(p.downloadedBytes, s)).foregroundStyle(Look.brass)
                            Text("↑ " + Format.size(p.uploadedBytes, s)).foregroundStyle(Look.patina)
                        }
                        .font(Look.font(.figures, 12.5))
                    }
                    .padding(.vertical, 8)
                    .overlay(alignment: .top) { if i > 0 { Rectangle().fill(Look.rule).frame(height: 1) } }
                }
            }
            VStack(alignment: .leading, spacing: 0) {
                Heading(title: s.t("mac.card.webSeedsTitle"), note: s.t("mac.card.webSeedsNote"))
                if (d?.webSeeds ?? []).isEmpty {
                    noteText(s.t("webseeds.none")).padding(.bottom, 8)
                }
                ForEach(d?.webSeeds ?? []) { w in
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(alignment: .firstTextBaseline) {
                            Text(w.url.replacingOccurrences(of: "https://", with: "").replacingOccurrences(of: "http://", with: ""))
                                .font(Look.font(.medium, 13.5)).lineLimit(1).truncationMode(.middle)
                            Spacer(minLength: 8)
                            Text(s.t("webseeds.is.\(w.status.rawValue)")).font(Look.font(.medium, 12.5))
                                .foregroundStyle(w.status == .working ? Look.patina : w.status == .failed ? Look.alarm : Look.mistDim)
                        }
                        Text(w.status == .refused ? s.t("webseeds.refusedWhy") : w.message ?? s.t("mac.card.gave", ["size": Format.size(w.downloadedBytes, s)]))
                            .font(Look.font(.regular, 12)).foregroundStyle(Look.mistDim).lineLimit(2)
                    }
                    .padding(8)
                    .contextMenu {
                        Button(s.t("webseeds.remove"), role: .destructive) { model.removeWebSeed(t.id, w.url) }
                    }
                    .help(w.url)
                }
                Addresses(text: $adding, placeholder: "https://")
                    .padding(.top, 8)
                noteText(s.t("mac.card.seedAddresses"))
                Button(s.t("webseeds.add")) {
                    model.addWebSeeds(t.id, adding)
                    adding = ""
                }
                .buttonStyle(SheetKey())
                .disabled(adding.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                .padding(.top, 10)
            }
        }
        .padding(.horizontal, 2)
    }
}

// MARK: - Info

/// Where it is and what it is put in, its last check, and what it is (design: Card: Info).
struct CardInfo: View {
    let model: AppModel
    let t: TorrentSummary
    let d: TorrentDetails?
    @State private var tagging = false
    @State private var tag = ""
    @State private var newCategory = false

    var body: some View {
        let s = model.strings
        VStack(alignment: .leading, spacing: 20) {
            VStack(spacing: 0) {
                fact(s.t("details.folder"), value: Text(t.outputFolder).lineLimit(2).truncationMode(.head)) {
                    if t.state == .moving {
                        Button(s.t("common.cancel")) { model.cancelMove(t.id) }.buttonStyle(SheetKey())
                    } else {
                        Button(s.t("move.do")) { model.chooseMove(t) }.buttonStyle(SheetKey())
                    }
                }
                fact(s.t("category.of"), value: Text(t.category ?? s.t("category.none"))) {
                    Menu {
                        Button(s.t("category.none")) { model.setCategory([t.id], nil) }
                        ForEach(model.snapshot?.categories ?? []) { c in Button(c.name) { model.setCategory([t.id], c.name) } }
                        Divider()
                        Button(s.t("category.add")) { newCategory = true }
                    } label: {
                        HStack(spacing: 6) {
                            Text(s.t("mac.card.change"))
                            Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold))
                        }
                    }
                    .menuStyle(.button)
                    .menuIndicator(.hidden)
                    .modifier(NewCategory(asking: $newCategory, strings: s) { name in model.setCategory([t.id], name) })
                    .buttonStyle(SheetKey())
                    .fixedSize()
                }
                VStack(alignment: .leading, spacing: 4) {
                    Text(s.t("tags.title")).font(Look.font(.regular, 12)).foregroundStyle(Look.mistDim)
                    Flow(spacing: 6) {
                        ForEach(t.tags, id: \.self) { name in
                            HStack(spacing: 6) {
                                Text(name).font(Look.font(.regular, 13))
                                Button { model.setTags([t.id], remove: [name]) } label: {
                                    Image(systemName: "xmark").font(.system(size: 8.5, weight: .bold)).foregroundStyle(Look.mist)
                                }
                                .buttonStyle(.plain)
                                .help(s.t("tags.remove", ["tag": name]))
                            }
                            .padding(.leading, 10)
                            .padding(.trailing, 7)
                            .frame(height: 26)
                            .background(RoundedRectangle(cornerRadius: 8).fill(Look.porcelain.opacity(0.12)))
                        }
                        Button { tagging = true } label: {
                            Text("+ " + s.t("tags.add")).font(Look.font(.regular, 13)).foregroundStyle(Look.mist)
                                .padding(.horizontal, 10)
                                .frame(height: 26)
                                .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color.white.opacity(0.14), lineWidth: 1))
                        }
                        .buttonStyle(.plain)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.vertical, 9)
                .overlay(alignment: .top) { Rectangle().fill(Color.white.opacity(0.06)).frame(height: 1) }
            }
            VStack(alignment: .leading, spacing: 0) {
                Heading(title: s.t("check.title"))
                Check(model: model, t: t)
                Button(t.check == nil ? s.t("check.do") : s.t("mac.card.checkAgain")) { model.recheck([t.id]) }
                    .buttonStyle(SheetKey())
                    .disabled(t.state == .checking || t.state == .moving)
                    .padding(.top, 10)
            }
            VStack(spacing: 0) {
                if let d {
                    fact(s.t("details.pieces"), value: Text(s.t("mac.pieceCount", ["n": Format.count(Int(d.totalPieces), locale: s.locale), "size": Format.round(UInt64(d.pieceLength), s)])).font(Look.font(.figures, 13.5))) { EmptyView() }
                }
                fact(s.t("details.hash"), value: Text(t.id).font(Look.font(.figures, 13.5)).textSelection(.enabled)) {
                    Button(s.t("mac.card.copy")) { model.copy(t.id) }.buttonStyle(SheetKey())
                }
                if d?.private == true {
                    fact(s.t("mac.private"), value: Text(s.t("trackers.private"))) { EmptyView() }
                }
            }
        }
        .padding(.horizontal, 2)
        .alert(s.t("tags.add"), isPresented: $tagging) {
            TextField(s.t("mac.card.tagName"), text: $tag)
            Button(s.t("tags.add")) {
                let name = tag.trimmingCharacters(in: .whitespaces)
                if !name.isEmpty { model.setTags([t.id], add: [name]) }
                tag = ""
            }
            .keyboardShortcut(.defaultAction)
            Button(s.t("common.cancel"), role: .cancel) { tag = "" }
        }
    }

    private func fact(_ label: String, value: some View, @ViewBuilder key: () -> some View) -> some View {
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text(label).font(Look.font(.regular, 12)).foregroundStyle(Look.mistDim)
                value.font(Look.font(.regular, 13.5))
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            key()
        }
        .padding(.vertical, 9)
        .overlay(alignment: .top) { Rectangle().fill(Color.white.opacity(0.06)).frame(height: 1) }
    }
}

/// What the last check of the files came to, in words (as the web interface's details).
private struct Check: View {
    let model: AppModel
    let t: TorrentSummary

    var body: some View {
        let s = model.strings
        if t.state == .checking {
            Text(s.t("check.running", ["percent": Format.percent(t.progressBytes, max(t.totalBytes, 1))])).font(Look.font(.regular, 13.5)).foregroundStyle(Look.brass)
        } else if let c = t.check {
            let bad = c.lostPieces > 0
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: bad ? "exclamationmark" : "checkmark")
                    .font(.system(size: 11, weight: .bold))
                    .foregroundStyle(bad ? Look.alarm : Look.patina)
                    .frame(width: 22, height: 22)
                    .background(Circle().fill((bad ? Look.alarm : Look.patina).opacity(0.14)))
                VStack(alignment: .leading, spacing: 2) {
                    Text(summary(c)).font(Look.font(.medium, 14)).fixedSize(horizontal: false, vertical: true)
                    Text(details(c)).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mist).fixedSize(horizontal: false, vertical: true)
                }
            }
        } else {
            Text(s.t("check.never")).font(Look.font(.regular, 13.5)).foregroundStyle(Look.mist)
        }
    }

    private func summary(_ c: CheckResult) -> String {
        let s = model.strings
        if c.lostPieces > 0 {
            var names = c.lostNames.joined(separator: ", ")
            if c.lostFiles > c.lostNames.count { names += s.t("check.andMore", ["n": c.lostFiles - c.lostNames.count]) }
            return s.t("check.lost", ["pieces": Format.count(Int(c.lostPieces), locale: s.locale), "size": Format.size(c.lostBytes, s), "names": names])
        }
        return s.t(c.goodPieces == c.totalPieces ? "check.whole" : "check.clean")
    }

    private func details(_ c: CheckResult) -> String {
        let s = model.strings
        var parts = [s.t(c.asked ? "mac.card.checkedAsked" : "mac.card.checkedAt", ["when": Format.ago(c.finishedAt, s)])]
        parts.append(c.tookMs < 1000 ? s.t("check.readAtOnce", ["size": Format.size(c.checkedBytes, s)]) : s.t("check.read", ["size": Format.size(c.checkedBytes, s), "time": Format.eta(c.tookMs / 1000, s)]))
        if c.foundBytes > 0 { parts.append(s.t("check.found", ["size": Format.size(c.foundBytes, s)])) }
        if c.lostPieces > 0 { parts.append(s.t(t.state == .downloading ? "check.lostFetching" : t.state.isRunning ? "check.lostBack" : "check.lostWaiting")) }
        return parts.joined(separator: ". ").replacingOccurrences(of: "..", with: ".")
    }
}
