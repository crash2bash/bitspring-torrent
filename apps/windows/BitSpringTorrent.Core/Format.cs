using System.Globalization;

namespace BitSpringTorrent.Core;

/// <summary>Numbers as a person reads them, as apps/desktop/src/lib/format.ts (and Format.swift)
/// writes them. Sizes are binary (1 MiB = 1024 KiB), as file managers and every other
/// torrent client show them.</summary>
public static class Format
{
    /// <summary>How trackers are asked, by the setting for it: <c>same</c> (as everything
    /// else), <c>direct</c>, or <c>own</c> (through a proxy of their own).</summary>
    public static string TrackersVia(string? proxyTrackers) =>
        string.IsNullOrWhiteSpace(proxyTrackers) ? "same" : proxyTrackers.Trim() == "direct" ? "direct" : "own";

    /// <summary>The setting for how trackers are asked, from the way chosen and the address
    /// typed for a proxy of their own. With that way chosen and no address yet, it stays
    /// as it <paramref name="was"/>: there is nothing to say to the engine till one is typed.</summary>
    public static string? ProxyTrackers(string way, string address, string? was) => way switch
    {
        "direct" => "direct",
        "own" => address.Trim().Length > 0 ? address.Trim() : was,
        _ => null,
    };

    /// <summary>What was typed a line under another, as a list: each line without the
    /// spaces around it, and none of the empty ones, unless they are <paramref name="kept"/>:
    /// then one empty line stays between two that are not (the tiers of trackers).</summary>
    public static List<string> Lines(string typed, bool kept = false)
    {
        var lines = new List<string>();
        foreach (var line in typed.Split(['\r', '\n']).Select(l => l.Trim()))
        {
            if (line.Length > 0) lines.Add(line);
            else if (kept && lines.Count > 0 && lines[^1].Length > 0) lines.Add("");
        }
        if (lines.Count > 0 && lines[^1].Length == 0) lines.RemoveAt(lines.Count - 1);
        return lines;
    }

    private static readonly string[] Units = ["unit.b", "unit.kib", "unit.mib", "unit.gib", "unit.tib"];

    private static (double Value, int Unit) Scale(ulong bytes)
    {
        double v = bytes;
        var u = 0;
        while (v >= 1024 && u < Units.Length - 1)
        {
            v /= 1024;
            u++;
        }
        return (v, u);
    }

    /// <summary>The number and its unit apart: ("1.5", "MiB"). One decimal below 100 of a
    /// unit, none above.</summary>
    public static (string Number, string Unit) SizeParts(ulong bytes, Strings s)
    {
        var (v, u) = Scale(bytes);
        var digits = u == 0 || v >= 100 ? 0 : 1;
        return (Number(v, digits, s), s.T(Units[u]));
    }

    /// <summary>1536 → "1.5 KiB".</summary>
    public static string Size(ulong bytes, Strings s)
    {
        var (n, u) = SizeParts(bytes, s);
        return $"{n} {u}";
    }

    /// <summary>A size somebody chose: "1 MiB", "1.5 MiB", with no decimal that says nothing.</summary>
    public static string Round(ulong bytes, Strings s)
    {
        var (v, u) = Scale(bytes);
        var text = v.ToString(v >= 100 ? "0" : "0.#", s.Culture);
        return $"{text} {s.T(Units[u])}";
    }

    /// <summary>A speed limit: "1.5 MiB/s".</summary>
    public static string Rate(ulong bytesPerSecond, Strings s) => s.T("unit.perSecond", ("size", Round(bytesPerSecond, s)));

    /// <summary>Bytes per second; nothing at all for no traffic, so idle rows stay quiet.</summary>
    public static string Speed(ulong bytesPerSecond, Strings s) =>
        bytesPerSecond > 0 ? s.T("unit.perSecond", ("size", Size(bytesPerSecond, s))) : "";

    /// <summary>A speed as its figure and its unit apart, for the readouts: ("6.1", "MiB/s").</summary>
    public static (string Number, string Unit) SpeedParts(ulong bytesPerSecond, Strings s)
    {
        var (n, u) = SizeParts(bytesPerSecond, s);
        return (n, s.T("unit.perSecond", ("size", u)));
    }

    /// <summary>Time left, to two units: "3 h 12 min", "4 min 10 s", "25 s".</summary>
    public static string Eta(ulong? seconds, Strings s)
    {
        if (seconds is not { } t) return "";
        if (t >= 86400UL * 30) return "∞";
        ulong d = t / 86400, h = t % 86400 / 3600, m = t % 3600 / 60, sec = t % 60;
        if (d > 0) return s.T("dur.dh", ("d", d), ("h", h));
        if (h > 0) return s.T("dur.hm", ("h", h), ("m", m));
        if (m > 0) return s.T("dur.ms", ("m", m), ("s", sec));
        return s.T("dur.s", ("s", sec));
    }

    /// <summary>Progress as a whole percent that says 100 only when it is all there.</summary>
    public static string Percent(ulong done, ulong total)
    {
        if (total == 0) return "";
        var p = done >= total ? 100 : Math.Min(99, (int)((double)done / total * 100));
        return $"{p} %";
    }

    /// <summary>Uploaded over downloaded: "0.42".</summary>
    public static string Ratio(ulong uploaded, ulong downloaded, Strings s) =>
        downloaded == 0 ? "" : Number((double)uploaded / downloaded, 2, s);

    public static string Count(int n, Strings s) => n.ToString("#,0", s.Culture);

    public static string Number(double v, int digits, Strings s) => v.ToString("F" + digits, s.Culture);

    /// <summary>A clock time from seconds since 1970: "23:00".</summary>
    public static string Clock(ulong at, Strings s) =>
        DateTimeOffset.FromUnixTimeSeconds((long)at).ToLocalTime().ToString("HH:mm", s.Culture);
}
