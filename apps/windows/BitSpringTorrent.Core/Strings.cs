using System.Globalization;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace BitSpringTorrent.Core;

[JsonSerializable(typeof(Dictionary<string, string>))]
internal sealed partial class Dictionaries : JsonSerializerContext;

/// <summary>The interface's words: the web interface's dictionaries (apps/desktop/src/lib/locales),
/// carried as they are, so every interface says the same thing in every language it has.
/// English stands in for a key a translation lacks; a key nobody has shows as itself. As
/// Strings.swift on the Mac. Words only Windows says are under <c>win.*</c>.</summary>
public sealed class Strings
{
    public string Locale { get; }
    public CultureInfo Culture { get; }
    private readonly Dictionary<string, string> words;
    private readonly Dictionary<string, string> english;

    /// <summary>The dictionaries in <paramref name="folder"/> (en.json, ru.json, ...), in the
    /// language the system asks for first of those there are; <paramref name="pick"/> forces one.</summary>
    public Strings(string? folder, string? pick = null)
    {
        Dictionary<string, string> Load(string code)
        {
            if (folder == null) return [];
            var file = System.IO.Path.Combine(folder, code + ".json");
            if (!File.Exists(file)) return [];
            return JsonSerializer.Deserialize(File.ReadAllText(file), Dictionaries.Default.DictionaryStringString) ?? [];
        }
        var have = folder != null && Directory.Exists(folder)
            ? Directory.GetFiles(folder, "*.json").Select(f => System.IO.Path.GetFileNameWithoutExtension(f)).ToHashSet()
            : [];
        var wanted = pick != null ? [pick] : new[] { CultureInfo.CurrentUICulture.Name, CultureInfo.CurrentUICulture.TwoLetterISOLanguageName };
        Locale = wanted
            .Select(w => w.ToLowerInvariant().Split('-', '_')[0])
            .FirstOrDefault(have.Contains) ?? "en";
        Culture = CultureInfo.GetCultureInfo(Locale);
        english = Load("en");
        words = Locale == "en" ? english : Load(Locale);
    }

    /// <summary>The text for <paramref name="key"/>, with <c>{name}</c> places filled.</summary>
    public string T(string key, params (string Name, object Value)[] values)
    {
        var s = words.GetValueOrDefault(key) ?? english.GetValueOrDefault(key) ?? key;
        foreach (var (name, value) in values)
            s = s.Replace("{" + name + "}", Convert.ToString(value, Culture));
        return s;
    }

    /// <summary>Whether there is a text for <paramref name="key"/> at all.</summary>
    public bool Has(string key) => words.ContainsKey(key) || english.ContainsKey(key);

    /// <summary>"1 file", "3 files": <c>key.one</c>, <c>key.few</c>, <c>key.many</c>,
    /// <c>key.other</c> by the language's rules, <c>{n}</c> the count.</summary>
    public string Plural(string key, int n, params (string Name, object Value)[] values)
    {
        var all = values.Append(("n", (object)Format.Count(n, this))).ToArray();
        var form = Form(n, Locale);
        return Has($"{key}.{form}") ? T($"{key}.{form}", all) : T($"{key}.other", all);
    }

    /// <summary>CLDR's plural form of a whole number, for the languages there are.</summary>
    public static string Form(int n, string locale)
    {
        if (locale is not ("ru" or "uk")) return n == 1 ? "one" : "other";
        int ten = n % 10, hundred = n % 100;
        if (ten == 1 && hundred != 11) return "one";
        if (ten is >= 2 and <= 4 && hundred is not (>= 12 and <= 14)) return "few";
        return "many";
    }
}
