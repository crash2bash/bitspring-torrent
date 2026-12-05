import AppKit
import SwiftUI
import TorrentCore

/// A rule, made or changed (design: A rule): what a title must and must not have, how, from
/// which feeds, and where it goes, beside what it would take now, asked again as it is typed.
struct RuleSheet: View {
    @Bindable var editor: RuleEditor
    let model: AppModel
    @FocusState private var nameFocused: Bool
    @State private var newCategory = false

    var body: some View {
        let s = model.strings
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 14) {
                Image(systemName: "line.3.horizontal.decrease")
                    .font(.system(size: 18, weight: .medium))
                    .foregroundStyle(Look.brass)
                    .frame(width: 44, height: 44)
                    .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Look.brass.opacity(0.12)))
                    .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Look.brass.opacity(0.35), lineWidth: 1))
                VStack(alignment: .leading, spacing: 4) {
                    TextField(s.t("rules.namePlaceholder"), text: $editor.draft.name)
                        .textFieldStyle(.plain)
                        .font(Look.font(.figuresBold, 24))
                        .focused($nameFocused)
                        .padding(.bottom, 2)
                        .overlay(alignment: .bottom) {
                            Rectangle().fill(Color.white.opacity(nameFocused ? 0.35 : 0.18)).frame(height: 1)
                                .mask(HStack(spacing: 3) { ForEach(0..<120, id: \.self) { _ in Rectangle().frame(width: 3) } })
                        }
                    Text(editor.was != nil && editor.draft.madeAt > 0 ? s.t("mac.rule.made", ["date": Format.day(editor.draft.madeAt, s)]) : s.t("mac.rule.fresh"))
                        .font(Look.font(.regular, 13))
                        .foregroundStyle(Look.mist)
                }
                Toggle("", isOn: $editor.draft.on)
                    .labelsHidden()
                    .toggleStyle(.switch)
                    .tint(Look.porcelain)
                    .accessibilityLabel(s.t("rules.on"))
            }

            HStack(alignment: .top, spacing: 22) {
                form.frame(maxWidth: .infinity, alignment: .leading)
                Matches(editor: editor, model: model)
                    .frame(width: 330)
                    .frame(maxHeight: .infinity, alignment: .top)
            }
            .padding(.top, 18)

            HStack(spacing: 10) {
                Button(s.t(editor.was == nil ? "rules.discard" : "rules.remove")) { editor.remove() }
                    .buttonStyle(.plain)
                    .font(Look.font(.medium, 14))
                    .foregroundStyle(Look.alarm)
                    .padding(.horizontal, 6)
                Spacer()
                Button(s.t("common.cancel")) { model.rule = nil }
                    .buttonStyle(PillButton())
                    .keyboardShortcut(.cancelAction)
                Button(s.t("rules.save")) { editor.save() }
                    .buttonStyle(PillButton(kind: .main))
                    .keyboardShortcut(.defaultAction)
                    .disabled(!editor.canSave)
                    .help(editor.draft.name.trimmingCharacters(in: .whitespaces).isEmpty ? s.t("mac.rule.untitled") : "")
            }
            .padding(.top, 18)
        }
        .padding(.horizontal, 24)
        .padding(.top, 22)
        .padding(.bottom, 20)
        .frame(width: 860)
        .foregroundStyle(Look.porcelain)
        .preferredColorScheme(.dark)
        .onAppear { if editor.was == nil { nameFocused = true } }
    }

    private var form: some View {
        let s = model.strings
        let view = model.feeds
        return VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 6) {
                label(s.t("rules.must"))
                WordsField(text: $editor.draft.must, placeholder: s.t("rules.mustPlaceholder"), regex: editor.draft.regex, not: false, or: s.t("mac.or"))
                Text(s.t(editor.draft.regex ? "rules.regexHint" : "rules.wordsHint"))
                    .font(Look.font(.regular, 12))
                    .foregroundStyle(Look.mistDim)
                    .fixedSize(horizontal: false, vertical: true)
            }
            VStack(alignment: .leading, spacing: 6) {
                label(s.t("rules.mustNot"))
                WordsField(text: $editor.draft.mustNot, placeholder: s.t("rules.mustNotPlaceholder"), regex: editor.draft.regex, not: true, or: s.t("mac.or"))
            }
            VStack(spacing: 0) {
                option(s.t("rules.regex"), s.t("mac.rule.regexNote"), $editor.draft.regex)
                option(s.t("rules.episodes"), s.t("mac.rule.episodesNote"), $editor.draft.oncePerEpisode) {
                    if editor.draft.oncePerEpisode, !editor.draft.episodes.isEmpty {
                        Flow(spacing: 5) {
                            ForEach(editor.draft.episodes, id: \.self) { ep in
                                Text(ep).font(Look.font(.figures, 12.5)).foregroundStyle(Look.brass)
                                    .padding(.horizontal, 7).padding(.vertical, 1)
                                    .background(RoundedRectangle(cornerRadius: 6).fill(Look.brass.opacity(0.1)))
                                    .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(Look.brass.opacity(0.28), lineWidth: 1))
                            }
                        }
                        .padding(.top, 6)
                    }
                }
            }
            VStack(alignment: .leading, spacing: 6) {
                label(s.t("rules.feeds"))
                Flow(spacing: 6) {
                    feedChip(s.t("rules.allFeeds"), on: editor.draft.feeds.isEmpty) { editor.draft.feeds = [] }
                    ForEach(view?.feeds ?? []) { f in
                        feedChip(f.name, on: editor.draft.feeds.contains(f.url)) {
                            if let i = editor.draft.feeds.firstIndex(of: f.url) {
                                editor.draft.feeds.remove(at: i)
                            } else {
                                editor.draft.feeds.append(f.url)
                            }
                        }
                    }
                }
            }
            HStack(spacing: 10) {
                label(s.t("category.of"))
                Menu {
                    Button(s.t("category.none")) { editor.draft.category = nil }
                    ForEach(model.snapshot?.categories ?? []) { c in Button(c.name) { editor.draft.category = c.name } }
                    Divider()
                    Button(s.t("category.add")) { newCategory = true }
                } label: {
                    HStack(spacing: 7) {
                        Text(editor.draft.category ?? s.t("category.none")).lineLimit(1)
                        Image(systemName: "chevron.down").font(.system(size: 10, weight: .semibold))
                    }
                }
                .menuStyle(.button)
                .menuIndicator(.hidden)
                .modifier(NewCategory(asking: $newCategory, strings: s) { name in
                    model.nameCategory(nil, name) { editor.draft.category = $0 }
                })
                .buttonStyle(SheetKey())
                .fixedSize()
                label(s.t("rules.folder"))
                Menu {
                    Button(s.t("rules.folderAuto")) { editor.draft.folder = nil }
                    Divider()
                    Button(s.t("mac.chooseFolder")) { chooseFolder() }
                } label: {
                    HStack(spacing: 7) {
                        Image(systemName: "folder").font(.system(size: 12))
                        Text(editor.draft.folder.map { $0.split(separator: "/").suffix(2).joined(separator: " / ") } ?? s.t("rules.folderAuto"))
                            .lineLimit(1)
                            .truncationMode(editor.draft.folder == nil ? .tail : .head)
                    }
                }
                .menuStyle(.button)
                .menuIndicator(.hidden)
                .buttonStyle(SheetKey())
                .help(editor.draft.folder ?? s.t("rules.folderAuto"))
            }
            option(s.t("rules.paused"), s.t("mac.rule.pausedNote"), $editor.draft.paused)
        }
    }

    private func label(_ text: String) -> some View {
        Text(text).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mist).fixedSize()
    }

    private func option(_ title: String, _ note: String, _ on: Binding<Bool>, @ViewBuilder more: () -> some View = { EmptyView() }) -> some View {
        HStack(alignment: .top, spacing: 14) {
            VStack(alignment: .leading, spacing: 1) {
                Text(title).font(Look.font(.medium, 14))
                Text(note).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mist).fixedSize(horizontal: false, vertical: true)
                more()
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            Toggle("", isOn: on).labelsHidden().toggleStyle(.switch).tint(Look.porcelain)
        }
        .padding(.vertical, 9)
        .padding(.horizontal, 2)
        .overlay(alignment: .top) { Rectangle().fill(Color.white.opacity(0.06)).frame(height: 1) }
    }

    private func feedChip(_ name: String, on: Bool, toggle: @escaping () -> Void) -> some View {
        Button(action: toggle) {
            HStack(spacing: 7) {
                Image(systemName: on ? "checkmark" : "circle").font(.system(size: on ? 10 : 9, weight: .bold))
                Text(name).lineLimit(1)
            }
            .font(Look.font(.medium, 13))
            .foregroundStyle(on ? Look.porcelain : Look.mist)
            .padding(.leading, 9)
            .padding(.trailing, 12)
            .frame(height: 30)
            .background(Capsule().fill(Color.white.opacity(on ? 0.13 : 0.05)))
            .overlay(Capsule().strokeBorder(Color.white.opacity(on ? 0.16 : 0.1), lineWidth: 1))
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(on ? .isSelected : [])
        .animation(Motion.control, value: on)
    }

    private func chooseFolder() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        panel.title = model.strings.t("rules.folderTitle")
        if panel.runModal() == .OK, let url = panel.url {
            editor.draft.folder = url.path(percentEncoded: false)
        }
    }
}

