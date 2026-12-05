import AppKit
import SwiftUI
import TorrentCore

/// The entries of the feeds, newest first (design: Feeds): where the list of torrents is, plain
/// on the ground. A mark at each entry's start says what it is to us: new (porcelain, lit),
/// looked at (a faint ring) or added (brass: it is had).
struct FeedList: View {
    @Bindable var model: AppModel

    var body: some View {
        let s = model.strings
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 12) {
                GlassGroup(spacing: 12) {
                    Segments(
                        items: FeedFilter.allCases.map { f in
                            let n = model.count(f)
                            return .init(id: f.rawValue, title: s.t(f == .all ? "mac.all" : "mac.feeds.\(f.rawValue)"), badge: n > 0 ? Format.count(n, locale: s.locale) : nil)
                        },
                        picked: model.feedFilter.rawValue,
                        small: true
                    ) { model.feedFilter = FeedFilter(rawValue: $0) ?? .all }
                    .fixedSize()
                }
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass").font(.system(size: 12, weight: .medium)).foregroundStyle(Look.mistDim)
                    TextField(s.t("mac.feeds.search"), text: $model.feedSearch)
                        .textFieldStyle(.plain)
                        .font(Look.font(.regular, 13.5))
                    if !model.feedSearch.isEmpty {
                        Button { model.feedSearch = "" } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(Look.mistDim) }
                            .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 13)
                .frame(height: 34)
                .frame(minWidth: 140, maxWidth: 240)
                .glassSurface(Capsule())
                Spacer(minLength: 0)
                Button { model.refreshFeeds(model.feedURL) } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 13, weight: .medium))
                        .symbolEffect(.rotate, isActive: model.feedsChecking)
                }
                .buttonStyle(GlassKey(height: 34, round: true))
                .disabled(model.feedsChecking)
                .help(s.t("feeds.refresh"))
                .accessibilityLabel(s.t("feeds.refresh"))
                Button { model.markRead(model.feedURL, []) } label: {
                    Image(systemName: "checkmark.circle").font(.system(size: 14, weight: .medium))
                }
                .buttonStyle(GlassKey(height: 34, round: true))
                .disabled(model.count(.new) == 0)
                .help(s.t("feeds.readAll"))
                .accessibilityLabel(s.t("feeds.readAll"))
            }

            Title(model: model)
                .padding(.top, 18)

            let entries = model.entries
            if entries.isEmpty {
                Text(emptyText)
                    .foregroundStyle(Look.mist)
                    .frame(maxWidth: .infinity)
                    .padding(.top, 60)
                Spacer()
            } else {
                HStack(spacing: 12) {
                    Color.clear.frame(width: 18, height: 1)
                    Text(s.t("mac.col.entry")).frame(maxWidth: .infinity, alignment: .leading)
                    if model.feedURL == nil { Text(s.t("mac.col.feed")).frame(width: 150, alignment: .leading) }
                    Text(s.t("mac.col.size")).frame(width: 64, alignment: .trailing)
                    Text(s.t("mac.col.when")).frame(width: 84, alignment: .trailing)
                    Color.clear.frame(width: 30, height: 1)
                }
                .font(Look.font(.regular, 12))
                .foregroundStyle(Look.mistDim)
                .lineLimit(1)
                .padding(.leading, 10)
                .padding(.trailing, 6)
                .padding(.bottom, 7)
                .overlay(alignment: .bottom) { Rectangle().fill(Color.white.opacity(0.08)).frame(height: 1) }
                .padding(.top, 12)
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(Array(entries.enumerated()), id: \.element.id) { i, e in
                            EntryRow(model: model, e: e, all: model.feedURL == nil)
                                .overlay(alignment: .top) { if i > 0 { Rectangle().fill(Look.rule).frame(height: 1).padding(.horizontal, 6) } }
                        }
                    }
                    .padding(.top, 4)
                    .padding(.bottom, 100)
                }
            }
        }
    }

    private var emptyText: String {
        let s = model.strings
        if !model.feedSearch.trimmingCharacters(in: .whitespaces).isEmpty { return s.t("feeds.noMatch") }
        if model.shownFeed?.error != nil { return s.t("feeds.emptyError") }
        if model.feeds?.feeds.isEmpty ?? true { return s.t("feeds.none") }
        return s.t(model.feedsChecking ? "feeds.checking" : "feeds.empty")
    }
}

/// The feed shown, or all of them: its name, and when it was asked.
private struct Title: View {
    let model: AppModel

