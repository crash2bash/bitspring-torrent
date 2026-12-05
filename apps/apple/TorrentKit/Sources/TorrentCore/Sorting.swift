import Foundation

/// A column the list can be sorted by, as the web interface's `sorted` (lib/state.ts) has them:
/// equal rows keep the queue's order, so nothing jumps while the figures change.
public enum SortKey: String, CaseIterable, Sendable {
    case name, size, progress, down, up, eta

    /// Of numbers, the biggest is what one looks for first; names read A to Z, and the least
    /// time left is the nearest.
    public var biggestFirst: Bool { self != .name && self != .eta }

    public func sorted(_ rows: [TorrentSummary], descending: Bool, locale: String) -> [TorrentSummary] {
        let locale = Locale(identifier: locale)
        func order(_ a: TorrentSummary, _ b: TorrentSummary) -> ComparisonResult {
            func by<T: Comparable>(_ x: T, _ y: T) -> ComparisonResult { x < y ? .orderedAscending : x > y ? .orderedDescending : .orderedSame }
            return switch self {
            case .name: a.name.compare(b.name, options: [.caseInsensitive, .numeric], locale: locale)
            case .size: by(a.totalBytes, b.totalBytes)
            case .progress: by(a.fraction, b.fraction)
            case .down: by(a.downloadSpeed, b.downloadSpeed)
            case .up: by(a.uploadSpeed, b.uploadSpeed)
            // Nothing arriving sorts as never, after every real estimate.
            case .eta: by(a.etaSecs ?? .max, b.etaSecs ?? .max)
            }
        }
        // Equal rows keep the queue's order whichever way the list is turned (the web
        // interface turns them round with the rest), so a column of noughts reads as the queue.
        return rows.sorted { a, b in
            let c = order(a, b)
            if c == .orderedSame { return a.order < b.order }
            return descending ? c == .orderedDescending : c == .orderedAscending
        }
    }
}
