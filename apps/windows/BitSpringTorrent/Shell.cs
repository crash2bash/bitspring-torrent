using System.Diagnostics;
using System.Runtime.InteropServices;
using BitSpringTorrent.Core;

namespace BitSpringTorrent;

/// <summary>What the window's side does with the system: Explorer, the video player.</summary>
public sealed class Shell : IShell
{
    /// <summary>Shows the place in Explorer, picked in its folder; when it is not there yet,
    /// the nearest folder of it that is. Through the shell's own call, which only shows and
    /// picks: nothing is opened (a torrent's file may be a program), and the path is never
    /// read as Explorer's arguments.</summary>
    public void Reveal(string path)
    {
        var place = path;
        if (!File.Exists(place) && !Directory.Exists(place))
        {
            // Up to the nearest folder: a file met on the way is not shown either.
            while (!Directory.Exists(place) && Path.GetDirectoryName(place) is { Length: > 0 } up && up != place)
                place = up;
            if (!Directory.Exists(place)) return;
        }
        if (SHParseDisplayName(Path.GetFullPath(place), IntPtr.Zero, out var item, 0, out _) != 0 || item == IntPtr.Zero) return;
        try { SHOpenFolderAndSelectItems(item, 0, IntPtr.Zero, 0); }
        finally { Marshal.FreeCoTaskMem(item); }
    }

    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern int SHParseDisplayName(string name, IntPtr bindContext, out IntPtr item, uint attributesIn, out uint attributesOut);

    /// <summary>With no items given, opens the folder <paramref name="item"/> is in and picks it.</summary>
    [DllImport("shell32.dll")]
    private static extern int SHOpenFolderAndSelectItems(IntPtr item, uint count, IntPtr items, uint flags);

    /// <summary>Starts the player on the stream's address, as player.rs did: the player chosen
    /// in the settings, else BitSpring Video where it usually is or on the PATH. Every "watch"
    /// starts a player of its own: it plays an address only when given one this way.</summary>
    public void Play(string address, string? chosen)
    {
        var player = Find(chosen) ?? throw new EngineError("BitSpring Video was not found. Choose the player in the settings.");
        Process.Start(new ProcessStartInfo(player) { ArgumentList = { address }, UseShellExecute = false })?.Dispose();
    }

    /// <summary>Opens what the engine said may be opened (open_place: a film, a picture, a
    /// book, a folder; never a program) with what Windows opens it with.</summary>
    public void Open(string path) =>
        Process.Start(new ProcessStartInfo(path) { UseShellExecute = true })?.Dispose();

    public void Copy(string text)
    {
        var data = new Windows.ApplicationModel.DataTransfer.DataPackage();
        data.SetText(text);
        Windows.ApplicationModel.DataTransfer.Clipboard.SetContent(data);
    }

    /// <summary>The player's program files, as BitSpring Video's own builds name them: the
    /// bare player first (it takes an address), then the Windows app.</summary>
    private static readonly string[] Programs = ["bitspring-video.exe", "BitSpringVideo.exe"];

    private static string? Find(string? chosen)
    {
        if (!string.IsNullOrEmpty(chosen))
        {
            if (File.Exists(chosen)) return chosen;
            return Programs.Select(p => Path.Combine(chosen, p)).FirstOrDefault(File.Exists);
        }
        var folders = new List<string>();
        foreach (var root in new[] { Environment.SpecialFolder.LocalApplicationData, Environment.SpecialFolder.ProgramFiles })
        {
            var r = Environment.GetFolderPath(root);
            folders.Add(Path.Combine(r, "Programs", "BitSpring Video"));
            folders.Add(Path.Combine(r, "BitSpring Video"));
        }
        folders.AddRange((Environment.GetEnvironmentVariable("PATH") ?? "").Split(Path.PathSeparator, StringSplitOptions.RemoveEmptyEntries));
        return folders.SelectMany(f => Programs.Select(p => Path.Combine(f, p))).FirstOrDefault(File.Exists);
    }
}