/// What a title must (or must not) have: shown as the words the engine reads, a chip a word
/// and "or" between groups; typed into as plain text once clicked.
private struct WordsField: View {
    @Binding var text: String
    let placeholder: String
    let regex: Bool
    let not: Bool
    let or: String
    @FocusState private var focused: Bool

    var body: some View {
        let groups = RuleWords.groups(text)
        ZStack(alignment: .leading) {
            TextField(placeholder, text: $text)
                .textFieldStyle(.plain)
                .font(regex ? Look.font(.figures, 14) : Look.font(.regular, 14))
                .focused($focused)
                .opacity(focused || groups.isEmpty || regex ? 1 : 0)
            if !focused && !groups.isEmpty && !regex {
                Flow(spacing: 6) {
                    ForEach(Array(groups.enumerated()), id: \.offset) { i, group in
                        if i > 0 { Text(or).font(Look.font(.regular, 12)).foregroundStyle(Look.mistDim) }
                        ForEach(Array(group.enumerated()), id: \.offset) { _, word in
                            Text(word)
                                .font(Look.font(.medium, 13.5))
                                .foregroundStyle(not ? Color(hex: 0xF0A4A1) : Look.porcelain)
                                .padding(.horizontal, 9)
                                .frame(height: 26)
                                .background(RoundedRectangle(cornerRadius: 8).fill(not ? Look.alarm.opacity(0.12) : Look.porcelain.opacity(0.13)))
                        }
                    }
                }
                .contentShape(Rectangle())
                .onTapGesture { focused = true }
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .frame(minHeight: 40, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Color.white.opacity(0.07)))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Color.white.opacity(0.13), lineWidth: 1))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).stroke(Look.porcelain.opacity(focused ? 0.12 : 0), lineWidth: 3).padding(-1.5))
        .animation(Motion.hover, value: focused)
    }
}

