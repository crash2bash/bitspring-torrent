import Foundation

/// The interface's words: the web interface's dictionaries (apps/desktop/src/lib/locales), which
/// the app carries as they are, so both interfaces say the same thing in every language they
/// have. English stands in for a key a translation lacks; a key nobody has shows as itself.
public struct Strings: Sendable {
    public let locale: String
    private let words: [String: String]
    private let english: [String: String]

    /// The dictionaries in `folder` (en.json, ru.json, ...), in the language the system asks
    /// for first of those there are; `pick` forces one.
    public init(folder: URL?, pick: String? = nil) {
        func load(_ code: String) -> [String: String] {
            guard let folder, let data = try? Data(contentsOf: folder.appending(path: "\(code).json")) else { return [:] }
            return (try? JSONDecoder().decode([String: String].self, from: data)) ?? [:]
        }
        let have = folder.flatMap { try? FileManager.default.contentsOfDirectory(atPath: $0.path(percentEncoded: false)) }?
            .filter { $0.hasSuffix(".json") }.map { String($0.dropLast(5)) } ?? []
        let wanted = pick.map { [$0] } ?? Locale.preferredLanguages
        let code = wanted.lazy.map { $0.lowercased().split(whereSeparator: { $0 == "-" || $0 == "_" }).first.map(String.init) ?? "" }
            .first { have.contains($0) } ?? "en"
        locale = code
        english = load("en")
        words = code == "en" ? english : load(code)
    }

    /// The words of the app's own bundle (its `locales` folder).
    public static let app = Strings(folder: Bundle.main.url(forResource: "locales", withExtension: nil), pick: UserDefaults.standard.string(forKey: "language"))

    /// The text for `key`, with `{name}` places filled from `params`.
    public func t(_ key: String, _ params: [String: CustomStringConvertible] = [:]) -> String {
        var s = words[key] ?? english[key] ?? key
        for (k, v) in params {
            s = s.replacingOccurrences(of: "{\(k)}", with: v.description)
        }
        return s
    }

    /// Whether there is a text for `key` at all.
    public func has(_ key: String) -> Bool { words[key] != nil || english[key] != nil }

    /// "1 file", "3 files": `key.one`, `key.few`, `key.many`, `key.other` by the language's
    /// rules, `{n}` the count.
    public func plural(_ key: String, _ n: Int, _ params: [String: CustomStringConvertible] = [:]) -> String {
        var all = params
        all["n"] = Format.count(n, locale: locale)
        let form = Self.form(n, locale: locale)
        return has("\(key).\(form)") ? t("\(key).\(form)", all) : t("\(key).other", all)
    }

    /// CLDR's plural form of a whole number, for the languages there are (English, Russian).
    static func form(_ n: Int, locale: String) -> String {
        guard locale == "ru" || locale == "uk" else { return n == 1 ? "one" : "other" }
        let ten = n % 10, hundred = n % 100
        if ten == 1 && hundred != 11 { return "one" }
        if (2...4).contains(ten) && !(12...14).contains(hundred) { return "few" }
        return "many"
    }
}
