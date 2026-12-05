using System.Diagnostics;
using BitSpringTorrent.Core;

namespace BitSpringTorrent;

/// <summary>What the window's side does with the system: Explorer, the video player.</summary>
public sealed class Shell : IShell
{
    /// <summary>Shows the place in Explorer, picked in its folder; the nearest folder of it
    /// that exists when it is not there yet.</summary>
    public void Reveal(string path)
    {
        var place = path;
        while (!File.Exists(place) && !Directory.Exists(place) && Path.GetDirectoryName(place) is { Length: > 0 } up && up != place)
            place = up;
        // The place itself, picked in its folder; or, when it is not there yet, the folder it
        // will be in, opened.
        var start = place == path
            ? new ProcessStartInfo("explorer.exe") { ArgumentList = { "/select,", place } }
            : new ProcessStartInfo("explorer.exe") { ArgumentList = { place } };
        Process.Start(start)?.Dispose();
    }

    /// <summary>Starts the player on the stream's address, as player.rs did: the player chosen
    /// in the settings, else BitSpring Video where it usually is or on the PATH. Every "watch"
    /// starts a player of its own: it plays an address only when given one this way.</summary>
    public void Play(string address, string? chosen)
    {
        var player = Find(chosen) ?? throw new EngineError("BitSpring Video was not found. Choose the player in the settings.");
        Process.Start(new ProcessStartInfo(player) { ArgumentList = { address }, UseShellExecute = false })?.Dispose();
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
