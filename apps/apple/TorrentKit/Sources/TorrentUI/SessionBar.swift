import SwiftUI
import TorrentCore

/// The session as a whole, floating over the foot of the list (where BitSpring's mini player
/// floats): the speeds of the last minute, the speeds now and their limits, how the world
/// reaches us, and the key to the limits.
struct SessionBar: View {
    @Bindable var model: AppModel

    var body: some View {
        let s = model.strings
        let session = model.snapshot?.session
        HStack(spacing: 16) {
            Sparkline(history: model.history)
                .frame(width: 120, height: 30)
            speed("↓", session?.downloadSpeed ?? 0, limit: session?.downloadLimit, color: Look.brass)
            speed("↑", session?.uploadSpeed ?? 0, limit: session?.uploadLimit, color: Look.patina)
            Rectangle().fill(Color.white.opacity(0.12)).frame(width: 1, height: 26)
            ViewThatFits(in: .horizontal) {
                network(session, dht: true, peers: true, ip: true)
                network(session, dht: false, peers: true, ip: true)
                network(session, dht: false, peers: true, ip: false)
                network(session, dht: false, peers: false, ip: false)
            }
            Spacer(minLength: 0)
            Button {
                model.limitsOpen.toggle()
            } label: {
                HStack(spacing: 7) {
                    Text(s.t(session?.altLimits == true ? "mac.limitsKey.second" : "mac.limitsKey.usual")).lineLimit(1)
                    Image(systemName: "chevron.up").font(.system(size: 10, weight: .semibold))
                }
            }
            .buttonStyle(GlassKey(height: 38))
            .fixedSize()
            .popover(isPresented: $model.limitsOpen, arrowEdge: .top) {
                LimitsPopover(model: model)
            }
        }
        .padding(.leading, 16)
        .padding(.trailing, 10)
        .frame(height: 58)
        .glassPane(in: RoundedRectangle(cornerRadius: 20, style: .continuous), tint: Color(hex: 0x121A21, opacity: 0.62))
    }

    private func speed(_ arrow: String, _ value: UInt64, limit: UInt32?, color: Color) -> some View {
        let s = model.strings
        let parts = Format.speedParts(value, s)
        return VStack(alignment: .leading, spacing: 0) {
            // The figures change as they are, with no rolling digits: a speed changes nearly
            // every second, and each change animated was drawn again and again on the processor,
            // about a third of a core for as long as the window is in sight.
            HStack(alignment: .lastTextBaseline, spacing: 3) {
                Text("\(arrow) \(value > 0 ? parts.number : "0")")
                    .font(Look.font(.figuresBold, 17))
                Text(parts.unit).font(Look.font(.figures, 12.5)).foregroundStyle(Look.mist)
            }
            .foregroundStyle(color)
            Text(limit.map { s.t("mac.of", ["limit": Format.rate(UInt64($0), s)]) } ?? s.t("limit.none"))
                .font(Look.font(.regular, 12))
                .foregroundStyle(Look.mistDim)
        }
        .lineLimit(1)
        .fixedSize()
        .accessibilityElement(children: .combine)
    }

    private func network(_ session: SessionSummary?, dht: Bool, peers: Bool, ip: Bool) -> some View {
        let s = model.strings
        return HStack(spacing: 16) {
            HStack(spacing: 7) {
                // With the one network everything goes by away, there is no port to come to.
                let away = session?.networkAway == true
                let open = session?.listenPort != nil && session?.providerNat != true && !away
                Circle().fill(open ? Look.patina : Look.mistDim).frame(width: 7, height: 7)
                    .shadow(color: open ? Look.patina.opacity(0.7) : .clear, radius: 4)
                Text(away ? s.t("status.networkAway") : session?.listenPort.map { s.t("status.port", ["port": $0]) } ?? s.t("status.noPort"))
            }
            .help(session?.networkAway == true ? s.t("status.networkAwayHint") : session?.providerNat == true ? s.t("status.providerNatHint") : "")
            if dht, let nodes = session?.dhtNodes {
                Text(s.plural("status.dht", nodes))
            }
            if peers {
                Text(s.plural("status.peers", Int(session?.peersConnected ?? 0)))
            }
            // Where the world sees us: the first address of the internet known (IPv4 if any);
            // pointed at, each address and what says it is ours.
            if ip, let session, let outside = session.ownAddresses.first(where: { !$0.inner }) {
                Text(s.t("status.ip", ["ip": outside.ip]))
                    .foregroundStyle(Look.porcelain)
                    .underline(pattern: .dot, color: Look.porcelain.opacity(0.35))
                    .help(ownTitle(session))
            }
        }
        .font(Look.font(.regular, 13))
        .foregroundStyle(Look.mist)
        .lineLimit(1)
        .fixedSize()
    }
}

extension SessionBar {
    /// What the bar says of our own addresses when pointed at: each, and what says it is ours;
    /// how many peers were passed over as us.
    func ownTitle(_ session: SessionSummary) -> String {
        let s = model.strings
        var lines = [s.t("status.ipTitle"), ""]
        for a in session.ownAddresses {
            let by = [
                a.itself ? s.t("status.ipItself") : nil,
                a.tracker ? s.t("status.ipTracker") : nil,
                a.router ? s.t("status.ipRouter") : nil,
                a.peers > 0 ? s.plural("status.peers", a.peers) : nil,
            ].compactMap { $0 }
            lines.append("\(a.ip): \(by.joined(separator: ", "))" + (a.inner ? " (\(s.t("status.ipInner")))" : ""))
        }
        if session.peersPassedOver > 0 {
            lines += ["", s.t("status.passedOver", ["n": session.peersPassedOver])]
        }
        return lines.joined(separator: "\n")
    }
}

/// The last minute of the session's speeds: what arrives filled in brass, what is given as a
/// patina line over it.
struct Sparkline: View {
    let history: [SpeedSample]

    var body: some View {
        Canvas { ctx, size in
            guard history.count > 1 else { return }
            let top = Double(max(1, history.map { max($0.down, $0.up) }.max() ?? 1))
            func point(_ i: Int, _ v: UInt64) -> CGPoint {
                let n = max(59, history.count - 1)
                let x = size.width - CGFloat(history.count - 1 - i) / CGFloat(n) * size.width
                return CGPoint(x: x, y: size.height - 2 - CGFloat(Double(v) / top) * (size.height - 4))
            }
            var down = Path()
            var up = Path()
            for (i, h) in history.enumerated() {
                if i == 0 {
                    down.move(to: point(i, h.down))
                    up.move(to: point(i, h.up))
                } else {
                    down.addLine(to: point(i, h.down))
                    up.addLine(to: point(i, h.up))
                }
            }
            var area = down
            area.addLine(to: CGPoint(x: size.width, y: size.height))
            area.addLine(to: CGPoint(x: point(0, 0).x, y: size.height))
            area.closeSubpath()
            ctx.fill(area, with: .color(Look.brass.opacity(0.18)))
            ctx.stroke(down, with: .color(Look.brass), style: StrokeStyle(lineWidth: 1.5, lineJoin: .round))
            ctx.stroke(up, with: .color(Look.patina), style: StrokeStyle(lineWidth: 1.5, lineJoin: .round))
        }
        .accessibilityHidden(true)
    }
}
