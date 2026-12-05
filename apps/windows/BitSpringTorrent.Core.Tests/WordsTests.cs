using Xunit;

namespace BitSpringTorrent.Core.Tests;

/// <summary>Words and numbers as the web interface (format.ts) and the Mac app write them.</summary>
public sealed class WordsTests
{
    private static readonly Strings En = new(Repo.Locales, "en");
    private static readonly Strings Ru = new(Repo.Locales, "ru");

    [Fact]
    public void Sizes_are_binary_with_one_decimal_below_a_hundred()
    {
        Assert.Equal("1.5 KiB", Format.Size(1536, En));
        Assert.Equal("1,5 КиБ", Format.Size(1536, Ru).Replace(' ', ' '));
        Assert.Equal("100 MiB", Format.Size(100 * 1024 * 1024, En));
        Assert.Equal("512 B", Format.Size(512, En));
        Assert.Equal(("6.1", "MiB/s"), Format.SpeedParts((ulong)(6.1 * 1024 * 1024), En));
        Assert.Equal("", Format.Speed(0, En));
        Assert.Equal("2 MiB/s", Format.Rate(2 * 1024 * 1024, En));
    }

    [Fact]
    public void Times_left_to_two_units()
    {
        Assert.Equal("", Format.Eta(null, En));
        Assert.Equal("25 s", Format.Eta(25, En));
        Assert.Equal("4 min 10 s", Format.Eta(250, En));
        Assert.Equal("3 h 12 min", Format.Eta(3 * 3600 + 12 * 60, En));
        Assert.Equal("∞", Format.Eta(86400UL * 40, En));
    }

    [Fact]
    public void A_hundred_percent_only_when_all_is_there()
    {
        Assert.Equal("99 %", Format.Percent(999, 1000));
        Assert.Equal("100 %", Format.Percent(1000, 1000));
        Assert.Equal("", Format.Percent(0, 0));
    }

    [Fact]
    public void Counted_words_by_the_languages_rules()
    {
        Assert.Equal("one", Strings.Form(21, "ru"));
        Assert.Equal("few", Strings.Form(3, "ru"));
        Assert.Equal("many", Strings.Form(12, "ru"));
        Assert.Equal("other", Strings.Form(2, "en"));
        Assert.Equal("en", En.Locale);
        Assert.Equal("ru", Ru.Locale);
        Assert.Equal("no.such.key", En.T("no.such.key"));
    }
}

/// <summary>The limits' scales and the week, as the Mac has them.</summary>
public sealed class LimitsTests
{
    [Fact]
    public void A_limit_is_the_nearest_stop_or_none()
    {
        Assert.Equal(Limits.Steps.Length, Limits.Index(null));
        Assert.Equal(7, Limits.Index(25 * 1024 * 1024));
        Assert.Equal(7, Limits.Index(24 * 1024 * 1024));
        Assert.Null(Limits.Value(Limits.Steps.Length));
        Assert.Equal(100u * 1024, Limits.Value(0));
    }

    [Fact]
    public void The_week_goes_to_a_schedule_and_back()
    {
        var nights = new Schedule
        {
            On = true,
            Spans = [new Span { Days = [true, true, true, true, true, false, false], From = 23 * 60, To = 7 * 60 }],
        };
        var grid = Limits.Grid(nights);
        Assert.True(grid[0, 23]);   // Monday 23:00
        Assert.True(grid[1, 6]);    // Tuesday 06:00, from Monday night
        Assert.False(grid[0, 6]);   // Monday 06:00: Sunday night is not in it
        Assert.True(grid[5, 3]);    // Saturday 03:00, from Friday night
        Assert.False(grid[5, 23]);
        var again = Limits.Schedule(grid, true);
        var back = Limits.Grid(again);
        for (var d = 0; d < 7; d++)
            for (var h = 0; h < 24; h++)
                Assert.Equal(grid[d, h], back[d, h]);
        Assert.Equal(["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"], Limits.Days(new Strings(Repo.Locales, "en")));
    }
}