    var body: some View {
        let s = model.strings
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline, spacing: 14) {
                Text(model.shownFeed?.name ?? s.t("feeds.all"))
                    .font(Look.font(.figuresBold, 26))
                    .lineLimit(1)
                    .truncationMode(.middle)
                Text(line).font(Look.font(.regular, 13)).foregroundStyle(Look.mist).lineLimit(1)
            }
            if let error = model.shownFeed?.error {
                Text(error).font(Look.font(.regular, 13)).foregroundStyle(Look.alarm).textSelection(.enabled)
            }
        }
    }

    private var line: String {
        let s = model.strings
        if model.feedsChecking { return s.t("feeds.checking") }
        if let f = model.shownFeed {
            return [f.url, f.checkedAt.map { s.t("feeds.checked", ["when": Format.ago($0, s)]) }].compactMap { $0 }.joined(separator: ", ")
        }
        let view = model.feeds
        let count = s.plural("feeds.count", view?.feeds.count ?? 0)
        let every = view?.everyMinutes ?? 30
        if let last = view?.feeds.compactMap(\.checkedAt).max() {
            return s.t("mac.feeds.lineLast", ["feeds": count, "n": every, "when": Format.ago(last, s)])
        }
        return s.t("mac.feeds.line", ["feeds": count, "n": every])
    }
}

private struct EntryRow: View {
    let model: AppModel
    let e: Entry
    let all: Bool

