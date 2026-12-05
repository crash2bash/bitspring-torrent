using System.ComponentModel;
using Microsoft.UI.Xaml;

namespace BitSpringTorrent;

/// <summary>The list's columns, shared by its head and every row: where the list is narrow,
/// the size and the upload speed go (as on the Mac), so the names keep their room.</summary>
public sealed partial class Columns : INotifyPropertyChanged
{
    public static Columns Shared { get; } = new();

    /// <summary>Below this, the list is narrow.</summary>
    private const double Narrow = 700;

    private bool wide = true;

    public event PropertyChangedEventHandler? PropertyChanged;

    public GridLength Size => wide ? new GridLength(62) : new GridLength(0);
    public GridLength Up => wide ? new GridLength(74) : new GridLength(0);
    public GridLength Pieces => new(wide ? 112 : 72);
    public GridLength Left => new(wide ? 84 : 72);
    /// <summary>A column of no width keeps the space between columns: the narrow list
    /// gives that back by drawing the gone columns' neighbours closer.</summary>
    public Thickness Gap => wide ? new Thickness(0) : new Thickness(-12, 0, 0, 0);
    public Visibility Shown => wide ? Visibility.Visible : Visibility.Collapsed;

    public void Fit(double listWidth)
    {
        var now = listWidth >= Narrow;
        if (now == wide) return;
        wide = now;
        foreach (var p in new[] { nameof(Size), nameof(Up), nameof(Pieces), nameof(Left), nameof(Gap), nameof(Shown) })
            PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(p));
    }
}
