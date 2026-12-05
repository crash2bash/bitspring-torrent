import AppKit
import SwiftUI
import TorrentCore

/// The header: the wordmark, the screens, and the keys that add torrents and open the settings.
/// The only thing that floats over everything, so the only glass along the top.
struct Header: View {
    @Bindable var model: AppModel
    @Environment(\.openSettings) private var openSettings

    var body: some View {
        let s = model.strings
        HStack(spacing: 14) {
            Text(verbatim: "BitSpring Torrent")
                .font(Look.font(.figuresBold, 19))
                .tracking(0.38)
                .fixedSize()
                .allowsHitTesting(false)
                .padding(.trailing, 8)
                .accessibilityAddTraits(.isHeader)
            GlassGroup {
                let unread = model.snapshot?.feedsUnread ?? 0
                Segments(items: [
                    .init(id: Screen.transfers.rawValue, title: s.t("mac.transfers")),
                    .init(id: Screen.feeds.rawValue, title: s.t("feeds.title"), badge: unread > 0 ? s.plural("feeds.unread", unread) : nil),
                ], picked: model.screen.rawValue) { model.screen = Screen(rawValue: $0) ?? .transfers }
                .fixedSize()
            }
            Spacer(minLength: 0)
            GlassGroup {
                HStack(spacing: 14) {
                    Button {
                        model.openAdd()
                    } label: {
                        Label(s.t("mac.add"), systemImage: "plus").labelStyle(KeyLabel())
                    }
                    .buttonStyle(GlassKey())
                    .keyboardShortcut("o")
                    .help(s.t("add.title"))
                    Button {
                        model.openAdd(clipboard: NSPasteboard.general.string(forType: .string))
                    } label: {
                        Label(s.t("mac.magnet"), systemImage: "link").labelStyle(KeyLabel())
                    }
                    .buttonStyle(GlassKey())
                    .keyboardShortcut("v", modifiers: [.command, .shift])
                    .help(s.t("mac.magnetHint"))
                    Button {
                        openSettings()
                    } label: {
                        Image(systemName: "gearshape").font(.system(size: 15, weight: .regular))
                    }
                    .buttonStyle(GlassKey(round: true))
                    .help(s.t("action.settings"))
                    .accessibilityLabel(s.t("action.settings"))
                }
            }
        }
        // (The lights: 20 + 52, and 6 before the row's gap.)
        .padding(.leading, 92)
        .padding(.trailing, 16)
        .frame(height: 60)
        .frame(maxWidth: .infinity)
        .background(WindowDragArea())
    }
}

/// An icon and a word in a key, 9 points apart.
struct KeyLabel: LabelStyle {
    func makeBody(configuration: Configuration) -> some View {
        HStack(spacing: 8) {
            configuration.icon.font(.system(size: 13, weight: .medium))
            configuration.title
        }
    }
}

/// Pills in a capsule of glass, one of them lit: the filters, the inspector's tabs. Made as
/// BitSpring Audio's GlassPills: a new choice is answered at once, and the light flows to it as
/// one shape of real glass (``PillGlass``) under the words, which stay sharp; before macOS 26
/// the design's lit pill moves under a matched geometry; under Reduce Motion the light fades
/// across. The pointer over a pill brightens its words.
struct Segments: View {
    struct Item: Identifiable {
        var id: String
        var title: String
        var badge: String? = nil
        var alarm = false
        /// Drawn as this symbol alone (where the words do not fit); the title is still what it
        /// is called, for VoiceOver and the tooltip.
        var symbol: String? = nil
    }

    var items: [Item]
    var picked: String
    var small = false
    var pick: (String) -> Void
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Namespace private var pill

    var body: some View {
        ZStack {
            if #available(macOS 26, *) {
                PillGlass(items: items, picked: picked, small: small)
            }
            HStack(spacing: 0) {
                ForEach(items) { item in
                    let on = item.id == picked
                    Button {
                        guard !on else { return }
                        withAnimation(Motion.or(Motion.control, reduceMotion)) { pick(item.id) }
                    } label: {
                        PillHover { over in
                            PillWords(item: item, small: small, on: on || over)
                                .contentShape(Capsule())
                                .background {
                                    if #unavailable(macOS 26), on {
                                        if reduceMotion {
                                            LitPill().transition(.opacity)
                                        } else {
                                            LitPill().matchedGeometryEffect(id: "pill", in: pill)
                                        }
                                    }
                                }
                                .animation(Motion.hover, value: over)
                        }
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(item.badge.map { "\(item.title), \($0)" } ?? item.title)
                    .accessibilityAddTraits(on ? .isSelected : [])
                }
            }
        }
        .padding(3)
        .padding(1)
        .glassSurface(Capsule())
        .accessibilityElement(children: .contain)
    }
}

/// A pill's words (and its count), as wide and tall as the pill.
private struct PillWords: View {
    let item: Segments.Item
    let small: Bool
    var on = false

    var body: some View {
        HStack(spacing: 6) {
            if let symbol = item.symbol {
                Image(systemName: symbol).font(.system(size: small ? 12.5 : 13.5, weight: .medium)).help(item.title)
            } else {
                Text(item.title).font(Look.font(.medium, small ? 13 : 14))
            }
            if let badge = item.badge {
                Text(badge)
                    .font(Look.font(.figures, small ? 12 : 12.5))
                    .foregroundStyle(item.alarm ? Look.alarm : on ? Look.mist : Look.mistDim)
                    .contentTransition(.numericText())
            }
        }
        .foregroundStyle(item.alarm ? Look.alarm : on ? Look.porcelain : Look.mist)
        .lineLimit(1)
        .fixedSize()
        .frame(height: 17)
        .padding(.vertical, small ? 5 : 6)
        .padding(.horizontal, small ? 12 : 15)
    }
}

/// The chosen pill's light with the system's glass: one capsule of real glass, tinted to come
/// out as the design's lit pill, in a GlassEffectContainer under the words. A new choice carries
/// that one glass across, the system drawing it as it goes (BitSpring Audio's MacPillGlass).
@available(macOS 26, *)
private struct PillGlass: View {
    let items: [Segments.Item]
    let picked: String
    let small: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Namespace private var glass

    var body: some View {
        GlassEffectContainer(spacing: 0) {
            HStack(spacing: 0) {
                ForEach(items) { item in
                    PillWords(item: item, small: small)
                        .hidden()
                        .background {
                            if reduceMotion {
                                if item.id == picked { light.transition(.opacity) }
                            } else {
                                Color.clear.matchedGeometryEffect(id: item.id, in: glass)
                            }
                        }
                }
            }
            .background {
                if !reduceMotion {
                    light.matchedGeometryEffect(id: picked, in: glass, isSource: false)
                }
            }
        }
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }

    /// White 14 % over the capsule, as the design's lit pill: over the glass's own light that
    /// is a tint of 6 %.
    private var light: some View {
        Color.clear.glassEffect(Glass.regular.tint(.white.opacity(0.14 * 0.43)), in: Capsule())
    }
}

/// The design's lit pill, before the system's glass: white 14 % with a line of light on top.
struct LitPill: View {
    var body: some View {
        Capsule()
            .fill(Color.white.opacity(0.14))
            .overlay(Capsule().strokeBorder(LinearGradient(colors: [.white.opacity(0.16), .clear], startPoint: .top, endPoint: .center), lineWidth: 1))
    }
}

/// A view that knows whether the pointer is over it.
struct PillHover<Content: View>: View {
    @ViewBuilder let content: (Bool) -> Content
    @State private var over = false

    var body: some View {
        content(over).onHover { over = $0 }
    }
}
