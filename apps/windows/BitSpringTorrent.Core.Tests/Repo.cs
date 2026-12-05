using System.Runtime.InteropServices;

namespace BitSpringTorrent.Core.Tests;

/// <summary>Where things are in the repository, found from where the tests run.</summary>
internal static class Repo
{
    public static readonly string Root = Find();

    private static string Find()
    {
        var dir = new DirectoryInfo(AppContext.BaseDirectory);
        while (dir != null && !(File.Exists(Path.Combine(dir.FullName, "Cargo.toml")) && Directory.Exists(Path.Combine(dir.FullName, "crates", "door"))))
            dir = dir.Parent;
        return dir?.FullName ?? throw new InvalidOperationException("not inside the repository");
    }

    /// <summary>The web interface's dictionaries, which the Windows app carries.</summary>
    public static string Locales => Path.Combine(Root, "apps", "desktop", "src", "lib", "locales");

    /// <summary>The engine's library, as cargo leaves it: the one BITSPRING_TORRENT_LIBRARY
    /// names, else the newest of the usual places; null when none was built.</summary>
    public static string? EngineLibrary()
    {
        if (Environment.GetEnvironmentVariable("BITSPRING_TORRENT_LIBRARY") is { Length: > 0 } named) return named;
        var file = RuntimeInformation.IsOSPlatform(OSPlatform.Windows) ? "bitspring_torrent.dll"
            : RuntimeInformation.IsOSPlatform(OSPlatform.OSX) ? "libbitspring_torrent.dylib"
            : "libbitspring_torrent.so";
        var target = Environment.GetEnvironmentVariable("CARGO_TARGET_DIR") is { Length: > 0 } t ? t : Path.Combine(Root, "target");
        if (!Directory.Exists(target)) return null;
        return Directory.EnumerateFiles(target, file, SearchOption.AllDirectories)
            .Where(f => !f.Contains($"{Path.DirectorySeparatorChar}deps{Path.DirectorySeparatorChar}"))
            .OrderByDescending(File.GetLastWriteTimeUtc)
            .FirstOrDefault();
    }
}
