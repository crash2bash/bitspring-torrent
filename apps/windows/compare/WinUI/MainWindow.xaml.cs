using System.Runtime.InteropServices;
using System.Text.Json;
using Microsoft.UI;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;
using Windows.Graphics;
using Windows.UI;

namespace CompareWinUI;

public sealed partial class MainWindow : Window
{
    private static Brush B(string key) => (Brush)Application.Current.Resources[key];
    private static FontFamily F(string key) => (FontFamily)Application.Current.Resources[key];
    private static SolidColorBrush C(byte a, byte r, byte g, byte b) => new(Color.FromArgb(a, r, g, b));

    public MainWindow()
    {
        InitializeComponent();
        Title = "BitSpring Torrent";
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(Header);
        var bar = AppWindow.TitleBar;
        bar.ButtonBackgroundColor = Colors.Transparent;
        bar.ButtonInactiveBackgroundColor = Colors.Transparent;
        bar.ButtonForegroundColor = Color.FromArgb(255, 0xE8, 0xED, 0xEA);
        bar.ButtonHoverBackgroundColor = Color.FromArgb(0x1F, 255, 255, 255);
        bar.PreferredHeightOption = TitleBarHeightOption.Tall;

        // 1280 x 800 as the canvas, in the screen's own pixels.
        var scale = GetDpiForWindow(WinRT.Interop.WindowNative.GetWindowHandle(this)) / 96.0;
        AppWindow.MoveAndResize(new RectInt32(40, 40, (int)(1280 * scale), (int)(800 * scale)));

        var demo = JsonDocument.Parse(File.ReadAllText(System.IO.Path.Combine(AppContext.BaseDirectory, "demo.json"))).RootElement;
        Fill(demo);

        Root.Loaded += (_, _) =>
        {
            void First(object? s, object e)
            {
                CompositionTarget.Rendering -= First;
                App.Note($"Ready: {App.SinceStart()} ms from the process's start to the first frame");
            }
            CompositionTarget.Rendering += First;
        };
    }

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr hwnd);

    private void Fill(JsonElement demo)
    {
        // The list
        var rows = demo.GetProperty("rows").EnumerateArray().Select(Row.From).ToList();
        Rows.ItemsSource = rows;
        Rows.SelectedIndex = demo.GetProperty("selected").GetInt32();

        var first = true;
        foreach (var f in demo.GetProperty("filters").EnumerateArray())
        {
            var label = f[0].GetString()!;
            var bad = label == "Errors";
            var words = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 7 };
            words.Children.Add(new TextBlock { Text = label, Foreground = bad ? B("AlarmBrush") : null });
            words.Children.Add(new TextBlock
            {
                Text = f[1].GetString(),
                FontFamily = F("Figures"),
                FontSize = 12.5,
                VerticalAlignment = VerticalAlignment.Center,
                Foreground = bad ? B("AlarmBrush") : B("MistDimBrush"),
            });
            Filters.Children.Add(new ToggleButton { Style = (Style)Application.Current.Resources["Pill"], Content = words, IsChecked = first });
            first = false;
        }

        // The inspector
        var i = demo.GetProperty("inspector");
        var crumbs = i.GetProperty("crumbs");
        Crumb0.Text = crumbs[0].GetString();
        Crumb1.Text = crumbs[1].GetString();
        Crumb2.Text = crumbs[2].GetString();
        TorrentTitle.Text = i.GetProperty("title").GetString();
        var n = 0;
        foreach (var fact in i.GetProperty("facts").EnumerateArray())
        {
            Facts.Children.Add(new TextBlock
            {
                Text = fact.GetString(),
                FontFamily = n == 0 ? F("TextMedium") : F("Text"),
                FontSize = 13.5,
                Foreground = n == 0 ? B("PorcelainBrush") : B("MistBrush"),
            });
            n++;
        }
        StateText.Text = i.GetProperty("state").GetString();
        PeersText.Text = i.GetProperty("peers").GetString();
        Rate.Text = i.GetProperty("rate").GetString();
        Unit.Text = " " + i.GetProperty("unit").GetString();
        Left.Text = i.GetProperty("left").GetString();
        UpRateSide.Text = i.GetProperty("upRate").GetString();
        Promise.Text = i.GetProperty("promise").GetString();

        var m = i.GetProperty("mosaic");
        DrawMosaic(m.GetProperty("columns").GetInt32(), m.GetProperty("rows").GetInt32(), m.GetProperty("frac").GetDouble(), m.GetProperty("flight").GetInt32());

        var col = 0;
        foreach (var l in i.GetProperty("legend").EnumerateArray())
        {
            Legend.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Auto) });
            if (col < 2) Legend.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            var t = new TextBlock { FontFamily = F("Text"), FontSize = 12, Foreground = B("MistDimBrush") };
            t.Inlines.Add(new Microsoft.UI.Xaml.Documents.Run { Text = l[0].GetString() + " " });
            t.Inlines.Add(new Microsoft.UI.Xaml.Documents.Run { Text = l[1].GetString(), FontFamily = F("Figures"), FontSize = 13, Foreground = B("MistBrush") });
            Grid.SetColumn(t, col * 2);
            Legend.Children.Add(t);
            col++;
        }

        first = true;
        foreach (var tab in i.GetProperty("tabs").EnumerateArray())
        {
            var words = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 7 };
            words.Children.Add(new TextBlock { Text = tab[0].GetString() });
            if (tab[1].GetString() is { Length: > 0 } count)
                words.Children.Add(new TextBlock { Text = count, FontFamily = F("Figures"), FontSize = 12, VerticalAlignment = VerticalAlignment.Center, Foreground = B("MistDimBrush") });
            SubTabs.Children.Add(new ToggleButton { Style = (Style)Application.Current.Resources["Pill"], Content = words, IsChecked = first, FontSize = 13 });
            first = false;
        }

        first = true;
        foreach (var file in i.GetProperty("files").EnumerateArray())
        {
            var prio = file.GetProperty("prio").GetInt32();
            var line = new Grid { Height = 38, ColumnSpacing = 10, Padding = new Thickness(6, 0, 4, 0) };
            if (!first) line.BorderBrush = B("RuleBrush");
            line.BorderThickness = new Thickness(0, first ? 0 : 1, 0, 0);
            line.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(16) });
            line.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            line.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            line.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(34) });
            var name = file.GetProperty("name").GetString()!;
            line.Children.Add(new FontIcon { Glyph = name.EndsWith(".mp4") ? "" : "", FontSize = 14, Foreground = B("MistDimBrush") });
            var title = new TextBlock
            {
                Text = name,
                FontFamily = F("Text"),
                FontSize = 13.5,
                VerticalAlignment = VerticalAlignment.Center,
                TextTrimming = TextTrimming.CharacterEllipsis,
                Foreground = prio == 0 ? B("MistDimBrush") : B("PorcelainBrush"),
                TextDecorations = prio == 0 ? Windows.UI.Text.TextDecorations.Strikethrough : Windows.UI.Text.TextDecorations.None,
            };
            Grid.SetColumn(title, 1);
            line.Children.Add(title);
            var size = new TextBlock { Text = file.GetProperty("size").GetString(), Style = (Style)Application.Current.Resources["Fig"], FontSize = 13 };
            Grid.SetColumn(size, 2);
            line.Children.Add(size);
            var bars = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 2, HorizontalAlignment = HorizontalAlignment.Right, VerticalAlignment = VerticalAlignment.Center };
            for (var k = 0; k < 3; k++)
                bars.Children.Add(new Rectangle { Width = 6, Height = 11, RadiusX = 1.5, RadiusY = 1.5, Fill = k < prio ? B("PorcelainBrush") : C(0x1F, 255, 255, 255) });
            Grid.SetColumn(bars, 3);
            line.Children.Add(bars);
            Files.Children.Add(line);
            first = false;
        }

        // The session
        var s = demo.GetProperty("session");
        DownRate.Text = "↓ " + s.GetProperty("down").GetString();
        DownOf.Text = s.GetProperty("downOf").GetString();
        UpRate.Text = "↑ " + s.GetProperty("up").GetString();
        UpOf.Text = s.GetProperty("upOf").GetString();
        Port.Text = s.GetProperty("port").GetString();
        Dht.Text = s.GetProperty("dht").GetString();
        Peers.Text = s.GetProperty("peers").GetString();
        Limits.Content = s.GetProperty("limits").GetString();
        DrawSpark(s.GetProperty("sparkUp"), Color.FromArgb(255, 0x5F, 0xB3, 0xA3));
        DrawSpark(s.GetProperty("sparkDown"), Color.FromArgb(255, 0xC9, 0xA4, 0x5C));
    }

    private void DrawMosaic(int columns, int rows, double frac, int flight)
    {
        // 340 wide (the display's inside), 1.5 between cells.
        const double width = 372 - 2 - 32 - 2 - 30, gap = 1.5, h = 5;
        var w = (width - gap * (columns - 1)) / columns;
        var total = columns * rows;
        var got = (int)Math.Round(frac * total);
        for (var k = 0; k < total; k++)
        {
            var cell = new Rectangle { Width = w, Height = h, RadiusX = 1, RadiusY = 1 };
            if (k < got) cell.Fill = B("BrassBrush");
            else if (k < got + flight)
            {
                cell.Fill = C(0x6B, 0xC9, 0xA4, 0x5C);
                cell.Stroke = C(0x8C, 0xE8, 0xD7, 0xAA);
                cell.StrokeThickness = 1;
            }
            else cell.Fill = C(0x16, 255, 255, 255);
            Canvas.SetLeft(cell, (k % columns) * (w + gap));
            Canvas.SetTop(cell, (k / columns) * (h + gap));
            Mosaic.Children.Add(cell);
        }
        Mosaic.Height = rows * (h + gap) - gap;
    }

    private void DrawSpark(JsonElement values, Color color)
    {
        var v = values.EnumerateArray().Select(e => e.GetDouble()).ToArray();
        var line = new Polyline { Stroke = new SolidColorBrush(color), StrokeThickness = 1.5, StrokeLineJoin = PenLineJoin.Round };
        var shade = new LinearGradientBrush { StartPoint = new Point(0, 0), EndPoint = new Point(0, 1) };
        shade.GradientStops.Add(new GradientStop { Color = Color.FromArgb(0x55, color.R, color.G, color.B), Offset = 0 });
        shade.GradientStops.Add(new GradientStop { Color = Color.FromArgb(0x00, color.R, color.G, color.B), Offset = 1 });
        var fill = new Polygon { Fill = shade };
        for (var k = 0; k < v.Length; k++)
        {
            var p = new Point(k / (double)(v.Length - 1) * 120, 28 - v[k] * 26);
            line.Points.Add(p);
            fill.Points.Add(p);
        }
        fill.Points.Add(new Point(120, 30));
        fill.Points.Add(new Point(0, 30));
        Spark.Children.Add(fill);
        Spark.Children.Add(line);
    }
}

