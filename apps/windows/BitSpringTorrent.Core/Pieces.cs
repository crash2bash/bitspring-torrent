namespace BitSpringTorrent.Core;

/// <summary>A piece map as cells: how full each is (0..1), and where nothing was chosen for
/// download. The window draws it; this says what to draw, as PieceMap.svelte and the Mac's
/// PieceStrip and Mosaic do.</summary>
public sealed record PieceCells(double[] Fill, bool[] Left, Tone Tone)
{
    public static readonly PieceCells Empty = new([], [], Tone.Idle);

    /// <summary>The engine's stretches (0-255) averaged into <paramref name="n"/> cells; with
    /// none, a run from the start as long as the fraction.</summary>
    public static PieceCells Of(byte[] pieces, double fraction, int n, Tone tone, IReadOnlyList<bool>? chosen = null)
    {
        var fill = pieces.Length == 0
            ? Enumerable.Range(0, n).Select(i => i < fraction * n ? 1.0 : 0).ToArray()
            : Resample(pieces, n);
        var left = new bool[n];
        if (chosen is { Count: > 0 })
        {
            for (var i = 0; i < n; i++)
            {
                int a = i * chosen.Count / n, b = Math.Max(a + 1, (i + 1) * chosen.Count / n);
                var any = false;
                for (var k = a; k < Math.Min(b, chosen.Count) && !any; k++) any = chosen[k];
                // A cell is left out (a thin line) where nothing was chosen and nothing is there.
                left[i] = !any && fill[i] <= 0;
            }
        }
        return new PieceCells(fill, left, tone);
    }

    /// <summary><paramref name="values"/> (0-255) averaged into <paramref name="n"/> cells, 0..1.</summary>
    public static double[] Resample(byte[] values, int n)
    {
        if (values.Length == 0) return new double[n];
        var cells = new double[n];
        for (var i = 0; i < n; i++)
        {
            var a = i * values.Length / n;
            var b = Math.Min(values.Length, Math.Max(a + 1, (i + 1) * values.Length / n));
            double sum = 0;
            for (var k = a; k < b; k++) sum += values[k];
            cells[i] = sum / (b - a) / 255;
        }
        return cells;
    }

    /// <summary>The same picture: nothing to redraw.</summary>
    public bool Same(PieceCells? other) =>
        other != null && other.Tone == Tone && other.Fill.AsSpan().SequenceEqual(Fill) && other.Left.AsSpan().SequenceEqual(Left);

    /// <summary>A cell's brightness as the window shows it, in <paramref name="steps"/> levels:
    /// 0 for an empty cell, then from 30 % of the tone for the faintest lit one to the whole
    /// colour. The window keeps a brush per level.</summary>
    public static int Level(double fill, int steps) =>
        fill <= 0 ? 0 : 1 + (int)Math.Round(Math.Min(1, fill) * (steps - 2));
}
