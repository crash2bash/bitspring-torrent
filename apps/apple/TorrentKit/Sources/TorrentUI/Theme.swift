import CoreText
import SwiftUI

/// The look of the design (apps/apple/design/canvas), the BitSpring family's: a dark ground,
/// porcelain text, and colour for data alone. Brass is what has arrived and been verified (the
/// pieces, the download speed); patina, the green brass turns left out in the open, is what is
/// given to others (seeding, the upload speed). Alarm is for errors only. Controls have no
/// colour of their own.
enum Look {
    static let ground = Color(hex: 0x0B1217)
    static let porcelain = Color(hex: 0xE8EDEA)
    static let mist = Color(hex: 0xB2BFC3)
    static let mistDim = Color(hex: 0x7F9197)
    static let brass = Color(hex: 0xC9A45C)
    static let patina = Color(hex: 0x5FB3A3)
    static let alarm = Color(hex: 0xE5625E)
    static let ink = Color(hex: 0x121D23)
    /// A pane's fine edge.
    static let edge = Color.white.opacity(0.13)
    /// The line between rows.
    static let rule = Color.white.opacity(0.055)
    /// A cell of a map with nothing in it.
    static let empty = Color.white.opacity(0.085)

    enum Face: String {
        case regular = "Barlow-Regular"
        case medium = "Barlow-Medium"
        case semibold = "Barlow-SemiBold"
        case figures = "BarlowSemiCondensed-Medium"
        case figuresBold = "BarlowSemiCondensed-SemiBold"
    }

    /// A face at a size. Figures are tabular, so a column of numbers stays still as they change.
    static func font(_ face: Face, _ size: CGFloat) -> Font {
        let f = Font.custom(face.rawValue, fixedSize: size)
        return face == .figures || face == .figuresBold ? f.monospacedDigit() : f
    }

    /// The colour of a torrent's data by its state.
    static func tone(_ state: TorrentStateTone) -> Color {
        switch state {
        case .have: brass
        case .give: patina
        case .alarm: alarm
        case .done: porcelain
        case .idle: mistDim
        }
    }
}

/// How things move, as BitSpring Audio's Motion: springs without bounce, short.
enum Motion {
    /// A key going down and coming back up.
    static let press = Animation.snappy(duration: 0.18)
    /// A control changing state: a chosen pill, a switch.
    static let control = Animation.snappy(duration: 0.28)
    /// Content changing: a tab's page, a row finding its place.
    static let content = Animation.smooth(duration: 0.35)
    /// The pointer arriving over something.
    static let hover = Animation.easeOut(duration: 0.12)
    /// What stands in for movement under Reduce Motion.
    static let fade = Animation.easeInOut(duration: 0.2)

    /// `animation`, or under Reduce Motion the cross-fade that stands in for it.
    static func or(_ animation: Animation, _ reduceMotion: Bool) -> Animation {
        reduceMotion ? fade : animation
    }
}

enum TorrentStateTone { case have, give, alarm, done, idle }

extension Color {
    init(hex: UInt32, opacity: Double = 1) {
        self.init(.sRGB, red: Double((hex >> 16) & 0xFF) / 255, green: Double((hex >> 8) & 0xFF) / 255, blue: Double(hex & 0xFF) / 255, opacity: opacity)
    }
}

/// Barlow and Barlow Semi Condensed, from the package, for this process.
public enum BrandFonts {
    private static let registered: Bool = {
        for name in ["Barlow-Regular", "Barlow-Medium", "Barlow-SemiBold", "BarlowSemiCondensed-Regular", "BarlowSemiCondensed-Medium", "BarlowSemiCondensed-SemiBold"] {
            guard let url = Bundle.module.url(forResource: name, withExtension: "ttf", subdirectory: "Fonts") else { continue }
            CTFontManagerRegisterFontsForURL(url as CFURL, .process, nil)
        }
        return true
    }()

    public static func register() { _ = registered }
}

// MARK: - Glass