/// <summary>A row of the list, as demo.json has it.</summary>
public sealed class Row
{
    public string Name { get; init; } = "";
    public string Cat { get; init; } = "";
    public string Size { get; init; } = "";
    public string Pct { get; init; } = "";
    public string Down { get; init; } = "";
    public string Up { get; init; } = "";
    public string Eta { get; init; } = "";
    public string Problem { get; init; } = "";
    public string Glyph { get; init; } = "";
    public Brush ToneBrush { get; init; } = null!;
    public Brush NameBrush { get; init; } = null!;
    public bool Ok => Problem.Length == 0;
    public bool Bad => Problem.Length > 0;
    public List<Brush> Cells { get; init; } = new();

    private static Brush B(string key) => (Brush)Application.Current.Resources[key];

    public static Row From(JsonElement e)
    {
        string S(string k) => e.TryGetProperty(k, out var v) ? v.GetString() ?? "" : "";
        var tone = S("tone");
        var (glyph, brush) = tone switch
        {
            "down" => ("", B("BrassBrush")),
            "up" => ("", B("PatinaBrush")),
            "done" => ("", B("PorcelainBrush")),
            "bad" => ("", B("AlarmBrush")),
            _ => (S("eta") == "paused" ? "" : "", B("MistDimBrush")),
        };
        return new Row
        {
            Name = S("name"), Cat = S("cat"), Size = S("size"), Pct = S("pct"),
            Down = S("down"), Up = S("up"), Eta = S("eta"), Problem = S("problem"),
            Glyph = glyph, ToneBrush = brush,
            NameBrush = tone == "idle" ? B("MistBrush") : B("PorcelainBrush"),
            Cells = Strip.Cells(S("strip"), e.GetProperty("frac").GetDouble(), e.GetProperty("seed").GetUInt32())
                .Select(c => c switch
                {
                    'h' => B("BrassBrush"),
                    'p' => new SolidColorBrush(Color.FromArgb(0x61, 0xC9, 0xA4, 0x5C)),
                    _ => (Brush)new SolidColorBrush(Color.FromArgb(0x17, 255, 255, 255)),
                }).ToList(),
        };
    }
}

