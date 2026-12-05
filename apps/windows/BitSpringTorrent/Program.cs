using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;

namespace BitSpringTorrent;

/// <summary>How the program was started: what to open (magnet links, .torrent files, as a
/// browser or Explorer hands them over), and a few options for trying things out.</summary>
public sealed record Launch(
    List<string> Items, bool Demo, string? State, string? Downloads, string? Log, string? Language,
    string? Select, string? Filter, string? Show, (int Width, int Height)? Size, bool Commit)
{
    public static Launch Parse(string[] args)
    {
        var items = new List<string>();
        bool demo = false, commit = false;
        string? state = null, downloads = null, log = null, language = null, select = null, filter = null, show = null;
        (int, int)? size = null;
        for (var i = 0; i < args.Length; i++)
        {
            string? Next() => i + 1 < args.Length ? args[++i] : null;
            // Everything after "--" is something to open (how Windows starts the program for a
            // magnet link or a .torrent file): never an option, whatever it looks like.
            if (args[i] == "--")
            {
                items.AddRange(args[(i + 1)..]);
                break;
            }
            switch (args[i])
            {
                // The design's torrents, no engine: for screenshots.
                case "--demo": demo = true; break;
                // The real engine on a state and a download folder of their own.
                case "--state": state = Next(); break;
                case "--downloads": downloads = Next(); break;
                case "--log": log = Next(); break;
                case "--lang": language = Next(); break;
                // For screenshots: the torrent to show (the start of its name), the filter.
                case "--select": select = Next(); break;
                case "--filter": filter = Next(); break;
                case "--show": show = Next(); break;
                // For CI: the add dialog presses Add by itself once the torrent is known.
                case "--commit": commit = true; break;
                case "--size":
                    if (Next()?.Split('x') is [var w, var h] && int.TryParse(w, out var wi) && int.TryParse(h, out var hi)) size = (wi, hi);
                    break;
                default:
                    if (!args[i].StartsWith("--")) items.Add(args[i]);
                    break;
            }
        }
        return new Launch(items, demo, state, downloads, log, language, select, filter, show, size, commit);
    }
}

/// <summary>One window for the whole session: a second start (a magnet link clicked in a
/// browser while the app runs) hands what it was started with to the first, over a pipe only
/// this user can open, and goes. The first reads it as the engine reads a stranger's link.</summary>
public static class Program
{
    public static Launch Launch { get; private set; } = Launch.Parse([]);

    /// <summary>What a second start hands over: its items and the folder it was started in.</summary>
    public sealed record Handover(List<string> Items, string Folder);

    /// <summary>Pipes are seen from every session of the machine, the mutex only in this one:
    /// the session's number in the name keeps each start talking to its own session's app.</summary>
    private static string Pipe => Launch.Demo || Launch.State != null
        ? "BitSpringTorrent.Handover.Scratch." + Environment.ProcessId
        : "BitSpringTorrent.Handover." + System.Diagnostics.Process.GetCurrentProcess().SessionId;

    [DllImport("user32.dll")]
    private static extern bool AllowSetForegroundWindow(int processId);

    [STAThread]
    private static int Main(string[] args)
    {
        Launch = Launch.Parse(args);
        // A scratch start (demo, own state) is never the one others hand over to.
        var scratch = Launch.Demo || Launch.State != null;
        var primary = true;
        using var first = scratch ? null : new Mutex(true, @"Local\BitSpringTorrent", out primary);
        if (!primary)
        {
            HandOver();
            return 0;
        }

        WinRT.ComWrappersSupport.InitializeComWrappers();
        Application.Start(started =>
        {
            SynchronizationContext.SetSynchronizationContext(new DispatcherQueueSynchronizationContext(DispatcherQueue.GetForCurrentThread()));
            _ = new App();
        });
        GC.KeepAlive(first);
        return 0;
    }

    /// <summary>Gives this start's items to the running app, which may then come to the front.</summary>
    private static void HandOver()
    {
        AllowSetForegroundWindow(-1);
        var handover = new Handover(Launch.Items, Environment.CurrentDirectory);
        for (var attempt = 0; attempt < 25; attempt++)
        {
            try
            {
                using var pipe = new NamedPipeClientStream(".", Pipe, PipeDirection.Out, PipeOptions.CurrentUserOnly);
                pipe.Connect(200);
                var bytes = Encoding.UTF8.GetBytes(System.Text.Json.JsonSerializer.Serialize(handover, AppJson.Default.Handover));
                pipe.Write(bytes);
                return;
            }
            catch (Exception e) when (e is TimeoutException or IOException)
            {
                // The first one is still starting.
                Thread.Sleep(200);
            }
        }
    }

    /// <summary>Takes what later starts hand over, for as long as the app runs.</summary>
    public static async Task Listen(Func<Handover, Task> take, CancellationToken stop)
    {
        while (!stop.IsCancellationRequested)
        {
            try
            {
                await using var pipe = new NamedPipeServerStream(Pipe, PipeDirection.In, 1, PipeTransmissionMode.Byte, PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
                await pipe.WaitForConnectionAsync(stop);
                using var reader = new StreamReader(pipe, Encoding.UTF8);
                var text = await reader.ReadToEndAsync(stop);
                // Taken without waiting: its dialogs may stay open a while, and the next start
                // must find the pipe listening meanwhile.
                if (System.Text.Json.JsonSerializer.Deserialize(text, AppJson.Default.Handover) is { } h) _ = Take(take, h);
            }
            catch (OperationCanceledException) { return; }
            catch (Exception e) when (e is IOException or System.Text.Json.JsonException) { }
        }
    }

    private static async Task Take(Func<Handover, Task> take, Handover h)
    {
        try { await take(h); }
        catch (Exception e) { App.Note("handover: " + e.Message); }
    }
}

[System.Text.Json.Serialization.JsonSerializable(typeof(Program.Handover))]
internal sealed partial class AppJson : System.Text.Json.Serialization.JsonSerializerContext;
