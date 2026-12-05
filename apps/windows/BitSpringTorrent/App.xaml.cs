using System.Diagnostics;
using System.Runtime.InteropServices;
using BitSpringTorrent.Core;
using Microsoft.UI.Xaml;

namespace BitSpringTorrent;

public partial class App : Application
{
    private MainWindow? window;
    private IBackend? backend;
    private readonly CancellationTokenSource stopping = new();

    public App()
    {
        InitializeComponent();
        UnhandledException += (_, e) => Note($"Crash: {e.Exception}");
        DebugSettings.XamlResourceReferenceFailed += (_, e) => Note("Markup: " + e.Message);
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        var launch = Program.Launch;
        // The language chosen in the settings is kept beside the engine's state.
        if (!launch.Demo) AppPreferences.Folder = StateFolder(launch);
        // What Windows offers it for; not from a scratch start (CI, a try-out).
        if (!launch.Demo && launch.State == null) Task.Run(FileTypes.Register);
        var strings = new Strings(Path.Combine(AppContext.BaseDirectory, "locales"), launch.Language ?? AppPreferences.Language);
        string? failed = null;
        try
        {
            backend = launch.Demo ? new DemoBackend() : StartEngine(launch);
        }
        catch (Exception e) when (e is EngineError or DllNotFoundException or EntryPointNotFoundException)
        {
            // The window still comes up, and says why there is nothing in it.
            Note($"Engine: {e}");
            failed = e.Message;
            backend = new UnavailableBackend(strings.T("win.engineFailed", ("why", failed)));
        }
        var model = new AppModel(backend, strings, new Shell());
        window = new MainWindow(model, launch);
        window.Closed += (_, _) => Quit();
        window.Activate();
        model.Start();
        if (failed != null) model.Say(strings.T("win.engineFailed", ("why", failed)));
        _ = Program.Listen(async h => await window.Open(h.Items, h.Folder), stopping.Token);
        if (launch.Items.Count > 0) _ = window.Open(launch.Items, Environment.CurrentDirectory);
    }

    /// <summary>The engine on the Tauri app's state, so the settings and the torrents carry
    /// over: %APPDATA%\dev.bitspring.torrent, downloads to the user's Downloads.</summary>
    private static string StateFolder(Launch launch) =>
        launch.State ?? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "dev.bitspring.torrent");

    private static RustBackend StartEngine(Launch launch)
    {
        var state = StateFolder(launch);
        Directory.CreateDirectory(state);
        var downloads = launch.Downloads ?? KnownFolders.Downloads() ?? Path.Combine(state, "downloads");
        return RustBackend.Start(state, downloads);
    }

    private void Quit()
    {
        stopping.Cancel();
        // Resume data is written, so the next start checks nothing again.
        backend?.Shutdown();
    }

    /// <summary>Leave word of what happened where it can be found afterwards: the --log file.</summary>
    public static void Note(string line)
    {
        if (Program.Launch.Log is not { } log) return;
        try { File.AppendAllText(log, $"{DateTime.Now:HH:mm:ss.fff} {line}\n"); }
        catch (IOException) { }
    }

    /// <summary>Milliseconds since Windows started the process.</summary>
    public static long SinceStart() => (long)(DateTime.Now - Process.GetCurrentProcess().StartTime).TotalMilliseconds;
}

/// <summary>The folders Windows knows by an id, wherever the user has moved them.</summary>
internal static class KnownFolders
{
    private static readonly Guid DownloadsId = new("374DE290-123F-4565-9164-39C4925E467B");

    [DllImport("shell32.dll")]
    private static extern int SHGetKnownFolderPath(in Guid id, uint flags, IntPtr token, out IntPtr path);

    public static string? Downloads()
    {
        if (SHGetKnownFolderPath(DownloadsId, 0, IntPtr.Zero, out var p) != 0) return null;
        try { return Marshal.PtrToStringUni(p); }
        finally { Marshal.FreeCoTaskMem(p); }
    }
}
