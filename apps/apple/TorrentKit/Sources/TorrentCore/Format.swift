import Foundation

/// Numbers as a person reads them, as apps/desktop/src/lib/format.ts writes them. Sizes are
/// binary (1 MiB = 1024 KiB), as file managers and every other torrent client show them.
public enum Format {
    /// How trackers are asked, by the setting for it: "same" (as everything else), "direct",
    /// or "own" (through a proxy of their own).
    public static func trackersVia(_ proxyTrackers: String?) -> String {
        let said = proxyTrackers?.trimmingCharacters(in: .whitespaces) ?? ""
        return said.isEmpty ? "same" : said == "direct" ? "direct" : "own"
    }

    /// The setting for how trackers are asked, from the way chosen and the address typed for
    /// a proxy of their own. With that way chosen and no address yet it stays as it `was`:
    /// there is nothing to say to the engine till one is typed.
    public static func proxyTrackers(way: String, address: String, was: String?) -> String? {
        let address = address.trimmingCharacters(in: .whitespaces)
        switch way {
        case "direct": return "direct"
        case "own": return address.isEmpty ? was : address
        default: return nil
        }
    }

    /// What was typed a line under another, as a list: each line without the spaces around
    /// it and none of the empty ones, unless they are `kept`: then one empty line stays
    /// between two that are not (the tiers of trackers).
    public static func lines(_ typed: String, kept: Bool = false) -> [String] {
        var list: [String] = []
        for line in typed.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline).map({ $0.trimmingCharacters(in: .whitespaces) }) {
            if !line.isEmpty {
                list.append(line)
            } else if kept, let last = list.last, !last.isEmpty {
                list.append("")
            }
        }
        if list.last == "" { list.removeLast() }
        return list
    }

    static let units = ["unit.b", "unit.kib", "unit.mib", "unit.gib", "unit.tib"]

    /// The number and its unit apart: (1.5, "MiB"). One decimal below 100 of a unit, none above.
    public static func sizeParts(_ bytes: UInt64, _ s: Strings) -> (number: String, unit: String) {
        var v = Double(bytes)
        var u = 0
        while v >= 1024 && u < units.count - 1 {
            v /= 1024
            u += 1
        }
        let digits = u == 0 || v >= 100 ? 0 : 1
        return (number(v, digits: digits, locale: s.locale), s.t(units[u]))
    }

    /// 1536 -> "1.5 KiB".
    public static func size(_ bytes: UInt64, _ s: Strings) -> String {
        let p = sizeParts(bytes, s)
        return "\(p.number) \(p.unit)"
    }

    /// A size somebody chose: "1 MiB", "1.5 MiB", with no decimal that says nothing.
    public static func round(_ bytes: UInt64, _ s: Strings) -> String {
        var v = Double(bytes)
        var u = 0
        while v >= 1024 && u < units.count - 1 {
            v /= 1024
            u += 1
        }
        let f = NumberFormatter()
        f.locale = Locale(identifier: s.locale)
        f.maximumFractionDigits = v >= 100 ? 0 : 1
        return "\(f.string(from: v as NSNumber) ?? "\(v)") \(s.t(units[u]))"
    }

    /// A speed limit: "1.5 MiB/s".
    public static func rate(_ bytesPerSecond: UInt64, _ s: Strings) -> String {
        s.t("unit.perSecond", ["size": round(bytesPerSecond, s)])
    }

    /// Bytes per second; nothing at all for no traffic, so idle rows stay quiet.
    public static func speed(_ bytesPerSecond: UInt64, _ s: Strings) -> String {
        bytesPerSecond > 0 ? s.t("unit.perSecond", ["size": size(bytesPerSecond, s)]) : ""
    }

    /// A speed as its figure and its unit apart, for the readouts: ("6.1", "MiB/s").
    public static func speedParts(_ bytesPerSecond: UInt64, _ s: Strings) -> (number: String, unit: String) {
        let p = sizeParts(bytesPerSecond, s)
        let unit = s.t("unit.perSecond", ["size": p.unit])
        return (p.number, unit)
    }

    /// Time left, to two units: "3 h 12 min", "4 min 10 s", "25 s".
    public static func eta(_ seconds: UInt64?, _ s: Strings) -> String {
        guard let seconds else { return "" }
        if seconds >= 86400 * 30 { return "∞" }
        let d = seconds / 86400, h = (seconds % 86400) / 3600, m = (seconds % 3600) / 60, sec = seconds % 60
        if d > 0 { return s.t("dur.dh", ["d": d, "h": h]) }
        if h > 0 { return s.t("dur.hm", ["h": h, "m": m]) }
        if m > 0 { return s.t("dur.ms", ["m": m, "s": sec]) }
        return s.t("dur.s", ["s": sec])
    }

    /// Progress as a whole percent that says 100 only when it is all there.
    public static func percent(_ done: UInt64, _ total: UInt64) -> String {
        guard total > 0 else { return "" }
        let p = done >= total ? 100 : min(99, Int(Double(done) / Double(total) * 100))
        return "\(p) %"
    }

    /// Uploaded over downloaded: "0.42".
    public static func ratio(_ uploaded: UInt64, _ downloaded: UInt64, _ s: Strings) -> String {
        guard downloaded > 0 else { return "" }
        return number(Double(uploaded) / Double(downloaded), digits: 2, locale: s.locale)
    }

    public static func count(_ n: Int, locale: String) -> String {
        let f = NumberFormatter()
        f.locale = Locale(identifier: locale)
        f.numberStyle = .decimal
        return f.string(from: n as NSNumber) ?? "\(n)"
    }

    static func number(_ v: Double, digits: Int, locale: String) -> String {
        let f = NumberFormatter()
        f.locale = Locale(identifier: locale)
        f.minimumFractionDigits = digits
        f.maximumFractionDigits = digits
        f.minimumIntegerDigits = 1
        return f.string(from: v as NSNumber) ?? String(format: "%.\(digits)f", v)
    }

    /// A clock time from seconds since 1970: "23:00".
    public static func clock(_ at: UInt64, _ s: Strings) -> String {
        let f = DateFormatter()
        f.locale = Locale(identifier: s.locale)
        f.dateFormat = "HH:mm"
        return f.string(from: Date(timeIntervalSince1970: TimeInterval(at)))
    }
}

extension Format {
    /// How long ago a moment was (seconds since 1970), as the language says it: "5 min ago",
    /// "yesterday"; the date itself past a week.
    public static func ago(_ at: UInt64?, _ s: Strings, now: Date = Date()) -> String {
        guard let at else { return "" }
        let then = Date(timeIntervalSince1970: TimeInterval(at))
        let secs = max(0, now.timeIntervalSince(then))
        if secs >= 7 * 86400 {
            let f = DateFormatter()
            f.locale = Locale(identifier: s.locale)
            f.setLocalizedDateFormatFromTemplate(secs > 300 * 86400 ? "d MMM y" : "d MMM")
            return f.string(from: then)
        }
        let f = RelativeDateTimeFormatter()
        f.locale = Locale(identifier: s.locale)
        f.unitsStyle = .short
        f.dateTimeStyle = .named
        if secs < 60 { return f.localizedString(fromTimeInterval: 0) }
        return f.localizedString(for: then, relativeTo: now)
    }

    /// A day as the language writes it: "3 December".
    public static func day(_ at: UInt64, _ s: Strings) -> String {
        let f = DateFormatter()
        f.locale = Locale(identifier: s.locale)
        f.setLocalizedDateFormatFromTemplate("d MMMM")
        return f.string(from: Date(timeIntervalSince1970: TimeInterval(at)))
    }
}