    var body: some View {
        let s = model.strings
        let item = e.item
        let fresh = !item.isRead && !item.isAdded
        HStack(spacing: 12) {
            Group {
                if item.isAdded {
                    Image(systemName: "checkmark").font(.system(size: 11, weight: .bold)).foregroundStyle(Look.brass)
                } else if fresh {
                    Circle().fill(Look.porcelain).frame(width: 7, height: 7).shadow(color: Look.porcelain.opacity(0.55), radius: 4)
                } else {
                    Circle().strokeBorder(Color.white.opacity(0.18), lineWidth: 1.5).frame(width: 7, height: 7)
                }
            }
            .frame(width: 18)
            .help(s.t(item.isAdded ? "feeds.isAdded" : item.isRead ? "feeds.isRead" : "feeds.isNew"))
            HStack(alignment: .firstTextBaseline, spacing: 9) {
                Text(item.title)
                    .font(Look.font(fresh ? .medium : .regular, 14))
                    .foregroundStyle(fresh ? Look.porcelain : Look.mist)
                    .lineLimit(1)
                    .truncationMode(.middle)
                if let r = model.rule(for: e) {
                    Text(r.name)
                        .font(Look.font(.regular, 12))
                        .foregroundStyle(Look.brass)
                        .lineLimit(1)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 1)
                        .background(RoundedRectangle(cornerRadius: 7).fill(Look.brass.opacity(0.1)))
                        .overlay(RoundedRectangle(cornerRadius: 7).strokeBorder(Look.brass.opacity(0.28), lineWidth: 1))
                        .fixedSize()
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if all {
                Text(e.feed.name).font(Look.font(.regular, 13)).foregroundStyle(Look.mistDim).lineLimit(1).frame(width: 150, alignment: .leading)
            }
            Text(item.size.map { Format.size($0, s) } ?? "").font(Look.font(.figures, 13.5)).foregroundStyle(Look.mist).frame(width: 64, alignment: .trailing)
            Text(Format.ago(item.when, s)).font(Look.font(.figures, 13.5)).foregroundStyle(Look.mist).lineLimit(1).frame(width: 84, alignment: .trailing)
            Group {
                if item.isAdded {
                    Image(systemName: "checkmark").font(.system(size: 13, weight: .semibold)).foregroundStyle(Look.brass)
                        .help(s.t("feeds.isAdded"))
                } else {
                    Button { model.download(e) } label: {
                        Image(systemName: "arrow.down.to.line").font(.system(size: 12, weight: .semibold))
                            .frame(width: 30, height: 30)
                            .background(Circle().fill(Color.white.opacity(0.06)))
                            .overlay(Circle().strokeBorder(Look.edge, lineWidth: 1))
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .disabled(item.torrent == nil)
                    .help(item.torrent == nil ? s.t("feeds.nothing") : s.t("feeds.downloadShort"))
                    .accessibilityLabel(s.t("feeds.download", ["name": item.title]))
                }
            }
            .frame(width: 30)
        }
        .padding(.leading, 10)
        .padding(.trailing, 6)
        .frame(height: 44)
        .modifier(Hovering())
        .contentShape(Rectangle())
        // A press is a look at it; a double one adds it.
        .gesture(TapGesture(count: 2).onEnded { if item.torrent != nil { model.download(e) } })
        .simultaneousGesture(TapGesture().onEnded { if !item.isRead { model.markRead(e.feed.url, [item.id]) } })
        .contextMenu {
            if item.torrent != nil, !item.isAdded {
                Button(s.t("feeds.downloadShort")) { model.download(e) }
            }
            if !item.isRead {
                Button(s.t("feeds.markRead")) { model.markRead(e.feed.url, [item.id]) }
            }
            if let t = item.torrent {
                Button(s.t(t.lowercased().hasPrefix("magnet:") ? "feeds.copyMagnet" : "feeds.copyLink")) { model.copy(t) }
            }
            // Only a web page, as the web interface has it: the feed says what the address is,
            // and a browser is what opens it (the engine keeps no other kind, this is twice sure).
            if let page = item.page, let url = URL(string: page), ["http", "https"].contains(url.scheme?.lowercased() ?? ""), url.host() != nil {
                Button(s.t("feeds.openPage")) { NSWorkspace.shared.open(url) }
            }
        }
    }
}

/// The feeds, and the rules that download from them (design: Feeds, the panel), where the
/// inspector is on the Transfers screen.
struct FeedPanel: View {
    @Bindable var model: AppModel
    @State private var address = ""
    @State private var renaming: Feed?
    @State private var newName = ""

    var body: some View {
        let s = model.strings
        let view = model.feeds
        ScrollView {
            VStack(alignment: .leading, spacing: 0) {
                Text(s.t("feeds.title")).font(Look.font(.figuresBold, 19)).frame(height: 34)
                VStack(spacing: 0) {
                    feedRow(nil, name: s.t("feeds.all"), line: s.plural("mac.feeds.entries", view?.feeds.reduce(0) { $0 + $1.items.count } ?? 0), unread: view?.feeds.reduce(0) { $0 + $1.unread } ?? 0, bad: false)
                    ForEach(view?.feeds ?? []) { f in
                        feedRow(f, name: f.name, line: f.error ?? [URL(string: f.url)?.host(), f.checkedAt.map { Format.ago($0, s) }].compactMap { $0 }.joined(separator: ", "), unread: f.unread, bad: f.error != nil)
                    }
                }
                .padding(6)
                .glassSurface(RoundedRectangle(cornerRadius: 18, style: .continuous))
                .padding(.top, 8)
                .animation(Motion.control, value: model.feedURL)

                HStack(spacing: 8) {
                    Image(systemName: "dot.radiowaves.up.forward").font(.system(size: 12)).foregroundStyle(Look.mistDim)
                    TextField(s.t("mac.feeds.paste"), text: $address)
                        .textFieldStyle(.plain)
                        .font(Look.font(.regular, 13.5))
                        .onSubmit(add)
                    Button(s.t("mac.add"), action: add)
                        .buttonStyle(.plain)
                        .font(Look.font(.medium, 13))
                        .padding(.horizontal, 13)
                        .frame(height: 28)
                        .background(Capsule().fill(Color.white.opacity(0.1)))
                        .disabled(address.trimmingCharacters(in: .whitespaces).isEmpty)
                }
                .padding(.leading, 13)
                .padding(.trailing, 4)
                .frame(height: 36)
                .glassSurface(Capsule())
                .padding(.top, 10)

                HStack(spacing: 6) {
                    Text(s.t("mac.feeds.every"))
                    Menu {
                        ForEach([5, 10, 15, 30, 60, 120, 360], id: \.self) { m in
                            Button("\(m) \(s.t("rules.minutes"))") { model.setFeedOptions(every: UInt32(m)) }
                        }
                    } label: {
                        Text("\(view?.everyMinutes ?? 30) \(s.t("rules.minutes"))").font(Look.font(.figures, 12.5)).foregroundStyle(Look.mist).underline(color: Look.mistDim)
                    }
                    .menuStyle(.button)
                    .menuIndicator(.hidden)
                    .buttonStyle(.plain)
                    .fixedSize()
                }
                .font(Look.font(.regular, 12.5))
                .foregroundStyle(Look.mistDim)
                .padding(.top, 8)
                .padding(.leading, 2)

                HStack(alignment: .firstTextBaseline) {
                    Text(s.t("rules.open")).font(Look.font(.figuresBold, 19))
                    Text(s.t("mac.rules.self")).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mistDim)
                    Spacer()
                    Toggle("", isOn: Binding(get: { view?.auto ?? true }, set: { model.setFeedOptions(auto: $0) }))
                        .labelsHidden()
                        .toggleStyle(.switch)
                        .controlSize(.small)
                        .tint(Look.porcelain)
                        .accessibilityLabel(s.t("rules.auto"))
                }
                .frame(height: 34)
                .padding(.top, 22)
                VStack(spacing: 0) {
                    ForEach(Array((view?.rules ?? []).enumerated()), id: \.element.id) { i, r in
                        RuleRow(model: model, r: r)
                            .overlay(alignment: .top) { if i > 0 { Rectangle().fill(Look.rule).frame(height: 1) } }
                    }
                }
                .opacity(view?.auto == false ? 0.55 : 1)
                .padding(.top, 4)
                Button { model.editRule(nil) } label: {
                    Label(s.t("rules.add"), systemImage: "plus").labelStyle(KeyLabel())
                }
                .buttonStyle(GlassKey(height: 34))
                .padding(.top, 8)
            }
            .padding(.bottom, 24)
        }
        .scrollIndicators(.never)
        .padding(.top, 2)
        .alert(s.t("feeds.rename"), isPresented: Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } })) {
            TextField(s.t("mac.feeds.renameTitle"), text: $newName)
            Button(s.t("feeds.rename")) {
                if let f = renaming { model.renameFeed(f.url, newName) }
                renaming = nil
            }
            .keyboardShortcut(.defaultAction)
            Button(s.t("common.cancel"), role: .cancel) { renaming = nil }
        }
    }

    private func add() {
        model.addFeed(address)
        address = ""
    }

    private func feedRow(_ f: Feed?, name: String, line: String, unread: Int, bad: Bool) -> some View {
        let s = model.strings
        let on = model.feedURL == f?.url
        return Button {
            withAnimation(Motion.control) { model.feedURL = f?.url }
        } label: {
            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 1) {
                    Text(name).font(Look.font(.medium, 14)).lineLimit(1)
                    Text(line).font(Look.font(.regular, 12)).foregroundStyle(bad ? Look.alarm : Look.mistDim).lineLimit(1).truncationMode(.tail)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                Text(Format.count(unread, locale: s.locale))
                    .font(Look.font(.figures, 13))
                    .foregroundStyle(unread > 0 ? Look.porcelain : Look.mistDim)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 1)
                    .background(Capsule().fill(Color.white.opacity(unread > 0 ? 0.12 : 0)))
                    .contentTransition(.numericText())
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Color.white.opacity(on ? 0.12 : 0)))
            .contentShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(on ? .isSelected : [])
        .contextMenu {
            if let f {
                Button(s.t("feeds.refresh")) { model.refreshFeeds(f.url) }
                Button(s.t("feeds.rename") + "…") {
                    newName = f.name
                    renaming = f
                }
                if f.named == true {
                    Button(s.t("feeds.ownName")) { model.renameFeed(f.url, nil) }
                }
                Button(s.t("feeds.copyAddress")) { model.copy(f.url) }
                Divider()
                Button(s.t("feeds.remove"), role: .destructive) { model.removeFeed(f.url) }
            } else {
                Button(s.t("feeds.refresh")) { model.refreshFeeds(nil) }
                Button(s.t("feeds.readAll")) { model.markRead(nil, []) }
            }
        }
    }
}

