namespace BitSpringTorrent.Core;

/// <summary>The speed limits' scales and the second set's week, as the Mac's LimitsPopover has
/// them: a limit is one of a few round values or none; the week is seven rows of 24 hours.</summary>
public static class Limits
{
    /// <summary>Bytes per second along the scale; the stop past the last is "none".</summary>
    public static readonly uint[] Steps = [.. new uint[] { 100, 250, 500, 1024, 2048, 5120, 10240, 25600, 51200, 102_400 }.Select(k => k * 1024)];

    /// <summary>The stop nearest a limit; past the last for none.</summary>
    public static int Index(uint? limit)
    {
        if (limit is not { } v) return Steps.Length;
        var best = 0;
        for (var i = 1; i < Steps.Length; i++)
            if (Math.Abs((long)Steps[i] - v) < Math.Abs((long)Steps[best] - v)) best = i;
        return best;
    }

    public static uint? Value(int index) => index >= 0 && index < Steps.Length ? Steps[index] : null;

    /// <summary>"25 MiB/s", or "No limit".</summary>
    public static string Text(uint? limit, Strings s) => limit is { } v ? Format.Rate(v, s) : s.T("limit.none");

    /// <summary>Which hours of the week (Monday first) the second set holds in.</summary>
    public static bool[,] Grid(Schedule schedule)
    {
        var grid = new bool[7, 24];
        for (var d = 0; d < 7; d++)
            for (var h = 0; h < 24; h++)
                grid[d, h] = schedule.Holds(d * 1440 + h * 60 + 30);
        return grid;
    }

    /// <summary>A stretch for each run of hours in a day; a run to midnight ends at 00:00.</summary>
    public static Schedule Schedule(bool[,] grid, bool on)
    {
        var spans = new List<Span>();
        for (var d = 0; d < 7; d++)
        {
            var h = 0;
            while (h < 24)
            {
                if (!grid[d, h]) { h++; continue; }
                var end = h;
                while (end < 24 && grid[d, end]) end++;
                var days = new List<bool> { false, false, false, false, false, false, false };
                days[d] = true;
                spans.Add(new Span { Days = days, From = (ushort)(h * 60), To = (ushort)(end == 24 ? 0 : end * 60) });
                h = end;
            }
        }
        return new Schedule { On = on, Spans = spans };
    }

    /// <summary>"The usual set holds now; by the clock the second set holds from 23:00."</summary>
    public static string Holds(SessionSummary? session, Strings s)
    {
        var second = session?.AltLimits ?? false;
        var line = s.T(second ? "mac.holdsSecond" : "mac.holdsUsual");
        if (session?.AltSwitchAt is { } at)
            line += " " + s.T(second ? "limit.clockUsual" : "limit.clockSecond", ("time", Format.Clock(at, s)));
        return line;
    }

    /// <summary>Monday first, short: "Mon", "Пн".</summary>
    public static string[] Days(Strings s)
    {
        var names = s.Culture.DateTimeFormat.AbbreviatedDayNames;
        return [.. names.Skip(1), names[0]];
    }
}
