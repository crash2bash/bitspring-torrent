using System.Diagnostics;
using Microsoft.UI.Xaml;

namespace CompareWinUI;

public partial class App : Application
{
    /// <summary>Where to write what happened: `--log FILE`, otherwise nowhere.</summary>
    public static string? Log { get; private set; }

    private MainWindow? window;

    public App()
    {
        var args = Environment.GetCommandLineArgs();
        var at = Array.IndexOf(args, "--log");
        if (at >= 0 && at + 1 < args.Length) Log = args[at + 1];
        InitializeComponent();
        UnhandledException += (_, e) => Note($"Crash: {e.Exception}");
        DebugSettings.XamlResourceReferenceFailed += (_, e) => Note("Markup: " + e.Message);
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        try
        {
            window = new MainWindow();
            window.Activate();
        }
        catch (Exception e)
        {
            Note($"Crash: {e}");
            throw;
        }
    }

    /// <summary>Milliseconds since Windows started the process.</summary>
    public static long SinceStart() =>
        (long)(DateTime.Now - Process.GetCurrentProcess().StartTime).TotalMilliseconds;

    public static void Note(string line)
    {
        if (Log == null) return;
        try { File.AppendAllText(Log, line + "\n"); }
        catch (IOException) { }
    }
}
