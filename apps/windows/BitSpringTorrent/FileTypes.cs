using System.Runtime.InteropServices;
using System.Security;
using Microsoft.Win32;

namespace BitSpringTorrent;

/// <summary>Tells Windows that this program opens .torrent files and magnet links, so that it is
/// offered under "Open with" and in Settings, Default apps, as BitSpring Video does for videos.
///
/// The program has no installer to do this, so it does it itself each time it starts, for the
/// person using it only (nothing here needs an administrator), and only where what Windows has
/// written down differs from where the program is now. It never makes itself the program a
/// link or a file opens with: Windows leaves that to the person (Settings, Default apps, which
/// the settings page opens), and so does this. It writes no "magnet" key of its own, which
/// would take the links from whatever opens them now.</summary>
internal static class FileTypes
{
    private const string Name = "BitSpring Torrent";
    private const string TorrentKind = "BitSpringTorrent.Torrent";
    private const string MagnetKind = "BitSpringTorrent.Magnet";

    public static void Register()
    {
        try
        {
            var program = Environment.ProcessPath;
            if (program == null) return;
            // "--" ends the options: whatever a link or a file name holds (a quote that splits
            // it, a word that looks like an option) is read as something to open, never as one.
            var open = $"\"{program}\" -- \"%1\"";
            var picture = $"\"{program}\",0";
            var changed = false;

            using var classes = Registry.CurrentUser.CreateSubKey(@"Software\Classes");
            using var capabilities = Registry.CurrentUser.CreateSubKey($@"Software\{Name}\Capabilities");

            // The program as one that can be picked for a file.
            var application = $@"Applications\{Path.GetFileName(program)}";
            changed |= Set(classes, application, "FriendlyAppName", Name);
            changed |= Set(classes, $@"{application}\shell\open\command", null, open);
            changed |= Set(classes, $@"{application}\SupportedTypes", ".torrent", "");

            // A .torrent file: what it is called, its picture, how it is opened; offered for
            // the ending beside whatever opens it now.
            changed |= Set(classes, TorrentKind, null, "BitTorrent file");
            changed |= Set(classes, $@"{TorrentKind}\DefaultIcon", null, picture);
            changed |= Set(classes, $@"{TorrentKind}\shell\open\command", null, open);
            changed |= Set(classes, @".torrent\OpenWithProgids", TorrentKind, "");

            // A magnet link: a kind of address this program can be chosen for.
            changed |= Set(classes, MagnetKind, null, "Magnet link");
            changed |= Set(classes, MagnetKind, "URL Protocol", "");
            changed |= Set(classes, $@"{MagnetKind}\DefaultIcon", null, picture);
            changed |= Set(classes, $@"{MagnetKind}\shell\open\command", null, open);

            // Listed in Settings, Default apps, with what it can be chosen for.
            changed |= Set(capabilities, "", "ApplicationName", Name);
            changed |= Set(capabilities, "", "ApplicationDescription", "Downloads and shares torrents; films can be watched while they arrive.");
            changed |= Set(capabilities, "FileAssociations", ".torrent", TorrentKind);
            changed |= Set(capabilities, "URLAssociations", "magnet", MagnetKind);
            changed |= Set(Registry.CurrentUser, @"Software\RegisteredApplications", Name, $@"Software\{Name}\Capabilities");

            // Explorer keeps what it knew about file types until told that something changed.
            if (changed) SHChangeNotify(AssociationsChanged, 0, IntPtr.Zero, IntPtr.Zero);
        }
        catch (Exception e) when (e is SecurityException or UnauthorizedAccessException or IOException)
        {
            // The registry is closed to this person: the program works without any of this.
        }
    }

    /// <summary>Settings, Default apps, at this program's own page, where the person chooses.</summary>
    public static Uri DefaultAppsPage => new("ms-settings:defaultapps?registeredAppUser=" + Uri.EscapeDataString(Name));

    /// <summary>Write a value unless it is already there. Says whether anything was written.</summary>
    private static bool Set(RegistryKey under, string path, string? name, string value)
    {
        using var key = path == "" ? null : under.CreateSubKey(path);
        var at = key ?? under;
        if (at.GetValue(name) is string now && now == value) return false;
        at.SetValue(name, value, RegistryValueKind.String);
        return true;
    }

    private const int AssociationsChanged = 0x08000000;

    [DllImport("shell32.dll")]
    private static extern void SHChangeNotify(int what, uint how, IntPtr first, IntPtr second);
}
