import AppKit
import SwiftUI
import TorrentCore

/// The categories and the tags (design: Categories): the one the list is narrowed to, each with
/// how many torrents it has and where new ones of it are saved; made, named, given a folder and
/// done away with here. Under them the tags, there for as long as a torrent has one.
struct CategoriesPopover: View {
    @Bindable var model: AppModel
    /// The category being named: nil while none is; `old` nil for a new one.
    @State private var naming: Naming?
    @State private var hovered: String?
    @FocusState private var typing: Bool

    private struct Naming: Equatable {
        var old: String?
        var name: String
    }

    private var s: Strings { model.strings }

    /// As tall as it can be under the filter bar without leaving the screen; past that it scrolls.
    private var most: CGFloat { max(300, (NSScreen.main?.visibleFrame.height ?? 800) - 200) }

    var body: some View {
        let categories = model.snapshot?.categories ?? []
        let tags = model.tags
        // Every count in one pass over the torrents, not one per row.
        var inCategory: [String: Int] = [:]
        var withTag: [String: Int] = [:]
        for t in model.torrents {
            if let c = t.category { inCategory[c, default: 0] += 1 }
            for tag in t.tags { withTag[tag, default: 0] += 1 }
        }
        return ScrollView {
            VStack(alignment: .leading, spacing: 0) {
                heading(s.t("category.title"))
                VStack(spacing: 1) {
                    row(nil, count: model.torrents.count)
                    ForEach(categories) { c in
                        if naming?.old == c.name {
                            field
                        } else {
                            row(c, count: inCategory[c.name] ?? 0)
                        }
                    }
                    if naming != nil, naming?.old == nil {
                        field
                    }
                }
                if naming == nil || naming?.old != nil {
                    Button {
                        naming = Naming(old: nil, name: "")
                    } label: {
                        HStack(spacing: 10) {
                            Image(systemName: "plus").font(.system(size: 12, weight: .semibold)).frame(width: 16)
                            Text(s.t("category.add"))
                        }
                        .font(Look.font(.regular, 14))
                        .foregroundStyle(Look.mist)
                        .padding(.horizontal, 10)
                        .frame(maxWidth: .infinity, minHeight: 38, alignment: .leading)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
                if !tags.isEmpty {
                    Rectangle().fill(Color.white.opacity(0.08)).frame(height: 1)
                        .padding(.horizontal, 10)
                        .padding(.top, 8)
                        .padding(.bottom, 12)
                    heading(s.t("tags.title"))
                    Flow(spacing: 6) {
                        ForEach(tags, id: \.self) { tag in chip(tag, count: withTag[tag] ?? 0) }
                    }
                    .padding(.horizontal, 10)
                    Text(s.t("mac.tagsHint"))
                        .font(Look.font(.regular, 12))
                        .foregroundStyle(Look.mistDim)
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(.horizontal, 10)
                        .padding(.top, 12)
                }
            }
            .padding(.horizontal, 10)
            .padding(.top, 16)
            .padding(.bottom, 14)
        }
        .scrollBounceBehavior(.basedOnSize)
        .frame(width: 352)
        .frame(maxHeight: most)
        .preferredColorScheme(.dark)
        .animation(.smooth(duration: 0.25), value: naming)
        .onChange(of: naming) { _, now in typing = now != nil }
    }

    private func heading(_ text: String) -> some View {
        Text(text)
            .font(Look.font(.medium, 12.5))
            .foregroundStyle(Look.mistDim)
            .padding(.horizontal, 10)
            .padding(.bottom, 6)
    }

    /// One category, or (nil) any: picked with its key (a click, or Space from the keyboard);
    /// its menu on the round key beside it.
    private func row(_ c: TorrentCore.Category?, count: Int) -> some View {
        let on = model.category == c?.name
        let id = c?.name ?? ""
        return HStack(spacing: 10) {
            Button {
                model.category = c?.name
            } label: {
                HStack(spacing: 10) {
                    Circle()
                        .strokeBorder(on ? Look.porcelain : Color.white.opacity(0.3), lineWidth: on ? 4 : 1.5)
                        .frame(width: 14, height: 14)
                        .frame(width: 16)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(c?.name ?? s.t("mac.anyCategory"))
                            .font(Look.font(.medium, 14))
                            .foregroundStyle(Look.porcelain)
                        if let c {
                            Text(c.folder ?? s.t("mac.categoryNoFolder"))
                                .font(Look.font(.regular, 11.5))
                                .foregroundStyle(Look.mistDim)
                                .truncationMode(.middle)
                        }
                    }
                    .lineLimit(1)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    Text("\(count)")
                        .font(Look.font(.figures, 13))
                        .foregroundStyle(Look.mist)
                }
                .frame(maxHeight: .infinity)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityAddTraits(on ? .isSelected : [])
            if let c {
                more(c).opacity(hovered == id || on ? 1 : 0)
            } else {
                Color.clear.frame(width: 26, height: 26)
            }
        }
        .padding(.leading, 10)
        .padding(.trailing, 6)
        .frame(height: c == nil ? 38 : 42)
        .background(
            RoundedRectangle(cornerRadius: 11, style: .continuous)
                .fill(Color.white.opacity(on ? 0.12 : hovered == id ? 0.055 : 0))
        )
        .onHover { hovered = $0 ? id : (hovered == id ? nil : hovered) }
        .contextMenu { if let c { menu(c) } }
    }

    private func more(_ c: TorrentCore.Category) -> some View {
        Menu { menu(c) } label: {
            Image(systemName: "ellipsis")
                .font(.system(size: 12, weight: .bold))
                .foregroundStyle(Look.mist)
                .frame(width: 26, height: 26)
                .background(Circle().fill(Color.white.opacity(0.1)))
        }
        .menuStyle(.button)
        .menuIndicator(.hidden)
        .buttonStyle(.plain)
        .fixedSize()
        .accessibilityLabel(c.name)
    }

    @ViewBuilder
    private func menu(_ c: TorrentCore.Category) -> some View {
        Button(s.t("category.rename")) { naming = Naming(old: c.name, name: c.name) }
        Button(s.t("category.folder")) { chooseFolder(c) }
        if c.folder != nil {
            Button(s.t("category.noFolder")) { model.setCategoryFolder(c.name, nil) }
        }
        Divider()
        Button(s.t("category.remove"), role: .destructive) { model.removeCategory(c.name) }
    }

    /// A category being named, in place of its row (or under the others, for a new one):
    /// Return keeps the name, Esc leaves it as it was.
    private var field: some View {
        HStack(spacing: 10) {
            Circle().strokeBorder(Color.white.opacity(0.3), lineWidth: 1.5).frame(width: 14, height: 14).frame(width: 16)
            VStack(alignment: .leading, spacing: 1) {
                TextField(s.t("category.name"), text: Binding(get: { naming?.name ?? "" }, set: { naming?.name = $0 }))
                    .textFieldStyle(.plain)
                    .font(Look.font(.regular, 14))
                    .focused($typing)
                    .onSubmit(done)
                    .onExitCommand { naming = nil }
                Text(s.t("mac.categoryNaming"))
                    .font(Look.font(.regular, 11.5))
                    .foregroundStyle(Look.mistDim)
                    .lineLimit(1)
            }
        }
        .padding(.leading, 10)
        .padding(.trailing, 6)
        .frame(height: 42)
        .background(
            RoundedRectangle(cornerRadius: 11, style: .continuous)
                .fill(Color.white.opacity(0.07))
                .strokeBorder(Look.porcelain.opacity(0.5), lineWidth: 1.5)
        )
    }

    private func done() {
        if let n = naming { model.nameCategory(n.old, n.name) }
        naming = nil
    }

    private func chip(_ tag: String, count: Int) -> some View {
        let on = model.tag == tag
        return Button {
            model.tag = on ? nil : tag
        } label: {
            HStack(spacing: 6) {
                Text(tag).font(Look.font(on ? .medium : .regular, 13))
                Text("\(count)")
                    .font(Look.font(.figures, 12))
                    .foregroundStyle(on ? Look.ink.opacity(0.6) : Look.mistDim)
            }
            .foregroundStyle(on ? Look.ink : Look.mist)
            .padding(.horizontal, 11)
            .frame(height: 28)
            .background(
                Capsule().fill(on ? Look.porcelain.opacity(0.9) : Color.white.opacity(0.05))
                    .strokeBorder(Color.white.opacity(on ? 0 : 0.09), lineWidth: 1)
            )
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(on ? .isSelected : [])
    }

    private func chooseFolder(_ c: TorrentCore.Category) {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        panel.message = s.t("category.folderTitle", ["name": c.name])
        if let folder = c.folder { panel.directoryURL = URL(filePath: folder) }
        if panel.runModal() == .OK, let url = panel.url {
            model.setCategoryFolder(c.name, url.path(percentEncoded: false))
        }
    }
}

/// Naming a new category where one is picked (a row's menu, the card, the add sheet, a rule):
/// a field in an alert, and the name to whatever makes the category of it.
struct NewCategory: ViewModifier {
    @Binding var asking: Bool
    let strings: Strings
    let then: (String) -> Void
    @State private var name = ""

    func body(content: Content) -> some View {
        content.alert(strings.t("mac.categoryNew"), isPresented: $asking) {
            TextField(strings.t("category.name"), text: $name)
            Button(strings.t("common.cancel"), role: .cancel) { name = "" }
            Button(strings.t("mac.categoryMake")) {
                let typed = name.trimmingCharacters(in: .whitespacesAndNewlines)
                name = ""
                if !typed.isEmpty { then(typed) }
            }
        }
    }
}