/// <summary>A row's strip of 32 cells, as the canvas makes it (and ../Rust, the same way).</summary>
public static class Strip
{
    public static IEnumerable<char> Cells(string kind, double frac, uint seed)
    {
        var a = seed;
        double R()
        {
            unchecked
            {
                a += 0x6D2B79F5;
                var t = a;
                t = (t ^ (t >> 15)) * (t | 1);
                t ^= t + (t ^ (t >> 7)) * (t | 61);
                return (t ^ (t >> 14)) / 4294967296.0;
            }
        }
        var run = (int)Math.Round(frac * 32, MidpointRounding.AwayFromZero);
        for (var i = 0; i < 32; i++)
        {
            yield return kind switch
            {
                "full" => 'h',
                "order" => i < run ? 'h' : i == run ? 'p' : ' ',
                _ => R() < frac ? 'h' : R() < 0.06 ? 'p' : ' ',
            };
        }
    }
}

/// <summary>
/// A torrent's name with its category right after it: the name gives way (ellipsis) so that
/// the category always shows, which neither a StackPanel nor a Grid does by itself.
/// </summary>
public sealed class NameLine : Panel
{
    private const double Gap = 9;

    protected override Size MeasureOverride(Size available)
    {
        if (Children.Count < 2) return new Size();
        var cat = Children[1];
        cat.Measure(new Size(double.PositiveInfinity, available.Height));
        var room = Math.Max(0, available.Width - cat.DesiredSize.Width - Gap);
        Children[0].Measure(new Size(room, available.Height));
        return new Size(
            Math.Min(available.Width, Children[0].DesiredSize.Width + Gap + cat.DesiredSize.Width),
            Math.Max(Children[0].DesiredSize.Height, cat.DesiredSize.Height));
    }

    protected override Size ArrangeOverride(Size final)
    {
        if (Children.Count < 2) return final;
        var name = Children[0];
        var cat = Children[1];
        var h = Math.Max(name.DesiredSize.Height, cat.DesiredSize.Height);
        name.Arrange(new Rect(0, 0, name.DesiredSize.Width, h));
        // The category sits on the name's baseline: 1.5 lower for its smaller size.
        cat.Arrange(new Rect(name.DesiredSize.Width + Gap, 1.5, cat.DesiredSize.Width, h));
        return final;
    }
}