/// What the rule would take now, live as it is typed: those it has had passed by, the rest to be
/// downloaded now with a press.
private struct Matches: View {
    let editor: RuleEditor
    let model: AppModel

    var body: some View {
        let s = model.strings
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .firstTextBaseline) {
                Text(s.t("rules.matches")).font(Look.font(.figuresBold, 16))
                Spacer()
                if editor.matchError == nil {
                    Text(s.plural("rules.matchCount", editor.matches.count)).font(Look.font(.regular, 12.5)).foregroundStyle(Look.mist)
                        .contentTransition(.numericText())
                }
            }
            .padding(.horizontal, 2)
            .padding(.bottom, 8)
            if let error = editor.matchError {
                Text(error).font(Look.font(.regular, 13)).foregroundStyle(Look.alarm).padding(.vertical, 8)
            } else if model.feeds?.feeds.isEmpty ?? true {
                Text(s.t("rules.noFeeds")).font(Look.font(.regular, 13)).foregroundStyle(Look.mist).padding(.vertical, 8)
            } else if editor.matches.isEmpty {
                Text(s.t("rules.noMatches")).font(Look.font(.regular, 13)).foregroundStyle(Look.mist).padding(.vertical, 8)
            } else {
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(Array(editor.matches.enumerated()), id: \.element.key) { i, m in
                            row(m)
                                .overlay(alignment: .top) { if i > 0 { Rectangle().fill(Color.white.opacity(0.05)).frame(height: 1) } }
                        }
                    }
                }
                .frame(maxHeight: .infinity)
            }
            Spacer(minLength: 0)
            Text(s.t("rules.matchesNote"))
                .font(Look.font(.regular, 12))
                .foregroundStyle(Look.mistDim)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.top, 8)
                .padding(.horizontal, 2)
        }
        .padding(12)
        .background(RoundedRectangle(cornerRadius: 16, style: .continuous).fill(Color(hex: 0x04080C, opacity: 0.42)))
        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Color.white.opacity(0.06), lineWidth: 1))
        .animation(Motion.content, value: editor.matches.map(\.key))
    }

    private func row(_ m: RuleMatch) -> some View {
        let s = model.strings
        let feed = model.feeds?.feeds.first { $0.url == m.feed }
        let item = feed?.items.first { $0.id == m.id }
        return HStack(spacing: 8) {
            VStack(alignment: .leading, spacing: 1) {
                Text(m.title).font(Look.font(m.had ? .regular : .medium, 13.5)).foregroundStyle(m.had ? Look.mistDim : Look.porcelain).lineLimit(1).truncationMode(.middle)
                Text([feed?.name, item.map { Format.ago($0.when, s) }].compactMap { $0 }.joined(separator: ", "))
                    .font(Look.font(.regular, 12)).foregroundStyle(Look.mistDim).lineLimit(1)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if let ep = m.episode {
                Text(ep).font(Look.font(.figures, 12.5)).foregroundStyle(m.had ? Look.mistDim : Look.brass)
            }
            if m.had {
                Text(s.t("mac.rule.had")).font(Look.font(.regular, 12)).foregroundStyle(Look.mistDim).help(s.t("rules.had"))
            } else if item?.isAdded == true {
                Image(systemName: "checkmark").font(.system(size: 12, weight: .semibold)).foregroundStyle(Look.brass).help(s.t("feeds.isAdded"))
            } else {
                Button { editor.take(m) } label: {
                    Image(systemName: "arrow.down.to.line").font(.system(size: 11, weight: .semibold))
                        .frame(width: 28, height: 28)
                        .background(Circle().fill(Color.white.opacity(0.06)))
                        .overlay(Circle().strokeBorder(Look.edge, lineWidth: 1))
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .help(s.t("feeds.downloadShort"))
                .accessibilityLabel(s.t("feeds.download", ["name": m.title]))
            }
        }
        .padding(.vertical, 8)
        .padding(.horizontal, 2)
    }
}

/// A key inside a sheet: a faint pane with a fine edge.
struct SheetKey: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(Look.font(.medium, 13.5))
            .padding(.horizontal, 12)
            .frame(height: 34)
            .background(Capsule().fill(Color.white.opacity(configuration.isPressed ? 0.1 : 0.06)))
            .overlay(Capsule().strokeBorder(Look.edge, lineWidth: 1))
            .contentShape(Capsule())
    }
}

/// Views laid out in lines, wrapping to the next when the line is full (chips).
struct Flow: Layout {
    var spacing: CGFloat = 6

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? .infinity
        var x: CGFloat = 0, y: CGFloat = 0, line: CGFloat = 0, widest: CGFloat = 0
        for v in subviews {
            let size = v.sizeThatFits(.unspecified)
            if x > 0 && x + size.width > width {
                y += line + spacing
                x = 0
                line = 0
            }
            x += size.width + spacing
            line = max(line, size.height)
            widest = max(widest, x - spacing)
        }
        return CGSize(width: proposal.width ?? widest, height: y + line)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var x = bounds.minX, y = bounds.minY, line: CGFloat = 0
        for v in subviews {
            let size = v.sizeThatFits(.unspecified)
            if x > bounds.minX && x + size.width > bounds.maxX {
                y += line + spacing
                x = bounds.minX
                line = 0
            }
            line = max(line, size.height)
            v.place(at: CGPoint(x: x, y: y + (line - size.height) / 2), proposal: .unspecified)
            x += size.width + spacing
        }
    }
}