extension View {
    /// A pane of the system's Liquid Glass (macOS 26) in `shape`, the design's `.glass`; before
    /// it, a thin material with the same fine edge. `tint` darkens it where text must read
    /// over anything.
    @ViewBuilder
    func glassPane(in shape: some Shape, tint: Color = Color(hex: 0x161E26, opacity: 0.42), interactive: Bool = false) -> some View {
        if #available(macOS 26, *) {
            glassEffect(Glass.regular.tint(tint).interactive(interactive), in: shape)
        } else {
            background(tint, in: shape)
                .background(.ultraThinMaterial, in: shape)
                .overlay(shape.stroke(Look.edge, lineWidth: 1))
        }
    }

    /// The design's dark display set into glass: where figures are read.
    func sunk(radius: CGFloat = 13) -> some View {
        background(
            RoundedRectangle(cornerRadius: radius, style: .continuous)
                .fill(LinearGradient(colors: [Color(hex: 0x03070C, opacity: 0.78), Color(hex: 0x060B10, opacity: 0.66)], startPoint: .top, endPoint: .bottom))
                .overlay(RoundedRectangle(cornerRadius: radius, style: .continuous).stroke(Color.white.opacity(0.05), lineWidth: 1))
                .shadow(color: .black.opacity(0.35), radius: 10, y: 4)
        )
    }
}

extension View {
    /// Plain glass, untinted, as BitSpring Audio's glassSurface: the capsule the pills sit in.
    @ViewBuilder
    func glassSurface(_ shape: some InsettableShape, interactive: Bool = false) -> some View {
        if #available(macOS 26, *) {
            glassEffect(interactive ? Glass.regular.interactive() : Glass.regular, in: shape)
        } else {
            background(.ultraThinMaterial, in: shape)
                .overlay(shape.strokeBorder(Look.edge, lineWidth: 1))
        }
    }
}

/// Glass shapes near each other, drawn as one (the header's keys, the session bar's).
struct GlassGroup<Content: View>: View {
    var spacing: CGFloat = 14
    @ViewBuilder var content: Content

    var body: some View {
        if #available(macOS 26, *) {
            GlassEffectContainer(spacing: spacing) { content }
        } else {
            content
        }
    }
}

/// A capsule key of glass: the header's, the bars'. `round` for an icon alone.
struct GlassKey: ButtonStyle {
    var height: CGFloat = 36
    var round = false
    var quiet = false

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(Look.font(quiet ? .regular : .medium, height < 36 ? 13.5 : 14))
            .foregroundStyle(quiet ? Look.mist : Look.porcelain)
            .padding(.horizontal, round ? 0 : 14)
            .frame(width: round ? height : nil, height: height)
            .contentShape(Capsule())
            .glassPane(in: Capsule(), interactive: true)
            .opacity(configuration.isPressed ? 0.75 : 1)
    }
}

/// A plain pill of the design: Cancel, Add (`main`: porcelain, the one to press).
struct PillButton: ButtonStyle {
    enum Kind { case plain, main, watch }
    var kind: Kind = .plain
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(Look.font(.medium, 14))
            .lineLimit(1)
            .fixedSize()
            .foregroundStyle(kind == .main ? Look.ink : kind == .watch ? Look.brass : Look.porcelain)
            .padding(.horizontal, kind == .main ? 26 : 20)
            .frame(height: 38)
            .background {
                switch kind {
                case .main: Capsule().fill(Look.porcelain)
                case .watch:
                    Capsule().fill(Look.brass.opacity(0.08))
                        .overlay(Capsule().stroke(Look.brass, lineWidth: 1.5))
                        .shadow(color: Look.brass.opacity(0.2), radius: 11)
                case .plain:
                    Capsule().fill(Color.white.opacity(0.06)).overlay(Capsule().stroke(Look.edge, lineWidth: 1))
                }
            }
            .contentShape(Capsule())
            .opacity(enabled ? (configuration.isPressed ? 0.8 : 1) : 0.4)
    }
}

/// A row that answers the pointer: a faint pane over it.
struct Hovering: ViewModifier {
    var radius: CGFloat = 9
    @State private var over = false

    func body(content: Content) -> some View {
        content
            .background(RoundedRectangle(cornerRadius: radius, style: .continuous).fill(Color.white.opacity(over ? 0.04 : 0)))
            .onHover { over = $0 }
    }
}
