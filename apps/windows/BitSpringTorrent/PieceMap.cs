using BitSpringTorrent.Core;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;
using Path = Microsoft.UI.Xaml.Shapes.Path;

namespace BitSpringTorrent;

/// <summary>A piece map: a row's strip (one line of cells) or the inspector's mosaic (lines of
/// them, read left to right and down). Drawn as one shape per brightness, so a map of hundreds
/// of cells is a handful of elements, and only redrawn when its cells change.</summary>
public sealed partial class PieceMap : Canvas
{
    public static readonly DependencyProperty CellsProperty = DependencyProperty.Register(
        nameof(Cells), typeof(PieceCells), typeof(PieceMap), new PropertyMetadata(null, (d, _) => ((PieceMap)d).Draw()));

    public PieceCells? Cells
    {
        get => (PieceCells?)GetValue(CellsProperty);
        set => SetValue(CellsProperty, value);
    }

    /// <summary>Cells to a line; the lines are as many as the cells need.</summary>
    public int Columns { get; set; } = 32;

    public double Gap { get; set; } = 1.5;

    /// <summary>A line's height; the strip's is the whole height.</summary>
    public double CellHeight { get; set; } = 8;

    public PieceMap()
    {
        SizeChanged += (_, _) => Draw();
    }

    private void Draw()
    {
        Children.Clear();
        if (Cells is not { Fill.Length: > 0 } cells || ActualWidth <= 0) return;
        var n = cells.Fill.Length;
        var columns = Math.Min(Columns, n);
        var rows = (n + columns - 1) / columns;
        var w = (ActualWidth - Gap * (columns - 1)) / columns;
        var h = CellHeight;
        Height = rows * h + (rows - 1) * Gap;

        var levels = new GeometryGroup?[Look.Steps];
        GeometryGroup? left = null;
        for (var i = 0; i < n; i++)
        {
            double x = i % columns * (w + Gap), y = i / columns * (h + Gap);
            if (cells.Left.Length > i && cells.Left[i])
            {
                (left ??= new GeometryGroup()).Children.Add(new RectangleGeometry { Rect = new Rect(x, y + h / 2 - 1, w + Gap, 2) });
                continue;
            }
            var level = PieceCells.Level(cells.Fill[i], Look.Steps);
            (levels[level] ??= new GeometryGroup()).Children.Add(new RectangleGeometry { Rect = new Rect(x, y, Math.Max(0.5, w), h) });
        }
        for (var l = 0; l < levels.Length; l++)
            if (levels[l] is { } g) Children.Add(new Path { Data = g, Fill = Look.Brush(Look.Cell(cells.Tone, l)) });
        if (left != null) Children.Add(new Path { Data = left, Fill = Look.Brush(Look.LeftOut) });
    }
}

/// <summary>The last minute's speeds as two lines, down in brass over a shade, up in patina.</summary>
public sealed partial class Spark : Canvas
{
    private readonly Polyline down = new() { Stroke = Look.Brush(Look.Brass), StrokeThickness = 1.6, StrokeLineJoin = PenLineJoin.Round };
    private readonly Polyline up = new() { Stroke = Look.Brush(Look.Patina), StrokeThickness = 1.6, StrokeLineJoin = PenLineJoin.Round };
    private readonly Polygon shade = new();

    public Spark()
    {
        var b = new LinearGradientBrush { StartPoint = new Point(0, 0), EndPoint = new Point(0, 1) };
        b.GradientStops.Add(new GradientStop { Color = Windows.UI.Color.FromArgb(0x40, 0xC9, 0xA4, 0x5C), Offset = 0 });
        b.GradientStops.Add(new GradientStop { Color = Windows.UI.Color.FromArgb(0x00, 0xC9, 0xA4, 0x5C), Offset = 1 });
        shade.Fill = b;
        Children.Add(shade);
        Children.Add(up);
        Children.Add(down);
    }

    public void Show(double[] downs, double[] ups)
    {
        double w = ActualWidth > 0 ? ActualWidth : Width, h = ActualHeight > 0 ? ActualHeight : Height;
        PointCollection Line(double[] v)
        {
            var points = new PointCollection();
            // Sixty seconds across, the newest at the right.
            for (var i = 0; i < v.Length; i++)
                points.Add(new Point(w - (v.Length - 1 - i) * (w / 59), h - 2 - v[i] * (h - 4)));
            return points;
        }
        down.Points = Line(downs);
        up.Points = Line(ups);
        var area = Line(downs);
        if (area.Count > 0)
        {
            area.Add(new Point(w, h));
            area.Add(new Point(area[0].X, h));
        }
        shade.Points = area;
    }
}
