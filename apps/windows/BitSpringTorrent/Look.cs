using BitSpringTorrent.Core;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using Windows.UI;

namespace BitSpringTorrent;

/// <summary>The family's look as the markup reaches it (x:Bind functions): a tone's colour,
/// a state's glyph, a piece cell's brightness.</summary>
public static class Look
{
    public static readonly Color Porcelain = Color.FromArgb(255, 0xE8, 0xED, 0xEA);
    public static readonly Color Mist = Color.FromArgb(255, 0xB2, 0xBF, 0xC3);
    public static readonly Color MistDim = Color.FromArgb(255, 0x7F, 0x91, 0x97);
    public static readonly Color Brass = Color.FromArgb(255, 0xC9, 0xA4, 0x5C);
    public static readonly Color Patina = Color.FromArgb(255, 0x5F, 0xB3, 0xA3);
    public static readonly Color Alarm = Color.FromArgb(255, 0xE5, 0x62, 0x5E);

    private static readonly Dictionary<Color, SolidColorBrush> Brushes = [];

    public static SolidColorBrush Brush(Color c)
    {
        if (!Brushes.TryGetValue(c, out var b)) Brushes[c] = b = new SolidColorBrush(c);
        return b;
    }

    public static Color Of(Tone t) => t switch
    {
        Tone.Have => Brass,
        Tone.Give => Patina,
        Tone.Alarm => Alarm,
        Tone.Done => Porcelain,
        _ => MistDim,
    };

    /// <summary>A tone's colour: for a state's glyph, the inspector's state.</summary>
    public static Brush ToneBrush(Tone t) => Brush(Of(t));

    /// <summary>A name's colour: quieter while paused or waiting.</summary>
    public static Brush NameBrush(bool quiet) => Brush(quiet ? Mist : Porcelain);

    public static Brush AlarmOr(bool alarm, Color otherwise) => Brush(alarm ? Alarm : otherwise);

    /// <summary>A filter's words: alarm for the errors' one.</summary>
    public static Brush FilterBrush(bool error) => Brush(error ? Alarm : Mist);
    public static Brush FilterCountBrush(bool error) => Brush(error ? Alarm : MistDim);

    public static Brush PromiseBrush(bool alarm) => Brush(alarm ? Alarm : Brass);

    /// <summary>The words where a row's speeds would be: alarm for what is to be put right,
    /// and quiet for what is waited for.</summary>
    public static Brush NoteBrush(bool alarm) => Brush(alarm ? Alarm : Mist);

    /// <summary>What a torrent is doing, as a glyph of Segoe Fluent Icons.</summary>
    public static string Glyph(TorrentState s) => s switch
    {
        TorrentState.Downloading => "",
        TorrentState.Seeding => "",
        TorrentState.Paused => "",
        TorrentState.Completed => "",
        TorrentState.Queued => "",
        TorrentState.Checking => "",
        TorrentState.Moving => "",
        _ => "",
    };

    public static Visibility Shown(bool on) => on ? Visibility.Visible : Visibility.Collapsed;
    public static Visibility Hidden(bool on) => on ? Visibility.Collapsed : Visibility.Visible;
    public static Visibility ShownText(string s) => string.IsNullOrEmpty(s) ? Visibility.Collapsed : Visibility.Visible;

    // --- Piece maps ------------------------------------------------------------------------

    /// <summary>How many brightnesses a piece map is drawn in (PieceCells.Level).</summary>
    public const int Steps = 9;

    /// <summary>A cell with nothing in it.</summary>
    public static readonly Color Unlit = Color.FromArgb(0x1C, 0xE8, 0xED, 0xEA);

    /// <summary>Where a file not chosen for download is: a thin line, not a cell.</summary>
    public static readonly Color LeftOut = Color.FromArgb(0x3D, 0xE8, 0xED, 0xEA);

    /// <summary>A cell's colour at a level: the tone mixed into the empty cell's, from 30 %
    /// for the faintest lit one to the whole colour (PieceMap.svelte, the Mac's PieceTone).</summary>
    public static Color Cell(Tone tone, int level)
    {
        if (level <= 0) return Unlit;
        var lit = tone == Tone.Idle ? Mist : Of(tone);
        var fill = (double)(level - 1) / (Steps - 2);
        var t = 0.3 + 0.7 * fill;
        static byte Mix(byte a, byte b, double t) => (byte)Math.Round(a + (b - a) * t);
        return Color.FromArgb(Mix(Unlit.A, lit.A, t), Mix(Unlit.R, lit.R, t), Mix(Unlit.G, lit.G, t), Mix(Unlit.B, lit.B, t));
    }
}