/// A rule in the panel: its switch, its name, and what it did last or waits for.
private struct RuleRow: View {
    let model: AppModel
    let r: FeedRule

    var body: some View {
        let s = model.strings
        HStack(spacing: 12) {
            Toggle("", isOn: Binding(get: { r.on }, set: { model.setRule(r, on: $0) }))
                .labelsHidden()
                .toggleStyle(.switch)
                .controlSize(.mini)
                .tint(Look.porcelain)
                .accessibilityLabel(s.t("rules.onOf", ["name": r.name]))
            Button { model.editRule(r) } label: {
                VStack(alignment: .leading, spacing: 1) {
                    Text(r.name).font(Look.font(.medium, 14)).foregroundStyle(r.on ? Look.porcelain : Look.mistDim).lineLimit(1)
                    summary.font(Look.font(.regular, 12.5)).foregroundStyle(r.on ? Look.mist : Look.mistDim).lineLimit(1)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help(s.t("mac.rule.edit"))
            Image(systemName: "chevron.right").font(.system(size: 10, weight: .semibold)).foregroundStyle(Look.mistDim)
        }
        .padding(.vertical, 10)
        .padding(.horizontal, 4)
        .modifier(Hovering(radius: 10))
    }

    private var summary: Text {
        let s = model.strings
        guard r.on else { return Text(s.t("mac.rules.off")) }
        if r.oncePerEpisode, let last = r.episodes.last {
            // "Last took S01E05", the episode in brass: what it has.
            let parts = s.t("mac.rules.last", ["episode": "\u{1}"]).components(separatedBy: "\u{1}")
            return Text(parts.first ?? "") + Text(last).foregroundColor(Look.brass) + Text((parts.count > 1 ? parts[1] : "") + ", " + s.t("mac.rules.once"))
        }
        let words = r.must.trimmingCharacters(in: .whitespaces)
        return Text(words.isEmpty ? s.t("mac.rules.any") : "“\(words)”") + Text(", " + s.t("mac.rules.waiting"))
    }
}
