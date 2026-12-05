using System.ComponentModel;
using System.Runtime.CompilerServices;

namespace BitSpringTorrent.Core;

/// <summary>Something the window binds to (x:Bind, OneWay): it says when a property changes,
/// and only when the value is new, so a tick that changes nothing redraws nothing.</summary>
public abstract class Observable : INotifyPropertyChanged
{
    public event PropertyChangedEventHandler? PropertyChanged;

    protected bool Set<T>(ref T field, T value, [CallerMemberName] string? name = null)
    {
        if (EqualityComparer<T>.Default.Equals(field, value)) return false;
        field = value;
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(name));
        return true;
    }

    protected void Changed([CallerMemberName] string? name = null) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(name));
}

/// <summary>The colour of a torrent's data by what it is doing: brass arriving, patina given,
/// alarm for errors, porcelain for complete, mist for standing still (Theme.swift's tones).</summary>
public enum Tone { Have, Give, Alarm, Done, Idle }

public static class Tones
{
    /// <summary>The state glyph's and the display's tone.</summary>
    public static Tone Of(TorrentState s) => s switch
    {
        TorrentState.Downloading or TorrentState.Checking => Tone.Have,
        TorrentState.Seeding => Tone.Give,
        TorrentState.Completed => Tone.Done,
        TorrentState.Error => Tone.Alarm,
        _ => Tone.Idle,
    };

    /// <summary>The lit colour of a piece map: as <see cref="Of"/>, but mist where nothing moves.</summary>
    public static Tone Lit(TorrentState s) => s switch
    {
        TorrentState.Downloading => Tone.Have,
        TorrentState.Seeding => Tone.Give,
        TorrentState.Error => Tone.Alarm,
        _ => Tone.Idle,
    };
}
